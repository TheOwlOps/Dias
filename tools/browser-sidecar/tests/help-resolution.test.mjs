#!/usr/bin/env node
// Wave 6 hand-back resolutions: `control_set` release may carry
// help_outcome "done" | "skipped". Proves, over the real sidecar:
//   a. release with pending help + outcome=skipped -> status shows
//      last_help_resolution.outcome="skipped" (per-bot entry when
//      the bot is live, and pool-wide), with the pending reason,
//      and the help request is cleared.
//   b. outcome=done likewise records "done".
//   c. an UNMARKED release (pre-Wave-6 callers) clears help but
//      records NOTHING.
//   d. a release carrying an outcome but with NO pending help
//      records nothing.
//   e. an invalid outcome is refused (INVALID_PARAMS) and the
//      pending help survives the refused call.
// The map-only cases (a-e for pool-wide state) need no Chromium:
// help_set / control_set / status are fast-lane, map-only RPCs.
// The per-bot live-entry assertion additionally opens a page; if
// no Chromium can launch, that part SKIPS loudly (not a pass for
// the per-bot entry, which the rig also covers end-to-end).

import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const SIDECAR = path.join(here, "..", "server.mjs");
const RPC_TIMEOUT_MS = 60_000;

function fail(msg) {
  console.error(`\nFAIL: ${msg}`);
  process.exit(1);
}
function ok(msg) {
  console.log(`ok - ${msg}`);
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const pageServer = http.createServer((req, res) => {
  res.writeHead(200, { "content-type": "text/html" });
  res.end(`<!doctype html><title>hr</title><body>hand-back page</body>`);
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${pageServer.address().port}`;

const diasHome = fs.mkdtempSync(path.join(os.tmpdir(), "dias-help-resolution-"));
const env = { ...process.env };
for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];
Object.assign(env, { DIAS_HOME: diasHome });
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
      reject(new Error(`rpc ${method} timed out`));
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

const BOT = "hr-bot";
async function status() { return rpc("status", {}); }
function poolResolution(st, botId) {
  return (st.last_help_resolutions || []).find((r) => r.bot_id === botId) || null;
}
async function takeAndRelease(botId, outcome) {
  await rpc("control_set", { bot_id: botId, held: true });
  const params = { bot_id: botId, held: false };
  if (outcome !== undefined) params.help_outcome = outcome;
  await rpc("control_set", params);
}

try {
  // (a) skipped -------------------------------------------------------------
  await rpc("help_set", { bot_id: BOT, reason: "sign in to Example, then hand back" });
  await takeAndRelease(BOT, "skipped");
  let st = await status();
  let res = poolResolution(st, BOT);
  if (!res) fail(`(a) no last_help_resolution recorded pool-wide: ${JSON.stringify(st.last_help_resolutions)}`);
  if (res.outcome !== "skipped") fail(`(a) outcome should be "skipped", got ${JSON.stringify(res)}`);
  if (res.reason !== "sign in to Example, then hand back") fail(`(a) reason must be the pending help reason, got ${JSON.stringify(res)}`);
  if (typeof res.at_ms !== "number" || res.at_ms <= 0) fail(`(a) at_ms must be a timestamp, got ${JSON.stringify(res)}`);
  if ((st.help_requests || []).some((h) => h.bot_id === BOT)) fail("(a) help request must be cleared after release");
  ok("(a) release + pending help + skipped -> last_help_resolution{skipped, reason, at_ms}, help cleared");

  // (b) done ----------------------------------------------------------------
  await rpc("help_set", { bot_id: BOT, reason: "pass the 2FA prompt" });
  await takeAndRelease(BOT, "done");
  st = await status();
  res = poolResolution(st, BOT);
  if (!res || res.outcome !== "done" || res.reason !== "pass the 2FA prompt") {
    fail(`(b) outcome=done must replace the record, got ${JSON.stringify(res)}`);
  }
  if ((st.help_requests || []).some((h) => h.bot_id === BOT)) fail("(b) help must be cleared");
  ok("(b) release + pending help + done -> last_help_resolution{done}");

  // (c) unmarked release records nothing new --------------------------------
  // First clear the slate via a fresh bot id so "nothing recorded"
  // is distinguishable from a leftover record.
  const BOT_C = "hr-bot-unmarked";
  await rpc("help_set", { bot_id: BOT_C, reason: "captcha wall" });
  await takeAndRelease(BOT_C, undefined);
  st = await status();
  if (poolResolution(st, BOT_C)) fail("(c) an unmarked release must record nothing");
  if ((st.help_requests || []).some((h) => h.bot_id === BOT_C)) fail("(c) unmarked release still clears help (today's behavior)");
  ok("(c) unmarked release -> help cleared, NO last_help_resolution recorded");

  // (d) outcome with NO pending help records nothing -------------------------
  const BOT_D = "hr-bot-nopending";
  await takeAndRelease(BOT_D, "skipped");
  st = await status();
  if (poolResolution(st, BOT_D)) fail("(d) outcome with no pending help must record nothing");
  ok("(d) release + outcome + no pending help -> nothing recorded");

  // (e) invalid outcome refused, pending help survives -----------------------
  await rpc("help_set", { bot_id: BOT_D, reason: "still stuck" });
  const err = await rpcErr("control_set", { bot_id: BOT_D, held: false, help_outcome: "maybe" });
  if (!err || !err.data || err.data.code !== "INVALID_PARAMS") {
    fail(`(e) invalid outcome should be INVALID_PARAMS, got ${JSON.stringify(err)}`);
  }
  st = await status();
  if (!(st.help_requests || []).some((h) => h.bot_id === BOT_D)) fail("(e) refused release must not clear the pending help");
  await rpc("help_set", { bot_id: BOT_D, reason: null });
  ok("(e) invalid help_outcome refused with INVALID_PARAMS; help untouched");

  // Per-bot live entry -------------------------------------------------------
  try {
    await rpc("open", { bot_id: BOT, url: `${base}/` });
  } catch (e) {
    if (e && e.data && e.data.code === "CHROMIUM_NOT_FOUND") {
      console.log("SKIP (partial): no Chromium — per-bot live-entry assertion did not run.");
      console.log("\nHELP-RESOLUTION TESTS PASSED (pool-wide semantics; live entry skipped)");
      await shutdown();
      process.exit(0);
    }
    throw e;
  }
  await rpc("help_set", { bot_id: BOT, reason: "live entry check" });
  await takeAndRelease(BOT, "skipped");
  st = await status();
  const me = (st.bots || []).find((b) => b.bot_id === BOT);
  if (!me) fail(`live entry for ${BOT} missing from status: ${JSON.stringify(st.bots)}`);
  if (!me.last_help_resolution || me.last_help_resolution.outcome !== "skipped" || me.last_help_resolution.reason !== "live entry check") {
    fail(`per-bot status entry must carry last_help_resolution, got ${JSON.stringify(me)}`);
  }
  if (me.help !== null) fail(`per-bot help must be null after release, got ${JSON.stringify(me.help)}`);
  ok("per-bot status entry carries last_help_resolution and cleared help");

  console.log("\nHELP-RESOLUTION TESTS PASSED");
  await shutdown();
  process.exit(0);
} catch (e) {
  await shutdown();
  fail(e && e.message ? e.message : String(e));
}
