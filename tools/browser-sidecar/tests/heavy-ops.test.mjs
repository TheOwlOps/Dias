#!/usr/bin/env node
// Part B unit + RPC tests: (a) the global heavy-op semaphore caps
// in-flight work and releases FIFO, (b) the watchdog shard
// allowance sums per-bot overrides over the default cap, and
// (c) the internal `shard_cap` RPC validates and clears. The pure
// parts need no browser; the RPC part drives the real sidecar
// over stdio but never opens a page.

import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { HeavySemaphore, isHeavyMethod, shardAllowanceMb } from "../heavy-ops.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const SIDECAR = path.join(here, "..", "server.mjs");

function fail(msg) {
  console.error(`\nFAIL: ${msg}`);
  process.exit(1);
}
function ok(msg) {
  console.log(`ok - ${msg}`);
}
function assertEq(actual, expected, what) {
  if (actual !== expected) fail(`${what}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
}

// --- (a) semaphore: cap + FIFO release --------------------------------
{
  assertEq(isHeavyMethod("snapshot"), true, "snapshot is heavy");
  assertEq(isHeavyMethod("screenshot"), true, "screenshot is heavy");
  assertEq(isHeavyMethod("click"), false, "click is not heavy");

  const sem = new HeavySemaphore(2);
  assertEq(await sem.acquire(1000), true, "acquire 1");
  assertEq(await sem.acquire(1000), true, "acquire 2");
  const order = [];
  const p3 = sem.acquire(5000).then((v) => { order.push(3); return v; });
  const p4 = sem.acquire(5000).then((v) => { order.push(4); return v; });
  assertEq(sem.inFlight, 2, "cap holds in-flight at 2");
  assertEq(sem.waiters.length, 2, "two waiters queued");
  sem.release();
  assertEq(await p3, true, "oldest waiter granted first");
  assertEq(sem.inFlight, 2, "in-flight refilled to cap, never above");
  sem.release();
  assertEq(await p4, true, "second waiter granted next");
  assertEq(JSON.stringify(order), JSON.stringify([3, 4]), "FIFO release order");
  assertEq(sem.maxInFlightSeen, 2, "max in-flight never exceeded cap");
  sem.release();
  sem.release();
  assertEq(sem.inFlight, 0, "all slots returned");
  ok("semaphore caps in-flight at the limit and releases FIFO");
}
{
  // The semaphore's wait timer is unref'd (a waiter must never keep
  // the sidecar alive); keep this test process alive across it.
  const keepAlive = setInterval(() => {}, 10);
  const sem = new HeavySemaphore(1);
  assertEq(await sem.acquire(1000), true, "timeout-case acquire");
  assertEq(await sem.acquire(30), false, "wait past timeout is refused, not queued forever");
  clearInterval(keepAlive);
  assertEq(sem.waiters.length, 0, "timed-out waiter removed");
  sem.release();
  assertEq(await sem.acquire(1000), true, "slot usable after timeout + release");
  sem.release();
  ok("semaphore wait timeout refuses cleanly");
}

// --- (b) watchdog allowance --------------------------------------------
{
  const none = new Map();
  assertEq(shardAllowanceMb(["a", "b"], none, 600), 1200, "no override: 2 bots x default");
  assertEq(shardAllowanceMb(["a"], none, 600), 600, "no override: 1 bot x default");
  assertEq(shardAllowanceMb([], none, 600), 600, "no bots: historical one-bot floor");
  const ov = new Map([["a", 1500]]);
  assertEq(shardAllowanceMb(["a", "b"], ov, 600), 2100, "override for a + default for b");
  assertEq(shardAllowanceMb(["b"], ov, 600), 600, "override for another bot does not leak");
  ov.set("b", 2000);
  assertEq(shardAllowanceMb(["a", "b"], ov, 600), 3500, "both bots overridden");
  ok("watchdog allowance sums per-bot overrides over the default cap");
}

// --- (c) shard_cap RPC ---------------------------------------------------
{
  const diasHome = fs.mkdtempSync(path.join(os.tmpdir(), "dias-heavy-ops-test-"));
  const env = { ...process.env, DIAS_HOME: diasHome };
  for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];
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
      try { msg = JSON.parse(line); } catch { continue; }
      const entry = pending.get(msg.id);
      if (!entry) continue;
      pending.delete(msg.id);
      clearTimeout(entry.timer);
      if (msg.error) entry.reject(msg.error);
      else entry.resolve(msg.result);
    }
  });
  const rpc = (method, params = {}) => new Promise((resolve, reject) => {
    const id = ++nextId;
    const timer = setTimeout(() => reject(new Error(`rpc ${method} timed out`)), 10_000);
    pending.set(id, { resolve, reject, timer });
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
  });
  try {
    const set = await rpc("shard_cap", { bot_id: "meetbot", cap_mb: 1500 });
    assertEq(set.cap_mb, 1500, "shard_cap set echoes cap");
    assertEq(set.bot_id, "meetbot", "shard_cap set echoes bot");
    const cleared = await rpc("shard_cap", { bot_id: "meetbot", cap_mb: null });
    assertEq(cleared.cap_mb, null, "shard_cap null clears the override");
    let rejected = null;
    try { await rpc("shard_cap", { bot_id: "meetbot", cap_mb: -5 }); } catch (e) { rejected = e; }
    if (!rejected || !String(rejected.message || "").includes("cap_mb")) {
      fail(`shard_cap negative cap must be refused, got ${JSON.stringify(rejected)}`);
    }
    ok("shard_cap RPC sets, clears and validates overrides");
  } finally {
    try { child.stdin.end(); } catch {}
    await new Promise((r) => setTimeout(r, 300));
    try { child.kill("SIGKILL"); } catch {}
  }
}

console.log("\nheavy-ops.test.mjs: all passed");
