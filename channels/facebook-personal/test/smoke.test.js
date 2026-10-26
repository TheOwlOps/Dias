// Offline smoke test for the Facebook Personal MCP bridge.
//
// Boots dist/server.js (built by the pretest step) over stdio with
// NO session present and speaks the NDJSON JSON-RPC subset Boom's
// MCP client uses. Verifies the handshake, the tool catalog, and
// that a tool call without a session fails honestly
// (connected:false) instead of crashing. No network, no Facebook
// account involved.

"use strict";

const { test } = require("node:test");
const assert = require("node:assert");
const { spawn } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const SERVER = path.join(__dirname, "..", "dist", "server.js");

function startBridge() {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "fb-bridge-test-"));
  const child = spawn(process.execPath, [SERVER], {
    env: {
      ...process.env,
      BOOM_HOME: home,
      FB_APPSTATE_PATH: path.join(home, "no-session.json"),
    },
    stdio: ["pipe", "pipe", "pipe"],
  });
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
      let msg;
      try {
        msg = JSON.parse(line);
      } catch {
        continue;
      }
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
      setTimeout(() => reject(new Error(`timeout waiting for ${method}`)), 10000);
    });
  return { child, rpc };
}

test("bridge handshake, tool catalog, honest no-session status", async () => {
  const { child, rpc } = startBridge();
  try {
    const init = await rpc("initialize", { protocolVersion: "2024-11-05" });
    assert.equal(init.result.serverInfo.name, "boom-facebook-personal");
    // serverInfo.version must come from package.json, not a literal.
    assert.equal(
      init.result.serverInfo.version,
      require("../package.json").version
    );

    const list = await rpc("tools/list", {});
    const names = list.result.tools.map((t) => t.name);
    assert.equal(names.length, 28, `expected 28 tools, got ${names.length}: ${names.join(",")}`);
    for (const expected of ["fb_status", "fb_threads", "fb_send_message", "fb_poll_messages", "fb_unsend", "fb_friend_requests", "fb_pin_message", "fb_thread_theme", "fb_group_admin", "fb_stickers_search", "fb_edit_message", "fb_logout"]) {
      assert.ok(names.includes(expected), `missing tool ${expected}`);
    }

    const status = await rpc("tools/call", { name: "fb_status", arguments: {} });
    const payload = JSON.parse(status.result.content[0].text);
    assert.equal(payload.connected, false);
    assert.match(payload.reason, /not logged in/);

    const ping = await rpc("ping", {});
    assert.deepEqual(ping.result, {});
  } finally {
    child.stdin.end();
    child.kill();
  }
});
