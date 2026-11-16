// CORS tests for the Boom Zalo Node bridge.
// The desktop webview (tauri://localhost) and the web dev server
// (http://127.0.0.1:5173) are cross-origin to the bridge at
// http://127.0.0.1:<port> — without reflected CORS headers the browser
// blocks every fetch and the Zalo panel reports "offline" forever.

import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

process.env.BOOM_HOME = fs.mkdtempSync(path.join(os.tmpdir(), "boom-zalo-cors-"));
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

test("GET /status with tauri origin reflects ACAO", async () => {
  const r = await request("GET", "/status", {
    headers: { Origin: "tauri://localhost" },
  });
  assert.equal(r.status, 200);
  assert.equal(r.headers["access-control-allow-origin"], "tauri://localhost");
  assert.equal(r.headers["vary"], "Origin");
});

test("GET /status with https tauri origin reflects ACAO", async () => {
  const r = await request("GET", "/status", {
    headers: { Origin: "https://tauri.localhost" },
  });
  assert.equal(r.status, 200);
  assert.equal(r.headers["access-control-allow-origin"], "https://tauri.localhost");
});

test("GET /status with localhost dev origin reflects ACAO", async () => {
  const r = await request("GET", "/status", {
    headers: { Origin: "http://127.0.0.1:5173" },
  });
  assert.equal(r.status, 200);
  assert.equal(r.headers["access-control-allow-origin"], "http://127.0.0.1:5173");
  const r2 = await request("GET", "/status", {
    headers: { Origin: "http://localhost:5173" },
  });
  assert.equal(r2.headers["access-control-allow-origin"], "http://localhost:5173");
});

test("GET /status with evil origin has no ACAO", async () => {
  const r = await request("GET", "/status", {
    headers: { Origin: "https://evil.example" },
  });
  assert.equal(r.status, 200);
  assert.equal(r.headers["access-control-allow-origin"], undefined);
});

test("GET /status without Origin has no ACAO (old behaviour)", async () => {
  const r = await request("GET", "/status");
  assert.equal(r.status, 200);
  assert.equal(r.headers["access-control-allow-origin"], undefined);
});

test("OPTIONS preflight from allowlist returns 204 with allow headers", async () => {
  const r = await request("OPTIONS", "/status", {
    headers: {
      Origin: "tauri://localhost",
      "Access-Control-Request-Method": "GET",
      "Access-Control-Request-Headers": "X-Bridge-Token, Content-Type",
    },
  });
  assert.equal(r.status, 204);
  assert.equal(r.headers["access-control-allow-origin"], "tauri://localhost");
  assert.ok(
    (r.headers["access-control-allow-methods"] || "").includes("GET"),
  );
  assert.ok(
    (r.headers["access-control-allow-headers"] || "")
      .toLowerCase()
      .includes("x-bridge-token"),
  );
  assert.equal(r.headers["access-control-max-age"], "600");
});

test("OPTIONS preflight from evil origin is not granted (405)", async () => {
  const r = await request("OPTIONS", "/status", {
    headers: {
      Origin: "https://evil.example",
      "Access-Control-Request-Method": "GET",
      "Access-Control-Request-Headers": "X-Bridge-Token",
    },
  });
  assert.equal(r.status, 405);
  assert.equal(r.headers["access-control-allow-origin"], undefined);
});

test("error response also carries CORS for allowlisted origin", async () => {
  const r = await request("GET", "/qr", {
    headers: { Origin: "tauri://localhost" },
  });
  assert.equal(r.status, 404);
  assert.equal(r.headers["access-control-allow-origin"], "tauri://localhost");
});

// --- Windows WebView2 origin -------------------------------------------------
// Tauri v2 on Windows serves the app from `http://tauri.localhost` (plain
// http, no port) — NOT `tauri://localhost` (macOS/Linux) and NOT
// `https://tauri.localhost`. The core backend's own origin check accepts
// it (braining/boom-core/src/server/auth.rs); the bridge must too, or every
// webview fetch is CORS-blocked on Windows and the connect panel reports
// "offline" / spins on "Starting…" while the bridge is up (owner report
// 2026-11-06, v0.4.0).

test("GET /status with Windows WebView2 origin reflects ACAO", async () => {
  const r = await request("GET", "/status", {
    headers: { Origin: "http://tauri.localhost" },
  });
  assert.equal(r.status, 200);
  assert.equal(r.headers["access-control-allow-origin"], "http://tauri.localhost");
  assert.equal(r.headers["vary"], "Origin");
});

test("GET /status with Windows WebView2 origin + port reflects ACAO", async () => {
  const r = await request("GET", "/status", {
    headers: { Origin: "http://tauri.localhost:18080" },
  });
  assert.equal(r.status, 200);
  assert.equal(r.headers["access-control-allow-origin"], "http://tauri.localhost:18080");
});

test("OPTIONS preflight from Windows WebView2 origin is granted", async () => {
  const r = await request("OPTIONS", "/status", {
    headers: {
      Origin: "http://tauri.localhost",
      "Access-Control-Request-Method": "GET",
      "Access-Control-Request-Headers": "X-Bridge-Token, Content-Type",
    },
  });
  assert.equal(r.status, 204);
  assert.equal(r.headers["access-control-allow-origin"], "http://tauri.localhost");
});

test("GET /qr error carries CORS for Windows WebView2 origin", async () => {
  const r = await request("GET", "/qr", {
    headers: { Origin: "http://tauri.localhost" },
  });
  assert.equal(r.status, 404);
  assert.equal(r.headers["access-control-allow-origin"], "http://tauri.localhost");
});

test("lookalike subdomain of tauri.localhost gets no ACAO", async () => {
  const r = await request("GET", "/status", {
    headers: { Origin: "http://tauri.localhost.evil.com" },
  });
  assert.equal(r.status, 200);
  assert.equal(r.headers["access-control-allow-origin"], undefined);
});
