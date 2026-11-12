#!/usr/bin/env node
// WS-A fast-lane + warmup tests for the browser sidecar. Drives the
// REAL server.mjs over stdio JSON-RPC against local test pages and
// proves:
//   a. warmup creates a WARM context (no page) for the bot, reports
//      already_live on repeat, and a later open works on it;
//   b. view_start for a HOT bot is answered by the fast lane while
//      a slow queued navigation is still running — response AND
//      first frame land long before the slow call finishes — and
//      status is answered concurrently too;
//   c. a COLD view_start attaches the screencast BEFORE its
//      rehydration navigation completes: the first frame arrives
//      before the view_start response (under the old order, frames
//      could only appear after the whole restore goto + settle);
//   d. the control barrier still applies after a fast-lane attach
//      (bot actions refused with CONTROL_HELD while held).
//
// Timing thresholds are deliberately generous (seconds, not ms) so
// the test asserts ORDERING, not machine speed. Needs a Chromium in
// the Playwright cache; SKIPs loudly when none can launch.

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

// --- local test pages -------------------------------------------------------
const SLOW_MS = 6_000;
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
  if (u.pathname === "/slow") {
    // Response deliberately delayed: any navigation here occupies
    // the sidecar queue for seconds.
    setTimeout(() => {
      res.writeHead(200, { "content-type": "text/html" });
      res.end(`<!doctype html><title>slow</title><body>slow page</body>`);
    }, SLOW_MS);
    return;
  }
  res.writeHead(404);
  res.end("nope");
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${pageServer.address().port}`;

// --- sidecar process --------------------------------------------------------
const boomHome = fs.mkdtempSync(path.join(os.tmpdir(), "boom-fastlane-test-"));
const env = { ...process.env };
for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];
Object.assign(env, {
  BOOM_HOME: boomHome,
  BOOM_BROWSER_HOT_CAP: "4",
  BOOM_BROWSER_WARM_CAP: "6",
  BOOM_BROWSER_HOT_IDLE_MS: "60000",
  BOOM_BROWSER_WARM_IDLE_MS: "120000",
  BOOM_BROWSER_SWEEP_MS: "5000",
});
const child = spawn(process.execPath, [SIDECAR], { env, stdio: ["pipe", "pipe", "pipe"] });

let nextId = 0;
const pending = new Map();
const frames = []; // { at, bot_id }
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
child.stderr.on("data", () => {});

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
async function rpcErr(method, params = {}) {
  try { await rpc(method, params); } catch (e) { return e; }
  return null;
}
async function shutdown() {
  try { child.stdin.end(); } catch {}
  await sleep(500);
  try { child.kill("SIGKILL"); } catch {}
  pageServer.close();
}
async function waitFor(fn, timeoutMs, what) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const v = await fn();
    if (v) return v;
    await sleep(120);
  }
  fail(`timed out waiting for ${what}`);
}
function skipIfNoChromium(e) {
  if (e && e.data && e.data.code === "CHROMIUM_NOT_FOUND") {
    console.log("\n==============================================================");
    console.log("SKIP: no Chromium could be launched in this environment,");
    console.log("so the fast-lane test did NOT run. Not a pass.");
    console.log("==============================================================");
    return true;
  }
  return false;
}

const WARM_BOT = "warmer";
const HOT_BOT = "hotbot";
const COLD_BOT = "coldbot";

try {
  // (a) warmup: warm context without a page.
  let warmRes;
  try {
    warmRes = await rpc("warmup", { bot_id: WARM_BOT });
  } catch (e) {
    if (skipIfNoChromium(e)) { await shutdown(); process.exit(0); }
    throw e;
  }
  if (!warmRes.warmed || warmRes.already_live) fail(`warmup first call shape wrong: ${JSON.stringify(warmRes)}`);
  let status = await rpc("status", {});
  let entry = status.bots.find((b) => b.bot_id === WARM_BOT);
  if (!entry) fail("warmup did not register the bot in the pool");
  if (entry.tier !== "warm" || entry.has_page) fail(`warmed bot should be warm with no page, got ${JSON.stringify(entry)}`);
  ok("warmup created a warm, page-less context");
  const warm2 = await rpc("warmup", { bot_id: WARM_BOT });
  if (!warm2.already_live) fail("second warmup should report already_live");
  const snapW = await rpc("open", { bot_id: WARM_BOT, url: `${base}/dash` });
  if (!String(snapW.url).includes("/dash")) fail(`open after warmup landed wrong: ${snapW.url}`);
  ok("open after warmup works (warm tier promoted to hot)");

  // Setup for (b): a hot bot on a live (self-updating) page.
  await rpc("open", { bot_id: HOT_BOT, url: `${base}/dash` });
  frames.length = 0;

  // (b) fast lane: slow queued open + concurrent view_start/status.
  const slowOpen = rpc("open", { bot_id: HOT_BOT, url: `${base}/slow` });
  slowOpen.catch(() => {});
  await sleep(400); // the slow open is now the queue's running step
  const vsAt = Date.now();
  const vs = await rpc("view_start", { bot_id: HOT_BOT });
  const vsMs = Date.now() - vsAt;
  if (!vs.viewing) fail(`fast-lane view_start did not report viewing: ${JSON.stringify(vs)}`);
  if (vsMs > SLOW_MS / 2) fail(`view_start took ${vsMs}ms behind a ${SLOW_MS}ms navigation — fast lane did not engage`);
  ok(`view_start answered in ${vsMs}ms while a ${SLOW_MS}ms navigation was in flight`);
  const frame = await waitFor(() => frames.find((f) => f.bot_id === HOT_BOT), 5_000, "a fast-lane screencast frame");
  if (frame.at - vsAt > SLOW_MS / 2) fail("first fast-lane frame arrived only after the slow navigation");
  ok("first frame streamed during the in-flight navigation");
  const stAt = Date.now();
  await rpc("status", {});
  const stMs = Date.now() - stAt;
  if (stMs > SLOW_MS / 2) fail(`status took ${stMs}ms behind the slow navigation — fast lane did not engage`);
  ok(`status answered in ${stMs}ms during the in-flight navigation`);
  await slowOpen; // let the queued navigation finish before moving on
  await rpc("view_stop", { bot_id: HOT_BOT });
  ok("slow navigation completed normally behind the fast lane");

  // (d) control barrier after fast-lane attach.
  const slowOpen2 = rpc("open", { bot_id: HOT_BOT, url: `${base}/slow` });
  slowOpen2.catch(() => {});
  await sleep(400);
  await rpc("view_start", { bot_id: HOT_BOT });
  await rpc("control_set", { bot_id: HOT_BOT, held: true });
  await slowOpen2;
  const heldErr = await rpcErr("open", { bot_id: HOT_BOT, url: `${base}/dash` });
  if (!heldErr || !(heldErr.data && heldErr.data.code === "CONTROL_HELD")) {
    fail(`open while control held should be CONTROL_HELD, got ${JSON.stringify(heldErr)}`);
  }
  await rpc("control_set", { bot_id: HOT_BOT, held: false });
  await rpc("view_stop", { bot_id: HOT_BOT });
  ok("control barrier intact after fast-lane attach (CONTROL_HELD)");

  // (c) cold view: screencast attaches before the restore navigation ends.
  await rpc("open", { bot_id: COLD_BOT, url: `${base}/slow` });
  await rpc("close", { bot_id: COLD_BOT });
  frames.length = 0;
  const cvAt = Date.now();
  let cvFrameAt = 0;
  const cv = rpc("view_start", { bot_id: COLD_BOT }).then((r) => {
    cvFrameAt = frames.filter((f) => f.bot_id === COLD_BOT).map((f) => f.at)[0] || 0;
    return r;
  });
  const firstColdFrame = await waitFor(
    () => frames.find((f) => f.bot_id === COLD_BOT),
    SLOW_MS,
    "the cold view's first frame (before its restore navigation completes)"
  );
  const cvRes = await cv;
  if (!cvRes.viewing) fail(`cold view_start did not report viewing: ${JSON.stringify(cvRes)}`);
  if (!(firstColdFrame.at < cvAt + SLOW_MS)) fail("cold first frame did not beat the restore navigation");
  if (!(cvFrameAt && cvFrameAt <= Date.now())) fail("cold frame bookkeeping broken");
  const snapC = await rpc("snapshot", { bot_id: COLD_BOT });
  if (!String(snapC.url).includes("/slow")) fail(`cold view should have restored the slow page, snapshot at ${snapC.url}`);
  await rpc("view_stop", { bot_id: COLD_BOT });
  ok(`cold view: first frame at +${firstColdFrame.at - cvAt}ms, restore navigation completed behind the stream`);

  console.log("\nALL FASTLANE TESTS PASSED");
  await shutdown();
  process.exit(0);
} catch (e) {
  console.error(e);
  await shutdown();
  process.exit(1);
}
