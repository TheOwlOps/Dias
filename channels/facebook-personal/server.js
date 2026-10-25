#!/usr/bin/env node
// Boom Facebook Personal bridge — MCP stdio server.
//
// Lets Boom drive a PERSONAL Facebook account (the Zalo Personal
// pattern): a standalone process holds the account session and exposes
// Messenger actions as MCP tools. Boom's built-in MCP client spawns
// this server over stdio (see $BOOM_HOME/mcp.json) and the tools show
// up for bots as `mcp_<server>_<tool>`.
//
// Protocol: newline-delimited JSON-RPC, the subset Boom's MCP client
// uses — initialize / ping / tools/list / tools/call — mirroring the
// framing of Boom's own boom-mcp server. stdout carries ONLY protocol
// frames; everything else goes to stderr.
//
// Auth: NO password ever reaches this process. Run login.js once; it
// saves the session (appState cookies) to
//   $FB_APPSTATE_PATH | $BOOM_HOME/facebook_personal/appstate.json
// with mode 0600, and this server reuses it. If Facebook invalidates
// the session, tools report it and login.js must be run again.
//
// Unofficial API (ws3-fca, a reverse-engineered web client — the
// maintained successor of the archived facebook-chat-api): it can be
// rate-limited or checkpointed by Meta and violates no law but does
// sit outside Meta's official API terms — use a secondary account,
// exactly like the Zalo Personal bridge advises.

"use strict";

// The chat library logs through console.*; stdout is the MCP channel,
// so EVERYTHING informational is redirected to stderr first.
console.log = (...a) => console.error(...a);
console.info = (...a) => console.error(...a);
console.warn = (...a) => console.error(...a);

const fs = require("fs");
const path = require("path");
const readline = require("readline");
const { fbLogin, currentUserID } = require("./lib");

const PROTOCOL_VERSIONS = ["2024-11-05", "2025-03-26"];
const INBOX_CAP = 200;

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

function appStatePath() {
  if (process.env.FB_APPSTATE_PATH) return process.env.FB_APPSTATE_PATH;
  if (process.env.BOOM_HOME) {
    return path.join(process.env.BOOM_HOME, "facebook_personal", "appstate.json");
  }
  return path.join(__dirname, "appstate.json");
}

let apiPromise = null;
let inbox = [];

function ensureApi() {
  if (apiPromise) return apiPromise;
  apiPromise = new Promise((resolve, reject) => {
    const p = appStatePath();
    if (!fs.existsSync(p)) {
      reject(
        new Error(
          `not logged in: no session at ${p} — run the Facebook Personal login first (channels/facebook-personal/login.js)`
        )
      );
      return;
    }
    let appState;
    try {
      appState = JSON.parse(fs.readFileSync(p, "utf8"));
    } catch (e) {
      reject(new Error(`session file unreadable: ${e.message}`));
      return;
    }
    const options = {
      logLevel: "silent",
      selfListen: false,
      listenEvents: true,
      updatePresence: false,
      userAgent:
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 " +
        "(KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36",
    };
    if (process.env.HTTPS_PROXY || process.env.https_proxy) {
      options.proxy = process.env.HTTPS_PROXY || process.env.https_proxy;
    }
    fbLogin({ appState }, options, (err, api) => {
      if (err) {
        apiPromise = null; // allow a later retry after re-login
        reject(new Error(`facebook session rejected: ${String(err.error || err).slice(0, 200)}`));
        return;
      }
      if (process.env.HTTPS_PROXY || process.env.https_proxy) {
        try {
          api.setOptions({ proxy: process.env.HTTPS_PROXY || process.env.https_proxy });
        } catch {
          /* older builds lack setOptions proxy — login proxy already applied */
        }
      }
      startListening(api);
      resolve(api);
    });
  });
  return apiPromise;
}

function startListening(api) {
  try {
    api.listenMqtt((err, event) => {
      if (err) {
        console.error("fb-personal: listen error", String(err).slice(0, 200));
        return;
      }
      if (event && (event.type === "message" || event.type === "message_reply")) {
        inbox.push({
          thread_id: event.threadID,
          sender_id: event.senderID,
          body: event.body || "",
          message_id: event.messageID,
          timestamp: event.timestamp || null,
          attachments: (event.attachments || []).map((a) => ({
            type: a.type,
            url: a.url || a.largePreviewUrl || undefined,
          })),
        });
        if (inbox.length > INBOX_CAP) inbox = inbox.slice(inbox.length - INBOX_CAP);
      }
    });
  } catch (e) {
    console.error("fb-personal: listenMqtt failed", String(e).slice(0, 200));
  }
}

/// Promisify one callback-style chat-library call.
function call(fn, ...args) {
  return new Promise((resolve, reject) => {
    fn(...args, (err, value) => (err ? reject(new Error(String(err.error || err).slice(0, 300))) : resolve(value)));
  });
}

function requireStr(args, key) {
  const v = args && args[key];
  if (typeof v !== "string" || !v.trim()) throw new Error(`argument "${key}" (string) is required`);
  return v;
}

function optInt(args, key, dflt, min, max) {
  const v = args && args[key];
  if (typeof v !== "number" || !Number.isFinite(v)) return dflt;
  return Math.min(max, Math.max(min, Math.floor(v)));
}

/// Media paths must live inside BOOM_HOME when it is set (same rule
/// as the Zalo bridge) so a bot cannot exfiltrate arbitrary files.
function checkedFile(filePath) {
  const resolved = path.resolve(filePath);
  const home = process.env.BOOM_HOME;
  if (home && !resolved.startsWith(path.resolve(home) + path.sep)) {
    throw new Error("file_path must resolve inside BOOM_HOME");
  }
  if (!fs.existsSync(resolved)) throw new Error(`file not found: ${filePath}`);
  return resolved;
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

const TOOLS = [
  {
    name: "fb_status",
    description:
      "Connection state of the personal Facebook session used by this bridge: whether it is logged in, and the account's user id. Never returns cookies or credentials.",
    inputSchema: { type: "object", properties: {} },
    run: async () => {
      try {
        const api = await ensureApi();
        return { connected: true, user_id: currentUserID(api) };
      } catch (e) {
        return { connected: false, reason: e.message };
      }
    },
  },
  {
    name: "fb_profile",
    description:
      "Basic public info for a Facebook user id (default: the logged-in account): name, profile URL, picture, gender. This is the account's own data API — it cannot fetch private details.",
    inputSchema: {
      type: "object",
      properties: { user_id: { type: "string", description: "User id; omit for the logged-in account" } },
    },
    run: async (args) => {
      const api = await ensureApi();
      const id = (args && args.user_id) || currentUserID(api);
      const info = await call(api.getUserInfo.bind(api), [id]);
      const u = info[id] || {};
      return {
        user_id: id,
        name: u.name,
        profile_url: u.profileUrl,
        thumb_src: u.thumbSrc,
        gender: u.gender,
        is_friend: u.isFriend,
        type: u.type,
      };
    },
  },
  {
    name: "fb_threads",
    description:
      "List the account's recent Messenger threads (1:1 and group chats), most recent first: thread id, name, group flag, participants, unread/message counts, last snippet.",
    inputSchema: {
      type: "object",
      properties: { limit: { type: "integer", description: "Max threads (1-50, default 10)" } },
    },
    run: async (args) => {
      const api = await ensureApi();
      const limit = optInt(args, "limit", 10, 1, 50);
      const threads = await call(api.getThreadList.bind(api), limit, null, []);
      return (threads || []).map((t) => ({
        thread_id: t.threadID,
        name: t.name,
        is_group: !!t.isGroup,
        participant_ids: t.participantIDs,
        unread_count: t.unreadCount,
        message_count: t.messageCount,
        snippet: t.snippet,
        timestamp: t.timestamp,
      }));
    },
  },
  {
    name: "fb_thread_info",
    description:
      "Details of one Messenger thread: name, group flag, participants with nicknames, admin ids, emoji, color, approval mode.",
    inputSchema: {
      type: "object",
      properties: { thread_id: { type: "string" } },
      required: ["thread_id"],
    },
    run: async (args) => {
      const api = await ensureApi();
      const t = await call(api.getThreadInfo.bind(api), requireStr(args, "thread_id"));
      return {
        thread_id: t.threadID,
        name: t.name,
        is_group: !!t.isGroup,
        participant_ids: t.participantIDs,
        nicknames: t.nicknames,
        admin_ids: t.adminIDs,
        emoji: t.emoji,
        color: t.color,
        approval_mode: t.approvalMode,
        message_count: t.messageCount,
      };
    },
  },
  {
    name: "fb_history",
    description:
      "Recent messages of one thread, oldest first: sender id, body, timestamp, message id, attachment types.",
    inputSchema: {
      type: "object",
      properties: {
        thread_id: { type: "string" },
        limit: { type: "integer", description: "Max messages (1-50, default 20)" },
      },
      required: ["thread_id"],
    },
    run: async (args) => {
      const api = await ensureApi();
      const limit = optInt(args, "limit", 20, 1, 50);
      const msgs = await call(api.getThreadHistory.bind(api), requireStr(args, "thread_id"), limit, null);
      return (msgs || [])
        .filter((m) => m && m.type === "message")
        .map((m) => ({
          message_id: m.messageID,
          sender_id: m.senderID,
          body: m.body || "",
          timestamp: m.timestamp,
          attachments: (m.attachments || []).map((a) => a.type),
        }));
    },
  },
  {
    name: "fb_send_message",
    description:
      "Send a text message AS the logged-in personal account to a thread (a user id for 1:1, or a group thread id). Optional mentions: [{tag, user_id}] where tag is the exact substring of the text to link. This really sends — use only when the user asked for this exact message.",
    inputSchema: {
      type: "object",
      properties: {
        thread_id: { type: "string" },
        text: { type: "string" },
        mentions: {
          type: "array",
          items: {
            type: "object",
            properties: { tag: { type: "string" }, user_id: { type: "string" } },
            required: ["tag", "user_id"],
          },
        },
        reply_to: { type: "string", description: "Message id to quote-reply to" },
      },
      required: ["thread_id", "text"],
    },
    run: async (args) => {
      const api = await ensureApi();
      const threadId = requireStr(args, "thread_id");
      const msg = { body: requireStr(args, "text") };
      if (Array.isArray(args.mentions) && args.mentions.length) {
        msg.mentions = args.mentions.map((m) => ({ tag: m.tag, id: m.user_id }));
      }
      const info = await new Promise((resolve, reject) => {
        const cb = (err, v) => (err ? reject(new Error(String(err.error || err).slice(0, 300))) : resolve(v));
        if (args.reply_to) api.sendMessage(msg, threadId, cb, args.reply_to);
        else api.sendMessage(msg, threadId, cb);
      });
      return { sent: true, message_id: info && info.messageID, thread_id: (info && info.threadID) || threadId };
    },
  },
  {
    name: "fb_send_image",
    description:
      "Send an image file from disk to a thread, with an optional caption. The file must resolve inside BOOM_HOME when BOOM_HOME is set.",
    inputSchema: {
      type: "object",
      properties: {
        thread_id: { type: "string" },
        file_path: { type: "string" },
        text: { type: "string", description: "Optional caption" },
      },
      required: ["thread_id", "file_path"],
    },
    run: async (args) => {
      const api = await ensureApi();
      const file = checkedFile(requireStr(args, "file_path"));
      const msg = { body: (args && args.text) || "", attachment: fs.createReadStream(file) };
      const info = await call(api.sendMessage.bind(api), msg, requireStr(args, "thread_id"));
      return { sent: true, message_id: info && info.messageID };
    },
  },
  {
    name: "fb_poll_messages",
    description:
      "Drain the queue of inbound messages received since the last poll (the bridge listens continuously while it runs). Returns and clears up to `limit` messages.",
    inputSchema: {
      type: "object",
      properties: { limit: { type: "integer", description: "Max messages (1-200, default 50)" } },
    },
    run: async (args) => {
      await ensureApi();
      const limit = optInt(args, "limit", 50, 1, 200);
      const out = inbox.slice(0, limit);
      inbox = inbox.slice(limit);
      return { messages: out, remaining: inbox.length };
    },
  },
  {
    name: "fb_friends",
    description: "List the account's Facebook friends (id + name) as the chat API exposes them.",
    inputSchema: { type: "object", properties: {} },
    run: async () => {
      const api = await ensureApi();
      if (typeof api.getFriendsList !== "function") {
        throw new Error("this ws3-fca build does not expose getFriendsList");
      }
      const friends = await call(api.getFriendsList.bind(api));
      return (friends || []).map((f) => ({
        user_id: f.userID,
        name: f.fullName || f.name,
        profile_url: f.profileUrl || f.url,
      }));
    },
  },
  {
    name: "fb_create_group",
    description:
      "Create a new Messenger group chat with the given participant user ids and an optional title, AS the logged-in account. Reports honestly if the underlying library build cannot create groups.",
    inputSchema: {
      type: "object",
      properties: {
        participant_ids: { type: "array", items: { type: "string" }, minItems: 2 },
        title: { type: "string" },
      },
      required: ["participant_ids"],
    },
    run: async (args) => {
      const api = await ensureApi();
      if (typeof api.createNewGroup !== "function") {
        throw new Error("this ws3-fca build does not expose createNewGroup");
      }
      const ids = (args.participant_ids || []).map(String);
      if (ids.length < 2) throw new Error("a group needs at least 2 other participants");
      const threadId = await call(api.createNewGroup.bind(api), ids, (args && args.title) || "");
      return { created: true, thread_id: typeof threadId === "object" ? threadId.threadID : threadId };
    },
  },
  {
    name: "fb_add_to_group",
    description: "Add a user to a Messenger group thread (the account must be a member; some groups need admin approval).",
    inputSchema: {
      type: "object",
      properties: { thread_id: { type: "string" }, user_id: { type: "string" } },
      required: ["thread_id", "user_id"],
    },
    run: async (args) => {
      const api = await ensureApi();
      // ws3-fca 3.5.2 has no addUserToGroup: the equivalent is
      // gcmember("add"|"remove", userIDs, threadID). It reports
      // validation failures as an {type:"error_gc"} result, not an
      // error, so translate that into a thrown error.
      if (typeof api.gcmember !== "function") {
        throw new Error("this ws3-fca build does not expose gcmember (add/remove group member)");
      }
      const res = await call(api.gcmember.bind(api), "add", requireStr(args, "user_id"), requireStr(args, "thread_id"));
      if (res && res.type === "error_gc") throw new Error(res.error || "gcmember add failed");
      return { added: true };
    },
  },
  {
    name: "fb_remove_from_group",
    description: "Remove a user from a Messenger group thread. Destructive and visible to the group — only when the user explicitly asked.",
    inputSchema: {
      type: "object",
      properties: { thread_id: { type: "string" }, user_id: { type: "string" } },
      required: ["thread_id", "user_id"],
    },
    run: async (args) => {
      const api = await ensureApi();
      if (typeof api.gcmember !== "function") {
        throw new Error("this ws3-fca build does not expose gcmember (add/remove group member)");
      }
      const res = await call(api.gcmember.bind(api), "remove", requireStr(args, "user_id"), requireStr(args, "thread_id"));
      if (res && res.type === "error_gc") throw new Error(res.error || "gcmember remove failed");
      return { removed: true };
    },
  },
  {
    name: "fb_rename_group",
    description: "Rename a Messenger group thread (sets the conversation title for everyone).",
    inputSchema: {
      type: "object",
      properties: { thread_id: { type: "string" }, title: { type: "string" } },
      required: ["thread_id", "title"],
    },
    run: async (args) => {
      const api = await ensureApi();
      // ws3-fca 3.5.2 has no setTitle: the equivalent is gcname
      // (same argument order: title, threadID).
      if (typeof api.gcname !== "function") {
        throw new Error("this ws3-fca build does not expose gcname (rename group)");
      }
      await call(api.gcname.bind(api), requireStr(args, "title"), requireStr(args, "thread_id"));
      return { renamed: true };
    },
  },
  {
    name: "fb_set_nickname",
    description: "Set one participant's nickname inside a thread (visible to the whole thread).",
    inputSchema: {
      type: "object",
      properties: {
        thread_id: { type: "string" },
        user_id: { type: "string" },
        nickname: { type: "string" },
      },
      required: ["thread_id", "user_id", "nickname"],
    },
    run: async (args) => {
      const api = await ensureApi();
      // ws3-fca 3.5.2 has no changeNickname: the equivalent is
      // nickname (same argument order: nickname, threadID, userID).
      if (typeof api.nickname !== "function") {
        throw new Error("this ws3-fca build does not expose nickname (set nickname)");
      }
      await call(
        api.nickname.bind(api),
        requireStr(args, "nickname"),
        requireStr(args, "thread_id"),
        requireStr(args, "user_id")
      );
      return { set: true };
    },
  },
  {
    name: "fb_react",
    description: "React to a message with an emoji (e.g. ❤️, 👍, 😆, 😮, 😢, 😡, or empty string to remove the reaction).",
    inputSchema: {
      type: "object",
      properties: { message_id: { type: "string" }, reaction: { type: "string" } },
      required: ["message_id", "reaction"],
    },
    run: async (args) => {
      const api = await ensureApi();
      await call(api.setMessageReaction.bind(api), String(args.reaction || ""), requireStr(args, "message_id"));
      return { reacted: true };
    },
  },
  {
    name: "fb_unsend",
    description:
      "Unsend (recall) a message previously sent by this account. Falls back to deleting it for the account only when true unsend is unavailable in this library build.",
    inputSchema: {
      type: "object",
      properties: { message_id: { type: "string" } },
      required: ["message_id"],
    },
    run: async (args) => {
      const api = await ensureApi();
      const id = requireStr(args, "message_id");
      if (typeof api.unsendMessage === "function") {
        await call(api.unsendMessage.bind(api), id);
        return { unsent: true };
      }
      if (typeof api.deleteMessage === "function") {
        await call(api.deleteMessage.bind(api), id);
        return { unsent: false, deleted_for_self: true };
      }
      throw new Error("this ws3-fca build exposes neither unsendMessage nor deleteMessage");
    },
  },
];

// ---------------------------------------------------------------------------
// JSON-RPC over stdio (NDJSON)
// ---------------------------------------------------------------------------

function send(obj) {
  process.stdout.write(JSON.stringify(obj) + "\n");
}

function result(id, value) {
  send({ jsonrpc: "2.0", id, result: value });
}

function rpcError(id, code, message) {
  send({ jsonrpc: "2.0", id, error: { code, message } });
}

async function handle(msg) {
  const method = msg.method || "";
  const isNotification = msg.id === undefined || msg.id === null || method.startsWith("notifications/");
  if (isNotification) return;
  const id = msg.id;
  const params = msg.params || {};
  try {
    if (method === "initialize") {
      const requested = params.protocolVersion || "";
      result(id, {
        protocolVersion: PROTOCOL_VERSIONS.includes(requested) ? requested : PROTOCOL_VERSIONS[0],
        capabilities: { tools: { listChanged: false } },
        serverInfo: { name: "boom-facebook-personal", version: "0.1.0" },
      });
    } else if (method === "ping") {
      result(id, {});
    } else if (method === "tools/list") {
      result(id, {
        tools: TOOLS.map((t) => ({ name: t.name, description: t.description, inputSchema: t.inputSchema })),
      });
    } else if (method === "tools/call") {
      const tool = TOOLS.find((t) => t.name === params.name);
      if (!tool) return rpcError(id, -32602, `unknown tool: ${params.name}`);
      try {
        const value = await tool.run(params.arguments || {});
        const text = typeof value === "string" ? value : JSON.stringify(value);
        result(id, { content: [{ type: "text", text }] });
      } catch (e) {
        result(id, { content: [{ type: "text", text: String(e.message || e) }], isError: true });
      }
    } else {
      rpcError(id, -32601, `method not found: ${method}`);
    }
  } catch (e) {
    rpcError(id, -32603, String(e && e.message ? e.message : e));
  }
}

const rl = readline.createInterface({ input: process.stdin });
rl.on("line", (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  let msg;
  try {
    msg = JSON.parse(trimmed);
  } catch {
    console.error("fb-personal: ignoring unparseable line");
    return;
  }
  handle(msg).catch((e) => console.error("fb-personal: handler crash", e));
});
rl.on("close", () => process.exit(0));

console.error("fb-personal: MCP server ready (session: " + appStatePath() + ")");
