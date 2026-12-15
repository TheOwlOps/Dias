// HTTP-level test: the `raw` denylist must fire BEFORE any
// connection check — a blocked method is 403 even while the bridge
// is offline, and session material can never be requested.

import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

process.env.DIAS_HOME = fs.mkdtempSync(path.join(os.tmpdir(), "dias-zalo-deny-"));
process.env.DIAS_ZALO_AUTOLOGIN = "0";

const { startBridge } = await import("../server.js");

let bridge;

before(async () => {
  bridge = await startBridge({ port: 0 });
});

after(async () => {
  await new Promise((resolve) => bridge.server.close(resolve));
});

function postAction(body) {
  return new Promise((resolve, reject) => {
    const req = http.request(
      {
        host: "127.0.0.1",
        port: bridge.port,
        path: "/action",
        method: "POST",
        headers: {
          Host: `127.0.0.1:${bridge.port}`,
          "Content-Type": "application/json",
          "X-Bridge-Token": bridge.bridgeToken,
        },
      },
      (res) => {
        const chunks = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () => {
          let parsed = null;
          try {
            parsed = JSON.parse(Buffer.concat(chunks).toString("utf8"));
          } catch { /* keep null */ }
          resolve({ status: res.statusCode, body: parsed });
        });
      },
    );
    req.on("error", reject);
    req.write(JSON.stringify(body));
    req.end();
  });
}

test("raw getCookie is 403 while offline (denylist precedes connection check)", async () => {
  const r = await postAction({ action: "raw", method: "getCookie", args: [] });
  assert.equal(r.status, 403);
  assert.match(r.body.error, /denied/i);
});

test("raw getContext and custom are 403", async () => {
  for (const method of ["getContext", "custom", "getcookie"]) {
    const r = await postAction({ action: "raw", method, args: [] });
    assert.equal(r.status, 403, method);
  }
});

test("raw with an allowed method passes the denylist and hits the honest 503 offline", async () => {
  const r = await postAction({ action: "raw", method: "sendMessage", args: [] });
  assert.equal(r.status, 503);
});
