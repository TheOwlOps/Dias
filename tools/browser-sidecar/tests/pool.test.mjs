#!/usr/bin/env node
// Integration test for the v2 pool sidecar: drives the REAL server.mjs
// over stdio JSON-RPC against a tiny local page that stores a marker
// in a cookie + localStorage. Proves, end to end:
//   1. per-bot isolation — bot B does not see bot A's state;
//   2. cooling to cold persists storage-state.json into the bot's
//      on-disk profile ($BOOM_HOME/bots/<id>/browser/);
//   3. reopening the bot restores its cookie/localStorage (logins
//      survive eviction).
//
// Run with `npm test` in tools/browser-sidecar. Needs a Chromium in
// the Playwright cache (or BOOM_CHROMIUM_PATH). If none can launch,
// the test SKIPS loudly (banner + exit 0) instead of passing vacuously.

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

// --- tiny state page -------------------------------------------------------
const pageServer = http.createServer((req, res) => {
  res.writeHead(200, { "content-type": "text/html" });
  res.end(`<!doctype html><title>pool test</title><body>
<div id="state">STATE pending</div>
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
    "STATE cookie=[" + document.cookie + "] ls=[" + ls + "]";
</script></body>`);
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${pageServer.address().port}`;

// --- sidecar process --------------------------------------------------------
const boomHome = fs.mkdtempSync(path.join(os.tmpdir(), "boom-pool-test-"));
const env = { ...process.env };
// The test page is loopback-only; the sandbox egress proxy must not
// get involved, so the child runs with a proxy-free environment.
for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];
Object.assign(env, {
  BOOM_HOME: boomHome,
  BOOM_BROWSER_HOT_CAP: "1",
  BOOM_BROWSER_WARM_CAP: "3",
  BOOM_BROWSER_HOT_IDLE_MS: "250",
  BOOM_BROWSER_WARM_IDLE_MS: "450",
  BOOM_BROWSER_SWEEP_MS: "50",
});
const child = spawn(process.execPath, [SIDECAR], { env, stdio: ["pipe", "pipe", "pipe"] });

// Child stderr still streams through live (as with "inherit"), but
// the tail is kept so a step-3/4 failure can print it for diagnosis:
// the 2026-11-19 flake left no trace of WHICH deadline died.
let childStderrTail = "";
child.stderr.on("data", (d) => {
  process.stderr.write(d);
  childStderrTail = (childStderrTail + d).slice(-4000);
});
// Last status payload seen, printed on step-3/4 failures (same reason).
let lastStatus = null;
function failWithDiag(msg) {
  console.error(`\nFAIL: ${msg}`);
  console.error(`last status payload: ${lastStatus ? JSON.stringify(lastStatus) : "(none captured)"}`);
  console.error(`--- child stderr (tail) ---\n${childStderrTail || "(empty)"}`);
  process.exit(1);
}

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
async function shutdown() {
  try {
    child.stdin.end();
  } catch {}
  await new Promise((r) => setTimeout(r, 500));
  try {
    child.kill("SIGKILL");
  } catch {}
  pageServer.close();
}

// --- the actual test ----------------------------------------------------------
try {
  // 1. Bot A sets its marker.
  let snap;
  try {
    snap = await rpc("open", { bot_id: "bota", url: `${base}/?set=alpha` });
  } catch (e) {
    if (e && e.data && e.data.code === "CHROMIUM_NOT_FOUND") {
      console.log("\n==============================================================");
      console.log("SKIP: no Chromium could be launched in this environment,");
      console.log("so the pool integration test did NOT run. This is not a pass.");
      console.log("==============================================================");
      await shutdown();
      process.exit(0);
    }
    throw e;
  }
  if (!snap.text.includes("alpha")) {
    fail(`bot A's snapshot should show its own marker, got text: ${snap.text}`);
  }
  ok("bot A opened the page and its cookie/localStorage marker is set");

  // 2. Bot B must NOT see A's state (context isolation).
  snap = await rpc("open", { bot_id: "botb", url: `${base}/` });
  if (snap.text.includes("alpha")) {
    fail(`bot B leaked bot A's state, got text: ${snap.text}`);
  }
  ok("bot B opened the same page and does NOT see bot A's state");

  // 3. Idle timeouts cool A all the way to cold; its state lands on disk.
  const statePath = path.join(boomHome, "bots", "bota", "browser", "storage-state.json");
  let aCold = false;
  // Same order as RPC_TIMEOUT_MS: cooling rides the serialized queue
  // behind sweep+watchdog steps whose /proc scan slows down exactly
  // when the machine is loaded — 10s made this step the flake
  // collector of the suite (2026-11-19 audit leftover, investigated
  // 2026-11-22: sequential 23/23 pass; parallel-stress failures were
  // all deadline expiries, never a wrong marker).
  const deadline = Date.now() + 45_000;
  while (Date.now() < deadline) {
    const st = await rpc("status", {});
    lastStatus = st;
    if (!st.bots.some((b) => b.bot_id === "bota")) {
      aCold = true;
      break;
    }
    await new Promise((r) => setTimeout(r, 150));
  }
  if (!aCold) failWithDiag("bot A never cooled to cold within 45s of idling");
  if (!fs.existsSync(statePath)) failWithDiag(`bot A is cold but ${statePath} was not written`);
  ok("bot A cooled to cold and storage-state.json exists in its profile dir");

  // 4. Reopening A restores the marker (persistence across cold).
  snap = await rpc("open", { bot_id: "bota", url: `${base}/` });
  if (!snap.text.includes("alpha")) {
    // Best-effort fresh status for the diagnostic dump (bounded so a
    // wedged queue cannot hang the failure report itself).
    try {
      lastStatus = await Promise.race([
        rpc("status", {}),
        new Promise((_, reject) => setTimeout(() => reject(new Error("diag status timeout")), 3_000)),
      ]);
    } catch {}
    failWithDiag(`bot A's marker should have been restored from disk, got text: ${snap.text}`);
  }
  ok("bot A reopened after cold and its cookie/localStorage came back");

  // 5. Status reports the configured caps and a live shard.
  const st = await rpc("status", {});
  if (st.caps.hot !== 1 || st.caps.warm !== 3) {
    fail(`status caps should echo the env config {hot:1, warm:3}, got ${JSON.stringify(st.caps)}`);
  }
  if (!(st.shards >= 1)) fail(`status should report >= 1 shard, got ${st.shards}`);
  ok(`status payload sane (caps ${JSON.stringify(st.caps)}, shards ${st.shards}, counts ${JSON.stringify(st.counts)})`);

  console.log("\nPOOL INTEGRATION TEST PASSED");
  await shutdown();
  process.exit(0);
} catch (e) {
  await shutdown();
  fail(e && e.message ? e.message : String(e));
}
