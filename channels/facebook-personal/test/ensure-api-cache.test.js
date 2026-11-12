// Regression test for the ensureApi cache-promise bug.
//
// The pre-TS bridge only reset its cached login promise inside the
// login-error callback. A missing or unreadable session file
// rejected the promise BEFORE login was ever attempted, so the
// rejection was cached forever: log in afterwards and every tool
// still reported the original error until the bridge restarted.
//
// Offline proof: each stage below fails BEFORE any network login is
// attempted, and the reported reason must CHANGE as the session
// file changes. With the bug, stage 2 and 3 would repeat stage 1's
// reason verbatim.

"use strict";

const { test } = require("node:test");
const assert = require("node:assert");
const { spawn } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const SERVER = path.join(__dirname, "..", "dist", "server.js");

test("fb_status re-reads the session after a failure (no sticky rejection)", async () => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "fb-bridge-cache-"));
  const session = path.join(home, "appstate.json");
  const child = spawn(process.execPath, [SERVER], {
    env: { ...process.env, BOOM_HOME: home, FB_APPSTATE_PATH: session },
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
  const status = async () => {
    const res = await rpc("tools/call", { name: "fb_status", arguments: {} });
    return JSON.parse(res.result.content[0].text);
  };

  try {
    await rpc("initialize", { protocolVersion: "2024-11-05" });

    // Stage 1: no session file at all.
    const s1 = await status();
    assert.equal(s1.connected, false);
    assert.match(s1.reason, /not logged in/);

    // Stage 2: a corrupt session file appears (as a botched login
    // could leave behind). A sticky cache would repeat stage 1.
    fs.writeFileSync(session, "{ this is not json");
    const s2 = await status();
    assert.equal(s2.connected, false);
    assert.match(s2.reason, /session file unreadable/);

    // Stage 3: file removed again — back to the stage 1 reason,
    // proving each call re-evaluates instead of caching either way.
    fs.unlinkSync(session);
    const s3 = await status();
    assert.equal(s3.connected, false);
    assert.match(s3.reason, /not logged in/);
  } finally {
    child.stdin.end();
    child.kill();
  }
});
