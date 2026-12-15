#!/usr/bin/env node
// Regression test for the EPIPE crash (investigated 2026-11-22,
// anomaly-investigation.md §1): when the reader of the sidecar's
// stdout goes away WITHOUT closing stdin — dias-core aborting its
// stdout reader when it drops a sidecar generation, or a test
// harness process exiting outright — Node ignores SIGPIPE, so the
// next send() surfaces as an 'error' event (EPIPE) on
// process.stdout. Unhandled, that event threw and the sidecar died
// with exit code 1, skipping its graceful shutdown (closeAll).
// The fix treats a broken stdout exactly like stdin close: the
// sidecar must shut down gracefully and exit with code 0.
//
// This test needs no Chromium: it only exercises the RPC stdio
// plumbing, so it never skips.

import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const SIDECAR = path.join(here, "..", "server.mjs");
// Graceful shutdown is deadline-bounded inside the server
// (SHUTDOWN_TIMEOUT_MS, 5s default, plus process exit); 20s leaves
// generous headroom for a loaded machine without masking a hang.
const EXIT_TIMEOUT_MS = 20_000;

function fail(msg) {
  console.error(`\nFAIL: ${msg}`);
  process.exit(1);
}

const diasHome = fs.mkdtempSync(path.join(os.tmpdir(), "dias-epipe-test-"));
const env = { ...process.env, DIAS_HOME: diasHome };
for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];

const child = spawn(process.execPath, [SIDECAR], { env, stdio: ["pipe", "pipe", "pipe"] });
let stderr = "";
child.stderr.on("data", (d) => {
  stderr += d;
});

const exited = new Promise((resolve) => {
  child.on("exit", (code, signal) => resolve({ code, signal }));
});

// Give the server a moment to reach its main loop, then break the
// pipe exactly like the original repro: destroy the read end of the
// child's stdout on the parent side, then ask for several responses
// so send() writes into the broken pipe.
await new Promise((r) => setTimeout(r, 800));
child.stdout.destroy();
for (let i = 1; i <= 5; i++) {
  try {
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: i, method: "status", params: {} }) + "\n");
  } catch {}
}

const timeout = new Promise((resolve) => setTimeout(() => resolve(null), EXIT_TIMEOUT_MS));
const result = await Promise.race([exited, timeout]);
if (result === null) {
  try {
    child.kill("SIGKILL");
  } catch {}
  fail(`sidecar did not exit within ${EXIT_TIMEOUT_MS}ms after its stdout pipe broke`);
}
if (result.signal !== null || result.code !== 0) {
  fail(
    `sidecar should exit gracefully (code 0) after EPIPE, got code=${result.code} signal=${result.signal}\n` +
      `--- child stderr (tail) ---\n${stderr.slice(-2000)}`
  );
}
if (/write EPIPE|Unhandled 'error' event/.test(stderr)) {
  fail(`sidecar stderr still shows an unhandled EPIPE crash:\n${stderr.slice(-2000)}`);
}

console.log("ok - sidecar exits gracefully (code 0) when its stdout reader goes away (EPIPE)");
console.log("\nEPIPE REGRESSION TEST PASSED");
process.exit(0);
