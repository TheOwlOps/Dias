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

process.env.DIAS_HOME = fs.mkdtempSync(path.join(os.tmpdir(), "dias-zalo-mock-"));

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

test("change-group-owner passes (memberId, groupId) in zca-js order", async () => {
  let got = null;
  const actions = makeActions({
    changeGroupOwner: async (...args) => { got = args; return {}; },
  });
  await actions.get("change-group-owner").run({ userId: "111", groupId: "222" });
  assert.deepEqual(got, ["111", "222"]);
});

test("update-profile sends the nested { profile: { name, dob, gender } } payload", async () => {
  let got = null;
  const actions = makeActions({
    updateProfile: async (payload) => { got = payload; return ""; },
  });
  await actions.get("update-profile").run({ name: "Dias", dob: "1990-01-02", gender: 1 });
  assert.deepEqual(got, { profile: { name: "Dias", dob: "1990-01-02", gender: 1 } });
});

test("send-bank-card sends { binBank, numAccBank, nameAccBank } plus thread/type", async () => {
  let got = null;
  const actions = makeActions({
    sendBankCard: async (...args) => { got = args; return ""; },
  });
  // Legacy Dias-side names (code/number/name) must still be accepted.
  await actions.get("send-bank-card").run({
    threadId: "123", thread_type: "user",
    code: "970422", number: "0123456789", name: "NGUYEN VAN A",
  });
  assert.deepEqual(got[0], {
    binBank: "970422",
    numAccBank: "0123456789",
    nameAccBank: "NGUYEN VAN A",
  });
  assert.equal(got[1], "123");
  assert.equal(got[2], 0); // ThreadType.User
});

test("update-setting passes two scalar args (type, value)", async () => {
  let got = null;
  const actions = makeActions({
    updateSettings: async (...args) => { got = args; return ""; },
  });
  await actions.get("update-setting").run({ settingKey: "view_birthday", settingValue: 1 });
  assert.deepEqual(got, ["view_birthday", 1]);
});

test("create-catalog passes a plain string name and rejects an empty one", async () => {
  let got = null;
  const actions = makeActions({
    createCatalog: async (name) => { got = name; return {}; },
  });
  await actions.get("create-catalog").run({ name: "Gadgets" });
  assert.equal(typeof got, "string");
  assert.equal(got, "Gadgets");
  await assert.rejects(
    actions.get("create-catalog").run({}),
    (e) => {
      assert.ok(e instanceof HttpError);
      assert.equal(e.status, 400);
      return true;
    },
  );
});

test("create-auto-reply sends content + uids (no message/memberIds keys)", async () => {
  let got = null;
  const actions = makeActions({
    createAutoReply: async (payload) => { got = payload; return {}; },
  });
  await actions.get("create-auto-reply").run({
    message: "Away", memberIds: ["1", "2"], startTime: 10, endTime: 20, scope: 1,
  });
  assert.deepEqual(got, {
    content: "Away",
    startTime: 10,
    endTime: 20,
    scope: 1,
    isEnable: true,
    uids: ["1", "2"],
  });
  assert.equal("message" in got, false);
  assert.equal("memberIds" in got, false);
});

test("update-auto-reply sends a numeric id with content + uids", async () => {
  let got = null;
  const actions = makeActions({
    updateAutoReply: async (payload) => { got = payload; return {}; },
  });
  await actions.get("update-auto-reply").run({
    replyId: "7", content: "Back soon", uids: ["9"],
  });
  assert.equal(typeof got.id, "number");
  assert.equal(got.id, 7);
  assert.equal(got.content, "Back soon");
  assert.deepEqual(got.uids, ["9"]);
  assert.equal("message" in got, false);
  assert.equal("memberIds" in got, false);
});

test("add-quick-message sends { keyword, title }", async () => {
  let got = null;
  const actions = makeActions({
    addQuickMessage: async (payload) => { got = payload; return {}; },
  });
  await actions.get("add-quick-message").run({ keyword: "hi", message: "Hello there" });
  assert.deepEqual(got, { keyword: "hi", title: "Hello there" });
});

test("update-quick-message calls with (payload, numericItemId) as two args", async () => {
  let got = null;
  const actions = makeActions({
    updateQuickMessage: async (...args) => { got = args; return {}; },
  });
  await actions.get("update-quick-message").run({ itemId: "42", keyword: "hi", title: "Hey" });
  assert.equal(got.length, 2);
  assert.deepEqual(got[0], { keyword: "hi", title: "Hey" });
  assert.equal(typeof got[1], "number");
  assert.equal(got[1], 42);
});

// Raw file confinement (dispatcher-level, mock api): file-taking raw
// methods must resolve paths through safePath ($DIAS_HOME) before
// dispatch — an outside path is a 400 and the api is never called.
test("raw uploadAttachment rejects a path outside $DIAS_HOME and never calls the api", async () => {
  let called = false;
  const actions = makeActions({
    uploadAttachment: async () => { called = true; return []; },
  });
  await assert.rejects(
    actions.get("raw").run({ method: "uploadAttachment", args: [["/etc/passwd"]] }),
    (e) => {
      assert.ok(e instanceof HttpError);
      assert.equal(e.status, 400);
      assert.match(e.message, /outside \$DIAS_HOME/);
      return true;
    },
  );
  assert.equal(called, false);
});

test("raw uploadAttachment confines a real file inside $DIAS_HOME to its resolved path", async () => {
  const file = path.join(process.env.DIAS_HOME, "upload.txt");
  fs.writeFileSync(file, "hello");
  let got = null;
  const actions = makeActions({
    uploadAttachment: async (...args) => { got = args; return [{ fileUrl: "x" }]; },
  });
  await actions.get("raw").run({ method: "uploadAttachment", args: [[file]] });
  assert.deepEqual(got[0], [path.resolve(file)]);
});

test("raw sendMessage rejects attachments outside $DIAS_HOME and never calls the api", async () => {
  let called = false;
  const actions = makeActions({
    sendMessage: async () => { called = true; return {}; },
  });
  await assert.rejects(
    actions.get("raw").run({
      method: "sendMessage",
      args: [{ msg: "hi", attachments: ["/etc/passwd"] }, "123", 0],
    }),
    (e) => {
      assert.ok(e instanceof HttpError);
      assert.equal(e.status, 400);
      return true;
    },
  );
  assert.equal(called, false);
});

test("raw changeAccountAvatar rejects a path outside $DIAS_HOME and never calls the api", async () => {
  let called = false;
  const actions = makeActions({
    changeAccountAvatar: async () => { called = true; return ""; },
  });
  await assert.rejects(
    actions.get("raw").run({ method: "changeAccountAvatar", args: ["/etc/passwd"] }),
    (e) => {
      assert.ok(e instanceof HttpError);
      assert.equal(e.status, 400);
      return true;
    },
  );
  assert.equal(called, false);
});

// Round-2 confinement: zca-js accepts AttachmentSource scalars
// (wrapping them into arrays internally), so scalar forms and the
// other file-taking methods must be confined too — not just arrays.
async function assertRawConfined(actions, params) {
  await assert.rejects(actions.get("raw").run(params), (e) => {
    assert.ok(e instanceof HttpError);
    assert.equal(e.status, 400);
    assert.match(e.message, /outside \$DIAS_HOME/);
    return true;
  });
}

test("raw uploadAttachment SCALAR string outside $DIAS_HOME is rejected, mock not called", async () => {
  let called = false;
  const actions = makeActions({
    uploadAttachment: async () => { called = true; return []; },
  });
  await assertRawConfined(actions, {
    method: "uploadAttachment",
    args: ["/etc/passwd", "123", 0],
  });
  assert.equal(called, false);
});

test("raw uploadAttachment SCALAR string inside $DIAS_HOME reaches the mock resolved", async () => {
  const file = path.join(process.env.DIAS_HOME, "scalar.txt");
  fs.writeFileSync(file, "hello");
  let got = null;
  const actions = makeActions({
    uploadAttachment: async (...args) => { got = args; return [{ fileUrl: "x" }]; },
  });
  await actions.get("raw").run({
    method: "uploadAttachment",
    args: [file, "123", 0],
  });
  assert.equal(got[0], path.resolve(file));
  assert.equal(got[1], "123");
});

test("raw sendMessage SCALAR attachments string outside $DIAS_HOME is rejected", async () => {
  let called = false;
  const actions = makeActions({
    sendMessage: async () => { called = true; return {}; },
  });
  await assertRawConfined(actions, {
    method: "sendMessage",
    args: [{ msg: "hi", attachments: "/etc/passwd" }, "123", 0],
  });
  assert.equal(called, false);
});

test("raw changeGroupAvatar outside $DIAS_HOME is rejected, mock not called", async () => {
  let called = false;
  const actions = makeActions({
    changeGroupAvatar: async () => { called = true; return ""; },
  });
  await assertRawConfined(actions, {
    method: "changeGroupAvatar",
    args: ["/etc/passwd", "123"],
  });
  assert.equal(called, false);
});

test("raw uploadProductPhoto with file outside $DIAS_HOME is rejected, mock not called", async () => {
  let called = false;
  const actions = makeActions({
    uploadProductPhoto: async () => { called = true; return {}; },
  });
  await assertRawConfined(actions, {
    method: "uploadProductPhoto",
    args: [{ file: "/etc/passwd" }],
  });
  assert.equal(called, false);
});

test("raw createGroup with avatarSource outside $DIAS_HOME is rejected, mock not called", async () => {
  let called = false;
  const actions = makeActions({
    createGroup: async () => { called = true; return {}; },
  });
  await assertRawConfined(actions, {
    method: "createGroup",
    args: [{ name: "g", members: [], avatarSource: "/etc/passwd" }],
  });
  assert.equal(called, false);
});

test("raw addQuickMessage with media outside $DIAS_HOME is rejected, mock not called", async () => {
  let called = false;
  const actions = makeActions({
    addQuickMessage: async () => { called = true; return {}; },
  });
  await assertRawConfined(actions, {
    method: "addQuickMessage",
    args: [{ keyword: "k", title: "t", media: "/etc/passwd" }],
  });
  assert.equal(called, false);
});

test("raw createProductCatalog with files outside $DIAS_HOME is rejected, mock not called", async () => {
  let called = false;
  const actions = makeActions({
    createProductCatalog: async () => { called = true; return {}; },
  });
  await assertRawConfined(actions, {
    method: "createProductCatalog",
    args: [{ catalogId: "1", files: ["/etc/passwd"] }],
  });
  assert.equal(called, false);
});

test("auto-reply accepts uids as a single string (normalised to a one-element array)", async () => {
  let created = null;
  let updated = null;
  const actions = makeActions({
    createAutoReply: async (payload) => { created = payload; return {}; },
    updateAutoReply: async (payload) => { updated = payload; return {}; },
  });
  await actions.get("create-auto-reply").run({ message: "Away", uids: "12345" });
  assert.deepEqual(created.uids, ["12345"]);
  await actions.get("update-auto-reply").run({ replyId: 3, content: "Back", memberIds: "6789" });
  assert.deepEqual(updated.uids, ["6789"]);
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
