#!/usr/bin/env node
// Integration test for the v3 memory watchdog: drives the REAL
// server.mjs over stdio JSON-RPC in two scenarios.
//
//   Scenario OBSERVE (default 600 MB shard cap): opens a bot and
//   proves status carries real per-shard measurement —
//   shard_details[0] with a numeric pid and a numeric rss_mb after a
//   measured sweep, pool_rss_mb / pool_rss_budget_mb numeric, and
//   top-level `shards` still a plain count. (A separate scenario is
//   needed because under the 1 MB cap the measuring sweep recycles
//   in the same pass — an over-cap shard never survives to be
//   sampled, which is the watchdog working as designed.)
//
//   Scenario RECYCLE (DIAS_BROWSER_SHARD_RSS_CAP_MB=1, any live
//   Chromium tree is far over it):
//     a. an over-cap shard is recycled (counter +1, reason
//        "shard_rss_cap"), the bot's state lands on disk, and the
//        bot reopens with cookie/localStorage intact — a recycle is
//        invisible except a page reload;
//     b. PROTECTION: while a human holds the bot's control, NO
//        recycle occurs despite the 1 MB cap; releasing control
//        lets the next sweeps recycle again.
//
// Run with `npm test` in tools/browser-sidecar (runs after
// view.test.mjs). Needs a Chromium in the Playwright cache; if none
// can launch, the test SKIPS loudly instead of passing vacuously.

import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const SIDECAR = path.join(here, "..", "server.mjs");
const RPC_TIMEOUT_MS = 45_000;

function fail(msg) {
  console.error(`\nFAIL: ${msg}`);
  process.exit(1);
}
function ok(msg) {
  console.log(`ok - ${msg}`);
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// --- tiny state page (same shape as pool.test.mjs) --------------------
const pageServer = http.createServer((req, res) => {
  res.writeHead(200, { "content-type": "text/html" });
  res.end(`<!doctype html><title>watchdog test</title><body>
<div id="state">STATE pending</div>
<script>
  const q = new URLSearchParams(location.search);
  const v = q.get("set");
  if (v) {
    document.cookie = "dias_state=" + v + "; path=/";
    try { localStorage.setItem("dias_state", v); } catch (e) {}
  }
  let ls = "";
  try { ls = localStorage.getItem("dias_state") || ""; } catch (e) {}
  document.getElementById("state").textContent =
    "STATE cookie=[" + document.cookie + "] ls=[" + ls + "]";
</script></body>`);
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${pageServer.address().port}`;

function cleanEnv() {
  const env = { ...process.env };
  // The test page is loopback-only; keep the sandbox egress proxy out.
  for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];
  return env;
}

function startSidecar(overrides) {
  const diasHome = fs.mkdtempSync(path.join(os.tmpdir(), "dias-watchdog-test-"));
  const env = Object.assign(cleanEnv(), { DIAS_HOME: diasHome }, overrides);
  const child = spawn(process.execPath, [SIDECAR], { env, stdio: ["pipe", "pipe", "inherit"] });
  let nextId = 0;
  const pending = new Map();
  let buf = "";
  child.stdout.on("data", (chunk) => {
    buf += chunk;
    let idx;
    while ((idx = buf.indexOf("\n")) !== -1) {
      const line = buf.slice(0, idx);
      buf = buf.slice(idx + 1);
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
  function rpc(method, params = {}) {
    return new Promise((resolve, reject) => {
      const id = ++nextId;
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error(`rpc ${method} timed out after ${RPC_TIMEOUT_MS}ms`));
      }, RPC_TIMEOUT_MS);
      pending.set(id, { resolve, reject, timer });
      child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
    });
  }
  async function waitForStatus(fn, timeoutMs, what) {
    const deadline = Date.now() + timeoutMs;
    let last = null;
    while (Date.now() < deadline) {
      last = await rpc("status", {});
      const v = fn(last);
      if (v) return { status: last, value: v };
      await sleep(150);
    }
    fail(`timed out waiting for ${what}; last status: ${JSON.stringify(last).slice(0, 400)}`);
  }
  async function shutdown() {
    try {
      child.stdin.end();
    } catch {}
    await sleep(500);
    try {
      child.kill("SIGKILL");
    } catch {}
  }
  return { rpc, waitForStatus, shutdown, diasHome };
}

function isChromiumMissing(e) {
  return e && e.data && e.data.code === "CHROMIUM_NOT_FOUND";
}
function skipBanner() {
  console.log("\n==============================================================");
  console.log("SKIP: no Chromium could be launched in this environment,");
  console.log("so the watchdog integration test did NOT run. Not a pass.");
  console.log("==============================================================");
}

// --- scenario OBSERVE -------------------------------------------------------
async function scenarioObserve() {
  const sc = startSidecar({
    DIAS_BROWSER_SWEEP_MS: "300",
    DIAS_BROWSER_HOT_IDLE_MS: "600000",
    DIAS_BROWSER_WARM_IDLE_MS: "600000",
  });
  const BOT = "obsbot";
  try {
    let snap;
    try {
      snap = await sc.rpc("open", { bot_id: BOT, url: `${base}/?set=alpha` });
    } catch (e) {
      if (isChromiumMissing(e)) {
        skipBanner();
        await sc.shutdown();
        pageServer.close();
        process.exit(0);
      }
      throw e;
    }
    if (!snap.text.includes("alpha")) fail(`obsbot's marker missing: ${snap.text}`);

    const { status: st } = await sc.waitForStatus((s) => {
      const d = (s.shard_details || [])[0];
      return d && typeof d.rss_mb === "number" ? d : null;
    }, 15_000, "a measured shard in status");
    const d = st.shard_details[0];
    if (typeof st.shards !== "number" || st.shards < 1) {
      fail(`status.shards must stay a plain count >= 1, got ${JSON.stringify(st.shards)}`);
    }
    if (typeof d.pid !== "number" || !(d.pid > 0)) {
      fail(`shard_details[0].pid should be a real pid, got ${JSON.stringify(d)}`);
    }
    if (!(d.rss_mb >= 1)) {
      fail(`shard_details[0].rss_mb should be a real measurement (>= 1), got ${d.rss_mb}`);
    }
    if (!Array.isArray(d.bots) || !d.bots.includes(BOT)) {
      fail(`shard_details[0].bots should list the bot, got ${JSON.stringify(d.bots)}`);
    }
    if (typeof d.age_ms !== "number" || d.age_ms < 0) {
      fail(`shard_details[0].age_ms malformed: ${JSON.stringify(d)}`);
    }
    if (typeof st.pool_rss_mb !== "number" || st.pool_rss_mb < d.rss_mb) {
      fail(`pool_rss_mb should be numeric and cover the shard, got ${st.pool_rss_mb} vs ${d.rss_mb}`);
    }
    if (typeof st.pool_rss_budget_mb !== "number" || !(st.pool_rss_budget_mb > 0)) {
      fail(`pool_rss_budget_mb should be a positive number, got ${st.pool_rss_budget_mb}`);
    }
    if (!st.recycles || st.recycles.total !== 0) {
      fail(`no recycle may fire under the default caps here, got ${JSON.stringify(st.recycles)}`);
    }
    ok(
      `status measures the shard (pid ${d.pid}, rss_mb ${d.rss_mb}, pool_rss_mb ${st.pool_rss_mb}, ` +
        `budget ${st.pool_rss_budget_mb} MB) with shards still a plain count`
    );
  } finally {
    await sc.shutdown();
  }
}

// --- scenario RECYCLE -------------------------------------------------------
async function scenarioRecycle() {
  const sc = startSidecar({
    DIAS_BROWSER_HOT_CAP: "2",
    DIAS_BROWSER_WARM_CAP: "6",
    // Tier cooling must not interfere: only the watchdog may move bots.
    DIAS_BROWSER_HOT_IDLE_MS: "600000",
    DIAS_BROWSER_WARM_IDLE_MS: "600000",
    // A 5s sweep (not the 300ms a pure timing test would want): see
    // the protection dance below — a sweep queued during a slow
    // shard spawn runs before any control_set written after it, so
    // the sweep period must comfortably exceed a spawn's duration
    // for a hold to be able to land first at all.
    DIAS_BROWSER_SWEEP_MS: "5000",
    // Any real Chromium tree is orders of magnitude over 1 MB.
    DIAS_BROWSER_SHARD_RSS_CAP_MB: "1",
  });
  const BOT = "watchbot";
  try {
    let snap = await sc.rpc("open", { bot_id: BOT, url: `${base}/?set=alpha` });
    if (!snap.text.includes("alpha")) {
      fail(`bot's snapshot should show its marker, got: ${snap.text}`);
    }
    ok("bot opened the state page and set its marker");

    // (a) The over-cap shard is recycled; the reason is recorded.
    const { status: stAfter } = await sc.waitForStatus(
      (st) => (st.recycles && st.recycles.total >= 1 ? st.recycles : null),
      20_000,
      "the first watchdog recycle"
    );
    if (stAfter.recycles.last_reason !== "shard_rss_cap") {
      fail(`recycle reason should be "shard_rss_cap", got ${stAfter.recycles.last_reason}`);
    }
    if (typeof stAfter.recycles.last_at_ms !== "number") {
      fail(`recycles.last_at_ms should be a timestamp, got ${stAfter.recycles.last_at_ms}`);
    }
    ok("watchdog recycled the over-cap shard (reason shard_rss_cap)");

    const statePath = path.join(sc.diasHome, "bots", BOT, "browser", "storage-state.json");
    if (!fs.existsSync(statePath)) {
      fail(`the recycle should have saved the bot's state to ${statePath}`);
    }
    ok("the recycled bot's storage-state.json is on disk");

    // (a2) The bot reopens with its state intact.
    snap = await sc.rpc("open", { bot_id: BOT, url: `${base}/` });
    if (!snap.text.includes("alpha")) {
      fail(`bot's marker should survive the recycle, got: ${snap.text}`);
    }
    ok("bot reopened after the recycle with cookie/localStorage intact");

    // (b) Protection: hold control -> no recycle despite the 1 MB
    // cap. Getting the hold to LAND while the bot is live takes a
    // small dance: requests and sweeps share one queue in the
    // sidecar, and a sweep tick that fired during a slow shard
    // spawn (~2s) is queued ahead of a control_set written after
    // the spawn — it measures and recycles the still-unprotected
    // shard first. With a 5s sweep an attempt usually wins (no tick
    // falls inside the spawn window); loop {release, liven, hold,
    // verify} to cover the rest. Failed attempts are harmless: the
    // bot just cools with its state saved. Once a hold IS
    // processed, every later sweep must skip the shard.
    let st = null;
    let heldTotal = null;
    for (let attempt = 0; attempt < 10 && heldTotal === null; attempt++) {
      await sc.rpc("control_set", { bot_id: BOT, held: false });
      const cur = await sc.rpc("status", {});
      if (!cur.bots.some((b) => b.bot_id === BOT)) {
        await sc.rpc("open", { bot_id: BOT, url: `${base}/` });
      }
      await sc.rpc("control_set", { bot_id: BOT, held: true });
      st = await sc.rpc("status", {});
      const me = st.bots.find((b) => b.bot_id === BOT);
      if (me && me.control_held) heldTotal = st.recycles.total;
    }
    if (heldTotal === null) {
      fail("could not get the bot live with control held after 10 attempts");
    }
    await sleep(11_000); // > 2 full sweep periods at 5s
    st = await sc.rpc("status", {});
    if (st.recycles.total !== heldTotal) {
      fail(
        `no recycle may occur while control is held (was ${heldTotal}, now ${st.recycles.total})`
      );
    }
    if (!st.bots.some((b) => b.bot_id === BOT)) {
      fail("the protected bot should still be live after 2s of sweeps");
    }
    ok("with control held, >2 sweep periods passed and the over-cap shard was NOT recycled");

    // Releasing control exposes the shard again: a recycle lands.
    await sc.rpc("control_set", { bot_id: BOT, held: false });
    const { status: stRel } = await sc.waitForStatus(
      (s) => (s.recycles.total > heldTotal ? s.recycles : null),
      20_000,
      "a recycle after control release"
    );
    if (stRel.recycles.last_reason !== "shard_rss_cap") {
      fail(`post-release recycle reason should be "shard_rss_cap", got ${stRel.recycles.last_reason}`);
    }
    ok("after release, the watchdog recycled the shard again");
  } finally {
    await sc.shutdown();
  }
}

// --- run ----------------------------------------------------------------------
try {
  await scenarioObserve();
  await scenarioRecycle();
  console.log("\nWATCHDOG INTEGRATION TEST PASSED");
  pageServer.close();
  process.exit(0);
} catch (e) {
  pageServer.close();
  fail(e && e.message ? e.message : String(e));
}
