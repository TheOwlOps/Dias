// Wave 2-F unit tests: tools + session behaviour against a fake
// FbApi injected through session.setApiForTest — the same seam the
// MQTT listener and the real login use, so these drive production
// code paths (mapping, error translation, inbox ingest/dedupe/
// persist, auth-error session reset) with no network and no real
// Facebook account.

"use strict";

const { test } = require("node:test");
const assert = require("node:assert");
const { execFileSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const HOME = fs.mkdtempSync(path.join(os.tmpdir(), "fb-bridge-fake-"));
const APPSTATE = path.join(HOME, "appstate.json");
process.env.BOOM_HOME = HOME;
process.env.FB_APPSTATE_PATH = APPSTATE;

const session = require("../dist/session.js");
const { TOOLS } = require("../dist/tools.js");

const tool = (name) => {
  const t = TOOLS.find((x) => x.name === name);
  assert.ok(t, `tool ${name} exists`);
  return t;
};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function threadFixture(id) {
  return {
    threadID: id,
    name: "Group " + id,
    isGroup: true,
    participantIDs: ["1", "2"],
    nicknames: { 1: "Nick" },
    // getThreadInfo's raw shape: objects with id, mixed with strings.
    adminIDs: [{ id: "42" }, "7"],
    emoji: "👍",
    color: "FF0000",
    approvalMode: false,
    messageCount: 3,
  };
}

const historyFixture = [
  {
    type: "message",
    messageID: "m1",
    senderID: "111",
    body: "hello @Bob",
    timestamp: 1000,
    attachments: [{ type: "photo" }],
    mentions: { 222: "@Bob" },
    messageReactions: [{ reaction: "❤️", userID: "222" }],
    messageReply: null,
  },
  {
    type: "message_reply",
    messageID: "m2",
    senderID: "222",
    body: "reply text",
    timestamp: 2000,
    attachments: [],
    messageReply: { messageID: "m1", senderID: "111", body: "x".repeat(400) },
  },
  {
    type: "event",
    messageID: "m3",
    senderID: "111",
    timestamp: 3000,
    logMessageType: "log:thread-name",
    snippet: "Alice renamed the group",
  },
  { type: "unknown", messageID: "m4", error: "Unknown message type Foo" },
];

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
        name: "Test User",
        profileUrl: "https://fb/test",
        profilePicUrl: "https://pic/x.jpg",
        gender: "male",
        isFriend: true,
        type: "user",
      },
    }),
    getThreadList: async () => [
      {
        threadID: "t1",
        name: "Thread One",
        isGroup: true,
        participantIDs: ["1", "2"],
        adminIDs: ["1"],
        unreadCount: 2,
        messageCount: 5,
        snippet: "hi",
        timestamp: 111,
      },
    ],
    getThreadInfo: async (idOrIds) => {
      if (Array.isArray(idOrIds)) {
        const out = {};
        for (const id of idOrIds) out[id] = threadFixture(id);
        return out;
      }
      return threadFixture(idOrIds);
    },
    getThreadHistory: async () => historyFixture,
    sendMessage: async (msg, threadID, replyTo) => {
      calls.push({ m: "sendMessage", msg, threadID, replyTo });
      return { messageID: "mid-new", threadID };
    },
    setMessageReaction: async () => {},
    unsendMessage: async () => {},
    gcmember: async () => ({ type: "success" }),
    gcname: async () => {},
    nickname: async () => {},
    friend: {
      list: async () => [
        { userID: "f1", name: "Friend One", profilePicture: "https://pic/f1", url: "https://fb/f1" },
      ],
      requests: async () => [
        {
          userID: "r1",
          name: "Requester One",
          profilePicture: "https://pic/r1",
          socialContext: "3 mutual friends",
          url: "https://fb/r1",
        },
      ],
    },
    pinMessage: async (action, threadID, messageID) => {
      calls.push({ m: "pinMessage", action, threadID, messageID });
      return action === "list" ? { raw: "lightspeed" } : { success: true };
    },
    theme: async (name, threadID) => {
      calls.push({ m: "theme", name, threadID });
      return name === "list"
        ? [{ id: "th1", name: "Lavender", description: "purple theme" }]
        : { type: "thread_theme_update", themeID: "th1" };
    },
    emoji: async (emoji, threadID) => {
      calls.push({ m: "emoji", emoji, threadID });
      return {};
    },
    gcrule: async (action, userID, threadID) => {
      calls.push({ m: "gcrule", action, userID, threadID });
      return { type: "gc_rule_update" };
    },
    sendTypingIndicator: async (typing, threadID) => {
      calls.push({ m: "typing", typing, threadID });
    },
    markAsRead: async (threadID, read) => {
      calls.push({ m: "markAsRead", threadID, read });
      return null;
    },
    markAsSeen: async (ts) => {
      calls.push({ m: "markAsSeen", ts });
    },
    stickers: {
      search: async (query) => {
        calls.push({ m: "stickers.search", query });
        return [
          { ID: "s1", stickerID: "s1", url: "https://st/1.png", animatedUrl: "https://st/1.gif", packID: "p1", label: "cat" },
        ];
      },
    },
    // Synchronous fire-and-forget in the real library.
    editMessage: (text, messageID) => {
      calls.push({ m: "editMessage", text, messageID });
    },
    shareContact: (text, senderID, threadID) => {
      calls.push({ m: "shareContact", text, senderID, threadID });
    },
    resolvePhotoUrl: async (photoID) => "https://photo/" + photoID,
    logout: async () => {
      calls.push({ m: "logout" });
    },
  };
  return api;
}

const api = makeFakeApi();
session.setApiForTest(api);

test("fb_profile maps the 3.5.2 shape (profilePicUrl -> thumb_src)", async () => {
  const out = await tool("fb_profile").run({});
  assert.equal(out.user_id, "999000");
  assert.equal(out.name, "Test User");
  assert.equal(out.thumb_src, "https://pic/x.jpg");
  assert.equal(out.profile_url, "https://fb/test");
});

test("fb_friends and fb_friend_requests map the friend module", async () => {
  const friends = await tool("fb_friends").run({});
  assert.deepEqual(friends.friends, [
    { user_id: "f1", name: "Friend One", profile_picture: "https://pic/f1", url: "https://fb/f1" },
  ]);
  const reqs = await tool("fb_friend_requests").run({});
  assert.deepEqual(reqs.requests, [
    {
      user_id: "r1",
      name: "Requester One",
      profile_picture: "https://pic/r1",
      social_context: "3 mutual friends",
      url: "https://fb/r1",
    },
  ]);
});

test("thread tools share one normalised admin_ids schema", async () => {
  const single = await tool("fb_thread_info").run({ thread_id: "g1" });
  assert.deepEqual(single.admin_ids, ["42", "7"]);
  assert.equal(single.thread_id, "g1");

  const batch = await tool("fb_thread_info").run({ thread_ids: ["a", "b"] });
  assert.deepEqual(Object.keys(batch.threads).sort(), ["a", "b"]);
  assert.deepEqual(batch.threads.a.admin_ids, ["42", "7"]);
  assert.equal(batch.threads.b.name, "Group b");

  const list = await tool("fb_threads").run({});
  assert.deepEqual(list[0].admin_ids, ["1"]);
});

test("fb_thread_info batch is capped at 10 ids", async () => {
  const ids = Array.from({ length: 11 }, (_, i) => "t" + i);
  await assert.rejects(() => tool("fb_thread_info").run({ thread_ids: ids }), /at most 10/);
});

test("fb_history keeps replies, reactions, mentions and event rows", async () => {
  const rows = await tool("fb_history").run({ thread_id: "g1" });
  assert.equal(rows.length, 3, "the unknown formatter row is dropped");
  const [m1, m2, ev] = rows;
  assert.equal(m1.type, "message");
  assert.deepEqual(m1.attachments, ["photo"]);
  assert.deepEqual(m1.mentions, { 222: "@Bob" });
  assert.deepEqual(m1.message_reactions, [{ reaction: "❤️", user_id: "222" }]);
  assert.equal(m2.type, "message_reply");
  assert.equal(m2.message_reply.message_id, "m1");
  assert.equal(m2.message_reply.body.length, 301, "quoted body trimmed to 300 + ellipsis");
  assert.equal(ev.type, "event");
  assert.equal(ev.log_message_type, "log:thread-name");
  assert.equal(ev.log_message_body, "Alice renamed the group");
});

test("fb_send_message passes sticker/url/emoji/location through as runtime props", async () => {
  const out = await tool("fb_send_message").run({
    thread_id: "t1",
    text: "hi",
    sticker_id: "12345",
    url: "https://example.com/x",
    emoji: "🔥",
    emoji_size: "large",
    location: { latitude: 10.1, longitude: 106.2 },
  });
  assert.equal(out.sent, true);
  const sent = api.calls.find((c) => c.m === "sendMessage");
  assert.equal(sent.msg.sticker, "12345", "runtime prop is `sticker`, mapped from sticker_id");
  assert.equal(sent.msg.url, "https://example.com/x");
  assert.equal(sent.msg.emoji, "🔥");
  assert.equal(sent.msg.emojiSize, "large");
  assert.deepEqual(sent.msg.location, { latitude: 10.1, longitude: 106.2 });

  await assert.rejects(
    () => tool("fb_send_message").run({ thread_id: "t1", text: "x", emoji: "🔥", emoji_size: "huge" }),
    /emoji_size.*one of/
  );
  await assert.rejects(
    () => tool("fb_send_message").run({ thread_id: "t1", text: "x", emoji_size: "large" }),
    /only applies together with "emoji"/
  );
  await assert.rejects(
    () => tool("fb_send_message").run({ thread_id: "t1", text: "x", location: { latitude: "10" } }),
    /numeric latitude and longitude/
  );
});

test("fb_group_admin translates error_gc_rule results into throws", async () => {
  const ok = await tool("fb_group_admin").run({ thread_id: "g1", user_id: "u9", action: "promote" });
  assert.deepEqual(ok, { promoted: true, user_id: "u9", thread_id: "g1" });
  const call = api.calls.find((c) => c.m === "gcrule");
  assert.deepEqual([call.action, call.userID, call.threadID], ["admin", "u9", "g1"]);

  const real = api.gcrule;
  api.gcrule = async () => ({ type: "error_gc_rule", error: "User is already an admin." });
  try {
    await assert.rejects(
      () => tool("fb_group_admin").run({ thread_id: "g1", user_id: "u9", action: "promote" }),
      /already an admin/
    );
  } finally {
    api.gcrule = real;
  }
});

test("wave-2 tools reach the right library calls", async () => {
  const pin = await tool("fb_pin_message").run({ thread_id: "g1", action: "pin", message_id: "m1" });
  assert.deepEqual(pin, { pinned: true, thread_id: "g1", message_id: "m1" });
  const pinnedList = await tool("fb_pin_message").run({ thread_id: "g1", action: "list" });
  assert.deepEqual(pinnedList.pinned_state, { raw: "lightspeed" });
  await assert.rejects(
    () => tool("fb_pin_message").run({ thread_id: "g1", action: "pin" }),
    /message_id.*required/
  );

  const themes = await tool("fb_thread_theme").run({ thread_id: "g1", action: "list" });
  assert.deepEqual(themes.themes, [{ id: "th1", name: "Lavender", description: "purple theme" }]);
  const setTheme = await tool("fb_thread_theme").run({ thread_id: "g1", theme: "lavender" });
  assert.equal(setTheme.set, true);

  const em = await tool("fb_thread_emoji").run({ thread_id: "g1", emoji: "🔥" });
  assert.equal(em.set, true);

  const typing = await tool("fb_typing").run({ thread_id: "g1", typing: true });
  assert.deepEqual(typing, { typing: true });

  const read = await tool("fb_mark_read").run({ thread_id: "g1" });
  assert.deepEqual(read, { marked: "read", thread_id: "g1" });
  const seen = await tool("fb_mark_read").run({ thread_id: "g1", action: "seen" });
  assert.equal(seen.marked, "seen");
  assert.match(seen.scope, /account-wide/);

  const stickers = await tool("fb_stickers_search").run({ query: "cat" });
  assert.deepEqual(stickers.stickers, [
    { id: "s1", url: "https://st/1.png", animated_url: "https://st/1.gif", pack_id: "p1", label: "cat" },
  ]);

  const photo = await tool("fb_resolve_photo").run({ photo_id: "ph1" });
  assert.deepEqual(photo, { url: "https://photo/ph1" });
});

test("fb_mark_read surfaces markAsRead's resolved-error quirk", async () => {
  const real = api.markAsRead;
  api.markAsRead = async () => ({ error: "You can only use this function after you start listening." });
  try {
    await assert.rejects(
      () => tool("fb_mark_read").run({ thread_id: "g1" }),
      /after you start listening/
    );
  } finally {
    api.markAsRead = real;
  }
});

test("fb_edit_message and fb_share_contact are fire-and-forget, labelled as such", async () => {
  const edit = await tool("fb_edit_message").run({ message_id: "m1", text: "edited" });
  assert.deepEqual(edit, { sent: true, confirmed: false });
  const editCall = api.calls.find((c) => c.m === "editMessage");
  assert.deepEqual([editCall.text, editCall.messageID], ["edited", "m1"]);

  const share = await tool("fb_share_contact").run({ thread_id: "g1", user_id: "u7", text: "meet" });
  assert.deepEqual(share, { shared: true, confirmed: false });
  const shareCall = api.calls.find((c) => c.m === "shareContact");
  // Runtime argument order is (text, senderID, threadID).
  assert.deepEqual([shareCall.text, shareCall.senderID, shareCall.threadID], ["meet", "u7", "g1"]);
});

test("inbox ingests every event type, dedupes messages, keeps attachments whole", async () => {
  const before = await tool("fb_poll_messages").run({ limit: 200 });
  assert.equal(before.messages.length, 0);

  const msg = {
    type: "message",
    threadID: "g1",
    senderID: "111",
    body: "hello",
    messageID: "in-1",
    timestamp: 5000,
    attachments: [{ type: "photo", ID: "att1", url: "https://pic/a", width: 800, height: 600 }],
  };
  session.ingestEvent(msg);
  session.ingestEvent(msg); // MQTT replay after reconnect — deduped
  session.ingestEvent({ type: "message_reaction", threadID: "g1", messageID: "in-1", reaction: "❤️", senderID: "222", userID: "222" });
  session.ingestEvent({ type: "message_unsend", threadID: "g1", messageID: "in-0", senderID: "111", timestamp: 6000, deletionTimestamp: 6001 });
  session.ingestEvent({ type: "event", threadID: "g1", messageID: "in-2", author: 111, logMessageType: "log:thread-name", logMessageBody: "renamed", timestamp: 7000 });
  session.ingestEvent({ type: "read_receipt", threadID: "g1", reader: "222", time: 8000 });
  session.ingestEvent({ type: "typ", threadID: "g1", from: "222", isTyping: true });

  const drained = await tool("fb_poll_messages").run({ limit: 200 });
  assert.deepEqual(
    drained.messages.map((m) => m.type),
    ["message", "message_reaction", "message_unsend", "event", "read_receipt", "typ"]
  );
  assert.equal(drained.remaining, 0);
  const first = drained.messages[0];
  assert.deepEqual(first.attachments, [
    { type: "photo", ID: "att1", url: "https://pic/a", width: 800, height: 600 },
  ]);
  assert.equal(drained.messages[3].sender_id, "111", "event author coerced to string id");
  assert.equal(drained.messages[4].reader, "222");
  assert.equal(drained.messages[5].is_typing, true);

  const empty = await tool("fb_poll_messages").run({ limit: 200 });
  assert.equal(empty.messages.length, 0);
});

test("inbox persists to disk and is reloaded by a fresh process", async () => {
  session.ingestEvent({
    type: "message",
    threadID: "g9",
    senderID: "111",
    body: "survive restart",
    messageID: "persist-1",
    timestamp: 9000,
    attachments: [],
  });
  await sleep(300); // debounced persist
  const file = path.join(HOME, "inbox.json");
  assert.ok(fs.existsSync(file), "inbox.json written next to the appState path");
  assert.equal(fs.statSync(file).mode & 0o777, 0o600);
  const onDisk = JSON.parse(fs.readFileSync(file, "utf8"));
  assert.equal(onDisk[onDisk.length - 1].message_id, "persist-1");

  const script = `
    const s = require(${JSON.stringify(path.join(__dirname, "..", "dist", "session.js"))});
    const out = s.drainInbox(200);
    process.stdout.write(JSON.stringify(out.messages.map(m => m.message_id + ":" + m.type)));
  `;
  const stdout = execFileSync(process.execPath, ["-e", script], {
    env: { ...process.env, BOOM_HOME: HOME, FB_APPSTATE_PATH: APPSTATE },
    encoding: "utf8",
  });
  assert.match(stdout, /persist-1:message/);
});

test("fb_status reports liveness: mqtt flag from ctx, last_event_at from ingest", async () => {
  const status = await tool("fb_status").run({});
  assert.equal(status.connected, true);
  assert.equal(status.user_id, "999000");
  assert.equal(status.mqtt_connected, true, "fake ctx.mqttClient.connected");
  assert.equal(status.listening, false, "injected api starts no listener");
  assert.equal(typeof status.last_event_at, "number");
});

test("an auth error from a tool call drops the cached session", async () => {
  const real = api.getThreadList;
  api.getThreadList = async () => {
    throw new Error("Not logged in.");
  };
  try {
    await assert.rejects(() => tool("fb_threads").run({}), /Not logged in/);
    // The cache was dropped: fb_status must now attempt a fresh
    // login and report the missing session file instead of reusing
    // the dead api object.
    const status = await tool("fb_status").run({});
    assert.equal(status.connected, false);
    assert.match(status.reason, /not logged in: no session/);
  } finally {
    api.getThreadList = real;
    session.setApiForTest(api);
  }
  const ok = await tool("fb_threads").run({});
  assert.equal(ok[0].thread_id, "t1");
});

test("fb_logout requires confirm, ends the session and wipes local files", async () => {
  fs.writeFileSync(APPSTATE, JSON.stringify([{ key: "c_user", value: "999000" }]));
  await assert.rejects(() => tool("fb_logout").run({}), /confirm:true/);
  await assert.rejects(() => tool("fb_logout").run({ confirm: false }), /confirm:true/);
  assert.ok(fs.existsSync(APPSTATE), "no wipe without confirm");

  const out = await tool("fb_logout").run({ confirm: true });
  assert.deepEqual(out, { logged_out: true, server_confirmed: true });
  assert.ok(api.calls.some((c) => c.m === "logout"), "library logout called");
  assert.ok(!fs.existsSync(APPSTATE), "appState file deleted");
  assert.ok(!fs.existsSync(path.join(HOME, "inbox.json")), "inbox file deleted");

  const status = await tool("fb_status").run({});
  assert.equal(status.connected, false);
});
