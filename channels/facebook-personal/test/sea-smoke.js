// One-off SEA smoke: boots the single-file bridge binary with no
// session and checks the handshake, the tool catalog (28 tools
// since Wave 2-F), honest fb_status.
"use strict";
const { spawn } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const bin = process.argv[2];
const home = fs.mkdtempSync(path.join(os.tmpdir(), "fb-sea-smoke-"));
const child = spawn(bin, [], {
  env: { ...process.env, BOOM_HOME: home, FB_APPSTATE_PATH: path.join(home, "no-session.json") },
  stdio: ["pipe", "pipe", "pipe"],
});
let stderr = "";
child.stderr.on("data", (d) => (stderr += d));
const pending = new Map();
let buf = "";
child.stdout.setEncoding("utf8");
child.stdout.on("data", (d) => {
  buf += d;
  let idx;
  while ((idx = buf.indexOf("\n")) >= 0) {
    const line = buf.slice(0, idx).trim();
    buf = buf.slice(idx + 1);
    if (!line) continue;
    const msg = JSON.parse(line);
    if (msg.id !== undefined && pending.has(msg.id)) {
      pending.get(msg.id)(msg);
      pending.delete(msg.id);
    }
  }
});
let nextId = 1;
const rpc = (method, params) =>
  new Promise((resolve, reject) => {
    const id = nextId++;
    pending.set(id, resolve);
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
    setTimeout(() => reject(new Error("timeout " + method)), 15000);
  });

(async () => {
  const init = await rpc("initialize", { protocolVersion: "2024-11-05" });
  console.log("serverInfo:", JSON.stringify(init.result.serverInfo), "protocol:", init.result.protocolVersion);
  const list = await rpc("tools/list", {});
  console.log("tools:", list.result.tools.length, list.result.tools.map((t) => t.name).join(","));
  const status = await rpc("tools/call", { name: "fb_status", arguments: {} });
  console.log("fb_status:", status.result.content[0].text);
  child.stdin.end();
  child.kill();
  console.log("stderr (first line):", stderr.split("\n")[0]);
  process.exit(0);
})().catch((e) => {
  console.error("SEA SMOKE FAILED:", e);
  child.kill();
  process.exit(1);
});
