// Dispatcher tests with a mock zca-js API injected through the
// action context — verifies Wave 2 behaviour without a Zalo account:
// reaction enum routing, dedicated friend-status API, the 410
// mapping for dead endpoints, single-call group invites, per-thread
// send ordering, and Zalo error-code preservation.

import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { Reactions } from "zca-js";

process.env.BOOM_HOME = fs.mkdtempSync(path.join(os.tmpdir(), "boom-zalo-mock-"));

const { loadConfig } = await import("../src/util.js");
const { BridgeState } = await import("../src/state.js");
const { createActions, HttpError } = await import("../src/actions.js");

function makeActions(mockApi) {
  const config = loadConfig();
  const state = new BridgeState(config);
  const zalo = { stop: async () => {}, start: async () => {} };
  return createActions({ config, state, zalo, getApi: () => mockApi });
}

const zaloError = (message, code) => Object.assign(new Error(message), { code });

test("add-reaction sends the SHIT enum for 💩 (not HEART)", async () => {
  let gotIcon = null;
  const actions = makeActions({
    addReaction: async (icon) => { gotIcon = icon; return {}; },
  });
  await actions.get("add-reaction").run({
    msgId: "10", cliMsgId: "11", threadId: "123", thread_type: "user", icon: "💩",
  });
  assert.equal(gotIcon, Reactions.SHIT);
  assert.notEqual(gotIcon, Reactions.HEART);
});

test("check-friend-status uses the dedicated getFriendRequestStatus", async () => {
  let gotId = null;
  const actions = makeActions({
    getFriendRequestStatus: async (friendId) => {
      gotId = friendId;
      return { is_friend: 1, is_requesting: 0 };
    },
    getUserInfo: async () => { throw new Error("must not be used"); },
  });
  const r = await actions.get("check-friend-status").run({ userId: "777" });
  assert.equal(gotId, "777");
  assert.equal(r.is_friend, 1);
});

test("legacy endpoint maps a Zalo API error to 410 with the code preserved", async () => {
  const actions = makeActions({
    getFriendOnlines: async () => { throw zaloError("endpoint not found", 218); },
  });
  await assert.rejects(
    actions.get("get-online-friends").run({}),
    (e) => {
      assert.ok(e instanceof HttpError);
      assert.equal(e.status, 410);
      assert.equal(e.code, 218);
      assert.match(e.message, /endpoint not found/);
      return true;
    },
  );
});

test("legacy endpoint returns real data when Zalo answers", async () => {
  const actions = makeActions({
    getCloseFriends: async () => [{ userId: "1" }],
  });
  const r = await actions.get("get-close-friends").run({});
  assert.deepEqual(r, [{ userId: "1" }]);
});

test("invite-to-groups makes ONE inviteUserToGroups call", async () => {
  const calls = [];
  const actions = makeActions({
    inviteUserToGroups: async (userId, groupIds) => {
      calls.push([userId, groupIds]);
      return { grid_message_map: {} };
    },
    addUserToGroup: async () => { throw new Error("must not be used when invite exists"); },
  });
  await actions.get("invite-to-groups").run({ userId: "42", groupIds: ["100", "200"] });
  assert.equal(calls.length, 1);
  assert.deepEqual(calls[0], ["42", ["100", "200"]]);
});

test("sends to one thread stay in submission order through the queue", async () => {
  const sent = [];
  const actions = makeActions({
    sendMessage: async (content) => {
      // First message is artificially slower; the queue must still
      // deliver second after first for the same thread.
      if (content.msg === "first") await new Promise((r) => setTimeout(r, 40));
      sent.push(content.msg);
      return { message: { msgId: 1 }, attachment: [] };
    },
  });
  const p1 = actions.get("send").run({ threadId: "123", thread_type: "user", message: "first" });
  const p2 = actions.get("send").run({ threadId: "123", thread_type: "user", message: "second" });
  await Promise.all([p1, p2]);
  assert.deepEqual(sent, ["first", "second"]);
});

test("Zalo error codes survive the dispatcher (no flattening to a bare 502)", async () => {
  const actions = makeActions({
    getAllFriends: async () => { throw zaloError("session expired", 999); },
  });
  await assert.rejects(
    actions.get("friends").run({}),
    (e) => {
      assert.ok(e instanceof HttpError);
      assert.equal(e.status, 502);
      assert.equal(e.code, 999);
      return true;
    },
  );
});

test("catalogue: get-friend-requests is gone, sent-requests actions exist", async () => {
  const actions = makeActions({});
  assert.equal(actions.has("get-friend-requests"), false);
  assert.equal(actions.has("get-sent-requests"), true);
  assert.equal(actions.has("get-sent-friend-requests"), true);
  for (const name of [
    "send-seen-event", "send-delivered-event", "keep-alive",
    "get-bank-list", "get-bank-accounts", "create-bank-account",
    "update-bank-account", "delete-bank-account", "get-device-list",
    "get-avatar-url", "scan-url", "get-group-invite-box",
    "update-labels", "get-stickers", "get-sticker-category-detail",
  ]) {
    assert.ok(actions.has(name), `missing new action ${name}`);
  }
});
