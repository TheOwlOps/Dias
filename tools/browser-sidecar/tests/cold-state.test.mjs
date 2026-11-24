#!/usr/bin/env node
// Integration test: cooling a bot to COLD drops its context-bound
// in-memory state (ref registry, snapshot baseline, perception
// epoch, page stack) the way `purge` always did — while the on-disk
// profile (the login truth) is never touched. Drives the REAL
// server.mjs over stdio JSON-RPC. Proves:
//   1. a ref issued before the cold is refused with
//      STALE_PERCEPTION after the cold (the perception epoch was
//      dropped with the context, not carried over it) — and the
//      refusal happens WITHOUT waking the bot;
//   2. the bot's profile dir + storage-state.json survive the cold
//      (cooling is not purging: logins are disk state);
//   3. waking the bot restores its cookie/localStorage marker and
//      rebuilds perception: a fresh snapshot's refs click fine and
//      the click carries a change summary computed against the
//      NEW baseline.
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

function fail(msg) {
  console.error(`\nFAIL: ${msg}`);
  process.exit(1);
}
function ok(msg) {
  console.log(`ok - ${msg}`);
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// --- tiny page: marker in cookie + localStorage, plus a button ----
// that flips a line of text (so a click has an observable effect
// and a change summary to compute).
const pageServer = http.createServer((req, res) => {
  res.writeHead(200, { "content-type": "text/html" });
  res.end(`<!doctype html><title>cold state</title><body>
<div id="state">STATE pending</div>
<button id="flip" onclick="document.getElementById('out').textContent = 'flipped'">Flip</button>
<p id="out">not flipped</p>
<script>
  const q = new URLSearchParams(location.search);
  const v = q.get("set");
  if (v) {
    document.cookie = "boom_state=" + v + "; path=/";
    try { localStorage.setItem("boom_state", v); } catch (e) {}
  }
  let ls = "";
  try { ls = localStorage.getItem("boom_state") || ""; } catch (e) {}
  document.getElementById("state").textContent =
    "STATE cookie=<redacted>" + document.cookie + "] ls=[" + ls + "]";
</script></body>`);
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${pageServer.address().port}`;

// --- sidecar process ---------------------------------------------------------
const boomHome = fs.mkdtempSync(path.join(os.tmpdir(), "boom-cold-test-"));
const env = { ...process.env };
for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];
Object.assign(env, {
  BOOM_HOME: boomHome,
  BOOM_BROWSER_HOT_CAP: "2",
  BOOM_BROWSER_WARM_CAP: "3",
  BOOM_BROWSER_HOT_IDLE_MS: "250",
  BOOM_BROWSER_WARM_IDLE_MS: "450",
  BOOM_BROWSER_SWEEP_MS: "50",
});
const child = spawn(process.execPath, [SIDECAR], { env, stdio: ["pipe", "pipe", "pipe"] });
child.stderr.on("data", (d) => process.stderr.write(d));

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
async function shutdown() {
  try {
    child.stdin.end();
  } catch {}
  await sleep(500);
  try {
    child.kill("SIGKILL");
  } catch {}
  pageServer.close();
}
const findRef = (snap, label) =>
  (snap.elements || []).find((e) => e.label === label || e.name === label || (e.text || "").includes(label))?.ref;

try {
  const bot = "coldbot";
  // 1. Open, set the marker, take a snapshot (refs + baseline issued).
  let snap;
  try {
    snap = await rpc("open", { bot_id: bot, url: `${base}/?set=tok-cold` });
  } catch (e) {
    if (e && e.data && e.data.code === "CHROMIUM_NOT_FOUND") {
      console.log("\n==============================================================");
      console.log("SKIP: no Chromium could be launched in this environment,");
      console.log("so the cold-state integration test did NOT run.");
      console.log("==============================================================");
      await shutdown();
      process.exit(0);
    }
    throw e;
  }
  if (!snap.text.includes("tok-cold")) fail(`marker missing after open: ${snap.text}`);
  const staleRef = findRef(snap, "Flip");
  if (!staleRef) fail(`no Flip ref in snapshot: ${JSON.stringify(snap.elements).slice(0, 300)}`);
  ok("bot opened, marker set, snapshot issued a Flip ref");

  // 2. Idle until the sweep cools the bot all the way to cold.
  const deadline = Date.now() + 45_000;
  let cold = false;
  while (Date.now() < deadline) {
    const st = await rpc("status", {});
    if (!st.bots.some((b) => b.bot_id === bot) && (st.cold_bots || []).includes(bot)) {
      cold = true;
      break;
    }
    await sleep(150);
  }
  if (!cold) fail("bot never cooled to cold within 45s of idling");
  ok("bot cooled to cold");

  // 3. RED LINE: the on-disk profile survives cooling untouched.
  const profileDir = path.join(boomHome, "bots", bot, "browser", "profile");
  const statePath = path.join(boomHome, "bots", bot, "browser", "storage-state.json");
  if (!fs.existsSync(profileDir)) fail(`profile dir was removed by cooling: ${profileDir}`);
  if (!fs.existsSync(statePath)) fail(`storage-state.json missing after cold: ${statePath}`);
  ok("profile dir + storage-state.json survived the cold (no purge)");

  // 4. The pre-cold ref is refused as STALE_PERCEPTION, and the
  // refusal does not wake the bot (the epoch died with the context;
  // the check runs before any rehydration).
  const err = await rpc("click", { bot_id: bot, ref: staleRef }).catch((e) => e);
  if (!err || !err.data || err.data.code !== "STALE_PERCEPTION") {
    fail(`pre-cold ref should be STALE_PERCEPTION, got: ${JSON.stringify(err).slice(0, 300)}`);
  }
  const stAfter = await rpc("status", {});
  if (stAfter.bots.some((b) => b.bot_id === bot)) {
    fail("the stale-ref click woke the bot — perception check must run before rehydration");
  }
  ok("pre-cold ref refused with STALE_PERCEPTION and the bot stayed cold");

  // 5. Wake: the marker (login state) is restored from disk.
  snap = await rpc("snapshot", { bot_id: bot });
  if (!snap.text.includes("tok-cold")) {
    fail(`marker should be restored after wake, got text: ${snap.text}`);
  }
  ok("bot woke and its cookie/localStorage marker came back");

  // 6. Perception rebuilt: the fresh snapshot's ref clicks, the
  // page flips, and the click carries a change summary computed
  // against the NEW baseline (text_changed).
  const freshRef = findRef(snap, "Flip");
  if (!freshRef) fail("no Flip ref in the post-wake snapshot");
  const clicked = await rpc("click", { bot_id: bot, ref: freshRef });
  if (!(clicked.text || "").includes("flipped")) {
    fail(`click after wake did not flip the page: ${clicked.text}`);
  }
  if (!clicked.change || clicked.change.text_changed !== true) {
    fail(`click after wake should carry a change summary vs the new baseline, got: ${JSON.stringify(clicked.change)}`);
  }
  ok("fresh refs click after wake and the change summary uses the new baseline");

  await rpc("close", { bot_id: bot });
  console.log("\nCOLD-STATE INTEGRATION TEST PASSED");
  await shutdown();
  process.exit(0);
} catch (e) {
  await shutdown();
  fail(e && e.message ? e.message : String(e));
}
