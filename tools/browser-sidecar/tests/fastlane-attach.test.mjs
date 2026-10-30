#!/usr/bin/env node
// Single-flight screencast ATTACH tests (review follow-up, Finding 3).
// CDP session CREATION was already single-flight (b.cdpPromise), but
// attachScreencast itself was not: two concurrent view_start calls
// both passed the `b.viewing` check before either set it, so both
// sent Page.startScreencast on the shared session — and the fast
// lane's error path (stopViewQuiet) could detach the session the
// other consumer was streaming from.
//
// Proves, against the REAL server.mjs (BOOM_BROWSER_TIMING=1; the
// `view.start_screencast` timing line is emitted once per actual
// Page.startScreencast send):
//   a. two CONCURRENT view_start calls for a hot bot both succeed
//      and produce exactly ONE screencast attach;
//   b. a further concurrent pair while already viewing is a no-op
//      (still one attach total) and frames keep flowing — neither
//      consumer's presence tears down the shared stream;
//   c. after view_stop, a fresh view_start attaches again (the
//      single-flight does not wedge the bot un-viewable).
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

const boomHome = fs.mkdtempSync(path.join(os.tmpdir(), "boom-fastlane-attach-test-"));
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
});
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
  try { child.stdin.end(); } catch {}
  await sleep(500);
  try { child.kill("SIGKILL"); } catch {}
  pageServer.close();
}
function skipIfNoChromium(e) {
  if (e && e.data && e.data.code === "CHROMIUM_NOT_FOUND") {
    console.log("\n==============================================================");
    console.log("SKIP: no Chromium could be launched in this environment,");
    console.log("so the fastlane-attach test did NOT run. Not a pass.");
    console.log("==============================================================");
    return true;
  }
  return false;
}
const attachCount = () =>
  (stderrText.match(/view\.start_screencast/g) || []).length;
async function waitFor(fn, timeoutMs, what) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const v = fn();
    if (v) return v;
    await sleep(100);
  }
  fail(`timed out waiting for ${what}`);
}

const BOT = "attachbot";

try {
  try {
    await rpc("open", { bot_id: BOT, url: `${base}/dash` });
  } catch (e) {
    if (skipIfNoChromium(e)) { await shutdown(); process.exit(0); }
    throw e;
  }
  ok("bot is hot on /dash");

  // (a) two concurrent view_starts -> exactly one attach.
  frames.length = 0;
  const [v1, v2] = await Promise.all([
    rpc("view_start", { bot_id: BOT }),
    rpc("view_start", { bot_id: BOT }),
  ]);
  if (!v1.viewing || !v2.viewing) fail(`both concurrent view_starts should report viewing, got ${JSON.stringify([v1, v2])}`);
  await waitFor(() => frames.some((f) => f.bot_id === BOT), 5_000, "a screencast frame");
  await sleep(300); // let any duplicate attach's timing line land
  const n1 = attachCount();
  if (n1 !== 1) fail(`two concurrent view_starts produced ${n1} screencast attaches, expected exactly 1`);
  ok("two concurrent view_starts shared exactly one screencast attach, both report viewing");

  // (b) another concurrent pair while viewing: no new attach, and
  // the shared stream keeps flowing afterwards.
  const [v3, v4] = await Promise.all([
    rpc("view_start", { bot_id: BOT }),
    rpc("view_start", { bot_id: BOT }),
  ]);
  if (!v3.viewing || !v4.viewing) fail("repeat concurrent view_starts should report viewing");
  await sleep(300);
  if (attachCount() !== 1) fail(`repeat view_starts while viewing added attaches (total ${attachCount()}), expected still 1`);
  const framesBefore = frames.length;
  await sleep(1_200);
  if (frames.length <= framesBefore) fail("frames stopped flowing after concurrent consumers — shared stream was torn down");
  ok(`stream intact after concurrent consumers (${frames.length - framesBefore} more frames in 1.2s)`);

  // (c) stop, then start again: a fresh attach happens (count 2).
  await rpc("view_stop", { bot_id: BOT });
  frames.length = 0;
  const v5 = await rpc("view_start", { bot_id: BOT });
  if (!v5.viewing) fail("view_start after view_stop should report viewing");
  await waitFor(() => frames.some((f) => f.bot_id === BOT), 5_000, "a frame after re-attach");
  await sleep(300);
  if (attachCount() !== 2) fail(`expected exactly one NEW attach after view_stop (total 2), got ${attachCount()}`);
  ok("view_stop + view_start re-attaches exactly once");
  await rpc("view_stop", { bot_id: BOT });

  console.log("\nALL FASTLANE-ATTACH TESTS PASSED");
  await shutdown();
  process.exit(0);
} catch (e) {
  console.error(e);
  await shutdown();
  process.exit(1);
}
