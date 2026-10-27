#!/usr/bin/env node
// Integration test for per-call timeout + wedged-call recycle +
// bounded shutdown: drives the REAL server.mjs over stdio JSON-RPC
// against a local page that delays its response by 3s, with a
// 400ms call timeout configured.
//   1. open to the slow page fails with CALL_TIMEOUT well before
//      the 3s page delay elapses;
//   2. a following status call answers normally (queue unblocked);
//   3. closing stdin exits the child with code 0 within 10s.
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
const RPC_TIMEOUT_MS = 15_000;

function fail(msg) {
  console.error(`\nFAIL: ${msg}`);
  process.exit(1);
}
function ok(msg) {
  console.log(`ok - ${msg}`);
}

// --- slow page ---------------------------------------------------------------
const pageServer = http.createServer((req, res) => {
  setTimeout(() => {
    res.writeHead(200, { "content-type": "text/html" });
    res.end(`<!doctype html><title>slow</title><body>slow page</body>`);
  }, 3000);
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${pageServer.address().port}`;

// --- sidecar process --------------------------------------------------------
const boomHome = fs.mkdtempSync(path.join(os.tmpdir(), "boom-queue-timeout-test-"));
const env = { ...process.env };
for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];
Object.assign(env, {
  BOOM_HOME: boomHome,
  BOOM_BROWSER_CALL_TIMEOUT_MS: "400",
  BOOM_BROWSER_SHUTDOWN_TIMEOUT_MS: "2000",
});
const child = spawn(process.execPath, [SIDECAR], { env, stdio: ["pipe", "pipe", "inherit"] });

let exitPromise = null;
function waitForExit(ms) {
  if (!exitPromise) {
    exitPromise = new Promise((resolve) => {
      child.once("exit", (code, signal) => resolve({ code, signal }));
    });
  }
  return Promise.race([
    exitPromise,
    new Promise((resolve) => setTimeout(() => resolve(null), ms)),
  ]);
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
    entry.resolve(msg);
  }
});
function rpcRaw(method, params = {}) {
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
async function shutdownCleanup() {
  try {
    child.kill("SIGKILL");
  } catch {}
  try {
    pageServer.close();
  } catch {}
}

// --- the actual test ----------------------------------------------------------
try {
  // Warmup: a status call waits for the sidecar to finish booting
  // (module load can take several seconds on a loaded machine), so
  // the elapsed measurement below covers the open call itself, not
  // process startup.
  const warm = await rpcRaw("status", {});
  if (warm.error) fail(`warmup status should succeed, got: ${JSON.stringify(warm.error)}`);
  ok("sidecar booted (warmup status answered)");

  // 1. open to slow page -> CALL_TIMEOUT well before 3s.
  const started = Date.now();
  const openRes = await rpcRaw("open", { bot_id: "wedged", url: `${base}/` });
  const elapsed = Date.now() - started;
  if (openRes.error && openRes.error.data && openRes.error.data.code === "CHROMIUM_NOT_FOUND") {
    console.log("\n==============================================================");
    console.log("SKIP: no Chromium could be launched in this environment,");
    console.log("so the queue-timeout integration test did NOT run. This is not a pass.");
    console.log("==============================================================");
    await shutdownCleanup();
    process.exit(0);
  }
  if (!openRes.error) {
    fail(`open to slow page should have errored, got result: ${JSON.stringify(openRes.result).slice(0, 200)}`);
  }
  if (!openRes.error.data || openRes.error.data.code !== "CALL_TIMEOUT") {
    fail(`open should fail with CALL_TIMEOUT, got error: ${JSON.stringify(openRes.error)}`);
  }
  if (elapsed >= 2500) {
    fail(`CALL_TIMEOUT should arrive well before the 3s page delay, took ${elapsed}ms`);
  }
  ok(`open to slow page failed with CALL_TIMEOUT in ${elapsed}ms (< 2500ms)`);

  // 2. status answers normally — queue unblocked.
  const statusRes = await rpcRaw("status", {});
  if (statusRes.error) {
    fail(`status after wedged call should succeed, got error: ${JSON.stringify(statusRes.error)}`);
  }
  if (!statusRes.result || typeof statusRes.result !== "object") {
    fail(`status should return a result object, got: ${JSON.stringify(statusRes)}`);
  }
  ok("status after wedged call answered normally (queue unblocked)");

  // 3. Closing stdin exits 0 within 10s.
  try {
    child.stdin.end();
  } catch {}
  const exit = await waitForExit(10_000);
  if (!exit) {
    await shutdownCleanup();
    fail("child did not exit within 10s after stdin close");
  }
  if (exit.code !== 0) {
    fail(`child should exit with code 0, got code=${exit.code} signal=${exit.signal}`);
  }
  ok("child exited with code 0 within 10s after stdin close");

  console.log("\nQUEUE TIMEOUT TEST PASSED");
  try { pageServer.close(); } catch {}
  process.exit(0);
} catch (e) {
  await shutdownCleanup();
  fail(e && e.message ? e.message : String(e));
}
