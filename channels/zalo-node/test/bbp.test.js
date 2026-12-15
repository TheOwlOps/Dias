// BBP v1 contract tests for the Zalo bridge's dual-stack surface —
// no Zalo account needed. Boots the bridge offline like smoke.test.js
// and verifies: hello shape (no PII), token/Host gates, the action
// response envelope + echo, event-envelope mapping via the
// BridgeState taps, cursor drain semantics, SSE delivery, the
// bbp-endpoint.json file, and the bridge.json drift guard. A fake
// zca-js api is injected through ZaloManager.api (the same seam
// dispatcher.test.js uses via the action context: getApi() returns
// it) for the message.send/react success paths.

import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import crypto from "node:crypto";

process.env.DIAS_HOME = fs.mkdtempSync(path.join(os.tmpdir(), "dias-zalo-bbp-"));
process.env.DIAS_ZALO_AUTOLOGIN = "0";

const { startBridge } = await import("../server.js");
const { BBP_CAPABILITIES, CAPABILITIES_HASH } = await import("../src/bbp.js");

let bridge;

before(async () => {
  bridge = await startBridge({ port: 0 });
});

after(async () => {
  bridge.zalo.api = null;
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
            // non-JSON — keep raw text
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

const auth = () => ({ "X-Bridge-Token": bridge.bridgeToken });
const authJson = () => ({
  "Content-Type": "application/json",
  "X-Bridge-Token": bridge.bridgeToken,
});

const ADDR_USER = {
  channel_id: "zalo-personal",
  account_id: "default",
  conversation_id: "123456",
  conversation_kind: "direct",
};
const ADDR_GROUP = { ...ADDR_USER, conversation_id: "555", conversation_kind: "group" };

async function postAction(payload) {
  const r = await request("POST", "/bbp/v1/actions", {
    headers: authJson(),
    body: payload,
  });
  assert.equal(r.status, 200);
  return r.body;
}

async function drain(after) {
  const q = after ? `?after=${encodeURIComponent(after)}` : "";
  const r = await request("GET", `/bbp/v1/events/drain${q}`, { headers: auth() });
  assert.equal(r.status, 200);
  assert.ok(Array.isArray(r.body));
  return r.body;
}

// -- hello ------------------------------------------------------------

test("GET /bbp/v1/hello answers 200 without a token, with no PII", async () => {
  const r = await request("GET", "/bbp/v1/hello");
  assert.equal(r.status, 200);
  assert.equal(r.body.bridge_id, "zalo-personal");
  assert.equal(r.body.bridge_version, "0.1.0");
  assert.deepEqual(r.body.protocol_versions, [1]);
  assert.equal(r.body.instance_id, bridge.instanceId);
  assert.equal(r.body.manifest_version, 1);
  assert.ok(
    ["starting", "logged_out", "qr_pending", "connected", "error", "stopped"].includes(
      r.body.login_state,
    ),
  );
  assert.equal(r.body.capabilities_hash, CAPABILITIES_HASH);
  assert.match(r.body.capabilities_hash, /^[0-9a-f]{64}$/);
  // §3.7: hello carries no account identity, and never the token.
  assert.equal("account" in r.body, false);
  assert.equal("uid" in r.body, false);
  assert.equal("name" in r.body, false);
  assert.ok(!r.text.includes(bridge.bridgeToken));
});

test("GET /bbp/v1/hello with a hostile Host header is 403", async () => {
  const r = await request("GET", "/bbp/v1/hello", {
    headers: { Host: "evil.example.com" },
  });
  assert.equal(r.status, 403);
});

// -- auth gates ---------------------------------------------------------

test("BBP drain and actions without a token are 401", async () => {
  const d = await request("GET", "/bbp/v1/events/drain");
  assert.equal(d.status, 401);
  const e = await request("GET", "/bbp/v1/events");
  assert.equal(e.status, 401);
  const a = await request("POST", "/bbp/v1/actions", {
    headers: { "Content-Type": "application/json" },
    body: { action_id: "x", action: "account.status" },
  });
  assert.equal(a.status, 401);
});

test("unknown /bbp/v1/* path with a token is 404 like legacy", async () => {
  const r = await request("GET", "/bbp/v1/nope", { headers: auth() });
  assert.equal(r.status, 404);
  assert.equal(r.body.error, "not found");
});

// -- actions: envelope + echo ------------------------------------------

test("account.status returns an ok envelope with the echo preserved", async () => {
  const body = await postAction({ action_id: "a-status", action: "account.status" });
  assert.equal(body.status, "ok");
  assert.equal(body.retcode, 0);
  assert.equal(body.echo, "a-status");
  assert.equal(body.data.login_state, "starting"); // autologin off
  assert.equal(body.data.account, null);
});

test("unknown action is unsupported 4001 with the echo preserved", async () => {
  const body = await postAction({ action_id: "a-unknown", action: "nope.nope" });
  assert.equal(body.status, "unsupported");
  assert.equal(body.retcode, 4001);
  assert.equal(body.echo, "a-unknown");
});

test("missing action_id is failed 1001 with an empty echo", async () => {
  const body = await postAction({ action: "account.status" });
  assert.equal(body.status, "failed");
  assert.equal(body.retcode, 1001);
  assert.equal(body.echo, "");
});

test("message.send while logged out is failed 5001 with echo", async () => {
  const body = await postAction({
    action_id: "a-send-out",
    action: "message.send",
    address: ADDR_USER,
    params: { content: [{ type: "text", text: "hi" }] },
  });
  assert.equal(body.status, "failed");
  assert.equal(body.retcode, 5001);
  assert.equal(body.echo, "a-send-out");
  assert.equal(body.data.message, "not_logged_in");
});

test("message.react with an out-of-set emoji is failed 3002 with echo", async () => {
  const body = await postAction({
    action_id: "a-react-bad",
    action: "message.react",
    address: ADDR_USER,
    params: { message_id: "m-1", emoji: "🚀" },
  });
  assert.equal(body.status, "failed");
  assert.equal(body.retcode, 3002);
  assert.equal(body.echo, "a-react-bad");
});

test("message.edit / message.unreact / typing.stop / history.list are unsupported", async () => {
  for (const action of ["message.edit", "message.unreact", "typing.stop", "history.list"]) {
    const body = await postAction({
      action_id: `a-${action}`,
      action,
      address: ADDR_USER,
      params: { message_id: "m-1", content: [{ type: "text", text: "x" }] },
    });
    assert.equal(body.status, "unsupported", action);
    assert.equal(body.retcode, 4001, action);
    assert.equal(body.echo, `a-${action}`, action);
  }
});

// -- event mapping via the state taps -----------------------------------

test("pushMessage maps to a full message.created envelope; drain is cursor-based and non-destructive", async () => {
  bridge.state.pushMessage({
    id: "m-1",
    cli_msg_id: "c-1",
    thread_id: "123456",
    thread_type: "user",
    author_id: "789",
    author_name: "Alice",
    text: "hello bbp",
    ts: 1700000000,
  });
  const all = await drain();
  const env = all.find((e) => e.kind === "message.created" && e.message?.message_id === "m-1");
  assert.ok(env, "message.created present");
  assert.equal(env.protocol, "bbp");
  assert.equal(env.version, 1);
  assert.equal(env.type, "event");
  assert.ok(env.event_id.startsWith(`${bridge.instanceId}:`));
  assert.equal(env.channel_id, "zalo-personal");
  assert.equal(env.account_id, "default");
  assert.deepEqual(env.address, {
    channel_id: "zalo-personal",
    account_id: "default",
    conversation_id: "123456",
    conversation_kind: "direct",
  });
  assert.deepEqual(env.actor, { platform_user_id: "789", display_name: "Alice" });
  assert.equal(env.message.address.conversation_id, "123456");
  assert.deepEqual(env.message.author, { platform_user_id: "789", display_name: "Alice" });
  assert.deepEqual(env.message.content, [{ type: "text", text: "hello bbp" }]);
  // BridgeMessage.ts is seconds -> RFC 3339.
  assert.equal(env.message.ts, "2023-11-14T22:13:20.000Z");
  assert.equal(env.message.raw.text, "hello bbp");

  // Non-destructive: a second no-cursor drain returns the same events.
  const again = await drain();
  assert.deepEqual(again, all);
  // Cursor semantics: after=<first id> returns only the newer events.
  const afterFirst = await drain(all[0].event_id);
  assert.equal(afterFirst.length, all.length - 1);
  assert.ok(afterFirst.every((e) => e.event_id !== all[0].event_id));
  // Unknown stale cursor -> all buffered (consumers dedupe).
  const stale = await drain(`${bridge.instanceId}:999999`);
  assert.deepEqual(stale, all);
});

test("quote + attachment message maps Reply first, then Text, then media segments", async () => {
  bridge.state.pushMessage({
    id: "m-2",
    cli_msg_id: "c-2",
    thread_id: "555",
    thread_type: "group",
    author_id: "789",
    author_name: "Alice",
    text: "my reply",
    ts: 1700000060,
    quote: { msgId: "q-1", cliMsgId: "qc-1", msg: "original words" },
    attachments: [{ kind: "photo", url: "https://x/p.jpg", title: "a cat" }],
  });
  const all = await drain();
  const env = all.find((e) => e.message?.message_id === "m-2");
  assert.ok(env);
  assert.equal(env.address.conversation_kind, "group");
  assert.deepEqual(env.message.content, [
    { type: "reply", message_id: "q-1", quote: [{ type: "text", text: "original words" }] },
    { type: "text", text: "my reply" },
    { type: "image", media: { url: "https://x/p.jpg" }, caption: "a cat" },
  ]);
  assert.equal(env.message.reply_to, "q-1");
});

test("self messages carry data.self", async () => {
  bridge.state.pushMessage({
    id: "m-3",
    cli_msg_id: "c-3",
    thread_id: "123456",
    thread_type: "user",
    author_id: "789",
    author_name: "Alice",
    text: "from my phone",
    ts: 1700000120,
    self: true,
  });
  const all = await drain();
  const env = all.find((e) => e.message?.message_id === "m-3");
  assert.ok(env);
  assert.deepEqual(env.data, { self: true });
});

test("reaction / undo / seen / group / friend events map to BBP kinds", async () => {
  bridge.state.pushEvent({
    type: "reaction",
    thread_id: "123456",
    data: { msgId: "m-9", cliMsgId: "c-9", icon: "👍", uidFrom: "999", dName: "Reactor" },
    ts: 1700000200,
  });
  bridge.state.pushEvent({
    type: "undo",
    thread_id: "123456",
    data: { msgId: "m-10", cliMsgId: "c-10" },
    ts: 1700000201,
  });
  bridge.state.pushEvent({
    type: "seen_messages",
    messages: [{ msgId: "m-9" }, { cliMsgId: "c-11" }],
    ts: 1700000202,
  });
  bridge.state.pushEvent({
    type: "group_event",
    event: "join_group",
    data: { groupId: "555" },
    ts: 1700000203,
  });
  bridge.state.pushEvent({
    type: "friend_event",
    event: "friend_request",
    data: { userId: "777" },
    ts: 1700000204,
  });
  const all = await drain();

  const reaction = all.find((e) => e.kind === "reaction.added");
  assert.ok(reaction);
  assert.equal(reaction.data.emoji, "👍");
  assert.equal(reaction.data.message_id, "m-9");
  assert.equal(reaction.data.cli_msg_id, "c-9");
  assert.equal(reaction.message.message_id, "m-9");
  assert.deepEqual(reaction.message.content, []);
  assert.deepEqual(reaction.actor, { platform_user_id: "999", display_name: "Reactor" });

  const deleted = all.find((e) => e.kind === "message.deleted");
  assert.ok(deleted);
  assert.equal(deleted.data.message_id, "m-10");
  assert.equal(deleted.address.conversation_id, "123456");

  const read = all.find((e) => e.kind === "receipt.read");
  assert.ok(read);
  assert.deepEqual(read.data.message_ids, ["m-9", "c-11"]);

  const joined = all.find((e) => e.kind === "member.joined");
  assert.ok(joined);
  assert.equal(joined.address.conversation_id, "555");
  assert.equal(joined.address.conversation_kind, "group");

  const friend = all.find((e) => e.kind === "friend.request");
  assert.ok(friend);
  assert.deepEqual(friend.actor, { platform_user_id: "777" });
});

test("setStatus maps to login.state_changed, and error also emits meta.error", async () => {
  bridge.state.setStatus("error", "dias failed");
  bridge.state.setStatus("starting"); // restore for other tests
  const all = await drain();
  const changed = all.filter((e) => e.kind === "login.state_changed");
  assert.ok(changed.some((e) => e.data.state === "error"));
  const meta = all.find((e) => e.kind === "meta.error");
  assert.ok(meta);
  assert.equal(meta.data.message, "dias failed");
  // Heartbeats are SSE-only: never in the ring buffer.
  assert.ok(!all.some((e) => e.kind === "meta.heartbeat"));
});

// -- SSE ------------------------------------------------------------------

test("SSE /bbp/v1/events replays the backlog and then streams live events", async () => {
  const received = await new Promise((resolve, reject) => {
    const req = http.request(
      {
        host: "127.0.0.1",
        port: bridge.port,
        path: "/bbp/v1/events",
        method: "GET",
        headers: { Host: `127.0.0.1:${bridge.port}`, ...auth() },
      },
      (res) => {
        assert.equal(res.statusCode, 200);
        let buf = "";
        res.on("data", (c) => {
          buf += c.toString("utf8");
          if (buf.includes("live-marker-1")) {
            req.destroy();
            resolve(buf);
          }
        });
        res.on("error", () => {});
        // Push after the stream is established.
        setTimeout(() => {
          bridge.state.pushMessage({
            id: "m-live",
            cli_msg_id: "c-live",
            thread_id: "123456",
            thread_type: "user",
            author_id: "789",
            author_name: "Alice",
            text: "live-marker-1",
            ts: 1700000300,
          });
        }, 50);
        setTimeout(() => reject(new Error("SSE live event never arrived")), 5000);
      },
    );
    req.on("error", () => {});
    req.end();
  });
  assert.ok(received.includes('"kind":"message.created"'));
});

// -- endpoint file ---------------------------------------------------------

test("bbp-endpoint.json exists with mode 0600 and matching port/instance/token", () => {
  const file = path.join(process.env.DIAS_HOME, "zalo_personal", "bbp-endpoint.json");
  const stat = fs.statSync(file);
  assert.equal(stat.mode & 0o777, 0o600);
  const parsed = JSON.parse(fs.readFileSync(file, "utf8"));
  assert.equal(parsed.port, bridge.port);
  assert.equal(parsed.instance_id, bridge.instanceId);
  assert.equal(parsed.token, bridge.bridgeToken);
});

// -- bridge.json drift guard -------------------------------------------------

test("bridge.json capabilities deep-equal the in-code constant", () => {
  const manifest = JSON.parse(
    fs.readFileSync(new URL("../bridge.json", import.meta.url), "utf8"),
  );
  assert.equal(manifest.manifest_version, 1);
  assert.equal(manifest.id, "zalo-personal");
  assert.equal(manifest.version, "0.1.0");
  assert.deepEqual(manifest.protocol_versions, [1]);
  assert.equal(manifest.world, "personal");
  assert.equal(manifest.unofficial, true);
  assert.deepEqual(manifest.capabilities, JSON.parse(JSON.stringify(BBP_CAPABILITIES)));
  assert.equal(
    crypto.createHash("sha256").update(JSON.stringify(BBP_CAPABILITIES)).digest("hex"),
    CAPABILITIES_HASH,
  );
  assert.deepEqual(manifest.login_flows, [
    { id: "qr", label_i18n: "loginFlow.qrTitle", steps: ["display_and_wait:qr_png"] },
  ]);
});

// -- success paths with a fake zca-js api -------------------------------------
// Injection pattern: dispatcher.test.js injects a mock api into
// createActions via the action context; startBridge's context reads
// zalo.getApi(), and ZaloManager.api is the field behind it — so
// assigning bridge.zalo.api is the same seam at server level.

test("message.send success: fake api receives {threadId, message, thread_type} and msgId comes back", async () => {
  const sent = [];
  const reacted = [];
  const typing = [];
  bridge.zalo.api = {
    sendMessage: async (content, threadId, type) => {
      sent.push({ content, threadId, type });
      return { message: { msgId: 4242 }, attachment: [] };
    },
    addReaction: async (icon, dest) => {
      reacted.push({ icon, dest });
      return {};
    },
    sendTypingEvent: async (threadId, type) => {
      typing.push([threadId, type]);
      return {};
    },
    getGroupInfo: async (gid) => ({
      gridInfoMap: {
        [gid]: { name: "Test Group", memVerList: ["111_0", "222_0"], avatar: "https://x/a.png" },
      },
    }),
    getGroupMembersInfo: async () => ({
      changed_profiles: {
        "111": { displayName: "An", avatar: "https://x/1.png" },
        "222": { displayName: "Binh" },
      },
    }),
    getUserInfo: async (uid) => ({
      changed_profiles: { [uid]: { displayName: "Peer Name", avatar: "https://x/p.png" } },
    }),
  };
  try {
    const send = await postAction({
      action_id: "a-send-ok",
      action: "message.send",
      address: ADDR_USER,
      params: { content: [{ type: "text", text: "hello bbp" }] },
    });
    assert.equal(send.status, "ok");
    assert.equal(send.echo, "a-send-ok");
    assert.equal(send.data.message_id, "4242");
    assert.equal(sent.length, 1);
    assert.equal(sent[0].content.msg, "hello bbp");
    assert.equal(sent[0].threadId, "123456");
    assert.equal(sent[0].type, 0); // ThreadType.User

    // cli_msg_id lookup: queue a message, then react by its id.
    bridge.state.pushMessage({
      id: "m-100",
      cli_msg_id: "c-100",
      thread_id: "123456",
      thread_type: "user",
      author_id: "789",
      author_name: "Alice",
      text: "react to me",
      ts: 1700000400,
    });
    const react = await postAction({
      action_id: "a-react-ok",
      action: "message.react",
      address: ADDR_USER,
      params: { message_id: "m-100", emoji: "👍" },
    });
    assert.equal(react.status, "ok");
    assert.equal(reacted.length, 1);
    assert.equal(reacted[0].dest.data.msgId, "m-100");
    assert.equal(reacted[0].dest.data.cliMsgId, "c-100");
    assert.equal(reacted[0].dest.threadId, "123456");

    const type1 = await postAction({
      action_id: "a-typing",
      action: "typing.start",
      address: ADDR_GROUP,
      params: {},
    });
    assert.equal(type1.status, "ok");
    assert.deepEqual(typing, [["555", 1]]); // ThreadType.Group

    const group = await postAction({
      action_id: "a-gget",
      action: "conversation.get",
      address: ADDR_GROUP,
      params: {},
    });
    assert.equal(group.status, "ok");
    assert.deepEqual(group.data, {
      title: "Test Group",
      kind: "group",
      member_count: 2,
      avatar_url: "https://x/a.png",
    });

    const members = await postAction({
      action_id: "a-members",
      action: "conversation.members",
      address: ADDR_GROUP,
      params: {},
    });
    assert.equal(members.status, "ok");
    assert.deepEqual(members.data.members, [
      { platform_user_id: "111", display_name: "An", avatar_url: "https://x/1.png" },
      { platform_user_id: "222", display_name: "Binh" },
    ]);

    const user = await postAction({
      action_id: "a-uget",
      action: "user.get",
      params: { platform_user_id: "999" },
    });
    assert.equal(user.status, "ok");
    assert.deepEqual(user.data, {
      platform_user_id: "999",
      display_name: "Peer Name",
      avatar_url: "https://x/p.png",
    });

    const direct = await postAction({
      action_id: "a-dget",
      action: "conversation.get",
      address: ADDR_USER,
      params: {},
    });
    assert.equal(direct.status, "ok");
    assert.deepEqual(direct.data, {
      title: "Peer Name",
      kind: "direct",
      avatar_url: "https://x/p.png",
    });

    const membersDirect = await postAction({
      action_id: "a-members-dm",
      action: "conversation.members",
      address: ADDR_USER,
      params: {},
    });
    assert.equal(membersDirect.status, "unsupported");
  } finally {
    bridge.zalo.api = null;
  }
});
