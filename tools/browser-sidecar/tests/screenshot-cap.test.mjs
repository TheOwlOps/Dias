#!/usr/bin/env node
// Integration test for the full-page screenshot height cap.
// A full-page capture used to have no pixel bound at the sidecar:
// a very tall page produced an unbounded PNG and an unbounded
// base64 payload across the RPC. Now full-page height is clipped
// at 16384px (the Chromium texture limit) and the result carries
// `truncated: true`; viewport captures are never clipped.
//
// Run with `npm test` in tools/browser-sidecar. Skips loudly
// (exit 0) when no Chromium can launch, like the other
// integration tests.

import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const SIDECAR = path.join(here, "..", "server.mjs");
const RPC_TIMEOUT_MS = 60_000;
const CAP = 16384;

let failures = 0;
function check(name, cond, extra) {
  if (cond) console.log(`  ok ${name}`);
  else {
    failures++;
    console.log(`  FAIL ${name}${extra !== undefined ? " — " + JSON.stringify(extra).slice(0, 200) : ""}`);
  }
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const pageServer = http.createServer((req, res) => {
  const u = new URL(req.url, "http://127.0.0.1");
  res.writeHead(200, { "content-type": "text/html" });
  if (u.pathname === "/tall") {
    res.end(`<!doctype html><title>Tall</title><body style="margin:0">
<div style="height:25000px;background:#336699"></div><p>bottom</p></body>`);
  } else if (u.pathname === "/short") {
    res.end(`<!doctype html><title>Short</title><body><p>short page</p></body>`);
  } else {
    res.writeHead(404);
    res.end("nope");
  }
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${pageServer.address().port}`;

function startSidecar() {
  const diasHome = fs.mkdtempSync(path.join(os.tmpdir(), "dias-shotcap-test-"));
  const env = { ...process.env };
  for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];
  Object.assign(env, { DIAS_HOME: diasHome, DIAS_BROWSER_SHARD_RSS_CAP_MB: "4096" });
  const child = spawn(process.execPath, [SIDECAR], { env, stdio: ["pipe", "pipe", "pipe"] });
  child.stderr.on("data", () => {});
  let nextId = 0;
  const pending = new Map();
  let buf = "";
  child.stdout.on("data", (chunk) => {
    buf += chunk.toString("utf8");
    let i;
    while ((i = buf.indexOf("\n")) >= 0) {
      const line = buf.slice(0, i);
      buf = buf.slice(i + 1);
      if (!line.trim()) continue;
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
  const rpc = (method, params = {}) =>
    new Promise((resolve, reject) => {
      const id = ++nextId;
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error(`rpc ${method} timed out`));
      }, RPC_TIMEOUT_MS);
      pending.set(id, { resolve, reject, timer });
      child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
    });
  const stop = async () => {
    try { child.stdin.end(); } catch {}
    await sleep(400);
    try { child.kill("SIGKILL"); } catch {}
    fs.rmSync(diasHome, { recursive: true, force: true });
  };
  return { rpc, stop };
}

function pngHeight(b64) {
  const buf = Buffer.from(b64, "base64");
  // PNG IHDR: width at 16, height at 20 (big-endian).
  return buf.readUInt32BE(20);
}

let skip = false;
try {
  console.log("[screenshot cap]");
  const { rpc, stop } = startSidecar();
  try {
    const bot = "shotbot";
    try {
      await rpc("open", { bot_id: bot, url: `${base}/tall` });
    } catch (e) {
      if (e && e.data && e.data.code === "CHROMIUM_NOT_FOUND") skip = true;
      throw e;
    }
    const tall = await rpc("screenshot", { bot_id: bot });
    check("tall full-page screenshot is truncated", tall.truncated === true, tall.truncated);
    check("tall screenshot height reported at the cap", tall.height === CAP, tall.height);
    check("tall PNG pixel height is the cap", pngHeight(tall.image_base64) === CAP, pngHeight(tall.image_base64));

    const view = await rpc("screenshot", { bot_id: bot, full_page: false });
    check("viewport screenshot is not truncated", view.truncated === false, view.truncated);

    await rpc("open", { bot_id: bot, url: `${base}/short` });
    const short = await rpc("screenshot", { bot_id: bot });
    check("short full-page screenshot is not truncated", short.truncated === false, short.truncated);
    check("short screenshot height is the page height", short.height > 0 && short.height < CAP, short.height);
    await rpc("close", { bot_id: bot });
  } finally {
    await stop();
  }
} catch (e) {
  if (!skip) {
    failures++;
    console.log(`  FAIL threw: ${e && e.message ? e.message : String(e)}`);
  }
} finally {
  pageServer.close();
}

if (skip) {
  console.log("SKIP: no Chromium could be launched; screenshot-cap test did NOT run.");
  process.exit(0);
}
if (failures > 0) {
  console.log(`\nSCREENSHOT-CAP TEST FAILED (${failures})`);
  process.exit(1);
}
console.log("\nSCREENSHOT-CAP TEST PASSED");
