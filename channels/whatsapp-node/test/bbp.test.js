// BBP v1 contract tests for the WhatsApp Personal bridge — no
// WhatsApp account needed and NO live WhatsApp connection is made:
// a fake Baileys socket (EventEmitter stub) is injected through
// WhatsAppManager.socketFactory, the same seam the real socket
// creation uses. Covers: hello shape + PII-freedom, fail-closed
// token-before-routing, echo, event mapping, the risk ack gate,
// pacing-adjacent retcodes, classifier-driven reconnect behaviour,
// the endpoint/instance files, and the bridge.json drift guard.

import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { EventEmitter } from "node:events";

process.env.BOOM_HOME = fs.mkdtempSync(path.join(os.tmpdir(), "boom-wa-bbp-"));
process.env.BOOM_WHATSAPP_AUTOLOGIN = "0";

const { startBridge } = await import("../server.js");
const { BBP_CAPABILITIES, CAPABILITIES_HASH, PACING } = await import("../src/bbp.js");
const { BBP_ACTIONS, BBP_EVENTS } = await import("../src/bbp-constants.js");

class FakeSock extends EventEmitter {
  constructor() {
    super();
    this.ev = this; // Baileys exposes .ev; the manager uses sock.ev.on
    this.sent = [];
    this.presence = [];
    this.user = { id: "999888@s.whatsapp.net" };
    this.loggedOut = false;
  }
  async sendMessage(jid, content, opts) {
    this.sent.push({ jid, content, opts });
    return {
      key: { remoteJid: jid, fromMe: true, id: `out-${this.sent.length}` },
    };
  }
  async sendPresenceUpdate(type, jid) {
    this.presence.push([type, jid]);
  }
  async groupMetadata() {
    return {
      subject: "Fake Group",
      participants: [
        { id: "111@s.whatsapp.net", admin: "admin" },
        { id: "222@s.whatsapp.net" },
      ],
    };
  }
  async profilePictureUrl() {
    return "https://x/p.png";
  }
  async requestPairingCode() {
    return "123-456";
  }
  async logout() {
    this.loggedOut = true;
  }
  end() {}
}

let bridge;
let lastFake = null;
let factoryCalls = 0;
let saveCredsCalls = 0;

before(async () => {
  bridge = await startBridge({ port: 0 });
  bridge.whatsapp.socketFactory = async () => {
    factoryCalls += 1;
    lastFake = new FakeSock();
    return { sock: lastFake, saveCreds: async () => { saveCredsCalls += 1; } };
  };
});

after(async () => {
  await bridge.whatsapp.stop().catch(() => {});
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
          const buf = Buffer.concat(chunks);
          let parsed = null;
          try {
            parsed = JSON.parse(buf.toString("utf8"));
          } catch {
            // non-JSON (PNG) — keep raw
          }
          resolve({ status: res.statusCode, body: parsed, buf, headers: res.headers });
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

const ADDR_DM = {
  channel_id: "whatsapp-personal",
  account_id: "default",
  conversation_id: "111@s.whatsapp.net",
  conversation_kind: "direct",
};
const ADDR_GROUP = {
  ...ADDR_DM,
  conversation_id: "123@g.us",
  conversation_kind: "group",
};

async function postAction(payload) {
  const r = await request("POST", "/bbp/v1/actions", {
    headers: authJson(),
    body: payload,
  });
  assert.equal(r.status, 200);
  return r.body;
}

async function drain() {
  const r = await request("GET", "/bbp/v1/events/drain", { headers: auth() });
  assert.equal(r.status, 200);
  return r.body;
}

async function status() {
  const r = await request("GET", "/status", { headers: auth() });
  assert.equal(r.status, 200);
  return r.body;
}

const tick = () => new Promise((r) => setTimeout(r, 20));

// -- hello --------------------------------------------------------------

test("hello answers 200 without a token, with no PII", async () => {
  const r = await request("GET", "/bbp/v1/hello");
  assert.equal(r.status, 200);
  assert.equal(r.body.bridge_id, "whatsapp-personal");
  assert.equal(r.body.bridge_version, "0.1.0");
  assert.deepEqual(r.body.protocol_versions, [1]);
  assert.equal(r.body.instance_id, bridge.instanceId);
  assert.equal(r.body.manifest_version, 1);
  assert.equal(r.body.capabilities_hash, CAPABILITIES_HASH);
  assert.match(r.body.capabilities_hash, /^[0-9a-f]{64}$/);
  // No account identity anywhere: no account/uid/name/jid/phone keys,
  // and never the token.
  for (const key of ["account", "uid", "name", "jid", "phone"]) {
    assert.equal(key in r.body, false, key);
  }
  assert.ok(!JSON.stringify(r.body).includes(bridge.bridgeToken));
});

test("hello with a hostile Host header is 403", async () => {
  const r = await request("GET", "/bbp/v1/hello", {
    headers: { Host: "evil.example.com" },
  });
  assert.equal(r.status, 403);
});

// -- fail-closed auth -----------------------------------------------------

test("token is checked BEFORE routing: unknown paths and /status without a token are 401", async () => {
  for (const p of ["/nope", "/status", "/bbp/v1/events/drain", "/bbp/v1/events"]) {
    const r = await request("GET", p);
    assert.equal(r.status, 401, p);
  }
  const a = await request("POST", "/bbp/v1/actions", {
    headers: { "Content-Type": "application/json" },
    body: { action_id: "x", action: "account.status" },
  });
  assert.equal(a.status, 401);
  const login = await request("POST", "/login/start", {
    headers: { "Content-Type": "application/json" },
    body: {},
  });
  assert.equal(login.status, 401);
});

test("unknown path WITH a token is 404", async () => {
  const r = await request("GET", "/bbp/v1/nope", { headers: auth() });
  assert.equal(r.status, 404);
});

// -- action envelope + echo ------------------------------------------------

test("account.status envelope: echo preserved, login_state + risk flag present", async () => {
  const body = await postAction({ action_id: "echo-42", action: "account.status" });
  assert.equal(body.status, "ok");
  assert.equal(body.retcode, 0);
  assert.equal(body.echo, "echo-42");
  assert.equal(body.data.login_state, "logged_out");
  assert.equal(body.data.account, null);
  assert.equal(body.data.risk_acknowledged, false);
});

test("missing action_id is failed 1001; unknown action is unsupported 4001", async () => {
  const noId = await postAction({ action: "account.status" });
  assert.equal(noId.status, "failed");
  assert.equal(noId.retcode, 1001);
  assert.equal(noId.echo, "");
  const unknown = await postAction({ action_id: "u1", action: "nope.nope" });
  assert.equal(unknown.status, "unsupported");
  assert.equal(unknown.retcode, 4001);
  assert.equal(unknown.echo, "u1");
});

test("message.send while logged out is failed 5001", async () => {
  const body = await postAction({
    action_id: "s-out",
    action: "message.send",
    address: ADDR_DM,
    params: { content: [{ type: "text", text: "hi" }] },
  });
  assert.equal(body.status, "failed");
  assert.equal(body.retcode, 5001);
  assert.equal(body.data.message, "not_logged_in");
});

// -- the ack gate ------------------------------------------------------------

test("ack gate: login.start / pairing are refused pre-ack with retcode 3003 and NO socket/session is created", async () => {
  const viaAction = await postAction({ action_id: "login-pre", action: "account.login.start" });
  assert.equal(viaAction.status, "failed");
  assert.equal(viaAction.retcode, 3003);
  assert.equal(viaAction.data.code, "RISK_NOT_ACKNOWLEDGED");
  assert.equal(viaAction.data.message, "risk_not_acknowledged");

  const viaRoute = await request("POST", "/login/start", {
    headers: authJson(),
    body: {},
  });
  assert.equal(viaRoute.status, 403);
  assert.equal(viaRoute.body.code, "RISK_NOT_ACKNOWLEDGED");
  assert.equal(viaRoute.body.retcode, 3003);

  const pairing = await request("POST", "/login/pairing", {
    headers: authJson(),
    body: { phone: "84901234567" },
  });
  assert.equal(pairing.status, 403);
  assert.equal(pairing.body.code, "RISK_NOT_ACKNOWLEDGED");

  // Nothing started: no session, no socket, no factory call.
  const st = await status();
  assert.equal(st.login_session_id, null);
  assert.equal(st.qr_available, false);
  assert.equal(st.risk_acknowledged, false);
  assert.equal(bridge.whatsapp.getSocket(), null);
  assert.equal(factoryCalls, 0);
});

test("account.ack_risk writes risk-ack.json (0600) and the ack survives a state restart", async () => {
  const body = await postAction({ action_id: "ack-1", action: "account.ack_risk" });
  assert.equal(body.status, "ok");
  assert.equal(body.data.acknowledged, true);
  assert.ok(typeof body.data.at === "string");

  const file = path.join(process.env.BOOM_HOME, "whatsapp_personal", "risk-ack.json");
  const stat = fs.statSync(file);
  assert.equal(stat.mode & 0o777, 0o600);
  const parsed = JSON.parse(fs.readFileSync(file, "utf8"));
  assert.equal(parsed.acknowledged, true);

  // A fresh BridgeState over the same config still sees the ack.
  const { BridgeState } = await import("../src/state.js");
  const fresh = new BridgeState(bridge.config);
  assert.equal(fresh.riskAcknowledged(), true);

  const st = await status();
  assert.equal(st.risk_acknowledged, true);
});

test("restored (already-paired) session operation is NOT ack-gated", async () => {
  const home2 = fs.mkdtempSync(path.join(os.tmpdir(), "boom-wa-restored-"));
  const prev = process.env.BOOM_HOME;
  process.env.BOOM_HOME = home2;
  try {
    const { loadConfig } = await import("../src/util.js");
    const { BridgeState } = await import("../src/state.js");
    const { WhatsAppManager } = await import("../src/whatsapp.js");
    const config = loadConfig();
    fs.mkdirSync(config.authDir, { recursive: true });
    fs.writeFileSync(
      path.join(config.authDir, "creds.json"),
      JSON.stringify({ registered: true }),
    );
    const state2 = new BridgeState(config);
    assert.equal(state2.riskAcknowledged(), false); // no ack on this home
    const manager2 = new WhatsAppManager(config, state2);
    let restored = null;
    manager2.socketFactory = async () => {
      restored = new FakeSock();
      return { sock: restored, saveCreds: async () => {} };
    };
    await manager2.startRestored();
    assert.ok(manager2.getSocket(), "restored session created a socket without any ack");
    await manager2.stop();
  } finally {
    process.env.BOOM_HOME = prev;
  }
});

// -- login flow with the fake socket ------------------------------------------

test("after ack: login.start creates a session + socket; pairing returns a code", async () => {
  const started = await postAction({ action_id: "login-1", action: "account.login.start" });
  assert.equal(started.status, "ok");
  assert.ok(started.data.session_id);
  assert.equal(factoryCalls, 1);
  assert.ok(lastFake);

  const pairing = await request("POST", "/login/pairing", {
    headers: authJson(),
    body: { phone: "+84 901 234 567" },
  });
  assert.equal(pairing.status, 200);
  assert.equal(pairing.body.code, "123-456");
  assert.equal(pairing.body.session_id, started.data.session_id);
});

test("QR flow: connection.update qr renders a PNG served by the session-id route without a token", async () => {
  lastFake.emit("connection.update", { qr: "fake-qr-payload" });
  // QR rendering is async — poll the status until it lands.
  let st;
  for (let i = 0; i < 40; i++) {
    st = await status();
    if (st.qr_available) break;
    await tick();
  }
  assert.equal(st.qr_available, true);
  assert.equal(st.status, "qr");
  const sessionId = st.login_session_id;
  assert.ok(sessionId);

  const qr = await request("GET", `/login/qr/${sessionId}`);
  assert.equal(qr.status, 200);
  assert.equal(qr.headers["content-type"], "image/png");
  assert.equal(qr.buf[0], 0x89); // PNG magic
  assert.equal(qr.buf[1], 0x50);

  const wrong = await request("GET", `/login/qr/${"0".repeat(48)}`);
  assert.equal(wrong.status, 404);
});

test("creds.update triggers saveCreds", async () => {
  const before = saveCredsCalls;
  lastFake.emit("creds.update");
  await tick();
  assert.equal(saveCredsCalls, before + 1);
});

test("connection open: status connected, self id in account.status, hello still PII-free", async () => {
  lastFake.emit("connection.update", { connection: "open" });
  await tick();
  const st = await status();
  assert.equal(st.connected, true);
  assert.equal(st.login_state, "connected");
  assert.equal(st.account.uid, "999888");

  const acct = await postAction({ action_id: "acct-1", action: "account.status" });
  assert.equal(acct.data.account.platform_user_id, "999888");

  const hello = await request("GET", "/bbp/v1/hello");
  assert.ok(!JSON.stringify(hello.body).includes("999888"));
});

// -- outbound actions through the fake socket ----------------------------------

test("message.send / react / delete / edit / typing / conversation / user actions reach the fake socket", async () => {
  const fake = lastFake;
  const sentBefore = fake.sent.length;

  const send = await postAction({
    action_id: "send-1",
    action: "message.send",
    address: ADDR_DM,
    params: {
      content: [
        { type: "text", text: "hello " },
        { type: "mention", user_id: "333", display_name: null },
      ],
    },
  });
  assert.equal(send.status, "ok");
  assert.equal(send.data.message_id, `out-${sentBefore + 1}`);
  const first = fake.sent[sentBefore];
  assert.equal(first.jid, "111@s.whatsapp.net");
  assert.deepEqual(first.content.mentions, ["333@s.whatsapp.net"]);
  assert.ok(first.content.text.includes("@333"));

  const react = await postAction({
    action_id: "react-1",
    action: "message.react",
    address: ADDR_DM,
    params: { message_id: "w-1", emoji: "🚀" }, // any emoji allowed
  });
  assert.equal(react.status, "ok");
  assert.equal(fake.sent.at(-1).content.react.text, "🚀");

  const del = await postAction({
    action_id: "del-1",
    action: "message.delete",
    address: ADDR_DM,
    params: { message_id: "out-1" },
  });
  assert.equal(del.status, "ok");
  assert.equal(fake.sent.at(-1).content.delete.id, "out-1");

  const edit = await postAction({
    action_id: "edit-1",
    action: "message.edit",
    address: ADDR_DM,
    params: { message_id: "out-1", content: [{ type: "text", text: "fixed" }] },
  });
  assert.equal(edit.status, "ok");
  assert.equal(fake.sent.at(-1).content.text, "fixed");
  assert.equal(fake.sent.at(-1).content.edit.id, "out-1");

  const typing = await postAction({
    action_id: "typing-1",
    action: "typing.start",
    address: ADDR_DM,
    params: {},
  });
  assert.equal(typing.status, "ok");
  assert.deepEqual(fake.presence.at(-1), ["composing", "111@s.whatsapp.net"]);

  const group = await postAction({
    action_id: "gget-1",
    action: "conversation.get",
    address: ADDR_GROUP,
    params: {},
  });
  assert.deepEqual(group.data, { title: "Fake Group", kind: "group", member_count: 2 });

  const members = await postAction({
    action_id: "mem-1",
    action: "conversation.members",
    address: ADDR_GROUP,
    params: {},
  });
  assert.deepEqual(members.data.members, [
    { platform_user_id: "111", role: "admin" },
    { platform_user_id: "222" },
  ]);

  const membersDm = await postAction({
    action_id: "mem-2",
    action: "conversation.members",
    address: ADDR_DM,
    params: {},
  });
  assert.equal(membersDm.status, "unsupported");

  const user = await postAction({
    action_id: "uget-1",
    action: "user.get",
    params: { platform_user_id: "111" },
  });
  assert.deepEqual(user.data, {
    platform_user_id: "111",
    avatar_url: "https://x/p.png",
  });
});

// -- inbound event mapping through the fake socket ------------------------------

test("messages.upsert maps DM text, group mention+quote, fromMe self, and media", async () => {
  const fake = lastFake;
  fake.emit("messages.upsert", {
    type: "notify",
    messages: [
      {
        key: { id: "w1", remoteJid: "111@s.whatsapp.net", fromMe: false },
        message: { conversation: "hello wa" },
        messageTimestamp: 1700000000,
      },
      {
        key: {
          id: "w2",
          remoteJid: "123@g.us",
          fromMe: false,
          participant: "222@s.whatsapp.net",
        },
        message: {
          extendedTextMessage: {
            text: "hi @333",
            contextInfo: {
              mentionedJid: ["333@s.whatsapp.net"],
              stanzaId: "q1",
              quotedMessage: { conversation: "orig words" },
            },
          },
        },
        messageTimestamp: 1700000060,
      },
      {
        key: { id: "w3", remoteJid: "111@s.whatsapp.net", fromMe: true },
        message: { conversation: "from my phone" },
        messageTimestamp: 1700000120,
      },
      {
        key: { id: "w4", remoteJid: "111@s.whatsapp.net", fromMe: false },
        message: {
          imageMessage: {
            caption: "a cat",
            url: "https://x/e.jpg",
            mimetype: "image/jpeg",
          },
        },
        messageTimestamp: 1700000180,
      },
    ],
  });
  await tick();
  const all = await drain();

  const dm = all.find((e) => e.message?.message_id === "w1");
  assert.ok(dm);
  assert.equal(dm.kind, "message.created");
  assert.equal(dm.protocol, "bbp");
  assert.equal(dm.channel_id, "whatsapp-personal");
  assert.deepEqual(dm.message.content, [{ type: "text", text: "hello wa" }]);
  assert.equal(dm.message.ts, "2023-11-14T22:13:20.000Z");
  assert.deepEqual(dm.actor, { platform_user_id: "111" });
  assert.equal(dm.address.conversation_kind, "direct");

  const grp = all.find((e) => e.message?.message_id === "w2");
  assert.ok(grp);
  assert.equal(grp.address.conversation_kind, "group");
  assert.deepEqual(grp.actor, { platform_user_id: "222" });
  assert.deepEqual(grp.message.content, [
    { type: "reply", message_id: "q1", quote: [{ type: "text", text: "orig words" }] },
    { type: "text", text: "hi @333" },
    { type: "mention", user_id: "333", display_name: null },
  ]);
  assert.equal(grp.message.reply_to, "q1");

  const self = all.find((e) => e.message?.message_id === "w3");
  assert.deepEqual(self.data, { self: true });

  const media = all.find((e) => e.message?.message_id === "w4");
  assert.deepEqual(media.message.content, [
    {
      type: "image",
      media: { mime: "image/jpeg", url: "https://x/e.jpg" },
      caption: "a cat",
    },
  ]);
});

test("receipts, revoke and reaction map to BBP event kinds", async () => {
  const fake = lastFake;
  fake.emit("messages.update", [
    { key: { id: "w1", remoteJid: "111@s.whatsapp.net" }, update: { status: 3 } },
    { key: { id: "w2", remoteJid: "111@s.whatsapp.net" }, update: { status: 4 } },
  ]);
  fake.emit("messages.upsert", {
    type: "notify",
    messages: [
      {
        key: { id: "w5", remoteJid: "111@s.whatsapp.net", fromMe: false },
        message: {
          protocolMessage: {
            type: 0,
            key: { id: "w1", remoteJid: "111@s.whatsapp.net", fromMe: true },
          },
        },
        messageTimestamp: 1700000200,
      },
      {
        key: { id: "w6", remoteJid: "111@s.whatsapp.net", fromMe: false },
        message: {
          reactionMessage: {
            key: { id: "w1", remoteJid: "111@s.whatsapp.net", fromMe: true },
            text: "👍",
          },
        },
        messageTimestamp: 1700000201,
      },
    ],
  });
  await tick();
  const all = await drain();

  const delivered = all.find((e) => e.kind === "receipt.delivered");
  assert.ok(delivered);
  assert.deepEqual(delivered.data.message_ids, ["w1"]);
  const read = all.find((e) => e.kind === "receipt.read");
  assert.deepEqual(read.data.message_ids, ["w2"]);

  const deleted = all.find((e) => e.kind === "message.deleted");
  assert.ok(deleted);
  assert.equal(deleted.data.message_id, "w1");
  assert.equal(deleted.address.conversation_id, "111@s.whatsapp.net");

  const reaction = all.find((e) => e.kind === "reaction.added");
  assert.ok(reaction);
  assert.equal(reaction.data.emoji, "👍");
  assert.equal(reaction.data.message_id, "w1");
});

test("presence composing maps to a typing event; heartbeats stay out of the ring buffer", async () => {
  lastFake.emit("presence.update", {
    id: "111@s.whatsapp.net",
    presences: { "111@s.whatsapp.net": { lastKnownPresence: "composing" } },
  });
  await tick();
  const all = await drain();
  const typing = all.find((e) => e.kind === "typing");
  assert.ok(typing);
  assert.equal(typing.address.conversation_id, "111@s.whatsapp.net");
  assert.ok(!all.some((e) => e.kind === "meta.heartbeat"));
});

// -- classifier-driven reconnect behaviour ---------------------------------------

function boomError(statusCode) {
  const err = new Error(`synthetic disconnect ${statusCode}`);
  err.output = { statusCode };
  err.isBoom = true;
  return err;
}

test("515 restartRequired recreates the socket immediately with the same auth", async () => {
  const callsBefore = factoryCalls;
  lastFake.emit("connection.update", {
    connection: "close",
    lastDisconnect: { error: boomError(515) },
  });
  await tick();
  await tick();
  assert.equal(factoryCalls, callsBefore + 1);
  assert.ok(bridge.whatsapp.getSocket());
});

test("408 transient close schedules a backoff reconnect (no immediate socket)", async () => {
  const callsBefore = factoryCalls;
  lastFake.emit("connection.update", {
    connection: "close",
    lastDisconnect: { error: boomError(408) },
  });
  await tick();
  assert.equal(factoryCalls, callsBefore);
  assert.equal(bridge.whatsapp.getSocket(), null);
  await bridge.whatsapp.stop(); // cancel the pending reconnect timer
});

test("401 loggedOut kills the session: state logged_out, no reconnect", async () => {
  await postAction({ action_id: "login-2", action: "account.login.start" });
  const fake = lastFake;
  assert.ok(fake);
  fake.emit("connection.update", {
    connection: "close",
    lastDisconnect: { error: boomError(401) },
  });
  await tick();
  const st = await status();
  assert.equal(st.status, "logged_out");
  assert.equal(st.login_state, "logged_out");
  assert.equal(bridge.whatsapp.getSocket(), null);
  const calls = factoryCalls;
  await tick();
  assert.equal(factoryCalls, calls, "no reconnect after logged_out");
});

// -- endpoint / instance files ------------------------------------------------------

test("bbp-endpoint.json is 0600 with matching port/instance/token; bridge-instance.json exists", () => {
  const dir = path.join(process.env.BOOM_HOME, "whatsapp_personal");
  const endpoint = path.join(dir, "bbp-endpoint.json");
  assert.equal(fs.statSync(endpoint).mode & 0o777, 0o600);
  const parsed = JSON.parse(fs.readFileSync(endpoint, "utf8"));
  assert.equal(parsed.port, bridge.port);
  assert.equal(parsed.instance_id, bridge.instanceId);
  assert.equal(parsed.token, bridge.bridgeToken);

  const instance = JSON.parse(
    fs.readFileSync(path.join(dir, "bridge-instance.json"), "utf8"),
  );
  assert.equal(instance.instance_id, bridge.instanceId);

  const stateDirStat = fs.statSync(dir);
  assert.equal(stateDirStat.mode & 0o777, 0o700);
});

// -- drift guard -----------------------------------------------------------------------

test("bridge.json capabilities + pacing + actions + events deep-equal the in-code constants", () => {
  const manifest = JSON.parse(
    fs.readFileSync(new URL("../bridge.json", import.meta.url), "utf8"),
  );
  assert.equal(manifest.manifest_version, 1);
  assert.equal(manifest.id, "whatsapp-personal");
  assert.equal(manifest.display_name, "WhatsApp Personal");
  assert.equal(manifest.version, "0.1.0");
  assert.deepEqual(manifest.protocol_versions, [1]);
  assert.equal(manifest.world, "personal");
  assert.equal(manifest.unofficial, true);
  assert.equal(manifest.transport.default_port, 17891);
  assert.equal(manifest.state_dir, "whatsapp_personal");
  assert.deepEqual(manifest.runtime, {
    kind: "sea-binary",
    asset: "whatsapp-node-bridge",
    entry: null,
  });
  assert.deepEqual(manifest.capabilities, JSON.parse(JSON.stringify(BBP_CAPABILITIES)));
  assert.deepEqual(manifest.pacing, JSON.parse(JSON.stringify(PACING)));
  assert.deepEqual(manifest.capabilities.pacing, JSON.parse(JSON.stringify(PACING)));
  assert.deepEqual(manifest.actions, BBP_ACTIONS);
  assert.deepEqual(manifest.events, BBP_EVENTS);
  assert.deepEqual(manifest.login_flows, [
    { id: "qr", label_i18n: "loginFlow.qrTitle", steps: ["display_and_wait:qr_png"] },
    {
      id: "pairing",
      label_i18n: "loginFlow.pairingTitle",
      steps: ["user_input:phone", "display_and_wait:code"],
    },
  ]);
});
