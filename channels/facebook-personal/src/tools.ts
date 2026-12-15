// The fb_* tools. Names, descriptions and input schemas are the
// bridge's public contract (pinned by test/tools-snapshot.json).
//
// What changed in the TypeScript rewrite is HOW the library is
// called: ws3-fca 3.5.2's core APIs are Promise-only, so tools await
// them directly under a per-call timeout (session.callApi) instead
// of the old callback promisifier — which never fired for
// Promise-only methods (tools hung) and, for sendMessage, landed in
// the replyToMessage parameter slot (every send threw).
//
// Wave 2-F additions (safe batch): friend requests, pin/unpin/list,
// thread theme + emoji, group admin via gcrule, typing indicator,
// deliberate mark-read/seen, sticker search + richer sendMessage
// (sticker/url/emoji/location), editMessage (fire-and-forget,
// labelled as such), shareContact, resolvePhotoUrl, logout. The
// risky batch (story.create, comments, follow, friend.accept /
// suggest) is deliberately NOT here — it needs its own opt-in flag
// decision first.

import * as fs from "fs";
import {
  callApi,
  currentUserID,
  drainInbox,
  ensureApi,
  logoutSession,
  safeDataClone,
  sessionLiveness,
  trimText,
} from "./session";
import type {
  FbApi,
  FbOutgoingMessage,
  FbThread,
} from "./types/ws3-fca-augment";
import {
  checkedFile,
  optBool,
  optInt,
  optStr,
  optStrArray,
  requireBool,
  requireStr,
  type ToolArgs,
} from "./validate";

export interface ToolDef {
  name: string;
  description: string;
  inputSchema: Record<string, unknown>;
  run: (args: ToolArgs) => Promise<unknown>;
}

/**
 * adminIDs is not one shape in 3.5.2: getThreadList maps the raw
 * GraphQL entries to id strings, getThreadInfo passes the entries
 * (objects with an `id`) through untouched. Both thread tools share
 * this normaliser so every thread the bridge reports has exactly
 * one admin_ids shape: an array of id strings.
 */
function adminIdList(t: FbThread): string[] {
  const out: string[] = [];
  for (const a of t.adminIDs || []) {
    if (typeof a === "string" && a) out.push(a);
    else if (a && typeof a === "object" && a.id !== undefined && a.id !== null) {
      out.push(String(a.id));
    }
  }
  return out;
}

/** The one thread-info shape, shared by the single + batch paths. */
function mapThreadInfo(t: FbThread): Record<string, unknown> {
  return {
    thread_id: t.threadID,
    name: t.name,
    is_group: !!t.isGroup,
    participant_ids: t.participantIDs,
    nicknames: t.nicknames,
    admin_ids: adminIdList(t),
    emoji: t.emoji,
    color: t.color,
    approval_mode: t.approvalMode,
    message_count: t.messageCount,
  };
}

/** A required enum-ish string argument, validated against a list. */
function requireChoice(args: ToolArgs, key: string, choices: string[]): string {
  const v = requireStr(args, key);
  if (!choices.includes(v)) {
    throw new Error(`argument "${key}" must be one of: ${choices.join(", ")}`);
  }
  return v;
}

/** An optional enum-ish string argument with a default. */
function optChoice(
  args: ToolArgs,
  key: string,
  choices: string[],
  dflt: string
): string {
  const v = optStr(args, key);
  if (v === undefined) return dflt;
  if (!choices.includes(v)) {
    throw new Error(`argument "${key}" must be one of: ${choices.join(", ")}`);
  }
  return v;
}

export const TOOLS: ToolDef[] = [
  {
    name: "fb_status",
    description:
      "Connection state of the personal Facebook session used by this bridge: whether it is logged in, and the account's user id. Never returns cookies or credentials.",
    inputSchema: { type: "object", properties: {} },
    run: async () => {
      try {
        const api = await ensureApi();
        // Extra liveness fields: mqtt_connected is read from the
        // library session ctx (api.ctx.mqttClient.connected) when
        // the build exposes it, last_event_at is the timestamp of
        // the most recent listen event of any type.
        return {
          connected: true,
          user_id: currentUserID(api),
          ...sessionLiveness(api),
        };
      } catch (e) {
        return {
          connected: false,
          reason: e instanceof Error ? e.message : String(e),
          ...sessionLiveness(null),
        };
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
      const id = optStr(args, "user_id") || currentUserID(api);
      if (!id) throw new Error("could not determine the account user id");
      // 3.5.2: a single string id returns an { id: info } map; the
      // picture field is profilePicUrl (bridge maps it to thumb_src).
      const info = await callApi(api.getUserInfo(id));
      const u = info[id] || {};
      return {
        user_id: id,
        name: u.name,
        profile_url: u.profileUrl,
        thumb_src: u.profilePicUrl ?? u.thumbSrc,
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
      // The tag selects the folder: [] is not the library default and
      // can return nothing — "INBOX" is the recent-threads folder.
      const threads = await callApi(api.getThreadList(limit, null, ["INBOX"]));
      return (threads || []).map((t) => ({
        thread_id: t.threadID,
        name: t.name,
        is_group: !!t.isGroup,
        participant_ids: t.participantIDs,
        admin_ids: adminIdList(t),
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
      "Details of one Messenger thread — or several at once with thread_ids (max 10): name, group flag, participants with nicknames, admin ids, emoji, color, approval mode. With thread_ids the result is {threads: {<thread id>: info}}.",
    inputSchema: {
      type: "object",
      properties: {
        thread_id: { type: "string" },
        thread_ids: {
          type: "array",
          items: { type: "string" },
          description: "Batch form: up to 10 thread ids; result is keyed by thread id",
        },
      },
    },
    run: async (args) => {
      const api = await ensureApi();
      const batch = optStrArray(args, "thread_ids", 10);
      if (batch && batch.length) {
        // Native batch in 3.5.2: an id array resolves to a map.
        const byId = await callApi(api.getThreadInfo([...new Set(batch)]));
        const threads: Record<string, unknown> = {};
        for (const [id, t] of Object.entries(byId || {})) {
          if (t) threads[id] = mapThreadInfo(t);
        }
        return { threads };
      }
      const single = optStr(args, "thread_id");
      if (!single) {
        throw new Error('argument "thread_id" (string) or "thread_ids" (array) is required');
      }
      const t = await callApi(api.getThreadInfo(single));
      if (!t) throw new Error(`thread not found: ${single}`);
      return mapThreadInfo(t);
    },
  },
  {
    name: "fb_history",
    description:
      "Recent history of one thread, oldest first: messages (with reactions, mentions and the quoted original for replies) and thread event rows (renames, member changes, pins…) marked type \"event\".",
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
      const msgs = await callApi(
        api.getThreadHistory(requireStr(args, "thread_id"), limit, null)
      );
      const out: Array<Record<string, unknown>> = [];
      for (const m of msgs || []) {
        if (!m) continue;
        if (m.type === "message" || m.type === "message_reply") {
          // The pre-Wave-2 filter dropped everything that was not a
          // plain message, so replies lost their quoted original
          // and reactions/mentions never reached the bots at all.
          const row: Record<string, unknown> = {
            type: m.type,
            message_id: m.messageID,
            sender_id: m.senderID,
            body: m.body || "",
            timestamp: m.timestamp,
            attachments: (m.attachments || []).map((a) => a.type),
          };
          if (m.mentions && Object.keys(m.mentions).length) {
            row["mentions"] = m.mentions;
          }
          if (m.messageReactions && m.messageReactions.length) {
            row["message_reactions"] = m.messageReactions.map((r) => ({
              reaction: r.reaction,
              user_id: r.userID,
            }));
          }
          if (m.messageReply) {
            row["message_reply"] = {
              message_id: m.messageReply.messageID,
              sender_id: m.messageReply.senderID,
              body: trimText(m.messageReply.body),
            };
          }
          out.push(row);
        } else if (m.type === "event") {
          out.push({
            type: "event",
            message_id: m.messageID,
            sender_id: m.senderID ?? m.author,
            timestamp: m.timestamp,
            log_message_type: m.logMessageType,
            // The GraphQL formatter carries the event text in
            // `snippet`; the delta formatter uses logMessageBody.
            log_message_body: trimText(m.logMessageBody ?? m.snippet),
          });
        }
        // Other row types ("unknown" formatter fallbacks) are
        // library error placeholders, not history — skip them.
      }
      return out;
    },
  },
  {
    name: "fb_send_message",
    description:
      "Send a message AS the logged-in personal account to a thread (a user id for 1:1, or a group thread id): text, and optionally a sticker (sticker_id, e.g. from fb_stickers_search), a shared link (url), a big emoji (emoji + emoji_size), or a location. Optional mentions: [{tag, user_id}] where tag is the exact substring of the text to link. This really sends — use only when the user asked for this exact message.",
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
        sticker_id: { type: "string", description: "Sticker id to attach (see fb_stickers_search)" },
        url: { type: "string", description: "Link to share with a preview card" },
        emoji: { type: "string", description: "A single emoji sent big (replaces the text body, per the library)" },
        emoji_size: { type: "string", description: "\"small\", \"medium\" (default) or \"large\"; only with emoji" },
        location: {
          type: "object",
          properties: {
            latitude: { type: "number" },
            longitude: { type: "number" },
          },
          required: ["latitude", "longitude"],
          description: "Location pin to attach",
        },
      },
      required: ["thread_id", "text"],
    },
    run: async (args) => {
      const api = await ensureApi();
      const threadId = requireStr(args, "thread_id");
      const msg: FbOutgoingMessage = { body: requireStr(args, "text") };
      const mentions = args && args["mentions"];
      if (Array.isArray(mentions) && mentions.length) {
        msg.mentions = (mentions as Array<{ tag: string; user_id: string }>).map(
          (m) => ({ tag: m.tag, id: m.user_id })
        );
      }
      // Sticker: the runtime message prop is `sticker` on both send
      // paths (sendMessage maps it to the form field sticker_id;
      // sendMessageMqtt maps it to the payload field sticker_id).
      // This tool uses sendMessage because it is the one path that
      // also covers url shares, hot emoji, location, mentions and
      // quote-replies in a single call.
      const stickerId = optStr(args, "sticker_id");
      if (stickerId) msg.sticker = stickerId;
      const url = optStr(args, "url");
      if (url) msg.url = url;
      const emoji = optStr(args, "emoji");
      if (emoji) {
        msg.emoji = emoji;
        msg.emojiSize = optChoice(
          args,
          "emoji_size",
          ["small", "medium", "large"],
          "medium"
        ) as FbOutgoingMessage["emojiSize"];
      } else if (optStr(args, "emoji_size")) {
        throw new Error('argument "emoji_size" only applies together with "emoji"');
      }
      const loc = args && args["location"];
      if (loc !== undefined && loc !== null) {
        if (typeof loc !== "object" || Array.isArray(loc)) {
          throw new Error('argument "location" must be an object {latitude, longitude}');
        }
        const la = (loc as Record<string, unknown>)["latitude"];
        const lo = (loc as Record<string, unknown>)["longitude"];
        if (
          typeof la !== "number" || !Number.isFinite(la) ||
          typeof lo !== "number" || !Number.isFinite(lo)
        ) {
          throw new Error('argument "location" needs numeric latitude and longitude');
        }
        msg.location = { latitude: la, longitude: lo };
      }
      // Runtime signature: sendMessage(msg, threadID, replyToMessage?,
      // isSingleUser?) — Promise-only, no callback slot.
      const info = await callApi(
        api.sendMessage(msg, threadId, optStr(args, "reply_to"))
      );
      return { sent: true, message_id: info && info.messageID, thread_id: (info && info.threadID) || threadId };
    },
  },
  {
    name: "fb_send_image",
    description:
      "Send an image file from disk to a thread, with an optional caption. The file must resolve inside DIAS_HOME when DIAS_HOME is set.",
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
      const msg: FbOutgoingMessage = {
        body: optStr(args, "text") || "",
        attachment: fs.createReadStream(file),
      };
      const info = await callApi(api.sendMessage(msg, requireStr(args, "thread_id")));
      return { sent: true, message_id: info && info.messageID };
    },
  },
  {
    name: "fb_poll_messages",
    description:
      "Drain the queue of inbound events received since the last poll (the bridge listens continuously while it runs): messages and replies, plus reactions, unsends, thread events, read receipts and typing notifications, each tagged with a `type`. Returns and clears up to `limit` events.",
    inputSchema: {
      type: "object",
      properties: { limit: { type: "integer", description: "Max messages (1-200, default 50)" } },
    },
    run: async (args) => {
      await ensureApi();
      const limit = optInt(args, "limit", 50, 1, 200);
      return drainInbox(limit);
    },
  },
  {
    name: "fb_friends",
    description: "List the account's Facebook friends (id + name) as the chat API exposes them.",
    inputSchema: { type: "object", properties: {} },
    run: async () => {
      const api = await ensureApi();
      // 3.5.2 has no getFriendsList — the friend module is the API.
      const friends = await callApi(api.friend.list());
      return {
        friends: (friends || []).map((f) => ({
          user_id: f.userID,
          name: f.name,
          profile_picture: f.profilePicture,
          url: f.url,
        })),
      };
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
      // Honest guard, kept from the pre-TS bridge: ws3-fca 3.5.2 has
      // NO group-creation API, so this throws on every current build.
      // The runtime check stays so a future build that grows the
      // method would be used rather than assumed away.
      const raw = api as unknown as Record<string, unknown>;
      if (typeof raw["createNewGroup"] !== "function") {
        throw new Error("this ws3-fca build does not expose createNewGroup");
      }
      const rawIds = args && args["participant_ids"];
      const ids = (Array.isArray(rawIds) ? rawIds : []).map(String);
      if (ids.length < 2) throw new Error("a group needs at least 2 other participants");
      const create = raw["createNewGroup"] as (
        participantIDs: string[],
        title: string
      ) => Promise<unknown>;
      const threadId = await callApi(create(ids, optStr(args, "title") || ""));
      return {
        created: true,
        thread_id:
          typeof threadId === "object" && threadId !== null
            ? (threadId as { threadID?: string }).threadID
            : threadId,
      };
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
      const res = await callApi(
        api.gcmember("add", requireStr(args, "user_id"), requireStr(args, "thread_id"))
      );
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
      const res = await callApi(
        api.gcmember("remove", requireStr(args, "user_id"), requireStr(args, "thread_id"))
      );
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
      await callApi(api.gcname(requireStr(args, "title"), requireStr(args, "thread_id")));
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
      await callApi(
        api.nickname(
          requireStr(args, "nickname"),
          requireStr(args, "thread_id"),
          requireStr(args, "user_id")
        )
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
      const reaction = args && typeof args["reaction"] === "string" ? (args["reaction"] as string) : "";
      await callApi(api.setMessageReaction(reaction, requireStr(args, "message_id")));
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
        await callApi(api.unsendMessage(id));
        return { unsent: true };
      }
      if (typeof api.deleteMessage === "function") {
        await callApi(api.deleteMessage(id));
        return { unsent: false, deleted_for_self: true };
      }
      throw new Error("this ws3-fca build exposes neither unsendMessage nor deleteMessage");
    },
  },
  {
    name: "fb_friend_requests",
    description:
      "List the account's incoming Facebook friend requests (who asked, with profile picture and social context). Listing only — accepting a request is a public social action and is deliberately not exposed by this bridge.",
    inputSchema: { type: "object", properties: {} },
    run: async () => {
      const api = await ensureApi();
      if (!api.friend || typeof api.friend.requests !== "function") {
        throw new Error("this ws3-fca build does not expose friend.requests");
      }
      const requests = await callApi(api.friend.requests());
      return {
        requests: (requests || []).map((r) => ({
          user_id: r.userID,
          name: r.name,
          profile_picture: r.profilePicture,
          social_context: r.socialContext,
          url: r.url,
        })),
      };
    },
  },
  {
    name: "fb_pin_message",
    description:
      "Pin or unpin a message in a thread, or list pinned-message state. Note: this library build has no parsed pinned-list API — action \"list\" returns the thread's raw lightspeed payload exactly as the library produces it.",
    inputSchema: {
      type: "object",
      properties: {
        thread_id: { type: "string" },
        action: { type: "string", description: "\"pin\", \"unpin\" or \"list\"" },
        message_id: { type: "string", description: "Required for pin/unpin" },
      },
      required: ["thread_id", "action"],
    },
    run: async (args) => {
      const api = await ensureApi();
      if (typeof api.pinMessage !== "function") {
        throw new Error("this ws3-fca build does not expose pinMessage");
      }
      const threadId = requireStr(args, "thread_id");
      const action = requireChoice(args, "action", ["pin", "unpin", "list"]) as
        | "pin"
        | "unpin"
        | "list";
      if (action === "list") {
        const raw = await callApi(api.pinMessage("list", threadId));
        return { thread_id: threadId, pinned_state: safeDataClone(raw) ?? null };
      }
      const messageId = requireStr(args, "message_id");
      await callApi(api.pinMessage(action, threadId, messageId));
      return { pinned: action === "pin", thread_id: threadId, message_id: messageId };
    },
  },
  {
    name: "fb_thread_theme",
    description:
      "Set a thread's colour theme by name (matched case-insensitively, e.g. \"lavender\"), or list the available themes with action \"list\".",
    inputSchema: {
      type: "object",
      properties: {
        thread_id: { type: "string" },
        theme: { type: "string", description: "Theme name to apply" },
        action: { type: "string", description: "\"list\" to list themes instead of setting one" },
      },
      required: ["thread_id"],
    },
    run: async (args) => {
      const api = await ensureApi();
      if (typeof api.theme !== "function") {
        throw new Error("this ws3-fca build does not expose theme");
      }
      const threadId = requireStr(args, "thread_id");
      const action = optStr(args, "action");
      const themeName = optStr(args, "theme");
      if ((action !== undefined && action !== "list") || (action === undefined && !themeName)) {
        if (action !== undefined && action !== "list") {
          throw new Error('argument "action" must be "list" when given');
        }
        throw new Error('argument "theme" (string) is required unless action is "list"');
      }
      if (action === "list" || !themeName) {
        const themes = (await callApi(api.theme("list", threadId))) as
          | Array<{ id: string; name?: string; description?: string }>
          | undefined;
        return {
          themes: (themes || []).map((t) => ({
            id: t.id,
            name: t.name,
            description: t.description,
          })),
        };
      }
      const res = await callApi(api.theme(themeName, threadId));
      return { set: true, theme: themeName, result: safeDataClone(res) ?? null };
    },
  },
  {
    name: "fb_thread_emoji",
    description: "Set a thread's default quick-reaction emoji (the big like button, e.g. ❤️ or 🔥).",
    inputSchema: {
      type: "object",
      properties: {
        thread_id: { type: "string" },
        emoji: { type: "string" },
      },
      required: ["thread_id", "emoji"],
    },
    run: async (args) => {
      const api = await ensureApi();
      if (typeof api.emoji !== "function") {
        throw new Error("this ws3-fca build does not expose emoji (thread emoji)");
      }
      const threadId = requireStr(args, "thread_id");
      const emoji = requireStr(args, "emoji");
      await callApi(api.emoji(emoji, threadId));
      return { set: true, emoji, thread_id: threadId };
    },
  },
  {
    name: "fb_group_admin",
    description:
      "Promote a member to group admin, or demote an admin back to member, in a Messenger group thread. SENSITIVE group-administration operation: it changes who controls the group and is visible to its members — only when the user explicitly asked for this exact change.",
    inputSchema: {
      type: "object",
      properties: {
        thread_id: { type: "string" },
        user_id: { type: "string" },
        action: { type: "string", description: "\"promote\" or \"demote\"" },
      },
      required: ["thread_id", "user_id", "action"],
    },
    run: async (args) => {
      const api = await ensureApi();
      if (typeof api.gcrule !== "function") {
        throw new Error("this ws3-fca build does not expose gcrule (group admin)");
      }
      const action = requireChoice(args, "action", ["promote", "demote"]);
      const userId = requireStr(args, "user_id");
      const threadId = requireStr(args, "thread_id");
      // gcrule reports validation failures (not a group, already an
      // admin, not an admin…) as an {type:"error_gc_rule"} RESULT,
      // exactly like gcmember's error_gc — translate it to a throw.
      const res = await callApi(
        api.gcrule(action === "promote" ? "admin" : "unadmin", userId, threadId)
      );
      if (res && res.type === "error_gc_rule") {
        throw new Error(res.error || `gcrule ${action} failed`);
      }
      return { promoted: action === "promote", user_id: userId, thread_id: threadId };
    },
  },
  {
    name: "fb_typing",
    description: "Show or hide the \"typing…\" indicator in a thread, AS the logged-in account.",
    inputSchema: {
      type: "object",
      properties: {
        thread_id: { type: "string" },
        typing: { type: "boolean", description: "true to show typing, false to hide" },
      },
      required: ["thread_id", "typing"],
    },
    run: async (args) => {
      const api = await ensureApi();
      if (typeof api.sendTypingIndicator !== "function") {
        throw new Error("this ws3-fca build does not expose sendTypingIndicator");
      }
      const typing = requireBool(args, "typing");
      await callApi(api.sendTypingIndicator(typing, requireStr(args, "thread_id")));
      return { typing };
    },
  },
  {
    name: "fb_mark_read",
    description:
      "Deliberately mark messages as read/seen — the deliberate counterpart of the bridge's disabled auto-marking. action \"read\" marks one thread read. action \"seen\" marks EVERYTHING seen up to now: this library's markAsSeen is account-wide, it cannot mark a single thread seen.",
    inputSchema: {
      type: "object",
      properties: {
        thread_id: { type: "string" },
        action: { type: "string", description: "\"read\" (default, one thread) or \"seen\" (account-wide)" },
      },
      required: ["thread_id"],
    },
    run: async (args) => {
      const api = await ensureApi();
      const threadId = requireStr(args, "thread_id");
      const action = optChoice(args, "action", ["read", "seen"], "read");
      if (action === "read") {
        if (typeof api.markAsRead !== "function") {
          throw new Error("this ws3-fca build does not expose markAsRead");
        }
        // 3.5.2 quirk: markAsRead RESOLVES with the error object on
        // failure instead of rejecting — check the value.
        const res = await callApi(api.markAsRead(threadId, true));
        if (res instanceof Error) throw res;
        if (res && typeof res === "object" && "error" in res) {
          throw new Error(String((res as { error: unknown }).error));
        }
        return { marked: "read", thread_id: threadId };
      }
      if (typeof api.markAsSeen !== "function") {
        throw new Error("this ws3-fca build does not expose markAsSeen");
      }
      await callApi(api.markAsSeen(Date.now()));
      return {
        marked: "seen",
        thread_id: threadId,
        scope: "account-wide (this library build has no per-thread seen)",
      };
    },
  },
  {
    name: "fb_stickers_search",
    description: "Search Facebook's sticker catalogue by keyword; results carry the sticker ids fb_send_message accepts as sticker_id.",
    inputSchema: {
      type: "object",
      properties: { query: { type: "string" } },
      required: ["query"],
    },
    run: async (args) => {
      const api = await ensureApi();
      if (!api.stickers || typeof api.stickers.search !== "function") {
        throw new Error("this ws3-fca build does not expose stickers.search");
      }
      const stickers = await callApi(api.stickers.search(requireStr(args, "query")));
      return {
        stickers: (stickers || []).map((s) => ({
          id: s.stickerID ?? s.ID,
          url: s.url,
          animated_url: s.animatedUrl,
          pack_id: s.packID,
          label: s.label,
        })),
      };
    },
  },
  {
    name: "fb_edit_message",
    description:
      "Edit the text of a message this account previously sent. FIRE-AND-FORGET: the library publishes the edit over MQTT and provides NO confirmation that it was applied — the result therefore reports confirmed:false. Do not claim the edit succeeded beyond \"sent\".",
    inputSchema: {
      type: "object",
      properties: {
        message_id: { type: "string" },
        text: { type: "string", description: "Replacement text" },
      },
      required: ["message_id", "text"],
    },
    run: async (args) => {
      const api = await ensureApi();
      if (typeof api.editMessage !== "function") {
        throw new Error("this ws3-fca build does not expose editMessage");
      }
      const text = requireStr(args, "text");
      const messageId = requireStr(args, "message_id");
      // Synchronous in 3.5.2 (throws synchronously when MQTT is
      // down); deferred into a promise so callApi can bound it and
      // the sync throw becomes a normal tool error.
      await callApi(
        Promise.resolve().then(() => {
          api.editMessage(text, messageId);
        })
      );
      return { sent: true, confirmed: false };
    },
  },
  {
    name: "fb_share_contact",
    description:
      "Share a user's contact card into a thread, with an optional accompanying text. Fire-and-forget over MQTT like the library implements it — the result reports confirmed:false.",
    inputSchema: {
      type: "object",
      properties: {
        thread_id: { type: "string" },
        user_id: { type: "string", description: "User whose contact card to share" },
        text: { type: "string", description: "Optional accompanying text" },
      },
      required: ["thread_id", "user_id"],
    },
    run: async (args) => {
      const api = await ensureApi();
      if (typeof api.shareContact !== "function") {
        throw new Error("this ws3-fca build does not expose shareContact");
      }
      const threadId = requireStr(args, "thread_id");
      const userId = requireStr(args, "user_id");
      const text = optStr(args, "text") || "";
      // Runtime argument order is (text, senderID, threadID) and the
      // call is a synchronous MQTT publish (see fb_edit_message).
      await callApi(
        Promise.resolve().then(() => {
          api.shareContact(text, userId, threadId);
        })
      );
      return { shared: true, confirmed: false };
    },
  },
  {
    name: "fb_resolve_photo",
    description: "Resolve a Facebook photo id to its direct image URL.",
    inputSchema: {
      type: "object",
      properties: { photo_id: { type: "string" } },
      required: ["photo_id"],
    },
    run: async (args) => {
      const api = await ensureApi();
      if (typeof api.resolvePhotoUrl !== "function") {
        throw new Error("this ws3-fca build does not expose resolvePhotoUrl");
      }
      const url = await callApi(api.resolvePhotoUrl(requireStr(args, "photo_id")));
      return { url };
    },
  },
  {
    name: "fb_logout",
    description:
      "Log the personal Facebook session OUT: ends the session server-side at Facebook and deletes the local session + inbox files. The account must be logged in again from scratch (browser login or cookie import) before any other tool works. Requires confirm:true.",
    inputSchema: {
      type: "object",
      properties: {
        confirm: { type: "boolean", description: "Must be true — this destroys the session" },
      },
      required: ["confirm"],
    },
    run: async (args) => {
      if (optBool(args, "confirm") !== true) {
        throw new Error(
          "fb_logout requires confirm:true — it ends the Facebook session server-side and deletes the local session"
        );
      }
      const res = await logoutSession();
      return { logged_out: true, server_confirmed: res.server_confirmed };
    },
  },
];
