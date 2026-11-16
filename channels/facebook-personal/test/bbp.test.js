// BBP v1 contract tests for the Facebook Personal bridge — no
// Facebook account needed. Two layers:
//
//   1. In-process: startBbpServer (dist/bbp.js) on an ephemeral
//      port with a fake FbApi injected through
//      session.setApiForTest — the same seam tools-fake.test.js
//      uses — driving event mapping through the REAL session
//      ingest path (session.ingestEvent -> session tap -> BBP ring
//      buffer) and actions through the REAL fb_* tool layer.
//      Includes the cursor-independence proof: the BBP ring/cursor
//      and the MCP inbox (fb_poll_messages / drainInbox) neither
//      advance nor starve each other.
//
//   2. Subprocess: dist/server.js spawned exactly like Boom spawns
//      it (stdio MCP) — verifies the bootstrap starts the BBP
//      listener in the SAME process, writes bbp-endpoint.json
//      (0600), keeps stdout purely JSON-RPC, and answers MCP and
//      BBP side by side with no session file present.

"use strict";

const { test, before, after } = require("node:test");
const assert = require("node:assert");
const http = require("node:http");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const crypto = require("node:crypto");
const { spawn } = require("node:child_process");

const HOME = fs.mkdtempSync(path.join(os.tmpdir(), "fb-bbp-"));
const APPSTATE = path.join(HOME, "appstate.json");
process.env.BOOM_HOME = HOME;
process.env.FB_APPSTATE_PATH = APPSTATE;

const session = require("../dist/session.js");
const { TOOLS } = require("../dist/tools.js");
const {
  startBbpServer,
  BBP_CAPABILITIES,
  BBP_ACTIONS,
  BBP_EVENTS,
  CAPABILITIES_HASH,
} = require("../dist/bbp.js");

const tool = (name) => TOOLS.find((x) => x.name === name);

// -- fake FbApi (tools-fake pattern) ------------------------------------

function makeFakeApi() {
  const calls = [];
  const api = {
    calls,
    getCurrentUserID: () => "999000",
    userID: "999000",
    ctx: { mqttClient: { connected: true } },
    setOptions() {},
    getAppState: () => [{ key: "c_user", value: "999000" }],
    listenMqtt: () => ({ stop() {} }),
    getUserInfo: async (id) => ({
      [id]: {
        name: "Peer Name",
        profileUrl: "https://fb/peer",
        profilePicUrl: "https://pic/peer.jpg",
        gender: "female",
        isFriend: true,
        type: "user",
      },
    }),
    getThreadList: async () => [],
    getThreadInfo: async (id) => {
      const group = String(id).startsWith("g-");
      return {
        threadID: id,
        name: group ? "Group " + id : "Peer " + id,
        isGroup: group,
        participantIDs: group ? ["111", "222", "999000"] : ["111", "999000"],
        nicknames: {},
        adminIDs: ["111"],
        emoji: "👍",
        color: "",
        approvalMode: false,
        messageCount: 3,
      };
    },
    getThreadHistory: async () => [
      {
        type: "message",
        messageID: "h-1",
        senderID: "111",
        body: "old hello",
        timestamp: 1700000000000,
        attachments: [],
      },
      {
        type: "message_reply",
        messageID: "h-2",
        senderID: "222",
        body: "old reply",
        timestamp: 1700000060000,
        attachments: [],
        messageReply: { messageID: "h-1", senderID: "111", body: "old hello" },
      },
      {
        type: "event",
        messageID: "h-3",
        senderID: "111",
        timestamp: 1700000120000,
        logMessageType: "log:thread-name",
        snippet: "renamed",
      },
    ],
    sendMessage: async (msg, threadID, replyTo) => {
      calls.push({ m: "sendMessage", msg, threadID, replyTo });
      return { messageID: "mid-new", threadID };
    },
    setMessageReaction: async (reaction, messageID) => {
      calls.push({ m: "setMessageReaction", reaction, messageID });
    },
    unsendMessage: async (messageID) => {
      calls.push({ m: "unsendMessage", messageID });
    },
    gcmember: async () => ({ type: "success" }),
    gcname: async () => {},
    nickname: async () => {},
    friend: { list: async () => [], requests: async () => [] },
    pinMessage: async () => ({}),
    theme: async () => [],
    emoji: async () => {},
    gcrule: async () => ({ type: "gc_rule_update" }),
    sendTypingIndicator: async (typing, threadID) => {
      calls.push({ m: "typing", typing, threadID });
    },
    markAsRead: async () => null,
    markAsSeen: async () => {},
    stickers: { search: async () => [] },
    editMessage: (text, messageID) => {
      calls.push({ m: "editMessage", text, messageID });
    },
    shareContact: () => {},
    resolvePhotoUrl: async (id) => "https://photo/" + id,
    logout: async () => {
      calls.push({ m: "logout" });
    },
  };
  return api;
}

const fake = makeFakeApi();

// -- HTTP helpers ---------------------------------------------------------

let handle;

before(async () => {
  handle = await startBbpServer({ port: 0 });
});

after(async () => {
  await handle.close();
});

function request(method, pathname, { headers = {}, body } = {}) {
  return new Promise((resolve, reject) => {
    const req = http.request(
      {
        host: "127.0.0.1",
        port: handle.port,
        path: pathname,
        method,
        headers: { Host: `127.0.0.1:${handle.port}`, ...headers },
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
            /* non-JSON — keep raw text */
          }
          resolve({ status: res.statusCode, body: parsed, text, headers: res.headers });
        });
      },
    );
    req.on("error", reject);
    if (body !== undefined) req.write(typeof body === "string" ? body : JSON.stringify(body));
    req.end();
  });
}

const auth = () => ({ "X-Bridge-Token": handle.bridgeToken });
const authJson = () => ({
  "Content-Type": "application/json",
  "X-Bridge-Token": handle.bridgeToken,
});

const ADDR_DM = {
  channel_id: "facebook-personal",
  account_id: "default",
  conversation_id: "u-111",
  conversation_kind: "direct",
};
const ADDR_GROUP = { ...ADDR_DM, conversation_id: "g-1", conversation_kind: "group" };

async function postAction(payload) {
  const r = await request("POST", "/bbp/v1/actions", {
    headers: authJson(),
    body: payload,
  });
  assert.equal(r.status, 200);
  return r.body;
}

async function drain(afterCursor) {
  const q = afterCursor ? `?after=${encodeURIComponent(afterCursor)}` : "";
  const r = await request("GET", `/bbp/v1/events/drain${q}`, { headers: auth() });
  assert.equal(r.status, 200);
  assert.ok(Array.isArray(r.body));
  return r.body;
}

async function ingestAndFlush(event) {
  session.ingestEvent(event);
  await handle.bbp.whenIdle();
}

// -- hello ----------------------------------------------------------------

test("GET /bbp/v1/hello answers 200 without a token, with no PII (logged out)", async () => {
  const r = await request("GET", "/bbp/v1/hello");
  assert.equal(r.status, 200);
  assert.equal(r.body.bridge_id, "facebook-personal");
  assert.equal(r.body.bridge_version, "0.1.0");
  assert.deepEqual(r.body.protocol_versions, [1]);
  assert.equal(r.body.instance_id, handle.instanceId);
  assert.equal(r.body.manifest_version, 1);
  assert.equal(r.body.login_state, "logged_out"); // no appState, no session
  assert.equal(r.body.capabilities_hash, CAPABILITIES_HASH);
  assert.match(r.body.capabilities_hash, /^[0-9a-f]{64}$/);
  // §3.7: hello carries no account identity, and never the token.
  assert.equal("account" in r.body, false);
  assert.equal("uid" in r.body, false);
  assert.equal("name" in r.body, false);
  assert.ok(!r.text.includes(handle.bridgeToken));
  assert.ok(!r.text.includes("999000"));
});

test("GET /bbp/v1/hello with a hostile Host header is 403", async () => {
  const r = await request("GET", "/bbp/v1/hello", {
    headers: { Host: "evil.example.com" },
  });
  assert.equal(r.status, 403);
});

// -- token gate (401 BEFORE routing) ---------------------------------------

test("BBP drain/events/actions and unknown paths without a token are 401", async () => {
  for (const [method, pathname] of [
    ["GET", "/bbp/v1/events/drain"],
    ["GET", "/bbp/v1/events"],
    ["GET", "/bbp/v1/nope"],
  ]) {
    const r = await request(method, pathname);
    assert.equal(r.status, 401, `${method} ${pathname}`);
  }
  const a = await request("POST", "/bbp/v1/actions", {
    headers: { "Content-Type": "application/json" },
    body: { action_id: "x", action: "account.status" },
  });
  assert.equal(a.status, 401);
});

test("unknown /bbp/v1/* path WITH a token is 404", async () => {
  const r = await request("GET", "/bbp/v1/nope", { headers: auth() });
  assert.equal(r.status, 404);
  assert.equal(r.body.error, "not found");
});

// -- not logged in: quiet + clean retcodes ---------------------------------

test("not logged in: account.status ok/logged_out, sends fail 5001, drain is empty", async () => {
  const status = await postAction({ action_id: "nl-status", action: "account.status" });
  assert.equal(status.status, "ok");
  assert.equal(status.retcode, 0);
  assert.equal(status.echo, "nl-status");
  assert.equal(status.data.login_state, "logged_out");
  assert.equal(status.data.account, null);

  const send = await postAction({
    action_id: "nl-send",
    action: "message.send",
    address: ADDR_DM,
    params: { content: [{ type: "text", text: "hi" }] },
  });
  assert.equal(send.status, "failed");
  assert.equal(send.retcode, 5001);
  assert.equal(send.echo, "nl-send");
  assert.equal(send.data.message, "not_logged_in");

  const react = await postAction({
    action_id: "nl-react",
    action: "message.react",
    address: ADDR_DM,
    params: { message_id: "m-1", emoji: "👍" },
  });
  assert.equal(react.retcode, 5001);

  // Events simply yield nothing — no error spam in the ring buffer.
  assert.deepEqual(await drain(), []);
});

test("missing action_id is failed 1001 with an empty echo", async () => {
  const body = await postAction({ action: "account.status" });
  assert.equal(body.status, "failed");
  assert.equal(body.retcode, 1001);
  assert.equal(body.echo, "");
});

test("account.status recovers after a failed login once the session is fixed (no restart)", async () => {
  // Session file present but unreadable: the login attempt fails
  // and the failure latches — hello reports logged_out.
  fs.writeFileSync(APPSTATE, "{ not json");
  try {
    const s1 = await postAction({ action_id: "rec-1", action: "account.status" });
    assert.equal(s1.data.login_state, "logged_out");
    const h1 = await request("GET", "/bbp/v1/hello");
    assert.equal(h1.body.login_state, "logged_out");

    // The session is repaired out-of-band (fresh cookies, network
    // back). Simulated with an api whose user id is NOT resolvable,
    // so the self-id cache cannot mask the latch: account.status
    // must RETRY the login and report connected — the core's
    // connect() polls this action, and a latched failure would
    // otherwise need a bridge restart to recover.
    session.setApiForTest({
      userID: undefined,
      getCurrentUserID: () => null,
      sendMessage: async () => ({ messageID: "x" }),
      listenMqtt: () => ({ stopListeningAsync: async () => {} }),
    });
    const s2 = await postAction({ action_id: "rec-2", action: "account.status" });
    assert.equal(
      s2.data.login_state,
      "connected",
      "status retried the login after the latched failure",
    );
    // (hello is not asserted here: with an unresolvable user id
    // hello reports "starting" by design — identity, not liveness,
    // is what hello's connected state certifies.)
  } finally {
    // Restore the standard fake for the remaining tests and drop
    // the bogus session file.
    session.setApiForTest(fake);
    fs.rmSync(APPSTATE, { force: true });
  }
});

// -- session injection -------------------------------------------------------

test("account.status after fake login reports connected + the account id", async () => {
  session.setApiForTest(fake);
  const status = await postAction({ action_id: "a-status", action: "account.status" });
  assert.equal(status.status, "ok");
  assert.equal(status.data.login_state, "connected");
  assert.deepEqual(status.data.account, { platform_user_id: "999000" });

  const hello = await request("GET", "/bbp/v1/hello");
  assert.equal(hello.body.login_state, "connected");
  // Still no PII in hello even when connected.
  assert.ok(!hello.text.includes("999000"));
});

// -- event mapping -----------------------------------------------------------

test("message maps to message.created (text + image segments, ms -> RFC3339)", async () => {
  await ingestAndFlush({
    type: "message",
    threadID: "u-111",
    senderID: "111",
    body: "hello bbp",
    messageID: "m-1",
    timestamp: 1700000000000,
    attachments: [{ type: "photo", url: "https://x/p.jpg" }],
    participantIDs: ["111", "999000"],
  });
  const all = await drain();
  const env = all.find((e) => e.message?.message_id === "m-1");
  assert.ok(env, "message.created present");
  assert.equal(env.protocol, "bbp");
  assert.equal(env.version, 1);
  assert.equal(env.type, "event");
  assert.ok(env.event_id.startsWith(`${handle.instanceId}:`));
  assert.equal(env.channel_id, "facebook-personal");
  assert.equal(env.account_id, "default");
  assert.equal(env.kind, "message.created");
  assert.deepEqual(env.address, {
    channel_id: "facebook-personal",
    account_id: "default",
    conversation_id: "u-111",
    conversation_kind: "direct",
  });
  assert.deepEqual(env.actor, { platform_user_id: "111" });
  assert.deepEqual(env.message.content, [
    { type: "text", text: "hello bbp" },
    { type: "image", media: { url: "https://x/p.jpg" }, caption: null },
  ]);
  assert.equal(env.message.ts, "2023-11-14T22:13:20.000Z");
  assert.equal(env.data, undefined, "not a self message: no data.self");
});

test("message_reply maps to message.created with a Reply segment first + reply_to (group)", async () => {
  await ingestAndFlush({
    type: "message_reply",
    threadID: "g-1",
    senderID: "222",
    body: "my reply",
    messageID: "m-2",
    timestamp: 1700000060000,
    attachments: [],
    messageReply: { messageID: "m-1", senderID: "111", body: "original words" },
    participantIDs: ["111", "222", "999000"],
  });
  const all = await drain();
  const env = all.find((e) => e.message?.message_id === "m-2");
  assert.ok(env);
  assert.equal(env.kind, "message.created");
  assert.equal(env.address.conversation_kind, "group");
  assert.deepEqual(env.message.content, [
    { type: "reply", message_id: "m-1", quote: [{ type: "text", text: "original words" }] },
    { type: "text", text: "my reply" },
  ]);
  assert.equal(env.message.reply_to, "m-1");
});

test("own-account messages are marked data.self", async () => {
  await ingestAndFlush({
    type: "message",
    threadID: "u-111",
    senderID: "999000", // the logged-in account (fake getCurrentUserID)
    body: "from my phone",
    messageID: "m-3",
    timestamp: 1700000120000,
    attachments: [],
    participantIDs: ["111", "999000"],
  });
  const all = await drain();
  const env = all.find((e) => e.message?.message_id === "m-3");
  assert.ok(env);
  assert.deepEqual(env.data, { self: true });
});

test("reaction / removal / unsend / typing / read_receipt / thread-log events map to BBP kinds", async () => {
  const beforeCount = (await drain()).length;
  await ingestAndFlush({
    type: "message_reaction",
    threadID: "u-111",
    messageID: "m-1",
    reaction: "❤️",
    senderID: "222",
    userID: "222",
  });
  await ingestAndFlush({
    type: "message_reaction",
    threadID: "u-111",
    messageID: "m-1",
    reaction: "",
    senderID: "222",
    userID: "222",
  });
  await ingestAndFlush({
    type: "message_unsend",
    threadID: "u-111",
    messageID: "m-0",
    senderID: "111",
    timestamp: 1700000200000,
    deletionTimestamp: 1700000200001,
  });
  await ingestAndFlush({ type: "typ", threadID: "u-111", from: "222", isTyping: true });
  await ingestAndFlush({ type: "typ", threadID: "u-111", from: "222", isTyping: false });
  await ingestAndFlush({ type: "read_receipt", threadID: "u-111", reader: "222", time: 1700000300000 });
  await ingestAndFlush({
    type: "event",
    threadID: "g-1",
    messageID: "e-1",
    author: "111",
    logMessageType: "log:thread-name",
    logMessageBody: "Alice renamed the group",
    timestamp: 1700000400000,
  });
  await ingestAndFlush({
    type: "event",
    threadID: "g-1",
    messageID: "e-2",
    author: "111",
    logMessageType: "log:subscribe",
    timestamp: 1700000401000,
  });
  await ingestAndFlush({
    type: "event",
    threadID: "g-1",
    messageID: "e-3",
    author: "222",
    logMessageType: "log:unsubscribe",
    timestamp: 1700000402000,
  });
  await ingestAndFlush({
    type: "event",
    threadID: "g-1",
    messageID: "e-4",
    author: "111",
    logMessageType: "log:thread-color", // no taxonomy peer in v1 -> skipped
    timestamp: 1700000403000,
  });

  const all = await drain();
  const fresh = all.slice(beforeCount);

  const added = fresh.find((e) => e.kind === "reaction.added");
  assert.ok(added);
  assert.equal(added.data.emoji, "❤️");
  assert.equal(added.data.message_id, "m-1");
  assert.equal(added.message.message_id, "m-1");
  assert.deepEqual(added.message.content, []);
  assert.deepEqual(added.actor, { platform_user_id: "222" });

  const removed = fresh.find((e) => e.kind === "reaction.removed");
  assert.ok(removed);
  assert.equal(removed.data.message_id, "m-1");

  const deleted = fresh.find((e) => e.kind === "message.deleted");
  assert.ok(deleted);
  assert.equal(deleted.data.message_id, "m-0");
  assert.equal(deleted.address.conversation_id, "u-111");

  const typings = fresh.filter((e) => e.kind === "typing");
  assert.equal(typings.length, 2);
  assert.deepEqual(typings.map((e) => e.data.active), [true, false]);

  const read = fresh.find((e) => e.kind === "receipt.read");
  assert.ok(read);
  assert.equal(read.data.reader_id, "222");
  assert.deepEqual(read.actor, { platform_user_id: "222" });

  const renamed = fresh.find((e) => e.kind === "conversation.renamed");
  assert.ok(renamed);
  assert.equal(renamed.address.conversation_id, "g-1");
  assert.equal(renamed.address.conversation_kind, "group");

  assert.ok(fresh.some((e) => e.kind === "member.added"));
  assert.ok(fresh.some((e) => e.kind === "member.left"));
  assert.equal(fresh.length, 9, "log:thread-color produced no envelope");
});

// -- cursor independence -----------------------------------------------------

test("BBP cursor and MCP inbox are independent; exactly-once per BBP cursor", async () => {
  // Start from a clean MCP inbox and a known BBP cursor.
  await tool("fb_poll_messages").run({ limit: 200 });
  const backlog = await drain();
  const cursor0 = backlog.length ? backlog[backlog.length - 1].event_id : null;

  session.ingestEvent({
    type: "message",
    threadID: "u-111",
    senderID: "111",
    body: "cursor one",
    messageID: "c-1",
    timestamp: 1700001000000,
    attachments: [],
    participantIDs: ["111", "999000"],
  });
  await handle.bbp.whenIdle();

  // BBP sees c-1 after the cursor…
  const bbpAfter0 = await drain(cursor0);
  assert.equal(bbpAfter0.length, 1);
  assert.equal(bbpAfter0[0].message.message_id, "c-1");
  const c1EventId = bbpAfter0[0].event_id;

  // …and the MCP inbox ALSO sees c-1 (independent visibility), and
  // draining it there must not advance the BBP cursor.
  const poll1 = await tool("fb_poll_messages").run({ limit: 200 });
  assert.deepEqual(poll1.messages.map((m) => m.message_id), ["c-1"]);
  const bbpStill = await drain(cursor0);
  assert.equal(bbpStill.length, 1, "MCP drain did not touch the BBP ring");

  session.ingestEvent({
    type: "message",
    threadID: "u-111",
    senderID: "111",
    body: "cursor two",
    messageID: "c-2",
    timestamp: 1700001060000,
    attachments: [],
    participantIDs: ["111", "999000"],
  });
  await handle.bbp.whenIdle();

  // A BBP consumer advancing to c-1's event_id sees ONLY c-2…
  const bbpAfterC1 = await drain(c1EventId);
  assert.equal(bbpAfterC1.length, 1);
  assert.equal(bbpAfterC1[0].message.message_id, "c-2");
  const c2EventId = bbpAfterC1[0].event_id;
  // …never sees c-2 twice for the same advanced cursor…
  assert.deepEqual(await drain(c2EventId), []);
  // …drain is non-destructive (same cursor, same result)…
  assert.deepEqual(await drain(c1EventId), bbpAfterC1);
  // …and an unknown stale cursor returns the whole buffer (dedupe
  // by event_id is the consumer's job, same as Zalo).
  const stale = await drain(`${handle.instanceId}:999999`);
  assert.ok(stale.some((e) => e.message?.message_id === "c-2"));

  // The MCP inbox independently delivers c-2 exactly once too.
  const poll2 = await tool("fb_poll_messages").run({ limit: 200 });
  assert.deepEqual(poll2.messages.map((m) => m.message_id), ["c-2"]);
  const poll3 = await tool("fb_poll_messages").run({ limit: 200 });
  assert.equal(poll3.messages.length, 0);
  // MCP polling never advanced the BBP cursor.
  assert.deepEqual(await drain(c1EventId), bbpAfterC1);
});

// -- SSE ---------------------------------------------------------------------

test("SSE /bbp/v1/events replays the backlog and then streams live events", async () => {
  const received = await new Promise((resolve, reject) => {
    const req = http.request(
      {
        host: "127.0.0.1",
        port: handle.port,
        path: "/bbp/v1/events",
        method: "GET",
        headers: { Host: `127.0.0.1:${handle.port}`, ...auth() },
      },
      (res) => {
        assert.equal(res.statusCode, 200);
        let buf = "";
        res.on("data", (c) => {
          buf += c.toString("utf8");
          if (buf.includes("live-marker-fb")) {
            req.destroy();
            resolve(buf);
          }
        });
        res.on("error", () => {});
        setTimeout(() => {
          session.ingestEvent({
            type: "message",
            threadID: "u-111",
            senderID: "111",
            body: "live-marker-fb",
            messageID: "m-live",
            timestamp: 1700002000000,
            attachments: [],
            participantIDs: ["111", "999000"],
          });
        }, 50);
        setTimeout(() => reject(new Error("SSE live event never arrived")), 8000);
      },
    );
    req.on("error", () => {});
    req.end();
  });
  assert.ok(received.includes('"kind":"message.created"'));
});

// -- actions: success paths via the fake api ---------------------------------

test("actions: send/react/unreact/typing/edit/delete via the existing tool paths", async () => {
  fake.calls.length = 0;

  const send = await postAction({
    action_id: "s-1",
    action: "message.send",
    address: ADDR_DM,
    params: { content: [{ type: "text", text: "hello bbp" }] },
  });
  assert.equal(send.status, "ok");
  assert.equal(send.echo, "s-1");
  assert.equal(send.data.message_id, "mid-new");
  const sentText = fake.calls.find((c) => c.m === "sendMessage");
  assert.equal(sentText.msg.body, "hello bbp");
  assert.equal(sentText.threadID, "u-111");
  assert.equal(sentText.replyTo, undefined);

  const sendReply = await postAction({
    action_id: "s-2",
    action: "message.send",
    address: ADDR_DM,
    params: {
      content: [
        { type: "reply", message_id: "m-1", quote: [{ type: "text", text: "original" }] },
        { type: "text", text: "replying" },
      ],
    },
  });
  assert.equal(sendReply.status, "ok");
  const sentReply = fake.calls.filter((c) => c.m === "sendMessage").pop();
  assert.equal(sentReply.msg.body, "replying", "quote line is not re-sent as body");
  assert.equal(sentReply.replyTo, "m-1");

  const sendSticker = await postAction({
    action_id: "s-3",
    action: "message.send",
    address: ADDR_DM,
    params: { content: [{ type: "sticker", media: null, native_id: "12345", keyword: null }] },
  });
  assert.equal(sendSticker.status, "ok");
  const sentSticker = fake.calls.filter((c) => c.m === "sendMessage").pop();
  assert.equal(sentSticker.msg.sticker, "12345");
  assert.equal(sentSticker.msg.body, undefined);

  const react = await postAction({
    action_id: "s-4",
    action: "message.react",
    address: ADDR_DM,
    params: { message_id: "m-1", emoji: "🚀" }, // reactions are "any" on FB
  });
  assert.equal(react.status, "ok");
  assert.deepEqual(
    fake.calls.find((c) => c.m === "setMessageReaction"),
    { m: "setMessageReaction", reaction: "🚀", messageID: "m-1" },
  );

  const unreact = await postAction({
    action_id: "s-5",
    action: "message.unreact",
    address: ADDR_DM,
    params: { message_id: "m-1", emoji: "🚀" },
  });
  assert.equal(unreact.status, "ok");
  assert.equal(
    fake.calls.filter((c) => c.m === "setMessageReaction").pop().reaction,
    "",
    "unreact removes via an empty reaction",
  );

  const typingStart = await postAction({
    action_id: "s-6",
    action: "typing.start",
    address: ADDR_DM,
    params: {},
  });
  assert.equal(typingStart.status, "ok");
  const typingStop = await postAction({
    action_id: "s-7",
    action: "typing.stop",
    address: ADDR_DM,
    params: {},
  });
  assert.equal(typingStop.status, "ok");
  assert.deepEqual(
    fake.calls.filter((c) => c.m === "typing").map((c) => c.typing),
    [true, false],
  );

  const edit = await postAction({
    action_id: "s-8",
    action: "message.edit",
    address: ADDR_DM,
    params: { message_id: "m-1", content: [{ type: "text", text: "edited" }] },
  });
  assert.equal(edit.status, "ok");
  assert.deepEqual(edit.data, { sent: true, confirmed: false });

  const del = await postAction({
    action_id: "s-9",
    action: "message.delete",
    address: ADDR_DM,
    params: { message_id: "m-1", for_everyone: true },
  });
  assert.equal(del.status, "ok");
  assert.ok(fake.calls.some((c) => c.m === "unsendMessage" && c.messageID === "m-1"));
});

test("actions: conversation.get / members / user.get / history.list shapes", async () => {
  const group = await postAction({
    action_id: "c-1",
    action: "conversation.get",
    address: ADDR_GROUP,
    params: {},
  });
  assert.equal(group.status, "ok");
  assert.deepEqual(group.data, { title: "Group g-1", kind: "group", member_count: 3 });

  const direct = await postAction({
    action_id: "c-2",
    action: "conversation.get",
    address: ADDR_DM,
    params: {},
  });
  assert.deepEqual(direct.data, { title: "Peer u-111", kind: "direct", member_count: 2 });

  const members = await postAction({
    action_id: "c-3",
    action: "conversation.members",
    address: ADDR_GROUP,
    params: {},
  });
  assert.equal(members.status, "ok");
  assert.deepEqual(members.data.members, [
    { platform_user_id: "111" },
    { platform_user_id: "222" },
    { platform_user_id: "999000" },
  ]);

  const membersDm = await postAction({
    action_id: "c-4",
    action: "conversation.members",
    address: ADDR_DM,
    params: {},
  });
  assert.equal(membersDm.status, "unsupported");
  assert.equal(membersDm.retcode, 4001);

  const user = await postAction({
    action_id: "c-5",
    action: "user.get",
    params: { platform_user_id: "111" },
  });
  assert.equal(user.status, "ok");
  assert.deepEqual(user.data, {
    platform_user_id: "111",
    display_name: "Peer Name",
    avatar_url: "https://pic/peer.jpg",
  });

  const history = await postAction({
    action_id: "c-6",
    action: "history.list",
    address: ADDR_GROUP,
    params: { limit: 20 },
  });
  assert.equal(history.status, "ok");
  assert.equal(history.data.messages.length, 2, "event rows are skipped");
  assert.equal(history.data.messages[0].message_id, "h-1");
  assert.deepEqual(history.data.messages[0].content, [{ type: "text", text: "old hello" }]);
  assert.equal(history.data.messages[1].reply_to, "h-1");
  assert.deepEqual(history.data.messages[1].content[0], {
    type: "reply",
    message_id: "h-1",
    quote: [{ type: "text", text: "old hello" }],
  });
});

test("actions: validation 3002, unknown + excluded actions unsupported 4001", async () => {
  const noConv = await postAction({
    action_id: "v-1",
    action: "message.send",
    params: { content: [{ type: "text", text: "x" }] },
  });
  assert.equal(noConv.status, "failed");
  assert.equal(noConv.retcode, 3002);

  const noEmoji = await postAction({
    action_id: "v-2",
    action: "message.react",
    address: ADDR_DM,
    params: { message_id: "m-1" },
  });
  assert.equal(noEmoji.retcode, 3002);

  const emptySend = await postAction({
    action_id: "v-3",
    action: "message.send",
    address: ADDR_DM,
    params: { content: [] },
  });
  assert.equal(emptySend.retcode, 3002);

  for (const action of ["nope.nope", "story.create", "friend.accept", "friend.suggest", "comment.create", "follow"]) {
    const body = await postAction({
      action_id: `v-${action}`,
      action,
      address: ADDR_DM,
      params: {},
    });
    assert.equal(body.status, "unsupported", action);
    assert.equal(body.retcode, 4001, action);
    assert.equal(body.echo, `v-${action}`, action);
    assert.equal("data" in body, false, "unsupported carries no data (serde skips null)");
  }
});

// -- endpoint file -------------------------------------------------------------

test("bbp-endpoint.json exists with mode 0600 and matching port/instance/token", () => {
  const file = path.join(HOME, "bbp-endpoint.json");
  const stat = fs.statSync(file);
  assert.equal(stat.mode & 0o777, 0o600);
  const parsed = JSON.parse(fs.readFileSync(file, "utf8"));
  assert.equal(parsed.port, handle.port);
  assert.equal(parsed.instance_id, handle.instanceId);
  assert.equal(parsed.token, handle.bridgeToken);
});

test("endpoint file lifecycle: a dead instance's file is stale, a restart overwrites it with the live instance", async () => {
  // Separate state dir so the main handle's endpoint file (asserted
  // above) is untouched. Mirrors the core supervisor's adoption
  // contract: the file is a CLAIM, hello is the PROOF — the file is
  // never deleted on shutdown, so after a crash it still names the
  // dead instance until a new instance boots and overwrites it.
  const dir2 = fs.mkdtempSync(path.join(os.tmpdir(), "fb-bbp-ep-"));
  const prevAppState = process.env.FB_APPSTATE_PATH;
  process.env.FB_APPSTATE_PATH = path.join(dir2, "appstate.json");
  const epFile = path.join(dir2, "bbp-endpoint.json");
  const helloAt = (port) =>
    new Promise((resolve, reject) => {
      const req = http.get(
        { host: "127.0.0.1", port, path: "/bbp/v1/hello" },
        (res) => {
          let raw = "";
          res.on("data", (c) => (raw += c));
          res.on("end", () => resolve(JSON.parse(raw)));
        },
      );
      req.on("error", reject);
    });
  try {
    const a = await startBbpServer({ port: 0 });
    const fileA = JSON.parse(fs.readFileSync(epFile, "utf8"));
    assert.equal(fileA.instance_id, a.instanceId);
    assert.equal((await helloAt(a.port)).instance_id, a.instanceId);

    // Instance A dies WITHOUT deleting the file (crash-shaped
    // shutdown; close() intentionally leaves the file in place).
    await a.close();
    const stale = JSON.parse(fs.readFileSync(epFile, "utf8"));
    assert.equal(stale.instance_id, a.instanceId, "file survives shutdown");
    await assert.rejects(
      helloAt(a.port),
      "the dead instance's port refuses — the stale file is not liveness",
    );

    // A new instance boots in the same state dir: the file now
    // names the LIVE instance, and hello agrees with it — which is
    // exactly the pair the supervisor's adoption check compares.
    const b = await startBbpServer({ port: 0 });
    try {
      const fileB = JSON.parse(fs.readFileSync(epFile, "utf8"));
      assert.notEqual(fileB.instance_id, a.instanceId);
      assert.equal(fileB.instance_id, b.instanceId);
      assert.equal(fileB.token, b.bridgeToken);
      assert.equal((await helloAt(b.port)).instance_id, fileB.instance_id);
    } finally {
      await b.close();
    }
  } finally {
    process.env.FB_APPSTATE_PATH = prevAppState;
    // startBbpServer re-registers the session taps on the newest
    // surface; hand them back to the main handle so the remaining
    // ingest-driven tests keep feeding its ring buffer.
    handle.bbp.registerTaps();
  }
});

// -- bridge.json drift guard ---------------------------------------------------

test("bridge.json capabilities deep-equal the in-code constant (+ manifest shape)", () => {
  const manifest = JSON.parse(
    fs.readFileSync(path.join(__dirname, "..", "bridge.json"), "utf8"),
  );
  assert.equal(manifest.manifest_version, 1);
  assert.equal(manifest.id, "facebook-personal");
  assert.equal(manifest.version, "0.1.0");
  assert.deepEqual(manifest.protocol_versions, [1]);
  assert.equal(manifest.world, "personal");
  assert.equal(manifest.unofficial, true);
  assert.equal(manifest.state_dir, "facebook_personal");
  assert.deepEqual(manifest.capabilities, JSON.parse(JSON.stringify(BBP_CAPABILITIES)));
  assert.equal(
    crypto.createHash("sha256").update(JSON.stringify(BBP_CAPABILITIES)).digest("hex"),
    CAPABILITIES_HASH,
  );
  assert.deepEqual(manifest.actions, BBP_ACTIONS);
  assert.deepEqual(manifest.events, BBP_EVENTS);
  assert.deepEqual(manifest.login_flows, [
    {
      id: "external_instructions",
      label_i18n: "loginFlow.externalTitle",
      steps: ["external_instructions:import_cookies", "verify"],
    },
  ]);
});

test("bridge.json deep-equals the core builtin manifest on EVERY field", () => {
  // The expected value is builtin_facebook_personal() from
  // braining/boom-core/src/server/channels/model.rs (core @b47a1c9),
  // transcribed field by field. Rust serializes Option::None as an
  // ABSENT key (skip_serializing_if) — so runtime has no `entry`,
  // transport has no `default_port`, and there is no top-level
  // `pacing` key. The core drift guard compares capabilities; this
  // test pins the rest (actions/events/login_flows/transport/
  // runtime/secrets/config_schema) to the same values.
  const manifest = JSON.parse(
    fs.readFileSync(path.join(__dirname, "..", "bridge.json"), "utf8"),
  );
  const expected = {
    manifest_version: 1,
    id: "facebook-personal",
    display_name: "Facebook Personal",
    kind: "bridge",
    version: "0.1.0",
    protocol_versions: [1],
    world: "personal",
    unofficial: true,
    runtime: { kind: "sea-binary", asset: "facebook-personal-bridge" },
    transport: { type: "http", bind: "127.0.0.1" },
    state_dir: "facebook_personal",
    config_schema: { type: "object", properties: {} },
    secrets: [{ key: "bridge_token", storage: "per-boot", required: true }],
    capabilities: JSON.parse(JSON.stringify(BBP_CAPABILITIES)),
    login_flows: [
      {
        id: "external_instructions",
        label_i18n: "loginFlow.externalTitle",
        steps: ["external_instructions:import_cookies", "verify"],
      },
    ],
    actions: [...BBP_ACTIONS],
    events: [...BBP_EVENTS],
  };
  assert.deepEqual(manifest, expected);
  assert.equal("default_port" in manifest.transport, false);
  assert.equal("entry" in manifest.runtime, false);
  assert.equal("pacing" in manifest, false);
});

test("BBP port defaults to 17892; env overrides (0 = ephemeral)", () => {
  const { bbpPort } = require("../dist/config.js");
  const savedA = process.env.BOOM_FACEBOOK_BRIDGE_PORT;
  const savedB = process.env.FB_BBP_PORT;
  try {
    delete process.env.BOOM_FACEBOOK_BRIDGE_PORT;
    delete process.env.FB_BBP_PORT;
    assert.equal(bbpPort(), 17892);
    process.env.BOOM_FACEBOOK_BRIDGE_PORT = "0";
    assert.equal(bbpPort(), 0);
    process.env.BOOM_FACEBOOK_BRIDGE_PORT = "17900";
    assert.equal(bbpPort(), 17900);
    process.env.BOOM_FACEBOOK_BRIDGE_PORT = "not-a-port";
    assert.equal(bbpPort(), 17892, "invalid override falls back to the default");
  } finally {
    if (savedA === undefined) delete process.env.BOOM_FACEBOOK_BRIDGE_PORT;
    else process.env.BOOM_FACEBOOK_BRIDGE_PORT = savedA;
    if (savedB === undefined) delete process.env.FB_BBP_PORT;
    else process.env.FB_BBP_PORT = savedB;
  }
});

// -- churn: ring capacity + cursor-evicted signalling -------------------------

test("login.state_changed is emitted on transitions only (no auth-flap flood)", async () => {
  const beforeLen = (await drain()).length;
  handle.bbp.ingestStatus("connected");
  handle.bbp.ingestStatus("connected");
  handle.bbp.ingestStatus("connected");
  handle.bbp.ingestStatus("logged_out");
  handle.bbp.ingestStatus("logged_out");
  const all = await drain();
  assert.equal(all.length, beforeLen + 2);
  const states = all.slice(beforeLen).map((e) => e.data.state);
  assert.deepEqual(states, ["connected", "logged_out"]);
});

test("churn: ring holds exactly 2000, evicted cursor is signalled via header, valid cursor is not", async () => {
  const ingestMsg = (n) =>
    session.ingestEvent({
      type: "message",
      threadID: "u-111",
      senderID: "111",
      body: `churn ${n}`,
      messageID: `churn-${n}`,
      timestamp: 1700010000000 + n * 1000,
      attachments: [],
      participantIDs: ["111", "999000"],
    });

  // Five early messages; capture a cursor that churn will evict.
  for (let n = 0; n < 5; n++) ingestMsg(n);
  await handle.bbp.whenIdle();
  const early = (await drain()).filter((e) => e.message?.message_id?.startsWith("churn-"));
  assert.equal(early.length, 5);
  const evictedCursor = early[2].event_id;

  // Concentrated churn: 2100 more messages (2105 total > 2000 cap).
  for (let n = 5; n < 2105; n++) ingestMsg(n);
  await handle.bbp.whenIdle();

  const all = await drain();
  assert.equal(all.length, 2000, "ring is capped at exactly 2000");
  assert.equal(new Set(all.map((e) => e.event_id)).size, 2000, "no duplicate event_ids");
  const churn = all.filter((e) => e.message?.message_id?.startsWith("churn-"));
  assert.equal(new Set(churn.map((e) => e.message.message_id)).size, churn.length, "no duplicate messages");
  assert.ok(!all.some((e) => e.event_id === evictedCursor), "early cursor was evicted");

  // Evicted cursor over HTTP: header signal + full surviving buffer.
  const resEvicted = await request(
    "GET",
    `/bbp/v1/events/drain?after=${encodeURIComponent(evictedCursor)}`,
    { headers: auth() },
  );
  assert.equal(resEvicted.status, 200);
  assert.equal(resEvicted.headers["x-bbp-cursor-evicted"], "true");
  assert.equal(resEvicted.headers["x-bbp-buffer-first"], all[0].event_id);
  assert.equal(resEvicted.headers["x-bbp-buffer-last"], all[all.length - 1].event_id);
  assert.equal(resEvicted.body.length, 2000);

  // Valid cursors: no signal, exact tail semantics.
  const last = all[all.length - 1];
  const secondLast = all[all.length - 2];
  const resTail = await request(
    "GET",
    `/bbp/v1/events/drain?after=${encodeURIComponent(secondLast.event_id)}`,
    { headers: auth() },
  );
  assert.equal(resTail.headers["x-bbp-cursor-evicted"], undefined);
  assert.deepEqual(resTail.body.map((e) => e.event_id), [last.event_id]);
  const resEmpty = await request(
    "GET",
    `/bbp/v1/events/drain?after=${encodeURIComponent(last.event_id)}`,
    { headers: auth() },
  );
  assert.equal(resEmpty.headers["x-bbp-cursor-evicted"], undefined);
  assert.deepEqual(resEmpty.body, []);

  // No-cursor drain: never signalled.
  const resAll = await request("GET", "/bbp/v1/events/drain", { headers: auth() });
  assert.equal(resAll.headers["x-bbp-cursor-evicted"], undefined);
  assert.equal(resAll.body.length, 2000);

  // The MCP inbox (cap 200) churned independently: it holds only
  // the newest churn messages, and polling it does not change the
  // BBP ring at all.
  const poll = await tool("fb_poll_messages").run({ limit: 200 });
  assert.ok(poll.messages.length > 0 && poll.messages.length <= 200);
  assert.ok(poll.messages.every((m) => Number(String(m.message_id).split("-")[1]) >= 1905));
  assert.equal((await drain()).length, 2000);
});

// -- account.logout (last in-process: it wipes the session) --------------------

test("account.logout ends the session; later sends are clean 5001 again", async () => {
  const out = await postAction({ action_id: "l-1", action: "account.logout" });
  assert.equal(out.status, "ok");
  assert.equal(out.data.server_confirmed, true);
  assert.ok(fake.calls.some((c) => c.m === "logout"));

  const send = await postAction({
    action_id: "l-2",
    action: "message.send",
    address: ADDR_DM,
    params: { content: [{ type: "text", text: "hi" }] },
  });
  assert.equal(send.status, "failed");
  assert.equal(send.retcode, 5001);
});

// -- subprocess: the real bootstrap ---------------------------------------------

test("bootstrap: dist/server.js serves MCP (stdio) and BBP (HTTP) in one process", async () => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "fb-bbp-boot-"));
  const child = spawn(process.execPath, [path.join(__dirname, "..", "dist", "server.js")], {
    env: {
      ...process.env,
      BOOM_HOME: home,
      FB_APPSTATE_PATH: path.join(home, "appstate.json"),
      BOOM_FACEBOOK_BRIDGE_PORT: "0",
    },
    stdio: ["pipe", "pipe", "pipe"],
  });
  const stdoutLines = [];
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
      stdoutLines.push(line);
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
  const httpGet = (port, pathname, headers = {}) =>
    new Promise((resolve, reject) => {
      const req = http.request(
        { host: "127.0.0.1", port, path: pathname, method: "GET", headers: { Host: `127.0.0.1:${port}`, ...headers } },
        (res) => {
          const chunks = [];
          res.on("data", (c) => chunks.push(c));
          res.on("end", () => resolve({ status: res.statusCode, body: JSON.parse(Buffer.concat(chunks).toString("utf8")) }));
        },
      );
      req.on("error", reject);
      req.end();
    });

  try {
    // MCP works as before (existing behaviour untouched).
    const init = await rpc("initialize", { protocolVersion: "2024-11-05" });
    assert.equal(init.result.serverInfo.name, "boom-facebook-personal");
    const list = await rpc("tools/list", {});
    assert.equal(list.result.tools.length, 28);

    // The BBP listener announced itself via the endpoint file.
    const endpointFile = path.join(home, "bbp-endpoint.json");
    let endpoint = null;
    for (let i = 0; i < 100 && !endpoint; i++) {
      if (fs.existsSync(endpointFile)) {
        endpoint = JSON.parse(fs.readFileSync(endpointFile, "utf8"));
      } else {
        await new Promise((r) => setTimeout(r, 100));
      }
    }
    assert.ok(endpoint, "bbp-endpoint.json written by the bootstrap");
    assert.equal(fs.statSync(endpointFile).mode & 0o777, 0o600);
    assert.ok(endpoint.port > 0);

    const hello = await httpGet(endpoint.port, "/bbp/v1/hello");
    assert.equal(hello.status, 200);
    assert.equal(hello.body.bridge_id, "facebook-personal");
    assert.equal(hello.body.instance_id, endpoint.instance_id);
    assert.equal(hello.body.login_state, "logged_out");

    const gated = await httpGet(endpoint.port, "/bbp/v1/events/drain");
    assert.equal(gated.status, 401);
    const open = await httpGet(endpoint.port, "/bbp/v1/events/drain", {
      "X-Bridge-Token": endpoint.token,
    });
    assert.equal(open.status, 200);
    assert.deepEqual(open.body, []);

    // stdout carried ONLY JSON-RPC frames: the BBP surface (and its
    // startup logging) never touched the MCP transport.
    assert.ok(stdoutLines.length >= 2);
    for (const line of stdoutLines) {
      const parsed = JSON.parse(line);
      assert.equal(parsed.jsonrpc, "2.0", `non-protocol stdout line: ${line.slice(0, 80)}`);
    }
  } finally {
    child.stdin.end();
    child.kill();
  }
});
