#!/usr/bin/env node
// Automatic user location — the `geolocation` RPC (internal plumbing
// for dias-core's get_current_location cascade, NOT a bot tool).
// Drives the REAL server.mjs over stdio JSON-RPC and proves:
//   a. a bot with no live page answers {ok:false, code:"NO_PAGE"}
//      immediately and is NOT hydrated (status shows no live/cold
//      entry for it) — the probe must never launch a browser;
//   b. with a live page, the result has the contract shape: on
//      success {ok:true, lat, lon, accuracy_m}; on failure
//      {ok:false, code: PERMISSION_DENIED|POSITION_UNAVAILABLE|
//      TIMEOUT, message}. Which of the two happens depends on the
//      environment's location provider (headless test Chromium has
//      none answering, so TIMEOUT is the expected outcome here) —
//      the test pins the SHAPE, never a specific fix;
//   c. while the user holds control (control_set held:true) the RPC
//      is refused with CONTROL_HELD, like every bot page action.
//
// Run with `npm test` in tools/browser-sidecar. Needs a Chromium in
// the Playwright cache (or DIAS_CHROMIUM_PATH). Case (a) runs
// without one; if no Chromium can launch, the rest SKIPS loudly
// (banner + exit 0) instead of passing vacuously.

import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const SIDECAR = path.join(here, "..", "server.mjs");
const RPC_TIMEOUT_MS = 45_000;
const BOT = "geobot";
const GHOST = "geo-ghost";

function fail(msg) {
  console.error(`\nFAIL: ${msg}`);
  process.exit(1);
}
function ok(msg) {
  console.log(`ok - ${msg}`);
}

// --- fixture page -----------------------------------------------------------
const pageServer = http.createServer((req, res) => {
  res.writeHead(200, { "content-type": "text/html" });
  res.end(`<!doctype html><title>geo fixture</title><body><p>geo</p></body>`);
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${pageServer.address().port}`;

// --- sidecar process --------------------------------------------------------
const diasHome = fs.mkdtempSync(path.join(os.tmpdir(), "dias-geolocation-test-"));
const env = { ...process.env };
for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];
Object.assign(env, { DIAS_HOME: diasHome });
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
    if (msg.method === "frame") continue;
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
  await new Promise((r) => setTimeout(r, 500));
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

// --- the actual test ----------------------------------------------------------
try {
  // (a) Ghost bot: NO_PAGE, and no hydration.
  const ghost = await rpc("geolocation", { bot_id: GHOST });
  if (ghost.ok !== false || ghost.code !== "NO_PAGE") {
    fail(`ghost geolocation should be {ok:false, code:"NO_PAGE"}, got ${JSON.stringify(ghost)}`);
  }
  if (ghost.bot_id !== GHOST) fail(`ghost result should carry bot_id, got ${JSON.stringify(ghost)}`);
  const status = await rpc("status", {});
  if ((status.bots || []).some((b) => b.bot_id === GHOST)) {
    fail("geolocation hydrated the ghost bot (it appears in status.bots)");
  }
  if ((status.cold_bots || []).includes(GHOST)) {
    fail("geolocation created a profile for the ghost bot (it appears in cold_bots)");
  }
  ok("(a) geolocation with no page open -> NO_PAGE, bot NOT hydrated");

  // Open a real page for the live cases; skip loudly without Chromium.
  try {
    await rpc("open", { bot_id: BOT, url: `${base}/` });
  } catch (e) {
    if (e && e.data && e.data.code === "CHROMIUM_NOT_FOUND") {
      console.log("\n==============================================================");
      console.log("SKIP: no Chromium could be launched in this environment,");
      console.log("so the live-page geolocation cases did NOT run.");
      console.log("Case (a) NO_PAGE/no-hydration DID run and pass.");
      console.log("This is not a full pass.");
      console.log("==============================================================");
      await shutdown();
      process.exit(0);
    }
    throw e;
  }
  ok("setup: opened the geo fixture page");

  // (b) Live page: contract shape either way.
  const fix = await rpc("geolocation", { bot_id: BOT });
  if (fix.bot_id !== BOT) fail(`result should carry bot_id, got ${JSON.stringify(fix)}`);
  if (fix.ok === true) {
    if (!Number.isFinite(fix.lat) || !Number.isFinite(fix.lon)) {
      fail(`successful fix needs finite lat/lon, got ${JSON.stringify(fix)}`);
    }
    if (fix.accuracy_m !== null && !Number.isFinite(fix.accuracy_m)) {
      fail(`accuracy_m must be a number or null, got ${JSON.stringify(fix)}`);
    }
    ok(`(b) live fix shape: lat=${fix.lat} lon=${fix.lon} accuracy_m=${fix.accuracy_m}`);
  } else if (fix.ok === false) {
    const codes = ["PERMISSION_DENIED", "POSITION_UNAVAILABLE", "TIMEOUT"];
    if (!codes.includes(fix.code)) {
      fail(`failed fix needs a mapped code (${codes.join("|")}), got ${JSON.stringify(fix)}`);
    }
    if (typeof fix.message !== "string") {
      fail(`failed fix needs a message string, got ${JSON.stringify(fix)}`);
    }
    ok(`(b) live failure shape: code=${fix.code} (environment has no answering provider)`);
  } else {
    fail(`result ok must be boolean, got ${JSON.stringify(fix)}`);
  }

  // (c) Held control refuses the probe.
  await rpc("control_set", { bot_id: BOT, held: true });
  const heldErr = await rpcErr("geolocation", { bot_id: BOT });
  expectCode(heldErr, "CONTROL_HELD", "(c) geolocation while held");
  await rpc("control_set", { bot_id: BOT, held: false });
  ok("(c) geolocation while held -> CONTROL_HELD");

  await shutdown();
  console.log("\nALL GEOLOCATION TESTS PASSED");
} catch (e) {
  console.error(e);
  await shutdown();
  process.exit(1);
}
