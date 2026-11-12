// QR login lifecycle tests — no Zalo account, no network.
//
// Owner report (2026-11-07, packaged v0.4.2 on Windows): the Zalo
// Personal dialog reaches the QR phase but shows a blank box and
// "QR code expired" forever. Root cause pinned in zca-js's loginQR:
// in callback mode the library does NOT regenerate a code on its
// own — QRCodeExpired / QRCodeDeclined only continue if the consumer
// calls the event's `actions.retry()`. The bridge used to drop the
// actions, so the first code (100s lifetime, lit at bridge
// auto-start) was the only code the bridge could ever serve; after
// it died, /qr 404'd permanently and a rejected login flow landed in
// a terminal `error` status with no retry.
//
// These tests drive ZaloManager.handleQrEvent with synthetic zca-js
// events (the exact dispatch contract) and pin the lifecycle:
//   * a generated code is published and decodable via /qr state;
//   * expiry clears the stale code AND calls retry() exactly once;
//   * decline surfaces the error, clears the code, and calls retry()
//     (it also carries data.code — it must NOT be re-published as a
//     fresh QR, the shadowing bug in the old payload-first dispatch);
//   * a fresh code after a decline clears the stale error;
//   * GotLoginInfo still persists credentials;
//   * a rejected loginQR schedules a relogin instead of dying.

import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

process.env.BOOM_HOME = fs.mkdtempSync(path.join(os.tmpdir(), "boom-zalo-qr-"));

const { loadConfig } = await import("../src/util.js");
const { BridgeState } = await import("../src/state.js");
const { ZaloManager } = await import("../src/zalo.js");
const { LoginQRCallbackEventType } = await import("zca-js");

const config = loadConfig();

// A real 1x1 PNG (passes the bridge's PNG magic check).
const TINY_PNG_B64 =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

function makeManager() {
  const state = new BridgeState(config);
  const manager = new ZaloManager(config, state);
  // QR events only ever arrive on a started manager (start() clears
  // `stopped` before loginQR runs) — simulate that here.
  manager.stopped = false;
  return { state, manager };
}

function actionsSpy() {
  const calls = { retry: 0, abort: 0 };
  return {
    calls,
    actions: {
      retry: () => { calls.retry += 1; },
      abort: () => { calls.abort += 1; },
    },
  };
}

const generatedEvent = (actions) => ({
  type: LoginQRCallbackEventType.QRCodeGenerated,
  data: { code: "https://qr.zalo.me/gen-1", image: TINY_PNG_B64 },
  actions,
});

test("generated QR is published to state", async () => {
  const { state, manager } = makeManager();
  const spy = actionsSpy();
  await manager.handleQrEvent(generatedEvent(spy.actions));
  assert.equal(state.qrAvailable(), true);
  assert.equal(state.status, "qr_pending");
  assert.ok(state.qrPng && state.qrPng.length > 8);
});

test("generated QR from a bare code renders a PNG via the qrcode fallback", async () => {
  const { state, manager } = makeManager();
  const spy = actionsSpy();
  await manager.handleQrEvent({
    type: LoginQRCallbackEventType.QRCodeGenerated,
    data: { code: "https://qr.zalo.me/code-only" },
    actions: spy.actions,
  });
  assert.equal(state.qrAvailable(), true);
  assert.equal(state.qrPng[0], 0x89);
  assert.equal(state.qrPng[1], 0x50);
});

test("expiry clears the stale code and calls retry() exactly once", async () => {
  const { state, manager } = makeManager();
  const gen = actionsSpy();
  await manager.handleQrEvent(generatedEvent(gen.actions));
  assert.equal(state.qrAvailable(), true);

  const exp = actionsSpy();
  await manager.handleQrEvent({
    type: LoginQRCallbackEventType.QRCodeExpired,
    data: null,
    actions: exp.actions,
  });
  assert.equal(state.qrPng, null);
  assert.equal(state.qrAvailable(), false);
  assert.equal(exp.calls.retry, 1);
  // A second expiry event for the same dead generation must not
  // double-fire regeneration while one is already in flight.
  await manager.handleQrEvent({
    type: LoginQRCallbackEventType.QRCodeExpired,
    data: null,
    actions: exp.actions,
  });
  assert.equal(exp.calls.retry, 1);
  await manager.stop();
});

test("decline surfaces the error, drops the code, and revives the flow via retry()", async () => {
  const { state, manager } = makeManager();
  const gen = actionsSpy();
  await manager.handleQrEvent(generatedEvent(gen.actions));

  const dec = actionsSpy();
  await manager.handleQrEvent({
    type: LoginQRCallbackEventType.QRCodeDeclined,
    // zca-js sends the dead code here — the old payload-first
    // dispatch re-published it as a fresh QR.
    data: { code: "https://qr.zalo.me/gen-1" },
    actions: dec.actions,
  });
  assert.equal(state.status, "error");
  assert.match(state.error, /declined/i);
  assert.equal(state.qrPng, null);
  assert.equal(state.qrAvailable(), false);
  assert.equal(dec.calls.retry, 1);
  await manager.stop();
});

test("a fresh code after a decline clears the stale error", async () => {
  const { state, manager } = makeManager();
  const dec = actionsSpy();
  await manager.handleQrEvent({
    type: LoginQRCallbackEventType.QRCodeDeclined,
    data: { code: "https://qr.zalo.me/dead" },
    actions: dec.actions,
  });
  assert.equal(state.status, "error");

  const gen = actionsSpy();
  await manager.handleQrEvent(generatedEvent(gen.actions));
  assert.equal(state.qrAvailable(), true);
  assert.equal(state.status, "qr_pending");
  assert.equal(state.error, null);
  await manager.stop();
});

test("expiry without actions (defensive) clears the code and does not throw", async () => {
  const { state, manager } = makeManager();
  const gen = actionsSpy();
  await manager.handleQrEvent(generatedEvent(gen.actions));
  await manager.handleQrEvent({
    type: LoginQRCallbackEventType.QRCodeExpired,
    data: null,
    actions: null,
  });
  assert.equal(state.qrPng, null);
  await manager.stop();
});

test("GotLoginInfo persists the reusable credentials", async () => {
  const { manager } = makeManager();
  await manager.handleQrEvent({
    type: LoginQRCallbackEventType.GotLoginInfo,
    data: {
      imei: "imei-123",
      cookie: [{ key: "zpsid", value: "x" }],
      userAgent: "UA-test",
    },
    actions: null,
  });
  const saved = JSON.parse(fs.readFileSync(config.credentialsPath, "utf8"));
  assert.equal(saved.imei, "imei-123");
  assert.deepEqual(saved.cookie, [{ key: "zpsid", value: "x" }]);
  assert.equal(saved.userAgent, "UA-test");
});

test("a full fake scan flow drives the manager to connected", async () => {
  const { state, manager } = makeManager();
  const fakeApi = {
    fetchAccountInfo: async () => ({
      profile: { userId: "999888", displayName: "Rig User" },
    }),
    listener: { on: () => {}, start: () => {}, stop: () => {} },
  };
  manager.zaloFactory = () => ({
    login: async () => {
      throw new Error("credentials path must not run without a file");
    },
    loginQR: async (_opts, cb) => {
      const spy = actionsSpy();
      cb(generatedEvent(spy.actions));
      cb({
        type: LoginQRCallbackEventType.QRCodeScanned,
        data: { avatar: "", display_name: "Rig User" },
        actions: spy.actions,
      });
      cb({
        type: LoginQRCallbackEventType.GotLoginInfo,
        data: {
          imei: "imei-scan",
          cookie: [{ key: "zpsid", value: "y" }],
          userAgent: "UA-scan",
        },
        actions: null,
      });
      return fakeApi;
    },
  });
  await manager.start();
  assert.equal(state.status, "connected");
  assert.equal(state.qrAvailable(), false);
  assert.equal(state.qrPng, null);
  assert.equal(state.selfProfile.displayName, "Rig User");
  const saved = JSON.parse(fs.readFileSync(config.credentialsPath, "utf8"));
  assert.equal(saved.imei, "imei-scan");
  await manager.stop();
});

test("a rejected loginQR flow schedules a relogin instead of dying", async () => {
  const { state, manager } = makeManager();
  manager.zaloFactory = () => ({
    loginQR: async () => {
      throw new Error("Cannot get scan result");
    },
    login: async () => {
      throw new Error("credentials path must not run without a file");
    },
  });
  await manager.start();
  assert.equal(state.status, "error");
  assert.match(state.error, /login failed: Cannot get scan result/);
  // Recovery is armed on the backoff ladder (first rung 15s).
  assert.ok(manager.reloginTimer, "expected a scheduled relogin");
  assert.equal(manager.reloginGuard, true);
  await manager.stop();
  assert.equal(manager.reloginTimer, null);
});
