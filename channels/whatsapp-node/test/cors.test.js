// CORS tests for the Boom WhatsApp Node bridge.
// Mirrors channels/zalo-node/test/cors.test.js: the desktop webview and
// the web dev server are cross-origin to the bridge — without reflected
// CORS headers the browser blocks every fetch. In particular Tauri v2
// on Windows (WebView2) serves the app from `http://tauri.localhost`
// (plain http), which the allowlist must reflect — the core backend's
// origin check (braining/boom-core/src/server/auth.rs) accepts the same
// host. No WhatsApp account is needed: /bbp/v1/hello is unauthenticated
// and BOOM_WHATSAPP_AUTOLOGIN=0 keeps the manager from dialing out.

import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

process.env.BOOM_HOME = fs.mkdtempSync(path.join(os.tmpdir(), "boom-wa-cors-"));
process.env.BOOM_WHATSAPP_AUTOLOGIN = "0";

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
            // non-JSON
          }
          resolve({ status: res.statusCode, headers: res.headers, body: parsed, text });
        });
      },
    );
    req.on("error", reject);
    if (body !== undefined) req.write(typeof body === "string" ? body : JSON.stringify(body));
    req.end();
  });
}

test("GET /bbp/v1/hello with tauri origin reflects ACAO", async () => {
  const r = await request("GET", "/bbp/v1/hello", {
    headers: { Origin: "tauri://localhost" },
  });
  assert.equal(r.status, 200);
  assert.equal(r.headers["access-control-allow-origin"], "tauri://localhost");
});

test("GET /bbp/v1/hello with Windows WebView2 origin reflects ACAO", async () => {
  const r = await request("GET", "/bbp/v1/hello", {
    headers: { Origin: "http://tauri.localhost" },
  });
  assert.equal(r.status, 200);
  assert.equal(r.headers["access-control-allow-origin"], "http://tauri.localhost");
  assert.equal(r.headers["vary"], "Origin");
});

test("OPTIONS preflight from Windows WebView2 origin is granted", async () => {
  const r = await request("OPTIONS", "/bbp/v1/hello", {
    headers: {
      Origin: "http://tauri.localhost",
      "Access-Control-Request-Method": "GET",
      "Access-Control-Request-Headers": "X-Bridge-Token, Content-Type",
    },
  });
  assert.equal(r.status, 204);
  assert.equal(r.headers["access-control-allow-origin"], "http://tauri.localhost");
});

test("GET /bbp/v1/hello with evil origin has no ACAO", async () => {
  const r = await request("GET", "/bbp/v1/hello", {
    headers: { Origin: "https://evil.example" },
  });
  assert.equal(r.status, 200);
  assert.equal(r.headers["access-control-allow-origin"], undefined);
});

test("lookalike subdomain of tauri.localhost gets no ACAO", async () => {
  const r = await request("GET", "/bbp/v1/hello", {
    headers: { Origin: "http://tauri.localhost.evil.com" },
  });
  assert.equal(r.status, 200);
  assert.equal(r.headers["access-control-allow-origin"], undefined);
});
