// Snapshot of the bridge's tools/list schemas.
//
// Generated BEFORE the TypeScript migration from the original
// server.js and committed as the contract: unchanged tools must
// serve byte-identical definitions. Wave 2-F intentionally changed
// fb_history / fb_thread_info / fb_send_message / fb_poll_messages
// (additive fields + fuller descriptions) and added 12 tools; the
// snapshot was regenerated and the diff reviewed for exactly those
// changes. If a tool schema intentionally changes again, regenerate
// and review the diff like a public API change.
"use strict";

const { test } = require("node:test");
const assert = require("node:assert");
const { spawn } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

// Entry point under test: the migrated build; the snapshot was
// generated against the pre-migration server.js (FB_BRIDGE_ENTRY
// still overrides for regeneration checks).
const SERVER =
  process.env.FB_BRIDGE_ENTRY || path.join(__dirname, "..", "dist", "server.js");
const SNAPSHOT = path.join(__dirname, "tools-snapshot.json");

function startBridge() {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "fb-bridge-snap-"));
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

test("tools/list matches the committed schema snapshot (28 tools)", async () => {
  const { child, rpc } = startBridge();
  try {
    await rpc("initialize", { protocolVersion: "2024-11-05" });
    const list = await rpc("tools/list", {});
    const tools = [...list.result.tools].sort((a, b) => a.name.localeCompare(b.name));
    assert.equal(tools.length, 28, `expected 28 tools, got ${tools.length}`);
    const expected = JSON.parse(fs.readFileSync(SNAPSHOT, "utf8"));
    assert.deepStrictEqual(tools, expected);
  } finally {
    child.stdin.end();
    child.kill();
  }
});

test("unknown tool is a JSON-RPC error -32602, unknown method -32601", async () => {
  const { child, rpc } = startBridge();
  try {
    await rpc("initialize", { protocolVersion: "2024-11-05" });
    const badTool = await rpc("tools/call", { name: "fb_nope", arguments: {} });
    assert.equal(badTool.error && badTool.error.code, -32602);
    const badMethod = await rpc("no/such-method", {});
    assert.equal(badMethod.error && badMethod.error.code, -32601);
  } finally {
    child.stdin.end();
    child.kill();
  }
});
