#!/usr/bin/env node
// Phase 3 takeover deltas (DESIGN §5) for the browser sidecar. Drives
// the REAL server.mjs over stdio JSON-RPC against local test pages
// and proves:
//   a. D1 — `input` is refused server-side with INPUT_NOT_HELD unless
//      the bot is control-held; while held, human input still lands.
//   b. D2 — `control_set` / `help_set` are answered on the fast lane:
//      they return promptly while a slow bot call is in flight, and a
//      bot action queued behind that call is refused (CONTROL_HELD)
//      once it reaches the barrier — and never runs after release.
//   c. D2b — a snapshot that STARTED before the take but is still in
//      flight when the hold lands drops its result and answers
//      CONTROL_HELD instead of delivering page content.
//   d. D3 — perception generation: after a hold→release cycle, refs
//      from a pre-hold snapshot are refused with STALE_PERCEPTION for
//      click/type, and fill_login refuses too, until the bot takes a
//      fresh snapshot; fresh refs then work. Refs also die when the
//      hold is SET (barrier refusal while held, stale after release).
//   e. Per-bot isolation: bot A held + generation-bumped leaves bot
//      B's actions, refs and input gating completely unaffected.
//
// Run with `npm test` in tools/browser-sidecar. Needs a Chromium in
// the Playwright cache; if none can launch, the test SKIPS loudly
// instead of passing vacuously.

import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const SIDECAR = path.join(here, "..", "server.mjs");
const RPC_TIMEOUT_MS = 90_000;
const SLOW_MS = 6_000;

function fail(msg) {
  console.error(`\nFAIL: ${msg}`);
  process.exit(1);
}
function ok(msg) {
  console.log(`ok - ${msg}`);
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// --- local test pages -------------------------------------------------------
const pageServer = http.createServer((req, res) => {
  const u = new URL(req.url, "http://127.0.0.1");
  if (u.pathname === "/dash") {
    res.writeHead(200, { "content-type": "text/html" });
    res.end(`<!doctype html><title>dash</title><body>
<button id="btn" style="position:fixed;left:8px;top:8px;width:200px;height:48px">PRESS ME</button>
<div id="state" style="margin-top:80px">NOT PRESSED</div>
<input id="txt" type="text" style="position:fixed;left:8px;top:120px;width:200px;height:30px">
<script>
  document.getElementById("btn").addEventListener("click", () => {
    document.getElementById("state").textContent = "PRESSED";
  });
</script></body>`);
    return;
  }
  if (u.pathname === "/login") {
    res.writeHead(200, { "content-type": "text/html" });
    res.end(`<!doctype html><title>login</title><body>
<form method="POST" action="/do-login">
  <input type="text" name="user" id="u">
  <input type="password" name="pass" id="p">
  <button type="submit">Sign in</button>
</form></body>`);
    return;
  }
  if (u.pathname === "/slow") {
    // Response deliberately delayed: a navigation (or a rehydration
    // triggered by snapshot) here occupies the call for seconds.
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
const boomHome = fs.mkdtempSync(path.join(os.tmpdir(), "boom-takeover-test-"));
const env = { ...process.env };
for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];
Object.assign(env, {
  BOOM_HOME: boomHome,
  BOOM_BROWSER_HOT_CAP: "8",
  BOOM_BROWSER_WARM_CAP: "12",
  BOOM_BROWSER_HOT_IDLE_MS: "60000",
  BOOM_BROWSER_WARM_IDLE_MS: "120000",
  BOOM_BROWSER_SWEEP_MS: "5000",
});
const child = spawn(process.execPath, [SIDECAR], {
  env,
  stdio: ["pipe", "pipe", "pipe"],
});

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
    if (msg.method === "frame") continue;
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
  try {
    await rpc(method, params);
  } catch (e) {
    return e;
  }
  return null;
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
function expectCode(err, code, what) {
  if (!err || !err.data || err.data.code !== code) {
    fail(`${what} should be refused with ${code}, got ${JSON.stringify(err)}`);
  }
}

const BOT_A = "take-a";
const BOT_B = "take-b";
const BOT_C = "take-c";
const BOT_D = "take-d";
const BOT_E = "take-e";
const BOT_F = "take-f";

try {
  // Setup probe: the first bot opens the dashboard. CHROMIUM_NOT_FOUND
  // here means the environment cannot run this test at all.
  let snap;
  try {
    snap = await rpc("open", { bot_id: BOT_A, url: `${base}/dash` });
  } catch (e) {
    if (e && e.data && e.data.code === "CHROMIUM_NOT_FOUND") {
      console.log("\n==============================================================");
      console.log("SKIP: no Chromium could be launched in this environment,");
      console.log("so the takeover test did NOT run. Not a pass.");
      console.log("==============================================================");
      await shutdown();
      process.exit(0);
    }
    throw e;
  }
  ok("setup: bot A opened the dashboard page");

  // (a) D1: input requires the hold, server-side -----------------------------
  let err = await rpcErr("input", { bot_id: BOT_A, kind: "mouse", action: "down", x: 100, y: 32 });
  expectCode(err, "INPUT_NOT_HELD", "mouse input without a hold");
  err = await rpcErr("input", { bot_id: BOT_A, kind: "key", key: "h", text: "h" });
  expectCode(err, "INPUT_NOT_HELD", "key input without a hold");
  ok("D1: input without a hold is refused with INPUT_NOT_HELD");

  await rpc("control_set", { bot_id: BOT_A, held: true });
  await rpc("input", { bot_id: BOT_A, kind: "mouse", action: "move", x: 100, y: 32 });
  await rpc("input", { bot_id: BOT_A, kind: "mouse", action: "down", x: 100, y: 32 });
  await rpc("input", { bot_id: BOT_A, kind: "mouse", action: "up", x: 100, y: 32 });
  await rpc("control_set", { bot_id: BOT_A, held: false });
  snap = await rpc("snapshot", { bot_id: BOT_A });
  if (!snap.text.includes("PRESSED")) {
    fail(`input while held should have pressed the button, page says: ${snap.text.slice(0, 200)}`);
  }
  ok("D1: input while held still drives the page");

  err = await rpcErr("input", { bot_id: BOT_A, kind: "mouse", action: "down", x: 100, y: 32 });
  expectCode(err, "INPUT_NOT_HELD", "mouse input after release");
  ok("D1: input is refused again once the hold is released");

  // (b) D2: the take lands promptly, the barrier catches queued actions -----
  await rpc("open", { bot_id: BOT_B, url: `${base}/dash` });
  snap = await rpc("snapshot", { bot_id: BOT_B });
  const btnB = snap.elements.find((el) => el.label === "PRESS ME");
  if (!btnB) fail("bot B snapshot lost the PRESS ME button");

  const slowOpen = rpc("open", { bot_id: BOT_B, url: `${base}/slow` });
  slowOpen.catch(() => {});
  await sleep(500); // the slow open is now the queue's running step

  const csAt = Date.now();
  await rpc("control_set", { bot_id: BOT_B, held: true });
  const csMs = Date.now() - csAt;
  if (csMs > SLOW_MS / 2) {
    fail(`control_set took ${csMs}ms behind a ${SLOW_MS}ms in-flight call — the take did NOT land promptly (fast lane missing)`);
  }
  ok(`D2: control_set answered in ${csMs}ms while a ${SLOW_MS}ms bot call was in flight`);

  const hsAt = Date.now();
  await rpc("help_set", { bot_id: BOT_B, reason: "fast lane check" });
  const hsMs = Date.now() - hsAt;
  if (hsMs > SLOW_MS / 2) {
    fail(`help_set took ${hsMs}ms behind the in-flight call — help_set is not on the fast lane`);
  }
  await rpc("help_set", { bot_id: BOT_B, reason: null });
  ok(`D2: help_set answered in ${hsMs}ms while the call was in flight`);

  // A bot action issued now queues behind the slow open; when it
  // finally executes, the hold has long landed, so the barrier
  // refuses it — and it must NOT run later, after release.
  const queuedClick = rpcErr("click", { bot_id: BOT_B, ref: btnB.ref });
  await slowOpen; // the in-flight action completes (physical limit)
  err = await queuedClick;
  expectCode(err, "CONTROL_HELD", "bot click queued behind the slow call, after the take landed");
  ok("D2: the next bot action after the take hits the barrier (CONTROL_HELD)");

  await rpc("control_set", { bot_id: BOT_B, held: false });
  snap = await rpc("snapshot", { bot_id: BOT_B });
  if (snap.text.includes("PRESSED")) {
    fail("the refused queued click ran after release — held actions must never be replayed");
  }
  ok("D2: the refused action did not run after hand-back");

  // (c) D2b: a snapshot in flight when the hold lands drops its result ------
  await rpc("open", { bot_id: BOT_C, url: `${base}/slow` }); // ~6s; last URL = /slow
  await rpc("close", { bot_id: BOT_C }); // cool it; the next snapshot rehydrates via /slow
  const snapPromise = rpcErr("snapshot", { bot_id: BOT_C });
  await sleep(700); // the snapshot is now in flight (rehydration goto)
  const cs2At = Date.now();
  await rpc("control_set", { bot_id: BOT_C, held: true });
  const cs2Ms = Date.now() - cs2At;
  err = await snapPromise;
  expectCode(err, "CONTROL_HELD", "snapshot that was in flight when the hold landed");
  if (cs2Ms > SLOW_MS / 2) {
    fail(`control_set during an in-flight snapshot took ${cs2Ms}ms — the take did not land promptly`);
  }
  ok("D2b: in-flight snapshot dropped its result and returned CONTROL_HELD");
  await rpc("control_set", { bot_id: BOT_C, held: false });

  // (d) D3: hand-back freshness ---------------------------------------------
  await rpc("open", { bot_id: BOT_D, url: `${base}/dash` });
  snap = await rpc("snapshot", { bot_id: BOT_D });
  const btnD = snap.elements.find((el) => el.label === "PRESS ME");
  const txtD = snap.elements.find((el) => el.tag === "input");
  if (!btnD || !txtD) fail("bot D snapshot lost the button or the input");

  await rpc("control_set", { bot_id: BOT_D, held: true });
  await rpc("control_set", { bot_id: BOT_D, held: false });

  err = await rpcErr("click", { bot_id: BOT_D, ref: btnD.ref });
  expectCode(err, "STALE_PERCEPTION", "click with a pre-hold ref after hand-back");
  err = await rpcErr("type", { bot_id: BOT_D, ref: txtD.ref, text: "hello" });
  expectCode(err, "STALE_PERCEPTION", "type with a pre-hold ref after hand-back");
  ok("D3: pre-hold click/type refs are refused with STALE_PERCEPTION after hand-back");

  snap = await rpc("snapshot", { bot_id: BOT_D });
  const btnD2 = snap.elements.find((el) => el.label === "PRESS ME");
  if (!btnD2) fail("fresh snapshot lost the PRESS ME button");
  snap = await rpc("click", { bot_id: BOT_D, ref: btnD2.ref });
  if (!snap.text.includes("PRESSED")) {
    fail(`click with a fresh post-release ref should work, page says: ${snap.text.slice(0, 200)}`);
  }
  ok("D3: a fresh snapshot after hand-back restores the bot's ability to act");

  // Refs die at SET time too: capture refs, set the hold — the
  // barrier refuses while held, and after release the same refs are
  // stale even though no snapshot happened in between.
  await rpc("open", { bot_id: BOT_D, url: `${base}/dash` });
  snap = await rpc("snapshot", { bot_id: BOT_D });
  const btnD3 = snap.elements.find((el) => el.label === "PRESS ME");
  if (!btnD3) fail("bot D re-open snapshot lost the PRESS ME button");
  await rpc("control_set", { bot_id: BOT_D, held: true });
  err = await rpcErr("click", { bot_id: BOT_D, ref: btnD3.ref });
  expectCode(err, "CONTROL_HELD", "click with refs captured just before the hold was set");
  await rpc("control_set", { bot_id: BOT_D, held: false });
  err = await rpcErr("click", { bot_id: BOT_D, ref: btnD3.ref });
  expectCode(err, "STALE_PERCEPTION", "click after a set+release with no fresh snapshot");
  ok("D3: refs captured before the hold was SET are dead after the cycle");

  // fill_login is perception-driven too (it spends vault credentials
  // on the page the bot last perceived): same freshness rule.
  await rpc("open", { bot_id: BOT_D, url: `${base}/login` });
  await rpc("control_set", { bot_id: BOT_D, held: true });
  await rpc("control_set", { bot_id: BOT_D, held: false });
  err = await rpcErr("fill_login", { bot_id: BOT_D, username: "alice", password: "secret-123" });
  expectCode(err, "STALE_PERCEPTION", "fill_login after a hold cycle with no fresh snapshot");
  await rpc("snapshot", { bot_id: BOT_D });
  const fillRes = await rpc("fill_login", { bot_id: BOT_D, username: "alice", password: "secret-123" });
  if (!fillRes.filled) fail(`fill_login after a fresh snapshot should work, got ${JSON.stringify(fillRes)}`);
  ok("D3: fill_login refuses on stale perception and works after a fresh snapshot");

  // (e) Per-bot isolation -----------------------------------------------------
  await rpc("open", { bot_id: BOT_E, url: `${base}/dash` });
  await rpc("open", { bot_id: BOT_F, url: `${base}/dash` });
  const snapE = await rpc("snapshot", { bot_id: BOT_E });
  const snapF = await rpc("snapshot", { bot_id: BOT_F });
  const btnE = snapE.elements.find((el) => el.label === "PRESS ME");
  const btnF = snapF.elements.find((el) => el.label === "PRESS ME");
  if (!btnE || !btnF) fail("isolation setup lost a PRESS ME button");

  await rpc("control_set", { bot_id: BOT_E, held: true });
  // While A is held: B can still perceive and act; B's input gating
  // is its own (B is not held, so B's input is refused); A's input
  // is accepted (A IS held).
  const snapF2 = await rpc("snapshot", { bot_id: BOT_F });
  if (!snapF2.text.includes("NOT PRESSED")) fail("bot F snapshot broke while bot E was held");
  err = await rpcErr("input", { bot_id: BOT_F, kind: "mouse", action: "down", x: 100, y: 32 });
  expectCode(err, "INPUT_NOT_HELD", "input for bot F while only bot E is held");
  await rpc("input", { bot_id: BOT_E, kind: "mouse", action: "down", x: 100, y: 32 });
  await rpc("input", { bot_id: BOT_E, kind: "mouse", action: "up", x: 100, y: 32 });
  await rpc("control_set", { bot_id: BOT_E, held: false });

  // A's generation bumped (twice); B's refs, issued before all of
  // that, must still work untouched.
  const snapF3 = await rpc("click", { bot_id: BOT_F, ref: btnF.ref });
  if (!snapF3.text.includes("PRESSED")) {
    fail(`bot F's pre-existing ref should still work after bot E's hold cycle, page says: ${snapF3.text.slice(0, 200)}`);
  }
  err = await rpcErr("click", { bot_id: BOT_E, ref: btnE.ref });
  expectCode(err, "STALE_PERCEPTION", "bot E click with its pre-hold ref (control case for isolation)");
  ok("isolation: bot E's hold cycle left bot F's actions and refs fully unaffected");

  console.log("\nTAKEOVER TESTS PASSED");
  await shutdown();
  process.exit(0);
} catch (e) {
  await shutdown();
  fail(e && e.message ? e.message : String(e));
}
