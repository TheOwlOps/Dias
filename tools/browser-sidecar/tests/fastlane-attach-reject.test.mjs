#!/usr/bin/env node
// Single-flight screencast attach — REJECTION paths (review
// finding N2). fastlane-attach.test.mjs proves the shared-success
// path; this suite proves what happens when the attach FAILS.
//
// Architecture note (why the assertions look the way they do): a
// view_start is first attempted on the FAST LANE, and an attach
// error there DECLINES to the queued handler, which retries the
// attach with full semantics. So a transient attach failure is
// absorbed before it ever reaches the RPC caller — the rejection
// is observable in the fast lane's decline log (stderr, TIMING),
// and a PERMANENT failure rejects on both paths and only then
// surfaces as the RPC error. The scenarios pin exactly that:
//
//   a. (fail-once) two concurrent view_starts: the first (shared)
//      attach send fails -> at least one fastlane_decline carries
//      the screencast error; the fallback retry attaches exactly
//      ONCE (one `view.start_screencast` timing line total), both
//      callers report viewing, frames flow; after view_stop a
//      fresh view_start attaches again — the failed attach left
//      no poisoned promise or wedged state behind.
//   b. (hang-once, 800ms deadline env) the first send never
//      settles: the Page.startScreencast DEADLINE is what releases
//      it (a fastlane_decline carries "did not complete within"),
//      the callers still end up viewing via the retry, and the
//      whole thing completes in deadline scale — not at the 15s
//      fast-lane op timeout or the 75s call timeout.
//   c. (fail, always) two concurrent view_starts BOTH reject at
//      the RPC surface with the screencast error (fast lane AND
//      queued path both fail), a later attempt rejects the same
//      way, no attach ever succeeds, and the bot stays answerable
//      (status) — repeated failure neither hangs nor wedges.
//
// Fault injection is the sidecar's test-only env hook
// BOOM_BROWSER_TEST_SCREENCAST (default off). Timing lines count
// SUCCESSFUL attaches only, exactly as in fastlane-attach.test.mjs.
//
// Needs a Chromium in the Playwright cache; SKIPs loudly when none
// can launch.

import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const SIDECAR = path.join(here, "..", "server.mjs");
const RPC_TIMEOUT_MS = 90_000;

function fail(msg) {
  console.error(`\nFAIL: ${msg}`);
  process.exit(1);
}
function ok(msg) {
  console.log(`ok - ${msg}`);
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const pageServer = http.createServer((req, res) => {
  const u = new URL(req.url, "http://127.0.0.1");
  if (u.pathname === "/dash") {
    res.writeHead(200, { "content-type": "text/html" });
    res.end(`<!doctype html><title>dash</title><body>
<div id="clock">0</div>
<script>let n=0; setInterval(() => { document.getElementById("clock").textContent = String(++n); }, 100);</script>
</body>`);
    return;
  }
  res.writeHead(404);
  res.end("nope");
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${pageServer.address().port}`;

function skipIfNoChromium(e) {
  if (e && e.data && e.data.code === "CHROMIUM_NOT_FOUND") {
    console.log("\n==============================================================");
    console.log("SKIP: no Chromium could be launched in this environment,");
    console.log("so the fastlane-attach-reject test did NOT run. Not a pass.");
    console.log("==============================================================");
    return true;
  }
  return false;
}

async function startServer(extraEnv) {
  const boomHome = fs.mkdtempSync(path.join(os.tmpdir(), "boom-attach-reject-"));
  const env = { ...process.env };
  for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];
  Object.assign(env, {
    BOOM_HOME: boomHome,
    BOOM_BROWSER_TIMING: "1",
    BOOM_BROWSER_HOT_CAP: "4",
    BOOM_BROWSER_WARM_CAP: "6",
    BOOM_BROWSER_HOT_IDLE_MS: "60000",
    BOOM_BROWSER_WARM_IDLE_MS: "120000",
    BOOM_BROWSER_SWEEP_MS: "5000",
  }, extraEnv);
  const child = spawn(process.execPath, [SIDECAR], { env, stdio: ["pipe", "pipe", "pipe"] });
  let nextId = 0;
  const pending = new Map();
  const frames = [];
  let stderrText = "";
  let buf = "";
  child.stdout.on("data", (chunk) => {
    buf += chunk;
    let idx;
    while ((idx = buf.indexOf("\n")) !== -1) {
      const line = buf.slice(0, idx);
      buf = buf.slice(idx + 1);
      let msg;
      try { msg = JSON.parse(line); } catch { continue; }
      if (msg.method === "frame" && msg.params) {
        frames.push({ at: Date.now(), bot_id: msg.params.bot_id });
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
  child.stderr.on("data", (d) => { stderrText += d.toString(); });
  function rpc(method, params = {}, timeoutMs = RPC_TIMEOUT_MS) {
    return new Promise((resolve, reject) => {
      const id = ++nextId;
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error(`rpc ${method} timed out after ${timeoutMs}ms`));
      }, timeoutMs);
      pending.set(id, { resolve, reject, timer });
      child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
    });
  }
  async function shutdown() {
    try { child.stdin.end(); } catch {}
    await sleep(500);
    try { child.kill("SIGKILL"); } catch {}
  }
  const attachCount = () =>
    (stderrText.match(/view\.start_screencast/g) || []).length;
  const declineWith = (substr) =>
    stderrText.split("\n").filter((l) => l.includes("fastlane_decline") && l.includes(substr)).length;
  async function waitFor(fn, timeoutMs, what) {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      const v = fn();
      if (v) return v;
      await sleep(100);
    }
    fail(`timed out waiting for ${what}`);
  }
  return { rpc, frames, attachCount, declineWith, waitFor, shutdown };
}

const BOT = "rejectbot";
const errText = (e) => JSON.stringify(e);

try {
  // ---- (a) fail-once: first attach rejects (shared), fallback retries once ----
  {
    const s = await startServer({ BOOM_BROWSER_TEST_SCREENCAST: "fail-once" });
    try {
      try {
        await s.rpc("open", { bot_id: BOT, url: `${base}/dash` });
      } catch (e) {
        if (skipIfNoChromium(e)) { await s.shutdown(); pageServer.close(); process.exit(0); }
        throw e;
      }
      ok("[fail-once] bot is hot on /dash");

      const [v1, v2] = await Promise.all([
        s.rpc("view_start", { bot_id: BOT }),
        s.rpc("view_start", { bot_id: BOT }),
      ]);
      if (!v1.viewing || !v2.viewing) {
        fail(`both view_starts should end up viewing via the fallback retry, got ${JSON.stringify([v1, v2])}`);
      }
      await sleep(300); // let any duplicate attach's timing line land
      const declines = s.declineWith("could not start screencast");
      if (declines < 1) {
        fail("expected at least one fastlane_decline carrying the screencast error (the first attach must have rejected and been declined)");
      }
      if (s.attachCount() !== 1) {
        fail(`exactly one successful attach should exist after the retry, timing count is ${s.attachCount()}`);
      }
      await s.waitFor(() => s.frames.some((f) => f.bot_id === BOT), 5_000, "a screencast frame");
      ok(`[fail-once] shared attach rejected (${declines} decline(s) logged), fallback attached exactly once, both callers viewing`);

      // Cleanup: stop + start attaches exactly once more — the
      // rejected attach left nothing poisoned behind.
      await s.rpc("view_stop", { bot_id: BOT });
      const v3 = await s.rpc("view_start", { bot_id: BOT });
      if (!v3.viewing) fail("view_start after view_stop should report viewing");
      await sleep(300);
      if (s.attachCount() !== 2) fail(`expected one more attach after view_stop (total 2), got ${s.attachCount()}`);
      ok("[fail-once] view_stop + view_start re-attaches cleanly after the earlier rejection");
      await s.rpc("view_stop", { bot_id: BOT });
    } finally {
      await s.shutdown();
    }
  }

  // ---- (b) hang-once: the startScreencast deadline releases the shared attach ----
  {
    const s = await startServer({
      BOOM_BROWSER_TEST_SCREENCAST: "hang-once",
      BOOM_BROWSER_SCREENCAST_DEADLINE_MS: "800",
    });
    try {
      await s.rpc("open", { bot_id: BOT, url: `${base}/dash` });
      ok("[hang-once] bot is hot on /dash");

      const startedAt = Date.now();
      const [v1, v2] = await Promise.all([
        s.rpc("view_start", { bot_id: BOT }, 30_000),
        s.rpc("view_start", { bot_id: BOT }, 30_000),
      ]);
      const elapsed = Date.now() - startedAt;
      if (!v1.viewing || !v2.viewing) {
        fail(`both view_starts should end up viewing via the post-deadline retry, got ${JSON.stringify([v1, v2])}`);
      }
      if (elapsed < 600) fail(`view_starts completed in ${elapsed}ms — too fast for the 800ms deadline to have governed the hanging send`);
      if (elapsed > 15_000) fail(`view_starts took ${elapsed}ms — the send deadline did not bound the hang`);
      await sleep(300);
      const declines = s.declineWith("did not complete within");
      if (declines < 1) {
        fail("expected a fastlane_decline carrying the deadline error (the hanging send must have been cut by the deadline)");
      }
      if (s.attachCount() !== 1) {
        fail(`exactly one successful attach should exist after the retry, timing count is ${s.attachCount()}`);
      }
      await s.waitFor(() => s.frames.some((f) => f.bot_id === BOT), 5_000, "a screencast frame");
      ok(`[hang-once] hanging send cut by the deadline in ${elapsed}ms, retry attached exactly once, both callers viewing`);
      await s.rpc("view_stop", { bot_id: BOT });
    } finally {
      await s.shutdown();
    }
  }

  // ---- (c) fail (always): rejection reaches every waiter; no wedge ----
  {
    const s = await startServer({ BOOM_BROWSER_TEST_SCREENCAST: "fail" });
    try {
      await s.rpc("open", { bot_id: BOT, url: `${base}/dash` });
      ok("[fail] bot is hot on /dash");

      const settled = await Promise.allSettled([
        s.rpc("view_start", { bot_id: BOT }, 30_000),
        s.rpc("view_start", { bot_id: BOT }, 30_000),
      ]);
      if (settled[0].status !== "rejected" || settled[1].status !== "rejected") {
        fail(`both concurrent view_starts should reject under permanent attach failure, got ${settled.map((x) => x.status).join(",")}`);
      }
      if (!/could not start screencast/.test(errText(settled[0].reason)) ||
          !/could not start screencast/.test(errText(settled[1].reason))) {
        fail(`rejections should carry the screencast error, got ${errText(settled[0].reason)} / ${errText(settled[1].reason)}`);
      }
      ok("[fail] both concurrent view_starts rejected with the screencast error");

      const third = await Promise.allSettled([s.rpc("view_start", { bot_id: BOT }, 30_000)]);
      if (third[0].status !== "rejected" || !/could not start screencast/.test(errText(third[0].reason))) {
        fail(`a later view_start should reject the same way, got ${third[0].status} ${third[0].status === "rejected" ? errText(third[0].reason) : ""}`);
      }
      if (s.attachCount() !== 0) fail(`no attach should ever succeed under permanent failure, timing count is ${s.attachCount()}`);
      const status = await s.rpc("status", {});
      if (!status || !Array.isArray(status.bots)) fail("status should still answer after repeated attach failures");
      ok("[fail] later attempt rejects identically; no attach succeeded; bot not wedged");
    } finally {
      await s.shutdown();
    }
  }

  console.log("\nALL FASTLANE-ATTACH-REJECT TESTS PASSED");
  pageServer.close();
  process.exit(0);
} catch (e) {
  console.error(e);
  pageServer.close();
  process.exit(1);
}
