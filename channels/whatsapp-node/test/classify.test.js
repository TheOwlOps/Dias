// Close-reason classifier tests — the spike's cases, ported with
// the classifier (spike/test/classify.test.js).

import { test } from "node:test";
import assert from "node:assert/strict";
import { DisconnectReason } from "@whiskeysockets/baileys";

const { classifyClose } = await import("../src/classify.js");

/** Build a Boom-shaped error like Baileys produces on disconnect. */
const boomLike = (statusCode) => {
  const err = new Error(`synthetic disconnect ${statusCode}`);
  err.output = { statusCode };
  err.isBoom = true;
  return err;
};

test("401 loggedOut → logged_out verdict, state considered dead", () => {
  const c = classifyClose(boomLike(DisconnectReason.loggedOut));
  assert.equal(DisconnectReason.loggedOut, 401);
  assert.equal(c.verdict, "logged_out");
  assert.equal(c.statusCode, 401);
  assert.equal(c.reasonName, "loggedOut");
  assert.equal(c.stateDead, true);
});

test("515 restartRequired → restart verdict, state kept", () => {
  const c = classifyClose(boomLike(DisconnectReason.restartRequired));
  assert.equal(DisconnectReason.restartRequired, 515);
  assert.equal(c.verdict, "restart");
  assert.equal(c.stateDead, false);
});

test("408 timedOut → reconnect verdict", () => {
  const c = classifyClose(boomLike(DisconnectReason.timedOut));
  assert.equal(c.verdict, "reconnect");
  assert.equal(c.statusCode, 408);
  assert.equal(c.stateDead, false);
});

test("428 connectionClosed → reconnect verdict", () => {
  const c = classifyClose(boomLike(DisconnectReason.connectionClosed));
  assert.equal(c.verdict, "reconnect");
  assert.equal(c.statusCode, 428);
  assert.equal(c.stateDead, false);
});

test("error without a status code → reconnect (transient assumption)", () => {
  const c = classifyClose(new Error("socket hang up"));
  assert.equal(c.verdict, "reconnect");
  assert.equal(c.statusCode, undefined);
  assert.equal(c.stateDead, false);
});

test("500 badSession is NOT classified logged_out (only 401 kills state)", () => {
  const c = classifyClose(boomLike(DisconnectReason.badSession));
  assert.notEqual(c.verdict, "logged_out");
  assert.equal(c.stateDead, false);
});
