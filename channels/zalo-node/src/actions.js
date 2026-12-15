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
// fake success. Truly unavailable capabilities also answer honestly.
//
// Wave 2 notes:
//  * Zalo errors keep their original `code` (ZaloApiError.code) in the
//    response body instead of being flattened to a bare 502.
//  * Outbound sends go through a per-thread queue with a minimum gap
//    and exponential backoff on rate-limit errors.
//  * `raw` is fenced by a hard denylist (session secrets can never be
//    read through the bridge).
import fs from "node:fs";
import path from "node:path";
import { MuteAction } from "zca-js";
import { THREAD_USER, THREAD_GROUP, parseThreadType, buildMentions, parseStyledText, safePath, extractUidFromZaloLink, ensureDir, reactionIcon, SendQueue, sleep, } from "./util.js";
export class HttpError extends Error {
    status;
    /** Original Zalo error code (ZaloApiError.code) when the failure
     *  came from Zalo — surfaced to callers as the body's `code` field
     *  so Dias can tell rate limits / dead sessions apart. */
    code;
    constructor(status, message, code) {
        super(message);
        this.status = status;
        if (typeof code === "number")
            this.code = code;
    }
}
/** The numeric Zalo error code on an error object, if any. */
function zaloCodeOf(e) {
    if (e && typeof e === "object") {
        const code = e.code;
        if (typeof code === "number")
            return code;
    }
    return undefined;
}
/**
 * Normalise any thrown error for the HTTP layer: HttpErrors pass
 * through untouched; Zalo API errors become 502s that KEEP the
 * original message and code (previously every foreign error was
 * flattened at the server with its context cut off).
 */
export function normalizeError(e) {
    if (e instanceof HttpError)
        return e;
    const code = zaloCodeOf(e);
    if (code !== undefined) {
        const msg = e instanceof Error ? e.message : String(e);
        return new HttpError(502, msg.slice(0, 300), code);
    }
    return e;
}
/**
 * For endpoints Zalo has deprecated server-side: call the real
 * library method, and only when Zalo itself answers with an API
 * error (carrying a code) conclude the capability is gone -> 410
 * with the original message and code preserved.
 */
async function callLegacyEndpoint(fn) {
    try {
        return await fn();
    }
    catch (e) {
        if (e instanceof HttpError && typeof e.code === "number") {
            throw new HttpError(410, e.message, e.code);
        }
        throw e;
    }
}
const RATE_LIMIT_HINT = /rate|too many|limit/i;
function isRateLimitError(e) {
    if (e instanceof HttpError) {
        if (e.code === 429)
            return true;
        return RATE_LIMIT_HINT.test(e.message);
    }
    if (zaloCodeOf(e) === 429)
        return true;
    const msg = e instanceof Error ? e.message : "";
    return RATE_LIMIT_HINT.test(msg);
}
/** Exponential backoff (1s -> 2s) for rate-limited sends, max 3 tries. */
async function withRateLimitRetry(fn) {
    let delay = 1000;
    for (let attempt = 0;; attempt++) {
        try {
            return await fn();
        }
        catch (e) {
            if (attempt >= 2 || !isRateLimitError(e))
                throw e;
            await sleep(delay);
            delay *= 2;
        }
    }
}
const IMG_EXTS = [".jpg", ".jpeg", ".png", ".gif", ".webp"];
const FILE_EXTS = [
    ".pdf", ".doc", ".docx", ".xls", ".xlsx", ".ppt", ".pptx",
    ".txt", ".csv", ".zip", ".rar", ".mp4", ".mp3", ".m4a",
];
const VOICE_EXTS = [".mp3", ".m4a", ".wav", ".ogg", ".aac"];
const MAX_DOWNLOAD = 25 * 1024 * 1024;
/**
 * Hard denylist for the `raw` escape hatch. Session material must
 * never leave the bridge: getCookie/getContext expose the live
 * session (secretKey, cookie jar), and `custom` is an open-ended
 * request builder. The substring rules catch renamed variants.
 */
const RAW_DENY_EXACT = new Set(["getcookie", "getcontext", "custom"]);
const RAW_DENY_SUBSTRINGS = ["cookie", "context"];
export function rawMethodDenied(method) {
    const m = method.trim().toLowerCase();
    if (!m)
        return true;
    if (RAW_DENY_EXACT.has(m))
        return true;
    return RAW_DENY_SUBSTRINGS.some((s) => m.includes(s));
}
/** Call the first candidate method that exists on the api object. */
async function call(api, names, ...args) {
    for (const name of names) {
        if (api && typeof api[name] === "function") {
            try {
                return await api[name](...args);
            }
            catch (e) {
                throw normalizeError(e);
            }
        }
    }
    throw new HttpError(501, `zca-js build does not expose any of: ${names.join(", ")}`);
}
export function createActions(ctx) {
    const actions = new Map();
    const sendQueue = new SendQueue();
    const def = (name, desc, run) => {
        actions.set(name, {
            name,
            desc,
            run: async (p) => {
                try {
                    return await run(p);
                }
                catch (e) {
                    throw normalizeError(e);
                }
            },
        });
    };
    /** def() for outbound sends: serialised per thread through the
     *  send queue, with rate-limit backoff. Reads never queue. */
    const defSend = (name, desc, run) => {
        def(name, desc, (p) => {
            const key = String(p.threadId ?? p.to ?? p.groupId ?? "global");
            return sendQueue.run(key, () => withRateLimitRetry(() => run(p)));
        });
    };
    const api = () => {
        const a = ctx.getApi();
        if (!a)
            throw new HttpError(503, "not connected to Zalo");
        return a;
    };
    const ttOf = (p) => {
        if (typeof p.isGroup === "boolean") {
            return p.isGroup
                ? { name: "group", type: THREAD_GROUP }
                : { name: "user", type: THREAD_USER };
        }
        const tt = parseThreadType(p.thread_type ?? p.threadType);
        if (!tt)
            throw new HttpError(400, "thread_type must be 'user' or 'group'");
        return tt;
    };
    const threadIdOf = (p) => {
        const id = String(p.threadId ?? p.to ?? p.groupId ?? "");
        if (!id)
            throw new HttpError(400, "threadId is required");
        return id;
    };
    /** Resolve a send attachment: local path inside $DIAS_HOME, or an
     *  http(s) URL downloaded into the bridge tmp dir (size-capped). */
    async function resolveAttachment(p, allowedExts) {
        if (p.filePath || p.file_path) {
            const f = safePath(ctx.config, p.filePath || p.file_path, allowedExts);
            if (!f) {
                throw new HttpError(400, "file_path invalid or outside $DIAS_HOME");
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
            const name = path.basename(u.pathname).replace(/[^0-9A-Za-z._-]/g, "_") || "file";
            const dest = path.join(tmpDir, `${Date.now()}-${name}`);
            const res = await fetch(u, {
                signal: AbortSignal.timeout(20_000),
                redirect: "follow",
            });
            if (!res.ok)
                throw new HttpError(502, `download failed: HTTP ${res.status}`);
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
            return await a.sendMessage({ msg: String(p[captionKey] ?? p.message ?? ""), attachments: [file] }, threadId, tt.type);
        }
        finally {
            if (cleanup)
                fs.promises.unlink(file).catch(() => { });
        }
    }
    /** Normalise the message params for sendSeenEvent/sendDeliveredEvent
     *  from either an explicit messages[] or a single message's fields. */
    function eventMessages(p) {
        if (Array.isArray(p.messages) && p.messages.length > 0)
            return p.messages;
        const m = (p.message ?? p);
        if (m.msgId == null && p.msgId == null) {
            throw new HttpError(400, "messages[] or msgId is required");
        }
        return [
            {
                msgId: String(m.msgId ?? ""),
                cliMsgId: String(m.cliMsgId ?? ""),
                uidFrom: String(m.uidFrom ?? ""),
                idTo: String(m.idTo ?? p.threadId ?? ""),
                msgType: String(m.msgType ?? ""),
                st: Number(m.st ?? 0),
                at: Number(m.at ?? 0),
                cmd: Number(m.cmd ?? 0),
                ts: m.ts ?? 0,
            },
        ];
    }
    // ---------------------------------------------------------------
    // Messaging (16 + seen/delivered events)
    // ---------------------------------------------------------------
    defSend("send", "Send a text message", async (p) => {
        const a = api();
        const tt = ttOf(p);
        const threadId = threadIdOf(p);
        const message = String(p.message ?? p.text ?? "");
        if (!message)
            throw new HttpError(400, "message is required");
        const { text, mentions } = buildMentions(message, p.mentions);
        const content = { msg: text, mentions };
        if (p.urgency !== undefined)
            content.urgency = Number(p.urgency);
        if (p.messageTtl !== undefined)
            content.ttl = Number(p.messageTtl);
        if (p.quote)
            content.quote = p.quote;
        return a.sendMessage(content, threadId, tt.type);
    });
    defSend("send-styled", "Send rich text (**bold** *italic* __underline__ ~~strike~~ c_HEX)", async (p) => {
        const a = api();
        const tt = ttOf(p);
        const threadId = threadIdOf(p);
        const message = String(p.message ?? "");
        if (!message)
            throw new HttpError(400, "message is required");
        if (Array.isArray(p.styles)) {
            return a.sendMessage({ msg: message, styles: p.styles }, threadId, tt.type);
        }
        const { msg, styles } = parseStyledText(message);
        const { text, mentions } = buildMentions(msg, p.mentions);
        return a.sendMessage({ msg: text, styles, mentions }, threadId, tt.type);
    });
    defSend("send-image", "Send an image (filePath inside $DIAS_HOME or url)", (p) => sendWithAttachment(p, IMG_EXTS));
    defSend("send-file", "Send a file (filePath inside $DIAS_HOME or url)", (p) => sendWithAttachment(p, FILE_EXTS));
    defSend("send-video", "Send a video by URL", async (p) => {
        const a = api();
        const tt = ttOf(p);
        const vid = {
            videoUrl: String(p.url ?? p.videoUrl ?? ""),
            thumbnailUrl: p.thumbnailUrl,
            duration: p.duration,
            width: p.width,
            height: p.height,
        };
        if (!vid.videoUrl)
            throw new HttpError(400, "url is required");
        return call(a, ["sendVideo"], vid, threadIdOf(p), tt.type);
    });
    defSend("send-voice", "Send a voice message (URL, or local filePath uploaded first)", async (p) => {
        const a = api();
        const tt = ttOf(p);
        const threadId = threadIdOf(p);
        const candidate = p.voiceUrl || p.url || p.filePath || p.file_path;
        if (!candidate)
            throw new HttpError(400, "voiceUrl/filePath is required");
        let voiceUrl = String(candidate);
        if (!/^https?:\/\//i.test(voiceUrl)) {
            // zca-js sendVoice fetches a URL — a local path can never work.
            // Upload the file through uploadAttachment first and send the
            // hosted URL it returns.
            const file = safePath(ctx.config, voiceUrl, VOICE_EXTS);
            if (!file) {
                throw new HttpError(400, "file_path invalid or outside $DIAS_HOME");
            }
            const uploaded = await call(a, ["uploadAttachment"], [file], threadId, tt.type);
            const first = Array.isArray(uploaded) ? uploaded[0] : uploaded;
            const fileUrl = first?.fileUrl ?? first?.normalUrl ?? first?.hdUrl;
            if (!fileUrl) {
                throw new HttpError(502, "uploadAttachment did not return a file URL for the voice file");
            }
            voiceUrl = String(fileUrl);
        }
        return call(a, ["sendVoice"], { voiceUrl }, threadId, tt.type);
    });
    defSend("send-link", "Send a URL with link preview", async (p) => {
        const a = api();
        const tt = ttOf(p);
        const link = String(p.url ?? p.link ?? "");
        if (!link)
            throw new HttpError(400, "url is required");
        return call(a, ["sendLink"], { link }, threadIdOf(p), tt.type);
    });
    defSend("send-sticker", "Send a sticker by keyword or stickerId/stickerCateId", async (p) => {
        const a = api();
        const tt = ttOf(p);
        const threadId = threadIdOf(p);
        let sticker = null;
        if (p.stickerId) {
            sticker = { id: p.stickerId, cateId: p.stickerCateId, type: p.stickerType };
        }
        else if (p.keyword) {
            const found = await call(a, ["searchSticker"], String(p.keyword));
            const list = found?.stickers ?? found ?? [];
            if (Array.isArray(list) && list.length > 0)
                sticker = list[0];
        }
        if (!sticker)
            throw new HttpError(404, "no sticker found");
        return call(a, ["sendSticker"], { id: sticker.id, cateId: sticker.cateId, type: sticker.type }, threadId, tt.type);
    });
    defSend("send-card", "Send a contact card", async (p) => {
        const a = api();
        const tt = ttOf(p);
        const userId = String(p.userId ?? "");
        if (!userId)
            throw new HttpError(400, "userId is required");
        return call(a, ["sendCard"], { userId }, threadIdOf(p), tt.type);
    });
    defSend("send-bank-card", "Send a bank card", async (p) => {
        const a = api();
        const tt = ttOf(p);
        return call(a, ["sendBankCard"], {
            binBank: String(p.binBank ?? p.code ?? ""),
            numAccBank: String(p.numAccBank ?? p.number ?? ""),
            nameAccBank: String(p.nameAccBank ?? p.name ?? ""),
        }, threadIdOf(p), tt.type);
    });
    defSend("send-typing", "Show typing indicator", async (p) => {
        const a = api();
        const tt = ttOf(p);
        return call(a, ["sendTypingEvent"], threadIdOf(p), tt.type);
    });
    defSend("send-seen-event", "Mark messages as seen (sendSeenEvent)", async (p) => {
        const a = api();
        const tt = ttOf(p);
        return call(a, ["sendSeenEvent"], eventMessages(p), tt.type);
    });
    defSend("send-delivered-event", "Mark messages as delivered (sendDeliveredEvent)", async (p) => {
        const a = api();
        const tt = ttOf(p);
        return call(a, ["sendDeliveredEvent"], Boolean(p.isSeen), eventMessages(p), tt.type);
    });
    defSend("send-to-stranger", "Message a non-friend (subject to their privacy settings)", async (p) => {
        const a = api();
        const userId = String(p.threadId ?? p.userId ?? "");
        const message = String(p.message ?? "");
        if (!userId || !message) {
            throw new HttpError(400, "threadId (userId) and message are required");
        }
        return a.sendMessage({ msg: message }, userId, THREAD_USER);
    });
    defSend("forward-message", "Forward a text message to multiple threads", async (p) => {
        const a = api();
        const tt = ttOf(p);
        const threadIds = (p.threadIds ?? []).map(String);
        if (!threadIds.length || !p.message) {
            throw new HttpError(400, "message and threadIds[] are required");
        }
        return call(a, ["forwardMessage"], { message: String(p.message), threadIds }, tt.type);
    });
    defSend("delete-message", "Delete a message (onlyMe default true)", async (p) => {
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
    defSend("undo-message", "Recall a message for everyone via the dedicated undo API (distinct from delete-message)", async (p) => {
        const a = api();
        const tt = ttOf(p);
        const threadId = threadIdOf(p);
        try {
            return await call(a, ["undo"], { msgId: String(p.msgId ?? ""), cliMsgId: String(p.cliMsgId ?? "") }, threadId, tt.type);
        }
        catch (e) {
            // Older zca-js builds without undo(): deleting for everyone
            // (onlyMe=false) is the equivalent recall path.
            if (e instanceof HttpError && e.status === 501) {
                const dest = {
                    data: {
                        cliMsgId: String(p.cliMsgId ?? ""),
                        msgId: String(p.msgId ?? ""),
                        uidFrom: String(p.uidFrom ?? ctx.state.selfProfile?.userId ?? ""),
                    },
                    threadId,
                    type: tt.type,
                };
                return a.deleteMessage(dest, false);
            }
            throw e;
        }
    });
    defSend("add-reaction", "React to a message (current session only)", async (p) => {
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
    // Friends (19)
    //
    // NOTE on get-friend-requests: zca-js has NO method to list
    // *received* friend requests (checked against the 2.2.0 dist:
    // only getSentFriendRequest + getFriendRequestStatus exist), so
    // the old catalogue entry — which could only ever answer 501 —
    // was removed rather than advertising a capability that does not
    // exist. A repo-wide grep found no Dias caller of that name.
    // ---------------------------------------------------------------
    def("friends", "List friends (optional name query)", async (p) => {
        const a = api();
        const raw = await call(a, ["getAllFriends", "getListFriends", "fetchAllFriendInfo"]);
        const list = raw?.friends ?? raw ?? [];
        const arr = Array.isArray(list) ? list : Object.values(list ?? {});
        if (!p.query)
            return arr;
        const q = String(p.query).toLowerCase();
        return arr.filter((f) => JSON.stringify(f).toLowerCase().includes(q));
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
    def("get-sent-requests", "List friend requests you have sent", async () => {
        return call(api(), ["getSentFriendRequest", "getSentFriendRequests"]);
    });
    def("get-sent-friend-requests", "List friend requests you have sent (Zalo exposes sent requests only — there is no received-requests list)", async () => {
        return call(api(), ["getSentFriendRequest", "getSentFriendRequests"]);
    });
    def("undo-friend-request", "Cancel a sent friend request", async (p) => {
        return call(api(), ["undoFriendRequest"], String(p.userId ?? ""));
    });
    def("unfriend", "Remove a friend", async (p) => {
        return call(api(), ["removeFriend"], String(p.userId ?? ""));
    });
    def("check-friend-status", "Friend/request status for a user (dedicated getFriendRequestStatus)", async (p) => {
        const friendId = String(p.userId ?? p.friendId ?? "");
        if (!friendId)
            throw new HttpError(400, "userId is required");
        return call(api(), ["getFriendRequestStatus"], friendId);
    });
    def("set-friend-nickname", "Set a friend's nickname (alias)", async (p) => {
        return call(api(), ["changeFriendAlias"], String(p.nickname ?? ""), String(p.userId ?? ""));
    });
    def("remove-friend-nickname", "Remove a friend's nickname", async (p) => {
        return call(api(), ["removeFriendAlias"], String(p.userId ?? ""));
    });
    def("get-online-friends", "Friends currently online (real API call; 410 only when Zalo itself reports the endpoint gone)", async () => {
        return callLegacyEndpoint(() => call(api(), ["getFriendOnlines"]));
    });
    def("get-close-friends", "Close friends list (real API call; 410 only when Zalo itself reports the endpoint gone)", async () => {
        return callLegacyEndpoint(() => call(api(), ["getCloseFriends"]));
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
        if (!p.query)
            return arr;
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
        }
        finally {
            if (cleanup)
                fs.promises.unlink(file).catch(() => { });
        }
    });
    def("add-group-admin", "Promote a member to group admin", async (p) => {
        return call(api(), ["addGroupDeputy"], String(p.userId ?? ""), String(p.groupId ?? ""));
    });
    def("remove-group-admin", "Demote a group admin", async (p) => {
        return call(api(), ["removeGroupDeputy"], String(p.userId ?? ""), String(p.groupId ?? ""));
    });
    def("change-group-owner", "Transfer group ownership", async (p) => {
        // zca-js signature: changeGroupOwner(memberId, groupId).
        return call(api(), ["changeGroupOwner"], String(p.userId ?? ""), String(p.groupId ?? ""));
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
        return call(api(), ["reviewPendingMemberRequest", "reviewPendingMembers"], { members: (p.memberIds ?? []).map(String), isApprove: p.isApprove !== false }, String(p.groupId ?? ""));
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
    def("get-group-chat-history", "Group chat history (real API call; 410 only when Zalo itself reports the endpoint gone)", async (p) => {
        const groupId = String(p.groupId ?? p.threadId ?? "");
        if (!groupId)
            throw new HttpError(400, "groupId is required");
        const count = p.count !== undefined ? Number(p.count) : undefined;
        return callLegacyEndpoint(() => count !== undefined && Number.isFinite(count)
            ? call(api(), ["getGroupChatHistory"], groupId, count)
            : call(api(), ["getGroupChatHistory"], groupId));
    });
    def("upgrade-group-to-community", "Upgrade a group to a community", async (p) => {
        return call(api(), ["upgradeGroupToCommunity"], String(p.groupId ?? ""));
    });
    def("invite-to-groups", "Invite a user to several groups (single inviteUserToGroups call)", async (p) => {
        const a = api();
        const userId = String(p.userId ?? "");
        if (!userId)
            throw new HttpError(400, "userId is required");
        const groupIds = (p.groupIds ?? []).map(String);
        if (!groupIds.length)
            throw new HttpError(400, "groupIds[] is required");
        try {
            return await call(a, ["inviteUserToGroups"], userId, groupIds);
        }
        catch (e) {
            // Fallback for builds without inviteUserToGroups: per-group adds.
            if (e instanceof HttpError && e.status === 501) {
                const out = [];
                for (const gid of groupIds) {
                    try {
                        out.push({ groupId: gid, ok: true, result: await a.addUserToGroup([userId], gid) });
                    }
                    catch (err) {
                        out.push({ groupId: gid, ok: false, error: err instanceof Error ? err.message : String(err) });
                    }
                }
                return out;
            }
            throw e;
        }
    });
    def("get-group-invites", "Pending group invitations", async () => {
        return call(api(), ["getGroupInviteBoxList"]);
    });
    def("get-group-invite-box", "Details of one group invitation (getGroupInviteBoxInfo)", async (p) => {
        const groupId = String(p.groupId ?? "");
        if (!groupId)
            throw new HttpError(400, "groupId is required");
        const payload = { groupId };
        if (p.mpage !== undefined)
            payload.mpage = Number(p.mpage);
        if (p.mcount !== undefined)
            payload.mcount = Number(p.mcount);
        return call(api(), ["getGroupInviteBoxInfo"], payload);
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
    def("get-mute-status", "Mute status of a conversation", async () => {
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
        return call(api(), ["addQuickMessage"], { keyword: String(p.keyword ?? ""), title: String(p.title ?? p.message ?? "") });
    });
    def("remove-quick-message", "Remove a quick message", async (p) => {
        return call(api(), ["removeQuickMessage"], String(p.itemId ?? ""));
    });
    def("update-quick-message", "Update a quick message", async (p) => {
        // zca-js signature: updateQuickMessage({ keyword, title }, itemId).
        return call(api(), ["updateQuickMessage"], { keyword: String(p.keyword ?? ""), title: String(p.title ?? p.message ?? "") }, Number(p.itemId ?? 0));
    });
    def("list-auto-replies", "List auto-reply rules", async () => {
        return call(api(), ["getAutoReplyList", "getListAutoReply"]);
    });
    def("create-auto-reply", "Create an auto-reply rule (max 1 active/account)", async (p) => {
        // zca-js permits uids as a single string or an array — normalise
        // before mapping so a scalar never throws a bare TypeError.
        const uidIn = p.uids ?? p.memberIds ?? [];
        const uids = (Array.isArray(uidIn) ? uidIn : [uidIn]).map(String);
        return call(api(), ["createAutoReply"], {
            content: String(p.content ?? p.message ?? ""),
            startTime: Number(p.startTime ?? 0),
            endTime: Number(p.endTime ?? 0),
            scope: p.scope ?? 0,
            isEnable: p.isEnable !== false,
            uids,
        });
    });
    def("update-auto-reply", "Update an auto-reply rule", async (p) => {
        const uidIn = p.uids ?? p.memberIds ?? [];
        const uids = (Array.isArray(uidIn) ? uidIn : [uidIn]).map(String);
        return call(api(), ["updateAutoReply"], {
            id: Number(p.replyId ?? p.id ?? 0),
            content: String(p.content ?? p.message ?? ""),
            startTime: Number(p.startTime ?? 0),
            endTime: Number(p.endTime ?? 0),
            scope: p.scope ?? 0,
            isEnable: p.isEnable !== false,
            uids,
        });
    });
    def("delete-auto-reply", "Delete an auto-reply rule", async (p) => {
        return call(api(), ["deleteAutoReply"], String(p.replyId ?? p.id ?? ""));
    });
    // ---------------------------------------------------------------
    // Profile & account (13 + devices/avatar-url/keep-alive)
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
    def("keep-alive", "Ping Zalo to keep the session alive (keepAlive)", async () => {
        return call(api(), ["keepAlive"]);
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
        // zca-js wants the fields nested: { profile: { name, dob, gender } }
        // with dob as a YYYY-MM-DD string.
        return call(api(), ["updateProfile"], {
            profile: {
                name: String(p.name ?? ""),
                dob: String(p.dob ?? p.dateOfBirth ?? ""),
                gender: p.gender,
            },
        });
    });
    def("update-profile-bio", "Update the profile bio/status line", async (p) => {
        return call(api(), ["updateBio", "updateProfileBio"], String(p.bio ?? ""));
    });
    def("change-avatar", "Change the account avatar (filePath or url)", async (p) => {
        const { file, cleanup } = await resolveAttachment(p, IMG_EXTS);
        try {
            return await call(api(), ["changeAccountAvatar", "updateAvatar"], file);
        }
        finally {
            if (cleanup)
                fs.promises.unlink(file).catch(() => { });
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
    def("get-avatar-url", "Avatar URLs for one or more users (getAvatarUrlProfile)", async (p) => {
        const ids = Array.isArray(p.userIds)
            ? p.userIds.map(String)
            : [String(p.userId ?? p.friendId ?? "")].filter(Boolean);
        if (!ids.length)
            throw new HttpError(400, "userId or userIds[] is required");
        const args = [ids.length === 1 ? ids[0] : ids];
        if (p.avatarSize !== undefined && Number.isFinite(Number(p.avatarSize))) {
            args.push(Number(p.avatarSize));
        }
        return call(api(), ["getAvatarUrlProfile"], ...args);
    });
    def("get-device-list", "Devices logged into this account (getListDevice)", async () => {
        return call(api(), ["getListDevice"]);
    });
    def("get-friend-board", "A user's board inside a DM", async (p) => {
        return call(api(), ["getFriendBoardList"], String(p.threadId ?? p.userId ?? ""));
    });
    // ---------------------------------------------------------------
    // Bank accounts (for selling bots; complements send-bank-card)
    // ---------------------------------------------------------------
    def("get-bank-list", "Banks supported by Zalo (getListBank)", async () => {
        return call(api(), ["getListBank"]);
    });
    def("get-bank-accounts", "The account's saved bank accounts (getListBankAccount)", async (p) => {
        const args = [];
        if (p.page !== undefined)
            args.push(Number(p.page));
        if (p.limit !== undefined)
            args.push(Number(p.limit));
        return call(api(), ["getListBankAccount"], ...args);
    });
    def("create-bank-account", "Save a bank account (binBank, numAccBank, nameAccBank)", async (p) => {
        const binBank = Number(p.binBank ?? p.bin ?? p.code ?? 0);
        const numAccBank = String(p.numAccBank ?? p.number ?? "");
        const nameAccBank = String(p.nameAccBank ?? p.name ?? "");
        if (!binBank || !numAccBank || !nameAccBank) {
            throw new HttpError(400, "binBank, numAccBank and nameAccBank are required");
        }
        return call(api(), ["createBankAccount"], { binBank, numAccBank, nameAccBank });
    });
    def("update-bank-account", "Update a saved bank account (accountId, binBank, numAccBank, nameAccBank)", async (p) => {
        const accountId = Number(p.accountId ?? 0);
        const binBank = Number(p.binBank ?? p.bin ?? p.code ?? 0);
        const numAccBank = String(p.numAccBank ?? p.number ?? "");
        const nameAccBank = String(p.nameAccBank ?? p.name ?? "");
        if (!accountId || !binBank || !numAccBank || !nameAccBank) {
            throw new HttpError(400, "accountId, binBank, numAccBank and nameAccBank are required");
        }
        return call(api(), ["updateBankAccount"], { accountId, binBank, numAccBank, nameAccBank });
    });
    def("delete-bank-account", "Delete a saved bank account (accountId)", async (p) => {
        const accountId = Number(p.accountId ?? 0);
        if (!accountId)
            throw new HttpError(400, "accountId is required");
        return call(api(), ["deleteBankAccount"], {
            accountId,
            isDefault: Boolean(p.isDefault),
        });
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
        // zca-js signature: createCatalog(catalogName: string).
        const name = String(p.name ?? p.catalogName ?? "");
        if (!name)
            throw new HttpError(400, "catalog name is required");
        return call(api(), ["createCatalog"], name);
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
    // Notes & boards (4) + labels & account settings (4)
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
    def("update-labels", "Replace conversation labels (updateLabels: labelData[], version)", async (p) => {
        const labelData = p.labelData ?? p.labels;
        if (!Array.isArray(labelData)) {
            throw new HttpError(400, "labelData[] is required");
        }
        return call(api(), ["updateLabels"], {
            labelData,
            version: Number(p.version ?? 0),
        });
    });
    def("get-settings", "Account settings", async () => {
        return call(api(), ["getSettings", "getAccountSettings"]);
    });
    def("update-setting", "Update one account setting", async (p) => {
        // zca-js signature: updateSettings(type, value) — two scalars.
        return call(api(), ["updateSettings", "updateSetting", "updateAccountSetting"], String(p.settingKey ?? p.type ?? ""), Number(p.settingValue ?? p.value ?? 0));
    });
    def("update-active-status", "Toggle the online/active status", async (p) => {
        return call(api(), ["updateActiveStatus", "setOnlineStatus"], Boolean(p.active));
    });
    // ---------------------------------------------------------------
    // Utilities (7)
    // ---------------------------------------------------------------
    def("search-stickers", "Search stickers by keyword", async (p) => {
        return call(api(), ["searchSticker"], String(p.keyword ?? ""));
    });
    def("get-stickers", "Sticker ids matching a keyword (getStickers)", async (p) => {
        return call(api(), ["getStickers"], String(p.keyword ?? ""));
    });
    def("search-sticker-detail", "Sticker detail", async (p) => {
        return call(api(), ["getStickerDetail", "getStickersDetail"], String(p.stickerId ?? ""));
    });
    def("get-sticker-category-detail", "All stickers in a category (getStickerCategoryDetail)", async (p) => {
        const cateId = Number(p.cateId ?? p.categoryId ?? 0);
        if (!cateId)
            throw new HttpError(400, "cateId is required");
        return call(api(), ["getStickerCategoryDetail"], cateId);
    });
    def("parse-link", "Parse a URL's metadata (title/description/thumbnail)", async (p) => {
        return call(api(), ["parseLink"], String(p.url ?? ""));
    });
    def("scan-url", "Check whether a URL is safe (scanURL)", async (p) => {
        const url = String(p.url ?? "");
        if (!url)
            throw new HttpError(400, "url is required");
        return call(api(), ["scanURL"], url);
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
        const file = path.join(ctx.config.passiveDir, `${gid.replace(/[^0-9A-Za-z_-]/g, "_")}.jsonl`);
        let lines;
        try {
            lines = fs.readFileSync(file, "utf8").split("\n").filter(Boolean);
        }
        catch {
            return [];
        }
        let rows = lines.slice(-count * 4).map((l) => {
            try {
                return JSON.parse(l);
            }
            catch {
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
        }
        catch {
            return [];
        }
    });
    // ---------------------------------------------------------------
    // Channel control (Dias-local equivalents of zaloclaw's 4)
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
        throw new HttpError(501, "self-update is an OpenClaw plugin concept; update Dias/the bridge instead");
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
        if (!uid)
            throw new HttpError(400, "could not extract a UID from the QR payload");
        const info = await call(api(), ["getUserInfo"], uid);
        return { uid, profile: info };
    });
    /**
     * Confine the file arguments of the file-taking `raw` methods to
     * $DIAS_HOME (via safePath, the same guard every named file action
     * uses), substituting the resolved absolute paths back into the
     * args. Matched case-insensitively on the method name. Any path
     * safePath rejects aborts the call with a 400 BEFORE dispatch.
     *
     * zca-js file parameters are `AttachmentSource` (= string | object)
     * or arrays of it, and the library wraps scalars into arrays before
     * reading files — so BOTH the scalar and the array form must be
     * confined. A string value is a local path; a non-string (object
     * form) is caller-supplied bytes/metadata, not a local path, and
     * passes through unchanged.
     */
    const confineRawFileArgs = (method, args) => {
        const confineValue = (v) => {
            if (typeof v !== "string")
                return v;
            const resolved = safePath(ctx.config, v);
            if (!resolved) {
                throw new HttpError(400, "raw: file path invalid or outside $DIAS_HOME");
            }
            return resolved;
        };
        /** AttachmentSource | AttachmentSource[] — confine either form. */
        const confineSource = (v) => Array.isArray(v) ? v.map(confineValue) : confineValue(v);
        const objArg = (v) => v && typeof v === "object" && !Array.isArray(v) ? v : null;
        const out = [...args];
        switch (method.toLowerCase()) {
            case "uploadattachment":
                // args[0]: AttachmentSource | AttachmentSource[]
                if (out.length)
                    out[0] = confineSource(out[0]);
                break;
            case "sendmessage": {
                // args[0].attachments: AttachmentSource | AttachmentSource[]
                const first = objArg(out[0]);
                if (first && "attachments" in first) {
                    first.attachments = confineSource(first.attachments);
                }
                break;
            }
            case "changeaccountavatar":
            case "changegroupavatar":
                // args[0]: AttachmentSource
                if (out.length)
                    out[0] = confineValue(out[0]);
                break;
            case "uploadproductphoto": {
                // args[0].file: AttachmentSource
                const first = objArg(out[0]);
                if (first && "file" in first)
                    first.file = confineValue(first.file);
                break;
            }
            case "creategroup": {
                // args[0].avatarSource: AttachmentSource; args[0].avatarPath: string
                const first = objArg(out[0]);
                if (first) {
                    if ("avatarSource" in first)
                        first.avatarSource = confineValue(first.avatarSource);
                    if ("avatarPath" in first)
                        first.avatarPath = confineValue(first.avatarPath);
                }
                break;
            }
            case "addquickmessage":
            case "updatequickmessage": {
                // args[0].media: AttachmentSource
                const first = objArg(out[0]);
                if (first && "media" in first)
                    first.media = confineValue(first.media);
                break;
            }
            case "createproductcatalog":
            case "updateproductcatalog": {
                // args[0].files: AttachmentSource[]
                const first = objArg(out[0]);
                if (first && "files" in first)
                    first.files = confineSource(first.files);
                break;
            }
        }
        return out;
    };
    // Generic escape hatch: call any zca-js api method by name —
    // EXCEPT anything that can touch the session. The denylist runs
    // BEFORE the connection check on purpose: a blocked method is 403
    // even while offline, and session material never leaves the bridge.
    def("raw", "Call any zca-js api method: { method, args[] } (session methods are denied)", async (p) => {
        const method = String(p.method ?? "");
        if (rawMethodDenied(method)) {
            throw new HttpError(403, `method '${method}' is denied: session/credential methods are never exposed by the bridge`);
        }
        const a = api();
        if (!method || typeof a[method] !== "function") {
            throw new HttpError(501, `zca-js api has no method '${method}'`);
        }
        const args = Array.isArray(p.args) ? p.args : [];
        return a[method](...confineRawFileArgs(method, args));
    });
    return actions;
}
