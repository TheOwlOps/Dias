#!/usr/bin/env node
// Fast-lane QUEUED-step veto tests (review follow-up, Finding 2).
// The fast lane used to consult only the RUNNING queue step: a
// close/purge already QUEUED behind a slow navigation was invisible,
// so view_start/status were still answered optimistically for a bot
// whose teardown was about to run (a just-purged bot could "revive",
// status could report a live bot moments before its teardown).
//
// Proves, against the REAL server.mjs over stdio JSON-RPC:
//   a. view_start sent while a purge for the same bot is QUEUED
//      behind a running slow navigation is NOT fast-laned: the
//      purge response lands first and view_start takes the queued
//      path (seconds, not milliseconds).
//   b. status sent while a close for the bot is QUEUED is NOT
//      fast-laned either: the close response lands first and the
//      status payload no longer lists the bot as live.
//
// Ordering assertions (response order + a generous elapsed floor)
// rather than tight timing, so the test asserts MECHANISM, not
// machine speed. Needs a Chromium in the Playwright cache; SKIPs
// loudly when none can launch.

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

const SLOW_MS = 6_000;
const pageServer = http.createServer((req, res) => {
  const u = new URL(req.url, "http://127.0.0.1");
  if (u.pathname === "/dash") {
    res.writeHead(200, { "content-type": "text/html" });
    res.end(`<!doctype html><title>dash</title><body>dash</body>`);
    return;
  }
  if (u.pathname === "/slow") {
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

const boomHome = fs.mkdtempSync(path.join(os.tmpdir(), "boom-fastlane-queue-test-"));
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
let buf = "";
child.stdout.on("data", (chunk) => {
  buf += chunk;
  let idx;
  while ((idx = buf.indexOf("\n")) !== -1) {
    const line = buf.slice(0, idx);
    buf = buf.slice(idx + 1);
    let msg;
    try { msg = JSON.parse(line); } catch { continue; }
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
    console.log("so the fastlane-queue test did NOT run. Not a pass.");
    console.log("==============================================================");
    return true;
  }
  return false;
}

const BOT = "queuebot";

try {
  try {
    await rpc("open", { bot_id: BOT, url: `${base}/dash` });
  } catch (e) {
    if (skipIfNoChromium(e)) { await shutdown(); process.exit(0); }
    throw e;
  }
  ok("bot is hot on /dash");

  // (a) purge QUEUED behind a running slow navigation vetoes the
  // view_start fast lane for that bot.
  const slowOpen = rpc("open", { bot_id: BOT, url: `${base}/slow` });
  slowOpen.catch(() => {});
  await sleep(400); // slow open is now the queue's running step
  const order = [];
  const purgeP = rpc("purge", { bot_id: BOT }).then((r) => { order.push("purge"); return r; });
  purgeP.catch(() => {});
  await sleep(300); // the purge line is read + queued behind the slow open
  const vsAt = Date.now();
  const vsP = rpc("view_start", { bot_id: BOT }).then((r) => { order.push("view_start"); return r; });
  const vs = await vsP;
  const vsMs = Date.now() - vsAt;
  await purgeP;
  await slowOpen;
  if (!vs.viewing) fail(`queued-path view_start should still report viewing, got ${JSON.stringify(vs)}`);
  if (order[0] !== "purge") {
    fail(`view_start was answered BEFORE the queued purge (order: ${order.join(",")}) — fast lane ignored the queued purge`);
  }
  if (vsMs < SLOW_MS / 2) {
    fail(`view_start answered in ${vsMs}ms despite a queued purge — fast lane ignored the queued lifecycle step`);
  }
  ok(`view_start waited for the queued purge (order: ${order.join(",")}, ${vsMs}ms)`);
  await rpc("view_stop", { bot_id: BOT });
  await rpc("close", { bot_id: BOT });

  // (b) close QUEUED behind a running slow navigation vetoes the
  // status fast lane: status is answered only after the close ran,
  // and no longer lists the bot as live.
  await rpc("open", { bot_id: BOT, url: `${base}/dash` });
  const slowOpen2 = rpc("open", { bot_id: BOT, url: `${base}/slow` });
  slowOpen2.catch(() => {});
  await sleep(400);
  const order2 = [];
  const closeP = rpc("close", { bot_id: BOT }).then((r) => { order2.push("close"); return r; });
  closeP.catch(() => {});
  await sleep(300);
  const stP = rpc("status", {}).then((r) => { order2.push("status"); return r; });
  const status = await stP;
  await closeP;
  await slowOpen2;
  if (order2[0] !== "close") {
    fail(`status was answered BEFORE the queued close (order: ${order2.join(",")}) — fast lane ignored the queued close`);
  }
  if (status.bots.some((b) => b.bot_id === BOT)) {
    fail(`status after the queued close still lists the bot as live: ${JSON.stringify(status.bots)}`);
  }
  ok(`status waited for the queued close and reports the bot cold (order: ${order2.join(",")})`);

  console.log("\nALL FASTLANE-QUEUE TESTS PASSED");
  await shutdown();
  process.exit(0);
} catch (e) {
  console.error(e);
  await shutdown();
  process.exit(1);
}
