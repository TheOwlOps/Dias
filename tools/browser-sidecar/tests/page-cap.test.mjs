#!/usr/bin/env node
// Integration test for the per-bot page cap + warm-tier page
// reclaim. Drives the REAL server.mjs over stdio JSON-RPC against
// a local popup-chain fixture (every page links target=_blank to
// the next, so each click adopts a popup and grows the return
// stack). Proves:
//   A. with BOOM_BROWSER_MAX_PAGES=3, a 4th page in the chain
//      closes the OLDEST stack page: tabs_open/pages_open stay at
//      the cap, the working page is never the victim, and
//      tab_close still walks back through the surviving stack;
//   B. cooling hot -> warm closes EVERY page in the context (not
//      just the working page): status reports the warm bot with
//      pages_open = 0, and waking it reopens a single page at the
//      last URL.
//
// Run with `npm test` in tools/browser-sidecar. Needs a Chromium in
// the Playwright cache (or BOOM_CHROMIUM_PATH). If none can launch,
// the test SKIPS loudly (banner + exit 0) instead of passing
// vacuously.

import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const SIDECAR = path.join(here, "..", "server.mjs");
const RPC_TIMEOUT_MS = 45_000;

let failures = 0;
function check(name, cond, extra) {
  if (cond) console.log(`  ok ${name}`);
  else {
    failures++;
    console.log(`  FAIL ${name}${extra !== undefined ? " — " + JSON.stringify(extra).slice(0, 200) : ""}`);
  }
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// --- popup-chain fixture ------------------------------------------------------
const pageServer = http.createServer((req, res) => {
  const u = new URL(req.url, "http://127.0.0.1");
  if (u.pathname !== "/chain") {
    res.writeHead(404);
    res.end("nope");
    return;
  }
  const n = Number.parseInt(u.searchParams.get("n") || "0", 10) || 0;
  res.writeHead(200, { "content-type": "text/html" });
  res.end(`<!doctype html><title>Chain ${n}</title><body>
<p>CHAIN page ${n}</p>
<a id="next" href="/chain?n=${n + 1}" target="_blank">Next page</a>
</body>`);
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${pageServer.address().port}`;

// --- sidecar harness ----------------------------------------------------------
function startSidecar(extraEnv) {
  const boomHome = fs.mkdtempSync(path.join(os.tmpdir(), "boom-pagecap-test-"));
  const env = { ...process.env };
  for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];
  Object.assign(env, { BOOM_HOME: boomHome, ...extraEnv });
  const child = spawn(process.execPath, [SIDECAR], { env, stdio: ["pipe", "pipe", "pipe"] });
  child.stderr.on("data", () => {});
  let nextId = 0;
  const pending = new Map();
  let buf = "";
  child.stdout.on("data", (chunk) => {
    buf += chunk.toString("utf8");
    let i;
    while ((i = buf.indexOf("\n")) >= 0) {
      const line = buf.slice(0, i);
      buf = buf.slice(i + 1);
      if (!line.trim()) continue;
      let msg;
      try {
        msg = JSON.parse(line);
      } catch {
        continue;
      }
      const entry = pending.get(msg.id);
      if (!entry) continue;
      pending.delete(msg.id);
      clearTimeout(entry.timer);
      if (msg.error) entry.reject(msg.error);
      else entry.resolve(msg.result);
    }
  });
  const rpc = (method, params = {}) =>
    new Promise((resolve, reject) => {
      const id = ++nextId;
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error(`rpc ${method} timed out after ${RPC_TIMEOUT_MS}ms`));
      }, RPC_TIMEOUT_MS);
      pending.set(id, { resolve, reject, timer });
      child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
    });
  const stop = async () => {
    try {
      child.stdin.end();
    } catch {}
    await sleep(400);
    try {
      child.kill("SIGKILL");
    } catch {}
    fs.rmSync(boomHome, { recursive: true, force: true });
  };
  return { rpc, stop };
}
const findRef = (snap, label) =>
  (snap.elements || []).find((e) => e.label === label || e.name === label || (e.text || "").includes(label))?.ref;
const botStatus = async (rpc, bot) => {
  const st = await rpc("status", {});
  return (st.bots || []).find((b) => b.bot_id === bot) || null;
};

let skip = false;
try {
  // ---- A. the cap closes the oldest stack page, never the active one ----
  console.log("[page cap]");
  {
    const { rpc, stop } = startSidecar({
      BOOM_BROWSER_MAX_PAGES: "3",
      BOOM_BROWSER_HOT_IDLE_MS: "600000",
      BOOM_BROWSER_WARM_IDLE_MS: "1200000",
      // The scenario under test is adoption/capping, not the RSS
      // watchdog (watchdog.test.mjs owns that): a 3-page shard can
      // legitimately exceed the stock 600MB allowance on a small
      // host and be recycled mid-scenario.
      BOOM_BROWSER_SHARD_RSS_CAP_MB: "4096",
    });
    try {
      const bot = "capbot";
      let s;
      try {
        s = await rpc("open", { bot_id: bot, url: `${base}/chain?n=0` });
      } catch (e) {
        if (e && e.data && e.data.code === "CHROMIUM_NOT_FOUND") {
          skip = true;
          throw e;
        }
        throw e;
      }
      // Walk the chain: each click adopts the next page.
      for (const n of [1, 2]) {
        s = await rpc("click", { bot_id: bot, ref: findRef(s, "Next page") });
        check(`click adopted chain page ${n}`, (s.title || "") === `Chain ${n}`, s.title);
      }
      let entry = await botStatus(rpc, bot);
      check("3 pages open at the cap", entry && entry.pages_open === 3, entry && entry.pages_open);
      // The 4th adoption exceeds the cap: the oldest stack page
      // (chain 0) must be closed, the new working page kept.
      s = await rpc("click", { bot_id: bot, ref: findRef(s, "Next page") });
      check("4th adoption still lands on chain page 3", (s.title || "") === "Chain 3", s.title);
      check("snapshot tabs_open stays at the cap", (s.tabs_open || 0) === 3, s.tabs_open);
      entry = await botStatus(rpc, bot);
      check("status pages_open stays at the cap", entry && entry.pages_open === 3, entry && entry.pages_open);
      // tab_close walks back through the SURVIVING stack (chain 2,
      // then chain 1 — chain 0 was reclaimed by the cap).
      const back1 = await rpc("tab_close", { bot_id: bot });
      check("tab_close returns to chain page 2", (back1.title || "") === "Chain 2", back1.title);
      const back2 = await rpc("tab_close", { bot_id: bot });
      check("tab_close returns to chain page 1", (back2.title || "") === "Chain 1", back2.title);
      const none = await rpc("tab_close", { bot_id: bot }).catch((e) => e);
      check(
        "tab_close past the reclaimed page → NO_TAB_TO_CLOSE",
        none && none.data && none.data.code === "NO_TAB_TO_CLOSE",
        none && none.data
      );
      await rpc("close", { bot_id: bot });
    } finally {
      await stop();
    }
  }

  // ---- B. cooling to warm closes the whole stack ----
  console.log("[warm reclaim]");
  if (!skip) {
    const { rpc, stop } = startSidecar({
      BOOM_BROWSER_HOT_IDLE_MS: "250",
      BOOM_BROWSER_WARM_IDLE_MS: "1200000",
      BOOM_BROWSER_SWEEP_MS: "50",
      // Same scoping as part A: keep the RSS watchdog out of the
      // tier-cooling scenario (a 3-page shard can exceed the stock
      // 600MB allowance and be recycled to cold before it can cool
      // to warm — observed on the 8GB test VM).
      BOOM_BROWSER_SHARD_RSS_CAP_MB: "4096",
    });
    try {
      const bot = "warmbot";
      let s = await rpc("open", { bot_id: bot, url: `${base}/chain?n=0` });
      for (const n of [1, 2]) {
        s = await rpc("click", { bot_id: bot, ref: findRef(s, "Next page") });
        check(`warm fixture adopted chain page ${n}`, (s.title || "") === `Chain ${n}`, s.title);
      }
      let entry = await botStatus(rpc, bot);
      check("3 pages open before cooling", entry && entry.pages_open === 3, entry && entry.pages_open);
      // Idle past the hot window: the sweep cools the bot to warm.
      // Poll for the SETTLED warm state: status rides the fast lane
      // and can observe the bot mid-cool (tier already warm while a
      // page close is still in flight), so one transitional payload
      // proves nothing — the stable end state is what counts.
      const deadline = Date.now() + 45_000;
      let warm = null;
      while (Date.now() < deadline) {
        entry = await botStatus(rpc, bot);
        if (entry && entry.tier === "warm" && entry.has_page === false && entry.pages_open === 0) {
          warm = entry;
          break;
        }
        await sleep(150);
      }
      check("bot cooled to warm", !!warm, warm && warm.tier);
      check(
        "warm bot has NO live pages (stack reclaimed)",
        warm && warm.pages_open === 0 && warm.has_page === false,
        warm && { pages_open: warm.pages_open, has_page: warm.has_page }
      );
      // Waking reopens exactly one page, at the last URL (chain 2).
      s = await rpc("snapshot", { bot_id: bot });
      check("wake reopens the last page", (s.title || "") === "Chain 2", s.title);
      check("wake reopens a single page", !s.tabs_open || s.tabs_open === 1, s.tabs_open);
      await rpc("close", { bot_id: bot });
    } finally {
      await stop();
    }
  }
} catch (e) {
  if (!skip) {
    failures++;
    console.log(`  FAIL threw: ${e && e.message ? e.message : String(e)}`);
  }
} finally {
  pageServer.close();
}

if (skip) {
  console.log("\n==============================================================");
  console.log("SKIP: no Chromium could be launched in this environment,");
  console.log("so the page-cap integration test did NOT run.");
  console.log("==============================================================");
  process.exit(0);
}
if (failures > 0) {
  console.log(`\nPAGE-CAP TEST FAILED (${failures})`);
  process.exit(1);
}
console.log("\nPAGE-CAP INTEGRATION TEST PASSED");
