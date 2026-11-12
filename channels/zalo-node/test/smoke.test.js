// Smoke tests for the Boom Zalo Node bridge — no Zalo account needed.
// Boots the bridge on an ephemeral port with BOOM_ZALO_AUTOLOGIN=0 and
// verifies the HTTP contract Boom's frontend relies on: /status shape,
// Host guard, token auth, /actions catalogue, and honest offline
// errors (503) instead of fake successes.

import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

process.env.BOOM_HOME = fs.mkdtempSync(path.join(os.tmpdir(), "boom-zalo-test-"));
process.env.BOOM_ZALO_AUTOLOGIN = "0";

const { startBridge } = await import("../server.js");

let bridge;

before(async () => {
  bridge = await startBridge({ port: 0 });
});

after(async () => {
  await new Promise((resolve) => bridge.server.close(resolve));
});

function request(method, pathname, { headers = {}, body } = {}) {
  return new Promise((resolve, reject) => {
    const req = http.request(
      {
        host: "127.0.0.1",
        port: bridge.port,
        path: pathname,
        method,
        headers: { Host: `127.0.0.1:${bridge.port}`, ...headers },
      },
      (res) => {
        const chunks = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () => {
          const text = Buffer.concat(chunks).toString("utf8");
          let parsed = null;
          try {
            parsed = JSON.parse(text);
          } catch {
            // non-JSON (e.g. PNG) — keep raw text
          }
          resolve({ status: res.statusCode, body: parsed, text });
        });
      },
    );
    req.on("error", reject);
    if (body !== undefined) req.write(typeof body === "string" ? body : JSON.stringify(body));
    req.end();
  });
}

const authHeaders = () => ({
  "Content-Type": "application/json",
  "X-Bridge-Token": bridge.bridgeToken,
});

test("GET /status has the contract fields", async () => {
  const r = await request("GET", "/status");
  assert.equal(r.status, 200);
  assert.equal(typeof r.body.instance_id, "string");
  assert.ok(r.body.instance_id.length >= 16);
  assert.ok(["starting", "qr_pending", "connected", "error"].includes(r.body.status));
  assert.equal(r.body.qr_available, false);
  assert.equal(r.body.bridge, "node-zca");
  assert.ok(Array.isArray(r.body.reactions));
  assert.equal(r.body.reactions.length, 14);
});

test("instance id file was written for desktop adoption", () => {
  const file = path.join(process.env.BOOM_HOME, ".zalo_bridge_id");
  assert.equal(fs.readFileSync(file, "utf8"), bridge.instanceId);
});

test("GET /qr is 404 before login", async () => {
  const r = await request("GET", "/qr");
  assert.equal(r.status, 404);
});

test("GET /messages drains an empty queue", async () => {
  const r = await request("GET", "/messages", {
    headers: { "X-Bridge-Token": bridge.bridgeToken },
  });
  assert.equal(r.status, 200);
  assert.deepEqual(r.body, []);
});

test("GET /messages without token is 401 and does NOT drain the queue", async () => {
  bridge.state.pushMessage({
    id: "1",
    cli_msg_id: "1",
    thread_id: "123",
    thread_type: "user",
    author_id: "456",
    author_name: "Tester",
    text: "queued",
    ts: 1,
  });
  assert.equal(bridge.state.messages.size, 1);
  const r = await request("GET", "/messages");
  assert.equal(r.status, 401);
  assert.match(r.body.error, /unauthorized/i);
  // The 401 must happen before any drain: the message is still queued.
  assert.equal(bridge.state.messages.size, 1);
  // With the token the same route works and drains it.
  const ok = await request("GET", "/messages", {
    headers: { "X-Bridge-Token": bridge.bridgeToken },
  });
  assert.equal(ok.status, 200);
  assert.equal(ok.body.length, 1);
  assert.equal(ok.body[0].text, "queued");
  assert.equal(bridge.state.messages.size, 0);
});

test("GET data routes without token are 401 (auth precedes routing and connection checks)", async () => {
  for (const pathname of [
    "/events",
    "/actions",
    "/group/members?group_id=123",
    "/user-info?uid=123",
    "/definitely-not-a-route",
  ]) {
    const r = await request("GET", pathname);
    assert.equal(r.status, 401, pathname);
    assert.match(r.body.error, /unauthorized/i, pathname);
  }
});

test("GET /status and /qr stay unauthenticated (pre-auth bootstrap exemption)", async () => {
  const s = await request("GET", "/status");
  assert.equal(s.status, 200);
  const q = await request("GET", "/qr");
  assert.notEqual(q.status, 401);
  assert.equal(q.status, 404); // no QR pending in this harness
});

test("hostile Host header is rejected", async () => {
  const r = await request("GET", "/status", { headers: { Host: "evil.example.com" } });
  assert.equal(r.status, 403);
});

test("POST without token is 401", async () => {
  const r = await request("POST", "/send", {
    headers: { "Content-Type": "application/json" },
    body: { to: "123456", text: "hi", thread_type: "user" },
  });
  assert.equal(r.status, 401);
});

test("POST with wrong content type is 415", async () => {
  const r = await request("POST", "/send", {
    headers: { "Content-Type": "text/plain", "X-Bridge-Token": bridge.bridgeToken },
    body: "hello",
  });
  assert.equal(r.status, 415);
});

test("POST /send while offline is an honest 503", async () => {
  const r = await request("POST", "/send", {
    headers: authHeaders(),
    body: { to: "123456", text: "hi", thread_type: "user" },
  });
  assert.equal(r.status, 503);
});

test("POST /send validates fields before the connection check", async () => {
  const r = await request("POST", "/send", {
    headers: authHeaders(),
    body: { to: "not-a-number", text: "hi", thread_type: "user" },
  });
  assert.equal(r.status, 400);
});

test("GET /actions lists the zaloclaw-style catalogue", async () => {
  const r = await request("GET", "/actions", {
    headers: { "X-Bridge-Token": bridge.bridgeToken },
  });
  assert.equal(r.status, 200);
  const names = r.body.map((a) => a.name);
  for (const expected of ["send", "add-reaction", "friends", "groups", "create-poll", "recall-group-history", "raw"]) {
    assert.ok(names.includes(expected), `missing action ${expected}`);
  }
  assert.ok(names.length >= 100, `expected >=100 actions, got ${names.length}`);
});

test("POST /action status works offline (local action)", async () => {
  const r = await request("POST", "/action", {
    headers: authHeaders(),
    body: { action: "status" },
  });
  assert.equal(r.status, 200);
  assert.equal(r.body.ok, true);
  assert.equal(r.body.result.connected, false);
});

test("POST /action with unknown action is 404", async () => {
  const r = await request("POST", "/action", {
    headers: authHeaders(),
    body: { action: "definitely-not-an-action" },
  });
  assert.equal(r.status, 404);
});

test("POST /action legacy endpoint now calls the real API (503 offline, not a hard-coded 410)", async () => {
  // Wave 2: get-online-friends / get-close-friends / get-group-chat-history
  // call the real zca-js methods. Offline that is an honest 503; the 410
  // mapping now only happens when Zalo itself returns an API error for
  // the endpoint (covered by the mock-API dispatcher tests).
  const r = await request("POST", "/action", {
    headers: authHeaders(),
    body: { action: "get-online-friends" },
  });
  assert.equal(r.status, 503);
});
