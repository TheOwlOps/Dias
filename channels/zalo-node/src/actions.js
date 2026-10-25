// Action registry — the zaloclaw-style action surface of the bridge,
// exposed via POST /action and GET /actions.
//
// Organisation and naming follow monas-team/zaloclaw's published
// 153-action reference (docs/actions.md, MIT). Implementations here
// are written independently against the public zca-js API docs
// (zca-js.tdung.com). Actions whose zca-js method name could not be
// confirmed from the docs are dispatched through `call()` with a list
// of candidate method names: if the installed zca-js build exposes
// none of them, the action answers 501 with the names tried — never a
// fake success. Truly unavailable capabilities (deprecated Zalo
// endpoints, OpenClaw-only self-update) also answer honestly.

import fs from "node:fs";
import path from "node:path";
import { Reactions, MuteAction } from "zca-js";
import {
  THREAD_USER,
  THREAD_GROUP,
  parseThreadType,
  buildMentions,
  parseStyledText,
  safePath,
  extractUidFromZaloLink,
  ensureDir,
} from "./util.js";

export class HttpError extends Error {
  constructor(status, message) {
    super(message);
    this.status = status;
  }
}

const IMG_EXTS = [".jpg", ".jpeg", ".png", ".gif", ".webp"];
const FILE_EXTS = [
  ".pdf", ".doc", ".docx", ".xls", ".xlsx", ".ppt", ".pptx",
  ".txt", ".csv", ".zip", ".rar", ".mp4", ".mp3", ".m4a",
];
const MAX_DOWNLOAD = 25 * 1024 * 1024;

const REACTION_KEYS = {
  heart: "HEART", like: "LIKE", haha: "HAHA", wow: "WOW",
  cry: "CRY", angry: "ANGRY", none: "NONE",
  "❤️": "HEART", "👍": "LIKE", "😂": "HAHA", "😆": "HAHA",
  "😮": "WOW", "😭": "CRY", "😡": "ANGRY",
};
const REACTION_FALLBACK = {
  HEART: "/-heart", LIKE: "/-strong", HAHA: ":>", WOW: ":o",
  CRY: ":-((", ANGRY: ":-h", NONE: "",
};

function reactionIcon(input) {
  const raw = String(input ?? "").trim();
  const key =
    REACTION_KEYS[raw.toLowerCase()] || REACTION_KEYS[raw] || "HEART";
  return (Reactions && Reactions[key]) || REACTION_FALLBACK[key];
}

/** Call the first candidate method that exists on the api object. */
async function call(api, names, ...args) {
  for (const name of names) {
    if (api && typeof api[name] === "function") {
      return api[name](...args);
    }
  }
  throw new HttpError(
    501,
    `zca-js build does not expose any of: ${names.join(", ")}`,
  );
}

export function createActions(ctx) {
  const actions = new Map();
  const def = (name, desc, run) => actions.set(name, { name, desc, run });

  const api = () => {
    const a = ctx.getApi();
    if (!a) throw new HttpError(503, "not connected to Zalo");
    return a;
  };
  const ttOf = (p) => {
    if (typeof p.isGroup === "boolean") {
      return p.isGroup
        ? { name: "group", type: THREAD_GROUP }
        : { name: "user", type: THREAD_USER };
    }
    const tt = parseThreadType(p.thread_type ?? p.threadType);
    if (!tt) throw new HttpError(400, "thread_type must be 'user' or 'group'");
    return tt;
  };
  const threadIdOf = (p) => {
    const id = String(p.threadId ?? p.to ?? p.groupId ?? "");
    if (!id) throw new HttpError(400, "threadId is required");
    return id;
  };

  /** Resolve a send attachment: local path inside $BOOM_HOME, or an
   *  http(s) URL downloaded into the bridge tmp dir (size-capped). */
  async function resolveAttachment(p, allowedExts) {
    if (p.filePath || p.file_path) {
      const f = safePath(ctx.config, p.filePath || p.file_path, allowedExts);
      if (!f) {
        throw new HttpError(400, "file_path invalid or outside $BOOM_HOME");
      }
      return { file: f, cleanup: false };
    }
    if (p.url) {
      const u = new URL(p.url);
      if (u.protocol !== "http:" && u.protocol !== "https:") {
        throw new HttpError(400, "url must be http(s)");
      }
      const tmpDir = path.join(ctx.config.stateDir, "tmp");
      ensureDir(tmpDir);
      const name =
        path.basename(u.pathname).replace(/[^0-9A-Za-z._-]/g, "_") || "file";
      const dest = path.join(tmpDir, `${Date.now()}-${name}`);
      const res = await fetch(u, {
        signal: AbortSignal.timeout(20_000),
        redirect: "follow",
      });
      if (!res.ok) throw new HttpError(502, `download failed: HTTP ${res.status}`);
      const buf = Buffer.from(await res.arrayBuffer());
      if (buf.length > MAX_DOWNLOAD) {
        throw new HttpError(400, "downloaded file too large (>25MB)");
      }
      fs.writeFileSync(dest, buf);
      return { file: dest, cleanup: true };
    }
    throw new HttpError(400, "filePath or url is required");
  }

  async function sendWithAttachment(p, allowedExts, captionKey = "caption") {
    const a = api();
    const tt = ttOf(p);
    const threadId = threadIdOf(p);
    const { file, cleanup } = await resolveAttachment(p, allowedExts);
    try {
      return await a.sendMessage(
        { msg: String(p[captionKey] ?? p.message ?? ""), attachments: [file] },
        threadId,
        tt.type,
      );
    } finally {
      if (cleanup) fs.promises.unlink(file).catch(() => {});
    }
  }

  // ---------------------------------------------------------------
  // Messaging (16)
  // ---------------------------------------------------------------
  def("send", "Send a text message", async (p) => {
    const a = api();
    const tt = ttOf(p);
    const threadId = threadIdOf(p);
    const message = String(p.message ?? p.text ?? "");
    if (!message) throw new HttpError(400, "message is required");
    const { text, mentions } = buildMentions(message, p.mentions);
    const content = { msg: text, mentions };
    if (p.urgency !== undefined) content.urgency = Number(p.urgency);
    if (p.messageTtl !== undefined) content.ttl = Number(p.messageTtl);
    if (p.quote) content.quote = p.quote;
    return a.sendMessage(content, threadId, tt.type);
  });

  def("send-styled", "Send rich text (**bold** *italic* __underline__ ~~strike~~ c_HEX)", async (p) => {
    const a = api();
    const tt = ttOf(p);
    const threadId = threadIdOf(p);
    const message = String(p.message ?? "");
    if (!message) throw new HttpError(400, "message is required");
    if (Array.isArray(p.styles)) {
      return a.sendMessage({ msg: message, styles: p.styles }, threadId, tt.type);
    }
    const { msg, styles } = parseStyledText(message);
    const { text, mentions } = buildMentions(msg, p.mentions);
    return a.sendMessage({ msg: text, styles, mentions }, threadId, tt.type);
  });

  def("send-image", "Send an image (filePath inside $BOOM_HOME or url)", (p) =>
    sendWithAttachment(p, IMG_EXTS),
  );
  def("send-file", "Send a file (filePath inside $BOOM_HOME or url)", (p) =>
    sendWithAttachment(p, FILE_EXTS),
  );

  def("send-video", "Send a video by URL", async (p) => {
    const a = api();
    const tt = ttOf(p);
    const vid = {
      videoUrl: String(p.url ?? p.videoUrl ?? ""),
      thumbnailUrl: p.thumbnailUrl,
      duration: p.duration,
      width: p.width,
      height: p.height,
    };
    if (!vid.videoUrl) throw new HttpError(400, "url is required");
    return call(a, ["sendVideo"], vid, threadIdOf(p), tt.type);
  });

  def("send-voice", "Send a voice message (filePath or URL)", async (p) => {
    const a = api();
    const tt = ttOf(p);
    const voiceUrl = p.voiceUrl || p.url || p.filePath || p.file_path;
    if (!voiceUrl) throw new HttpError(400, "voiceUrl/filePath is required");
    return call(a, ["sendVoice"], { voiceUrl: String(voiceUrl) }, threadIdOf(p), tt.type);
  });

  def("send-link", "Send a URL with link preview", async (p) => {
    const a = api();
    const tt = ttOf(p);
    const link = String(p.url ?? p.link ?? "");
    if (!link) throw new HttpError(400, "url is required");
    return call(a, ["sendLink"], { link }, threadIdOf(p), tt.type);
  });

  def("send-sticker", "Send a sticker by keyword or stickerId/stickerCateId", async (p) => {
    const a = api();
    const tt = ttOf(p);
    const threadId = threadIdOf(p);
    let sticker = null;
    if (p.stickerId) {
      sticker = { id: p.stickerId, cateId: p.stickerCateId, type: p.stickerType };
    } else if (p.keyword) {
      const found = await call(a, ["searchSticker"], String(p.keyword));
      const list = found?.stickers ?? found ?? [];
      if (Array.isArray(list) && list.length > 0) sticker = list[0];
    }
    if (!sticker) throw new HttpError(404, "no sticker found");
    return call(
      a,
      ["sendSticker"],
      { id: sticker.id, cateId: sticker.cateId, type: sticker.type },
      threadId,
      tt.type,
    );
  });

  def("send-card", "Send a contact card", async (p) => {
    const a = api();
    const tt = ttOf(p);
    const userId = String(p.userId ?? "");
    if (!userId) throw new HttpError(400, "userId is required");
    return call(a, ["sendCard"], { userId }, threadIdOf(p), tt.type);
  });

  def("send-bank-card", "Send a bank card", async (p) => {
    const a = api();
    const tt = ttOf(p);
    return call(
      a,
      ["sendBankCard"],
      {
        number: String(p.numAccBank ?? p.number ?? ""),
        code: String(p.binBank ?? p.code ?? ""),
        name: String(p.nameAccBank ?? p.name ?? ""),
      },
      threadIdOf(p),
      tt.type,
    );
  });

  def("send-typing", "Show typing indicator", async (p) => {
    const a = api();
    const tt = ttOf(p);
    return call(a, ["sendTypingEvent"], threadIdOf(p), tt.type);
  });

  def("send-to-stranger", "Message a non-friend (subject to their privacy settings)", async (p) => {
    const a = api();
    const userId = String(p.threadId ?? p.userId ?? "");
    const message = String(p.message ?? "");
    if (!userId || !message) {
      throw new HttpError(400, "threadId (userId) and message are required");
    }
    return a.sendMessage({ msg: message }, userId, THREAD_USER);
  });

  def("forward-message", "Forward a text message to multiple threads", async (p) => {
    const a = api();
    const tt = ttOf(p);
    const threadIds = (p.threadIds ?? []).map(String);
    if (!threadIds.length || !p.message) {
      throw new HttpError(400, "message and threadIds[] are required");
    }
    return call(
      a,
      ["forwardMessage"],
      { message: String(p.message), threadIds },
      tt.type,
    );
  });

  def("delete-message", "Delete a message (onlyMe default true)", async (p) => {
    const a = api();
    const tt = ttOf(p);
    const dest = {
      data: {
        cliMsgId: String(p.cliMsgId ?? ""),
        msgId: String(p.msgId ?? ""),
        uidFrom: String(p.uidFrom ?? ctx.state.selfProfile?.userId ?? ""),
      },
      threadId: threadIdOf(p),
      type: tt.type,
    };
    return a.deleteMessage(dest, p.onlyMe !== false);
  });

  def("undo-message", "Recall a message for everyone (current session only)", async (p) => {
    const a = api();
    const tt = ttOf(p);
    const dest = {
      data: {
        cliMsgId: String(p.cliMsgId ?? ""),
        msgId: String(p.msgId ?? ""),
        uidFrom: String(p.uidFrom ?? ctx.state.selfProfile?.userId ?? ""),
      },
      threadId: threadIdOf(p),
      type: tt.type,
    };
    // zca-js has no separate undo: deleting for everyone (onlyMe=false)
    // is the recall path, exactly like the Python bridge's undoMessage.
    return a.deleteMessage(dest, false);
  });

  def("add-reaction", "React to a message (current session only)", async (p) => {
    const a = api();
    const tt = ttOf(p);
    const dest = {
      data: { msgId: String(p.msgId ?? ""), cliMsgId: String(p.cliMsgId ?? "") },
      threadId: threadIdOf(p),
      type: tt.type,
    };
    return a.addReaction(reactionIcon(p.icon ?? p.emoji), dest);
  });

  // ---------------------------------------------------------------
  // Friends (19; 2 deprecated by Zalo -> honest 410)
  // ---------------------------------------------------------------
  def("friends", "List friends (optional name query)", async (p) => {
    const a = api();
    const raw = await call(a, ["getAllFriends", "getListFriends", "fetchAllFriendInfo"]);
    const list = raw?.friends ?? raw ?? [];
    const arr = Array.isArray(list) ? list : Object.values(list ?? {});
    if (!p.query) return arr;
    const q = String(p.query).toLowerCase();
    return arr.filter((f) =>
      JSON.stringify(f).toLowerCase().includes(q),
    );
  });
  def("find-user", "Find a user by phone number", async (p) => {
    return call(api(), ["findUser"], String(p.phoneNumber ?? p.phone ?? ""));
  });
  def("find-user-by-username", "Find a user by Zalo username", async (p) => {
    return call(api(), ["findUserByUsername"], String(p.username ?? ""));
  });
  def("get-multi-users-by-phones", "Find users by phone numbers", async (p) => {
    return call(api(), ["getMultiUsersByPhones"], (p.phoneNumbers ?? []).map(String));
  });
  def("send-friend-request", "Send a friend request", async (p) => {
    return call(api(), ["sendFriendRequest"], String(p.requestMessage ?? ""), String(p.userId ?? ""));
  });
  def("accept-friend-request", "Accept a friend request", async (p) => {
    return api().acceptFriendRequest(String(p.userId ?? ""));
  });
  def("reject-friend-request", "Reject a friend request", async (p) => {
    return call(api(), ["rejectFriendRequest"], String(p.userId ?? ""));
  });
  def("get-friend-requests", "List pending received friend requests", async () => {
    return call(api(), ["getFriendRequest", "getFriendRequests"]);
  });
  def("get-sent-requests", "List sent friend requests", async () => {
    return call(api(), ["getSentFriendRequest", "getSentFriendRequests"]);
  });
  def("undo-friend-request", "Cancel a sent friend request", async (p) => {
    return call(api(), ["undoFriendRequest"], String(p.userId ?? ""));
  });
  def("unfriend", "Remove a friend", async (p) => {
    return call(api(), ["removeFriend"], String(p.userId ?? ""));
  });
  def("check-friend-status", "Friend status derived from the user profile", async (p) => {
    const info = await call(api(), ["getUserInfo"], String(p.userId ?? ""));
    return info;
  });
  def("set-friend-nickname", "Set a friend's nickname (alias)", async (p) => {
    return call(api(), ["changeFriendAlias"], String(p.nickname ?? ""), String(p.userId ?? ""));
  });
  def("remove-friend-nickname", "Remove a friend's nickname", async (p) => {
    return call(api(), ["removeFriendAlias"], String(p.userId ?? ""));
  });
  def("get-online-friends", "DEPRECATED by Zalo (endpoint 404)", async () => {
    throw new HttpError(410, "Zalo removed this endpoint (404); not available");
  });
  def("get-close-friends", "DEPRECATED by Zalo (endpoint 404)", async () => {
    throw new HttpError(410, "Zalo removed this endpoint (404); not available");
  });
  def("get-friend-recommendations", "Friend recommendations", async () => {
    return call(api(), ["getFriendRecommendations"]);
  });
  def("get-alias-list", "List friend nicknames", async () => {
    return call(api(), ["getAliasList"]);
  });
  def("get-related-friend-groups", "Groups shared with a user", async (p) => {
    const uid = String(p.userId ?? ctx.state.selfProfile?.userId ?? "");
    return call(api(), ["getRelatedFriendGroup"], uid);
  });

  // ---------------------------------------------------------------
  // Groups (26) + invites (4)
  // ---------------------------------------------------------------
  def("groups", "List groups (optional query)", async (p) => {
    const a = api();
    const raw = await call(a, ["getAllGroups"]);
    const map = raw?.gridInfoMap ?? raw ?? {};
    const arr = Object.values(map ?? {});
    if (!p.query) return arr;
    const q = String(p.query).toLowerCase();
    return arr.filter((g) => JSON.stringify(g).toLowerCase().includes(q));
  });
  def("get-group-info", "Group details", async (p) => {
    return call(api(), ["getGroupInfo"], String(p.groupId ?? ""));
  });
  def("create-group", "Create a group", async (p) => {
    return call(api(), ["createGroup"], {
      name: String(p.groupName ?? p.name ?? ""),
      members: (p.memberIds ?? []).map(String),
    });
  });
  def("add-to-group", "Add members to a group", async (p) => {
    return call(api(), ["addUserToGroup"], (p.memberIds ?? []).map(String), String(p.groupId ?? ""));
  });
  def("remove-from-group", "Remove members from a group", async (p) => {
    return call(api(), ["removeUserFromGroup"], (p.memberIds ?? []).map(String), String(p.groupId ?? ""));
  });
  def("leave-group", "Leave a group", async (p) => {
    return call(api(), ["leaveGroup"], String(p.groupId ?? ""));
  });
  def("rename-group", "Rename a group", async (p) => {
    return call(api(), ["changeGroupName"], String(p.groupName ?? p.name ?? ""), String(p.groupId ?? ""));
  });
  def("change-group-avatar", "Change a group avatar (filePath or url)", async (p) => {
    const { file, cleanup } = await resolveAttachment(p, IMG_EXTS);
    try {
      return await call(api(), ["changeGroupAvatar"], file, String(p.groupId ?? ""));
    } finally {
      if (cleanup) fs.promises.unlink(file).catch(() => {});
    }
  });
  def("add-group-admin", "Promote a member to group admin", async (p) => {
    return call(api(), ["addGroupDeputy"], String(p.userId ?? ""), String(p.groupId ?? ""));
  });
  def("remove-group-admin", "Demote a group admin", async (p) => {
    return call(api(), ["removeGroupDeputy"], String(p.userId ?? ""), String(p.groupId ?? ""));
  });
  def("change-group-owner", "Transfer group ownership", async (p) => {
    return call(api(), ["changeGroupOwner"], String(p.groupId ?? ""), String(p.userId ?? ""));
  });
  def("disperse-group", "Disband a group", async (p) => {
    return call(api(), ["disperseGroup"], String(p.groupId ?? ""));
  });
  def("update-group-settings", "Update group settings", async (p) => {
    return call(api(), ["updateGroupSettings"], p.groupSettings ?? {}, String(p.groupId ?? ""));
  });
  def("enable-group-link", "Enable the group invite link", async (p) => {
    return call(api(), ["enableGroupLink"], String(p.groupId ?? ""));
  });
  def("disable-group-link", "Disable the group invite link", async (p) => {
    return call(api(), ["disableGroupLink"], String(p.groupId ?? ""));
  });
  def("get-group-link", "Get the group invite link", async (p) => {
    return call(api(), ["getGroupLinkDetail", "getGroupLinkInfo", "getGroupLink"], String(p.groupId ?? ""));
  });
  def("join-group-link", "Join a group via invite link", async (p) => {
    return call(api(), ["joinGroupLink"], String(p.link ?? ""));
  });
  def("get-pending-members", "List members waiting for approval", async (p) => {
    return call(api(), ["getPendingGroupMembers", "getListPendingMembers"], String(p.groupId ?? ""));
  });
  def("review-pending-members", "Approve/reject pending members", async (p) => {
    return call(
      api(),
      ["reviewPendingMemberRequest", "reviewPendingMembers"],
      { members: (p.memberIds ?? []).map(String), isApprove: p.isApprove !== false },
      String(p.groupId ?? ""),
    );
  });
  def("get-group-blocked", "List blocked members of a group", async (p) => {
    return call(api(), ["getGroupBlockedMember", "getListBlockedMembers", "getGroupBlockedMembers"], String(p.groupId ?? ""));
  });
  def("block-group-member", "Block a member in a group (Zalo-level)", async (p) => {
    return call(api(), ["blockGroupMember", "addGroupBlockedMember"], String(p.groupId ?? ""), String(p.userId ?? ""));
  });
  def("unblock-group-member", "Unblock a member in a group (Zalo-level)", async (p) => {
    return call(api(), ["unblockGroupMember", "removeGroupBlockedMember"], String(p.groupId ?? ""), String(p.userId ?? ""));
  });
  def("get-group-members-info", "Details of specific group members", async (p) => {
    return call(api(), ["getGroupMembersInfo"], (p.memberIds ?? []).map(String), String(p.groupId ?? ""));
  });
  def("get-group-chat-history", "DEPRECATED by Zalo — use recall-group-history", async () => {
    throw new HttpError(410, "Zalo removed this endpoint (404); use recall-group-history (passive log)");
  });
  def("upgrade-group-to-community", "Upgrade a group to a community", async (p) => {
    return call(api(), ["upgradeGroupToCommunity"], String(p.groupId ?? ""));
  });
  def("invite-to-groups", "Invite a user to several groups", async (p) => {
    const a = api();
    const out = [];
    for (const gid of (p.groupIds ?? []).map(String)) {
      try {
        out.push({ groupId: gid, ok: true, result: await a.addUserToGroup([String(p.userId ?? "")], gid) });
      } catch (e) {
        out.push({ groupId: gid, ok: false, error: String(e?.message ?? e) });
      }
    }
    return out;
  });
  def("get-group-invites", "Pending group invitations", async () => {
    return call(api(), ["getGroupInviteBoxList"]);
  });
  def("join-group-invite", "Accept a group invitation", async (p) => {
    return call(api(), ["joinGroupInviteBox"], String(p.groupId ?? ""));
  });
  def("delete-group-invite", "Delete a group invitation", async (p) => {
    return call(api(), ["deleteGroupInviteBox"], String(p.groupId ?? ""));
  });

  // ---------------------------------------------------------------
  // Polls (6) + reminders (6)
  // ---------------------------------------------------------------
  def("create-poll", "Create a poll in a thread", async (p) => {
    const opts = {
      question: String(p.title ?? p.question ?? ""),
      options: (p.options ?? []).map(String),
      expiredTime: p.expiredTime ?? 0,
      allowMultiChoices: Boolean(p.allowMultiChoices),
      allowAddNewOption: p.allowAddNewOption !== false,
      hideVoteResult: Boolean(p.hideVoteResult),
      isAnonymity: Boolean(p.isAnonymous),
    };
    return call(api(), ["createPoll"], opts, threadIdOf(p));
  });
  def("vote-poll", "Vote in a poll", async (p) => {
    return call(api(), ["votePoll"], String(p.pollId ?? ""), String(p.optionId ?? ""), threadIdOf(p));
  });
  def("lock-poll", "Lock a poll", async (p) => {
    return call(api(), ["lockPoll"], String(p.pollId ?? ""), threadIdOf(p));
  });
  def("get-poll-detail", "Poll details", async (p) => {
    return call(api(), ["getPollDetail"], String(p.pollId ?? ""));
  });
  def("add-poll-options", "Add options to a poll", async (p) => {
    return call(api(), ["addPollOptions"], {
      pollId: Number(p.pollId ?? 0),
      options: (p.options ?? []).map((opt) => ({ voted: false, content: String(opt) })),
      votedOptionIds: [],
    });
  });
  def("share-poll", "Share a poll to a thread", async (p) => {
    return call(api(), ["sharePoll"], String(p.pollId ?? ""), threadIdOf(p));
  });

  def("create-reminder", "Create a reminder in a thread", async (p) => {
    const opts = {
      title: String(p.title ?? ""),
      startTime: Number(p.startTime ?? 0),
      repeat: p.repeat ?? 0,
      emoji: p.emoji,
    };
    return call(api(), ["createReminder"], opts, threadIdOf(p));
  });
  def("edit-reminder", "Edit a reminder", async (p) => {
    const opts = {
      topicId: String(p.reminderId ?? ""),
      title: String(p.title ?? ""),
      startTime: Number(p.startTime ?? 0),
      repeat: p.repeat ?? 0,
      emoji: p.emoji,
    };
    return call(api(), ["editReminder"], opts, threadIdOf(p));
  });
  def("remove-reminder", "Remove a reminder", async (p) => {
    return call(api(), ["removeReminder"], String(p.reminderId ?? ""), threadIdOf(p));
  });
  def("list-reminders", "List reminders in a thread", async (p) => {
    return call(api(), ["getListReminder"], {}, threadIdOf(p));
  });
  def("get-reminder", "Reminder details", async (p) => {
    return call(api(), ["getReminder"], String(p.reminderId ?? ""));
  });
  def("get-reminder-responses", "Reminder accept/reject responses", async (p) => {
    return call(api(), ["getReminderResponses"], String(p.reminderId ?? ""));
  });

  // ---------------------------------------------------------------
  // Conversations (17) — several depend on zca-js exposing the
  // method; call() answers 501 honestly when it does not.
  // ---------------------------------------------------------------
  def("mute-conversation", "Mute a conversation", async (p) => {
    const tt = ttOf(p);
    return call(api(), ["setMute"], { duration: p.duration ?? -1 }, threadIdOf(p), tt.type);
  });
  def("unmute-conversation", "Unmute a conversation", async (p) => {
    const tt = ttOf(p);
    return call(api(), ["setMute"], { action: MuteAction.UNMUTE }, threadIdOf(p), tt.type);
  });
  def("get-mute-status", "Mute status of a conversation", async (p) => {
    const tt = ttOf(p);
    return call(api(), ["getMute"]);
  });
  def("pin-conversation", "Pin a conversation", async (p) => {
    const tt = ttOf(p);
    return call(api(), ["setPinnedConversations"], true, threadIdOf(p), tt.type);
  });
  def("unpin-conversation", "Unpin a conversation", async (p) => {
    const tt = ttOf(p);
    return call(api(), ["setPinnedConversations"], false, threadIdOf(p), tt.type);
  });
  def("get-pinned-conversations", "List pinned conversations", async () => {
    return call(api(), ["getPinConversations"]);
  });
  def("hide-conversation", "Hide a conversation", async (p) => {
    const tt = ttOf(p);
    return call(api(), ["setHiddenConversations", "hideConversation"], threadIdOf(p), tt.type, true);
  });
  def("unhide-conversation", "Unhide a conversation", async (p) => {
    const tt = ttOf(p);
    return call(api(), ["setHiddenConversations", "hideConversation"], threadIdOf(p), tt.type, false);
  });
  def("get-hidden-conversations", "List hidden conversations (+ PIN)", async () => {
    return call(api(), ["getHiddenConversations", "getHiddenConversationsList"]);
  });
  def("delete-chat", "Delete a conversation's history", async (p) => {
    const tt = ttOf(p);
    return call(api(), ["deleteChat"], threadIdOf(p), tt.type);
  });
  def("mark-unread", "Mark a conversation as unread", async (p) => {
    const tt = ttOf(p);
    return call(api(), ["addUnreadMark"], threadIdOf(p), tt.type);
  });
  def("unmark-unread", "Remove the unread mark", async (p) => {
    const tt = ttOf(p);
    return call(api(), ["removeUnreadMark"], threadIdOf(p), tt.type);
  });
  def("get-unread-marks", "List unread-marked conversations", async () => {
    return call(api(), ["getUnreadMark", "getUnreadMarkList"]);
  });
  def("set-auto-delete-chat", "Set auto-delete TTL for a conversation (0 = off)", async (p) => {
    const tt = ttOf(p);
    return call(api(), ["updateAutoDeleteChat"], Number(p.ttl ?? 0), threadIdOf(p), tt.type);
  });
  def("get-auto-delete-chats", "List auto-delete conversations", async () => {
    return call(api(), ["getAutoDeleteChat", "getAutoDeleteChatList"]);
  });
  def("get-archived-chats", "List archived conversations", async () => {
    return call(api(), ["getArchivedChatList"]);
  });
  def("update-archived-chat", "Toggle a conversation's archived state", async (p) => {
    const tt = ttOf(p);
    return call(api(), ["updateArchivedChatList"], p.archived !== false, [{ id: threadIdOf(p), type: tt.type }]);
  });

  // ---------------------------------------------------------------
  // Quick messages (4) + auto-reply (4)
  // ---------------------------------------------------------------
  def("list-quick-messages", "List quick messages", async () => {
    return call(api(), ["getQuickMessageList"]);
  });
  def("add-quick-message", "Add a quick message (may be account-tier limited)", async (p) => {
    return call(api(), ["addQuickMessage"], { keyword: String(p.keyword ?? ""), message: String(p.message ?? "") });
  });
  def("remove-quick-message", "Remove a quick message", async (p) => {
    return call(api(), ["removeQuickMessage"], String(p.itemId ?? ""));
  });
  def("update-quick-message", "Update a quick message", async (p) => {
    return call(api(), ["updateQuickMessage"], {
      itemId: String(p.itemId ?? ""),
      keyword: String(p.keyword ?? ""),
      message: String(p.message ?? ""),
    });
  });
  def("list-auto-replies", "List auto-reply rules", async () => {
    return call(api(), ["getAutoReplyList", "getListAutoReply"]);
  });
  def("create-auto-reply", "Create an auto-reply rule (max 1 active/account)", async (p) => {
    return call(api(), ["createAutoReply"], {
      message: String(p.message ?? ""),
      startTime: Number(p.startTime ?? 0),
      endTime: Number(p.endTime ?? 0),
      scope: p.scope ?? 0,
      isEnable: p.isEnable !== false,
      memberIds: (p.memberIds ?? []).map(String),
    });
  });
  def("update-auto-reply", "Update an auto-reply rule", async (p) => {
    return call(api(), ["updateAutoReply"], {
      id: String(p.replyId ?? p.id ?? ""),
      message: String(p.message ?? ""),
      startTime: Number(p.startTime ?? 0),
      endTime: Number(p.endTime ?? 0),
      scope: p.scope ?? 0,
      isEnable: p.isEnable !== false,
      memberIds: (p.memberIds ?? []).map(String),
    });
  });
  def("delete-auto-reply", "Delete an auto-reply rule", async (p) => {
    return call(api(), ["deleteAutoReply"], String(p.replyId ?? p.id ?? ""));
  });

  // ---------------------------------------------------------------
  // Profile & account (13)
  // ---------------------------------------------------------------
  def("me", "The logged-in account's profile", async () => {
    const a = api();
    const raw = await a.fetchAccountInfo();
    return raw?.profile ?? raw;
  });
  def("status", "Bridge + connection status (local)", async () => {
    return {
      connected: ctx.state.status === "connected",
      status: ctx.state.status,
      account: ctx.state.selfProfile,
    };
  });
  def("get-user-info", "A user's profile", async (p) => {
    return call(api(), ["getUserInfo"], String(p.userId ?? p.uid ?? ""));
  });
  def("last-online", "A user's last-online time", async (p) => {
    return call(api(), ["lastOnline"], String(p.userId ?? ""));
  });
  def("get-qr", "The account's Zalo QR payload", async (p) => {
    const uid = String(p.userId ?? ctx.state.selfProfile?.userId ?? "");
    return call(api(), ["getQR", "getQRCode"], uid);
  });
  def("update-profile", "Update profile (name, dob, gender)", async (p) => {
    return call(api(), ["updateProfile"], {
      name: p.name,
      dateOfBirth: p.dob ?? p.dateOfBirth,
      gender: p.gender,
    });
  });
  def("update-profile-bio", "Update the profile bio/status line", async (p) => {
    return call(api(), ["updateBio", "updateProfileBio"], String(p.bio ?? ""));
  });
  def("change-avatar", "Change the account avatar (filePath or url)", async (p) => {
    const { file, cleanup } = await resolveAttachment(p, IMG_EXTS);
    try {
      return await call(api(), ["changeAccountAvatar", "updateAvatar"], file);
    } finally {
      if (cleanup) fs.promises.unlink(file).catch(() => {});
    }
  });
  def("delete-avatar", "Delete the current avatar", async () => {
    return call(api(), ["deleteAvatar"]);
  });
  def("get-avatar-list", "List saved avatars", async () => {
    return call(api(), ["getAvatarList"]);
  });
  def("reuse-avatar", "Reuse a saved avatar", async (p) => {
    return call(api(), ["reuseAvatar"], String(p.photoId ?? ""));
  });
  def("get-full-avatar", "Full-size avatar URL of a user", async (p) => {
    return call(api(), ["getFullAvatar"], String(p.userId ?? ""));
  });
  def("get-friend-board", "A user's board inside a DM", async (p) => {
    return call(api(), ["getFriendBoardList"], String(p.threadId ?? p.userId ?? ""));
  });

  // ---------------------------------------------------------------
  // Block & access control (12): Zalo-level block/unblock call the
  // API; the rest are bridge-local lists enforced on inbound traffic.
  // ---------------------------------------------------------------
  def("zalo-block-user", "Block a user at Zalo level", async (p) => {
    return call(api(), ["blockUser"], String(p.userId ?? ""));
  });
  def("zalo-unblock-user", "Unblock a user at Zalo level", async (p) => {
    return call(api(), ["unblockUser"], String(p.userId ?? ""));
  });
  def("block-user", "Block a user locally (bridge ignores their messages)", async (p) => {
    ctx.state.blockUser(String(p.userId ?? ""));
    return { blocked: true };
  });
  def("unblock-user", "Remove a local block", async (p) => {
    ctx.state.unblockUser(String(p.userId ?? ""));
    return { blocked: false };
  });
  def("block-user-in-group", "Block a user locally in one group", async (p) => {
    ctx.state.blockUserInGroup(String(p.userId ?? ""), String(p.groupId ?? ""));
    return { blocked: true };
  });
  def("unblock-user-in-group", "Remove a local group block", async (p) => {
    ctx.state.unblockUserInGroup(String(p.userId ?? ""), String(p.groupId ?? ""));
    return { blocked: false };
  });
  def("allow-user-in-group", "Add a user to a group's local allowlist", async (p) => {
    ctx.state.allowUserInGroup(String(p.userId ?? ""), String(p.groupId ?? ""));
    return { allowed: true };
  });
  def("unallow-user-in-group", "Remove a user from a group's local allowlist", async (p) => {
    ctx.state.unallowUserInGroup(String(p.userId ?? ""), String(p.groupId ?? ""));
    return { allowed: false };
  });
  def("list-blocked", "List locally blocked users", async () => {
    return ctx.state.listAccess().blockedUsers;
  });
  def("list-allowed", "List local group allowlists", async () => {
    return ctx.state.listAccess().allowedInGroups;
  });
  def("list-blocked-in-group", "List locally blocked users in a group", async (p) => {
    return ctx.state.listAccess().blockedInGroups[String(p.groupId ?? "")] ?? [];
  });
  def("list-allowed-in-group", "List a group's local allowlist", async (p) => {
    return ctx.state.listAccess().allowedInGroups[String(p.groupId ?? "")] ?? [];
  });

  // ---------------------------------------------------------------
  // Catalog & products (8, Zalo Business)
  // ---------------------------------------------------------------
  def("create-catalog", "Create a product catalog (Business)", async (p) => {
    return call(api(), ["createCatalog"], { ...p });
  });
  def("update-catalog", "Update a catalog (Business)", async (p) => {
    return call(api(), ["updateCatalog"], { ...p });
  });
  def("delete-catalog", "Delete a catalog (Business)", async (p) => {
    return call(api(), ["deleteCatalog"], String(p.catalogId ?? ""));
  });
  def("get-catalogs", "List catalogs (Business)", async () => {
    return call(api(), ["getCatalogList", "getCatalogs"]);
  });
  def("create-product", "Create a product (Business)", async (p) => {
    return call(api(), ["createProductCatalog"], { ...p });
  });
  def("update-product", "Update a product (Business)", async (p) => {
    return call(api(), ["updateProductCatalog"], { ...p });
  });
  def("delete-product", "Delete a product (Business)", async (p) => {
    return call(api(), ["deleteProductCatalog"], { productIds: String(p.productId ?? ""), catalogId: String(p.catalogId ?? "") });
  });
  def("get-products", "List products in a catalog (Business)", async (p) => {
    return call(api(), ["getProductCatalogList"], { catalogId: String(p.catalogId ?? "") });
  });

  // ---------------------------------------------------------------
  // Notes & boards (4) + account settings (3)
  // ---------------------------------------------------------------
  def("create-note", "Create a note in a conversation", async (p) => {
    return call(api(), ["createNote"], { title: String(p.title ?? ""), content: String(p.message ?? p.content ?? "") }, threadIdOf(p));
  });
  def("edit-note", "Edit a note", async (p) => {
    return call(api(), ["editNote"], { topicId: String(p.topicId ?? ""), title: String(p.title ?? ""), content: String(p.message ?? p.content ?? "") }, threadIdOf(p));
  });
  def("get-boards", "List boards in a conversation", async (p) => {
    return call(api(), ["getListBoard", "getBoards"], threadIdOf(p));
  });
  def("get-labels", "List conversation labels", async () => {
    return call(api(), ["getLabels", "getAllLabels"]);
  });
  def("get-settings", "Account settings", async () => {
    return call(api(), ["getSettings", "getAccountSettings"]);
  });
  def("update-setting", "Update one account setting", async (p) => {
    return call(api(), ["updateSettings", "updateSetting", "updateAccountSetting"], { [String(p.settingKey ?? "")]: p.settingValue });
  });
  def("update-active-status", "Toggle the online/active status", async (p) => {
    return call(api(), ["updateActiveStatus", "setOnlineStatus"], Boolean(p.active));
  });

  // ---------------------------------------------------------------
  // Utilities (5)
  // ---------------------------------------------------------------
  def("search-stickers", "Search stickers by keyword", async (p) => {
    return call(api(), ["searchSticker"], String(p.keyword ?? ""));
  });
  def("search-sticker-detail", "Sticker detail", async (p) => {
    return call(api(), ["getStickerDetail", "getStickersDetail"], String(p.stickerId ?? ""));
  });
  def("parse-link", "Parse a URL's metadata (title/description/thumbnail)", async (p) => {
    return call(api(), ["parseLink"], String(p.url ?? ""));
  });
  def("send-report", "Report a user/thread", async (p) => {
    const tt = ttOf(p);
    return call(api(), ["sendReport"], { type: tt.type, id: threadIdOf(p), reason: Number(p.reason ?? 0) });
  });
  def("get-biz-account", "Business account info (Business accounts only)", async () => {
    return call(api(), ["getBizAccount", "getBizAccountInfo"]);
  });

  // ---------------------------------------------------------------
  // Passive history (2) — reads the local JSONL collector.
  // ---------------------------------------------------------------
  def("recall-group-history", "Read a group's passive JSONL history", async (p) => {
    const gid = String(p.groupId ?? p.threadId ?? "");
    const count = Math.min(Math.max(Number(p.count ?? 50), 1), 500);
    const file = path.join(
      ctx.config.passiveDir,
      `${gid.replace(/[^0-9A-Za-z_-]/g, "_")}.jsonl`,
    );
    let lines;
    try {
      lines = fs.readFileSync(file, "utf8").split("\n").filter(Boolean);
    } catch {
      return [];
    }
    let rows = lines.slice(-count * 4).map((l) => {
      try {
        return JSON.parse(l);
      } catch {
        return null;
      }
    }).filter(Boolean);
    if (p.query) {
      const q = String(p.query).toLowerCase();
      rows = rows.filter((r) => String(r.text ?? "").toLowerCase().includes(q));
    }
    return rows.slice(-count);
  });
  def("list-passive-groups", "Groups that have a passive log", async () => {
    try {
      return fs
        .readdirSync(ctx.config.passiveDir)
        .filter((f) => f.endsWith(".jsonl"))
        .map((f) => f.replace(/\.jsonl$/, ""));
    } catch {
      return [];
    }
  });

  // ---------------------------------------------------------------
  // Channel control (Boom-local equivalents of zaloclaw's 4)
  // ---------------------------------------------------------------
  def("stop-channel", "Stop the Zalo listener (bridge stays up)", async () => {
    await ctx.zalo.stop();
    return { stopped: true };
  });
  def("start-channel", "Start/re-login the Zalo listener", async () => {
    await ctx.zalo.start();
    return { started: true, status: ctx.state.status };
  });
  def("restart-channel", "Restart the Zalo listener", async () => {
    await ctx.zalo.stop();
    await ctx.zalo.start();
    return { restarted: true, status: ctx.state.status };
  });
  def("self-update", "Not applicable outside OpenClaw", async () => {
    throw new HttpError(501, "self-update is an OpenClaw plugin concept; update Boom/the bridge instead");
  });

  // ---------------------------------------------------------------
  // Lookups (bridge conveniences, parity with the Python bridge)
  // ---------------------------------------------------------------
  def("lookup-phone", "Phone -> profile, with per-field visibility", async (p) => {
    const a = api();
    const found = await call(a, ["findUser"], String(p.phone ?? p.phoneNumber ?? ""));
    const profile = found?.changed_profiles
      ? Object.values(found.changed_profiles)[0]
      : found;
    const visibility = {};
    if (profile && typeof profile === "object") {
      for (const [k, v] of Object.entries(profile)) {
        visibility[k] = v === null || v === undefined || v === "" ? "hidden" : "visible";
      }
    }
    return { profile, visibility };
  });
  def("lookup-qr", "Zalo QR payload/link -> UID -> profile", async (p) => {
    const uid = extractUidFromZaloLink(String(p.qr_data ?? p.qrData ?? p.link ?? ""));
    if (!uid) throw new HttpError(400, "could not extract a UID from the QR payload");
    const info = await call(api(), ["getUserInfo"], uid);
    return { uid, profile: info };
  });

  // Generic escape hatch: call any zca-js api method by name.
  def("raw", "Call any zca-js api method: { method, args[] }", async (p) => {
    const a = api();
    const method = String(p.method ?? "");
    if (!method || typeof a[method] !== "function") {
      throw new HttpError(501, `zca-js api has no method '${method}'`);
    }
    const args = Array.isArray(p.args) ? p.args : [];
    return a[method](...args);
  });

  return actions;
}
