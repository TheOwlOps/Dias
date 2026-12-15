// BBP v1 surface for the Zalo Personal bridge (design:
// bridge-protocol-design.md §3, §5.2, §8, §10.2; Amendment A:
// ADDITIVE ONLY — this module adds a dual-stack /bbp/v1/* surface
// beside the legacy routes and changes no legacy behaviour).
//
// The wire shapes here must satisfy the Rust serde model in
// braining/dias-core/src/server/channels/model.rs exactly:
//   * EventEnvelope — optional fields OMITTED when absent (Rust uses
//     skip_serializing_if); `data` omitted when null.
//   * ChannelMessage / MessageSegment — adjacently-shaped segment
//     objects tagged by "type"; Option fields of segment variants
//     serialize as explicit null (serde does not skip them there).
//   * ActionResponse — {status, retcode, data?, echo}; `data` is
//     omitted when null (e.g. unsupported responses carry no data).
//   * HelloResponse — no account field, no uid/name anywhere (§3.7).
import crypto from "node:crypto";
import { REACTIONS, safePath } from "./util.js";
import { HttpError } from "./actions.js";
export const BRIDGE_VERSION = "0.1.0";
export const CHANNEL_ID = "zalo-personal";
export const ACCOUNT_ID = "default";
const RING_CAP = 500;
/**
 * The §5.1-shaped capabilities declaration for zalo-personal — a
 * verbatim JSON translation of Rust's `zalo_personal_capabilities()`
 * (model.rs). Key order matches the Rust struct field order so the
 * canonical JSON.stringify below is stable. bridge.json embeds this
 * exact object; a test asserts the two never drift.
 */
export const BBP_CAPABILITIES = {
    direct_messages: true,
    groups: true,
    threads: false,
    max_text_len: 4000,
    segments: {
        text: "native",
        mention: "native",
        reply: "native",
        image: "native",
        voice: "native",
        video: "native",
        file: "native",
        sticker: "native",
        location: "unsupported",
        contact: "unsupported",
        link: "native",
        face: "unsupported",
        poke: "unsupported",
        forward: "unsupported",
    },
    edit: "unsupported",
    delete_for_everyone: "native",
    reactions: { fixed: [...REACTIONS] },
    typing: true,
    presence: true,
    receipt_delivered: true,
    receipt_read: true,
    reply_window: null,
    media_max_bytes: null,
    history_backfill: "degraded",
    multi_account: false,
    pacing: null,
};
/** sha256 hex of the canonical JSON.stringify of the capabilities. */
export const CAPABILITIES_HASH = crypto
    .createHash("sha256")
    .update(JSON.stringify(BBP_CAPABILITIES))
    .digest("hex");
/** BBP action names this bridge actually implements (bridge.json). */
export const BBP_ACTIONS = [
    "message.send",
    "message.react",
    "message.delete",
    "typing.start",
    "conversation.get",
    "conversation.members",
    "user.get",
    "account.status",
    "account.logout",
];
/** BBP event kinds this bridge actually emits (bridge.json). */
export const BBP_EVENTS = [
    "message.created",
    "message.deleted",
    "reaction.added",
    "typing",
    "receipt.delivered",
    "receipt.read",
    "friend.request",
    "friend.accepted",
    "member.joined",
    "member.left",
    "member.added",
    "member.removed",
    "conversation.renamed",
    "login.state_changed",
    "meta.heartbeat",
    "meta.error",
];
function truncateChars(s, max) {
    const chars = [...s];
    if (chars.length <= max)
        return s;
    return chars.slice(0, max).join("") + "…";
}
function segmentPlainText(seg) {
    switch (seg?.type) {
        case "text":
            return String(seg.text ?? "");
        case "mention":
            return `@${seg.display_name ?? seg.user_id ?? ""}`;
        case "reply":
            return Array.isArray(seg.quote)
                ? `> ${truncateChars(plainText(seg.quote), 200)}`
                : "> [quoted message]";
        case "image":
            return seg.caption != null ? `[image: ${seg.caption}]` : "[image]";
        case "voice":
            return seg.duration_ms != null
                ? `[voice ${Math.floor(Number(seg.duration_ms) / 1000)}s]`
                : "[voice]";
        case "video":
            return "[video]";
        case "file":
            return seg.media?.name ? `[file: ${seg.media.name}]` : "[file]";
        case "sticker":
            if (seg.keyword != null)
                return `[sticker: ${seg.keyword}]`;
            if (seg.native_id != null)
                return `[sticker: ${seg.native_id}]`;
            return "[sticker]";
        case "location":
            return seg.label != null
                ? `[location: ${seg.label}]`
                : `[location: ${seg.lat},${seg.lon}]`;
        case "contact":
            return `[contact: ${seg.display_name ?? ""}]`;
        case "link":
            return String(seg.url ?? "");
        case "face":
            return seg.name != null ? String(seg.name) : "[face]";
        case "poke":
            return "[poke]";
        case "forward":
            return "[forwarded]";
        default:
            return "";
    }
}
export function plainText(content) {
    if (!Array.isArray(content))
        return "";
    let out = "";
    content.forEach((seg, i) => {
        if (seg?.type === "reply") {
            if (out && !out.endsWith("\n"))
                out += "\n";
            out += segmentPlainText(seg);
            if (i + 1 < content.length)
                out += "\n";
        }
        else {
            out += segmentPlainText(seg);
        }
    });
    return out;
}
// ---------------------------------------------------------------------
// Small defensive extractors for zca-js payload shapes (the bridge's
// BridgeEvent/BridgeMessage payloads are intentionally open-shaped).
// ---------------------------------------------------------------------
function str(v) {
    return v == null ? "" : String(v);
}
function pickId(...vals) {
    for (const v of vals) {
        if (v != null && String(v) !== "")
            return String(v);
    }
    return "";
}
/** Extract {name, avatar} from a getUserInfo-style result, whose
 *  profile may live under changed_profiles[uid], profiles[uid],
 *  profile, or at the top level. */
function extractProfile(result, uid) {
    const r = (result ?? {});
    let p = r.changed_profiles?.[uid] ?? r.profiles?.[uid] ?? r.profile ?? null;
    if (!p && (r.displayName || r.zaloName || r.username || r.avatar))
        p = r;
    p = p ?? {};
    return {
        name: str(p.displayName || p.zaloName || p.username || ""),
        avatar: p.avatar ? str(p.avatar) : "",
    };
}
function zaloCodeOf(e) {
    if (e && typeof e === "object") {
        const code = e.code;
        if (typeof code === "number")
            return code;
    }
    return undefined;
}
export class BbpSurface {
    deps;
    #seq = 0;
    #buffer = [];
    /** BBP-only SSE subscribers (never state.sseClients). */
    sseClients = new Set();
    constructor(deps) {
        this.deps = deps;
    }
    /** Wire the BridgeState taps (called once from startBridge). */
    registerTaps() {
        const { state } = this.deps;
        state.bbpMessageTap = (msg) => this.ingestMessage(msg);
        state.bbpEventTap = (ev) => this.ingestEvent(ev);
        state.bbpStatusTap = (status, error) => this.ingestStatus(status, error);
    }
    // -- hello (§3.7: no account PII by construction) -------------------
    hello() {
        return {
            bridge_id: CHANNEL_ID,
            bridge_version: BRIDGE_VERSION,
            protocol_versions: [1],
            instance_id: this.deps.instanceId,
            manifest_version: 1,
            login_state: this.mapStatus(this.deps.state.status),
            capabilities_hash: CAPABILITIES_HASH,
        };
    }
    /** BridgeStatus -> BBP LoginState. The four bridge states map
     *  directly (connected/qr_pending/error/starting); BBP's
     *  logged_out/stopped have no bridge counterpart in v1. */
    mapStatus(status) {
        return status;
    }
    // -- envelope factory + ring buffer ---------------------------------
    #envelope(kind, opts = {}) {
        this.#seq += 1;
        const env = {
            protocol: "bbp",
            version: 1,
            type: "event",
            event_id: `${this.deps.instanceId}:${this.#seq}`,
            ts: new Date().toISOString(),
            channel_id: CHANNEL_ID,
            account_id: ACCOUNT_ID,
            kind,
        };
        if (opts.address)
            env.address = opts.address;
        if (opts.actor)
            env.actor = opts.actor;
        if (opts.message)
            env.message = opts.message;
        if (opts.data !== undefined)
            env.data = opts.data;
        if (opts.raw !== undefined)
            env.raw = opts.raw;
        return env;
    }
    /** A meta.heartbeat envelope for the SSE stream. Heartbeats are
     *  SSE-only: they are minted on demand and never ring-buffered. */
    heartbeatEnvelope() {
        return this.#envelope("meta.heartbeat");
    }
    #emit(env) {
        this.#buffer.push(env);
        if (this.#buffer.length > RING_CAP) {
            this.#buffer.splice(0, this.#buffer.length - RING_CAP);
        }
        const line = `data: ${JSON.stringify(env)}\n\n`;
        for (const res of this.sseClients) {
            try {
                res.write(line);
            }
            catch {
                this.sseClients.delete(res);
            }
        }
    }
    /**
     * Cursor drain (NON-destructive): unknown/null cursor -> all
     * buffered events; a known cursor -> the events after it; an
     * unknown STALE cursor (already evicted) -> all buffered events
     * (consumers dedupe by event_id).
     */
    drain(after) {
        if (after == null || after === "")
            return [...this.#buffer];
        const idx = this.#buffer.findIndex((e) => e.event_id === after);
        if (idx === -1)
            return [...this.#buffer];
        return this.#buffer.slice(idx + 1);
    }
    // -- address / actor builders ----------------------------------------
    #address(conversationId, kind) {
        // thread_id is omitted (Rust: skip_serializing_if = None).
        return {
            channel_id: CHANNEL_ID,
            account_id: ACCOUNT_ID,
            conversation_id: conversationId,
            conversation_kind: kind,
        };
    }
    #actor(userId, displayName) {
        const actor = { platform_user_id: userId };
        if (displayName)
            actor.display_name = displayName;
        return actor;
    }
    // -- event ingestion --------------------------------------------------
    ingestMessage(msg) {
        const env = this.#messageEnvelope(msg);
        if (env)
            this.#emit(env);
    }
    #messageEnvelope(msg) {
        const kind = msg.thread_type === "group" ? "group" : "direct";
        const address = this.#address(msg.thread_id, kind);
        const author = this.#actor(msg.author_id, msg.author_name || undefined);
        const segments = [];
        let replyTo;
        // Reply segment first, when a quote with an extractable message
        // id is present (Rust fixture shape: Reply{message_id, quote}).
        const quote = msg.quote;
        if (quote && typeof quote === "object") {
            const qid = pickId(quote.msgId, quote.cliMsgId);
            if (qid) {
                replyTo = qid;
                const qtext = typeof quote.msg === "string"
                    ? quote.msg
                    : typeof quote.content === "string"
                        ? quote.content
                        : typeof quote.text === "string"
                            ? quote.text
                            : null;
                segments.push({
                    type: "reply",
                    message_id: qid,
                    quote: qtext != null ? [{ type: "text", text: qtext }] : null,
                });
            }
        }
        if (msg.text)
            segments.push({ type: "text", text: msg.text });
        // Mentions deliberately stay in raw: appending Mention segments
        // would change the derived plain text away from the legacy text.
        for (const att of msg.attachments ?? []) {
            const seg = this.#attachmentSegment(att);
            if (seg)
                segments.push(seg);
        }
        if (segments.length === 0)
            return null;
        // message_id synthesis (documented): prefer the platform msgId,
        // then the client msgId, else a stable per-(thread,ts,author)
        // composite so the envelope always carries an id.
        const messageId = msg.id ?? msg.cli_msg_id ?? `${msg.thread_id}:${msg.ts}:${msg.author_id}`;
        const message = {
            message_id: messageId,
            address,
            author,
            content: segments,
            // BridgeMessage.ts is SECONDS; ChannelMessage.ts is RFC 3339.
            ts: new Date(msg.ts * 1000).toISOString(),
        };
        if (replyTo)
            message.reply_to = replyTo;
        message.raw = msg; // the BridgeMessage itself (already sanitized)
        return this.#envelope("message.created", {
            address,
            actor: author,
            message,
            data: msg.self ? { self: true } : undefined,
        });
    }
    #attachmentSegment(att) {
        const url = att.url ?? att.thumb;
        if (!url)
            return null; // no URL at all -> no media segment
        const media = { url };
        const k = String(att.kind ?? "").toLowerCase();
        if (k.includes("photo") || k.includes("image")) {
            return { type: "image", media, caption: att.title ?? null };
        }
        if (k.includes("video")) {
            return {
                type: "video",
                media,
                duration_ms: null,
                thumb: att.thumb && att.thumb !== url ? { url: att.thumb } : null,
            };
        }
        if (k.includes("voice") || k.includes("audio")) {
            return { type: "voice", media, duration_ms: null };
        }
        if (k.includes("link")) {
            return {
                type: "link",
                url,
                title: att.title ?? null,
                media: att.thumb ? { url: att.thumb } : null,
            };
        }
        if (k.includes("sticker")) {
            return { type: "sticker", media, native_id: null, keyword: att.title ?? null };
        }
        // "file" and every unknown kind degrade to a File segment.
        if (att.title)
            media.name = att.title;
        return { type: "file", media };
    }
    ingestEvent(ev) {
        // pushMessage internally calls pushEvent({type:"message",...});
        // the full message arrives via the message tap — ignore it here.
        if (ev.type === "message")
            return;
        const env = this.#eventEnvelope(ev);
        if (env)
            this.#emit(env);
    }
    #eventEnvelope(ev) {
        const tsIso = typeof ev.ts === "number" && ev.ts > 0
            ? new Date(ev.ts * 1000).toISOString()
            : new Date().toISOString();
        const data = (ev.data ?? {});
        const inner = (data.data ?? data.dest?.data ?? {});
        switch (ev.type) {
            case "reaction": {
                const threadId = pickId(ev.thread_id, data.threadId, inner.threadId);
                const target = pickId(data.msgId, data.cliMsgId, data.globalMsgId, inner.msgId, inner.cliMsgId, inner.globalMsgId);
                if (!threadId && !target)
                    return null;
                const isGroup = ev.thread_type === "group" || data.threadType === 1 || data.threadType === "group";
                const address = threadId
                    ? this.#address(threadId, isGroup ? "group" : "direct")
                    : undefined;
                const actorId = pickId(data.uidFrom, data.actorId, data.userId, inner.uidFrom, ev.actor_id);
                const actor = actorId
                    ? this.#actor(actorId, str(data.dName || data.displayName || "") || undefined)
                    : undefined;
                const emoji = pickId(data.icon, data.emoji, data.reaction, inner.icon, inner.emoji);
                const evData = {};
                if (emoji)
                    evData.emoji = emoji;
                if (target)
                    evData.message_id = target;
                const cli = pickId(data.cliMsgId, inner.cliMsgId);
                if (cli)
                    evData.cli_msg_id = cli;
                const message = target
                    ? {
                        message_id: target,
                        address: address ?? this.#address(threadId, "direct"),
                        author: actor ?? { platform_user_id: "" },
                        content: [],
                        ts: tsIso,
                    }
                    : undefined;
                return this.#envelope("reaction.added", {
                    address, actor, message, data: evData, raw: ev,
                });
            }
            case "undo": {
                const threadId = pickId(ev.thread_id, data.threadId, inner.threadId);
                const target = pickId(data.msgId, data.cliMsgId, data.globalMsgId, inner.msgId, inner.cliMsgId, inner.globalMsgId);
                const evData = {};
                if (target)
                    evData.message_id = target;
                const cli = pickId(data.cliMsgId, inner.cliMsgId);
                if (cli)
                    evData.cli_msg_id = cli;
                const address = threadId
                    ? this.#address(threadId, ev.thread_type === "group" ? "group" : "direct")
                    : undefined;
                const message = target
                    ? {
                        message_id: target,
                        address: address ?? this.#address(threadId, "direct"),
                        author: { platform_user_id: "" },
                        content: [],
                        ts: tsIso,
                    }
                    : undefined;
                return this.#envelope("message.deleted", {
                    address, message, data: evData, raw: ev,
                });
            }
            case "typing": {
                const threadId = pickId(ev.thread_id, data.threadId);
                if (!threadId)
                    return null;
                const address = this.#address(threadId, ev.thread_type === "group" ? "group" : "direct");
                const actorId = pickId(data.uidFrom, data.userId, inner.uidFrom);
                return this.#envelope("typing", {
                    address,
                    actor: actorId ? this.#actor(actorId) : undefined,
                    data: { active: true },
                    raw: ev,
                });
            }
            case "seen_messages":
            case "delivered_messages": {
                const items = Array.isArray(ev.messages) ? ev.messages : [];
                const messageIds = [];
                for (const item of items) {
                    if (typeof item === "string" && item)
                        messageIds.push(item);
                    else if (item && typeof item === "object") {
                        const id = pickId(item.msgId, item.cliMsgId, item.globalMsgId, item.id);
                        if (id)
                            messageIds.push(id);
                    }
                }
                return this.#envelope(ev.type === "seen_messages" ? "receipt.read" : "receipt.delivered", { data: { message_ids: messageIds }, raw: ev });
            }
            case "friend_event": {
                const name = str(ev.event ?? "");
                let kind = null;
                if (/request/i.test(name))
                    kind = "friend.request";
                else if (/accept|added/i.test(name))
                    kind = "friend.accepted";
                if (!kind)
                    return null; // other friend events are skipped in v1
                const actorId = pickId(data.userId, data.uid, data.uidFrom);
                return this.#envelope(kind, {
                    actor: actorId ? this.#actor(actorId) : undefined,
                    data: { event: name },
                    raw: ev,
                });
            }
            case "group_event": {
                const name = str(ev.event ?? "");
                let kind = null;
                if (/rename|change.*name/i.test(name))
                    kind = "conversation.renamed";
                else if (/leave/i.test(name))
                    kind = "member.left";
                else if (/remove|kick/i.test(name))
                    kind = "member.removed";
                else if (/add/i.test(name))
                    kind = "member.added";
                else if (/join/i.test(name))
                    kind = "member.joined";
                if (!kind)
                    return null;
                const convId = pickId(data.groupId, data.threadId, data.id, ev.thread_id);
                if (!convId)
                    return null;
                const evData = { event: name };
                if (kind === "conversation.renamed") {
                    const title = pickId(data.name, data.groupName, data.newName);
                    if (title)
                        evData.title = title;
                }
                const actorId = pickId(data.actorId, data.uidFrom, data.userId);
                return this.#envelope(kind, {
                    address: this.#address(convId, "group"),
                    actor: actorId ? this.#actor(actorId) : undefined,
                    data: evData,
                    raw: ev,
                });
            }
            default:
                return null;
        }
    }
    ingestStatus(status, error) {
        this.#emit(this.#envelope("login.state_changed", {
            data: { state: this.mapStatus(status) },
        }));
        if (status === "error" && error) {
            this.#emit(this.#envelope("meta.error", { data: { message: error } }));
        }
    }
    // -- actions (§3.4/§3.5) ----------------------------------------------
    #ok(echo, data) {
        return { status: "ok", retcode: 0, data, echo };
    }
    #failed(echo, retcode, message, extra) {
        return {
            status: "failed",
            retcode,
            data: { message, ...(extra ?? {}) },
            echo,
        };
    }
    #unsupported(echo) {
        // Rust ActionResponse::unsupported carries data: Null, which
        // serde skips — so no `data` key on the wire.
        return { status: "unsupported", retcode: 4001, echo };
    }
    #notLoggedIn(echo) {
        return this.#failed(echo, 5001, "not_logged_in");
    }
    /** Find the cli_msg_id for a platform message_id in the bridge's
     *  (non-destructively snapshotted) inbound queue. Best effort:
     *  the queue is bounded and legacy-drained, so a miss yields "". */
    lookupCliMsgId(messageId) {
        for (const m of this.deps.state.messages.snapshot()) {
            if (m.id != null && String(m.id) === messageId) {
                return m.cli_msg_id != null ? String(m.cli_msg_id) : null;
            }
        }
        return null;
    }
    /**
     * Handle one POST /bbp/v1/actions body. ALWAYS resolves to an
     * ActionResponse envelope (never throws): the server answers
     * HTTP 200 for every well-formed actions call.
     */
    async handleAction(body) {
        const echo = body && typeof body.action_id === "string" ? body.action_id : "";
        if (!echo) {
            // Missing action_id: failed 1001 (transport band), echo "".
            return this.#failed("", 1001, "missing action_id");
        }
        try {
            return await this.#dispatch(echo, body);
        }
        catch (e) {
            return this.#mapError(echo, e);
        }
    }
    #mapError(echo, e) {
        const rawMsg = e instanceof Error ? e.message : String(e);
        if ((e instanceof HttpError && e.status === 503) ||
            /not connected/i.test(rawMsg)) {
            return this.#notLoggedIn(echo);
        }
        const extra = {};
        const code = zaloCodeOf(e);
        if (code !== undefined)
            extra.platform_code = code;
        // Error text is capped and must never contain credentials; the
        // bridge token is never part of action error messages.
        return this.#failed(echo, 2000, rawMsg.slice(0, 300), extra);
    }
    async #dispatch(echo, body) {
        const { state, zalo, runAction } = this.deps;
        const action = str(body.action ?? "");
        const params = (body.params ?? {});
        const address = (body.address ?? undefined);
        const convId = address?.conversation_id != null ? String(address.conversation_id) : "";
        const threadType = address?.conversation_kind === "group" ? "group" : "user";
        const needConv = () => convId ? null : this.#failed(echo, 3002, "address.conversation_id is required");
        switch (action) {
            case "message.send": {
                const bad = needConv();
                if (bad)
                    return bad;
                if (!zalo.getApi())
                    return this.#notLoggedIn(echo);
                return this.#sendMessage(echo, params, convId, threadType);
            }
            case "message.react": {
                const emoji = str(params.emoji ?? "");
                if (!REACTIONS.includes(emoji)) {
                    return this.#failed(echo, 3002, "emoji is not in the fixed reaction set");
                }
                const bad = needConv();
                if (bad)
                    return bad;
                const messageId = str(params.message_id ?? "");
                if (!messageId)
                    return this.#failed(echo, 3002, "message_id is required");
                await runAction("add-reaction", {
                    msgId: messageId,
                    cliMsgId: this.lookupCliMsgId(messageId) ?? "",
                    threadId: convId,
                    thread_type: threadType,
                    icon: emoji,
                });
                return this.#ok(echo, {});
            }
            case "message.unreact":
                // The action catalogue has add-reaction but no
                // remove-reaction action, so unreact is honestly unsupported.
                return this.#unsupported(echo);
            case "message.delete": {
                const bad = needConv();
                if (bad)
                    return bad;
                const messageId = str(params.message_id ?? "");
                if (!messageId)
                    return this.#failed(echo, 3002, "message_id is required");
                // Zalo has no lesser delete: for_everyone=false still maps
                // to undo-message (recall for everyone), the only removal
                // the platform offers for own messages via this bridge.
                await runAction("undo-message", {
                    msgId: messageId,
                    cliMsgId: this.lookupCliMsgId(messageId) ?? "",
                    threadId: convId,
                    thread_type: threadType,
                });
                return this.#ok(echo, {});
            }
            case "message.edit":
                // zca-js exposes no message edit (capabilities: edit unsupported).
                return this.#unsupported(echo);
            case "history.list":
                return this.#unsupported(echo);
            case "typing.start": {
                const bad = needConv();
                if (bad)
                    return bad;
                // send-typing fits: {threadId, thread_type} -> sendTypingEvent.
                await runAction("send-typing", {
                    threadId: convId,
                    thread_type: threadType,
                });
                return this.#ok(echo, {});
            }
            case "typing.stop":
                // zca-js typing is a one-shot sendTypingEvent with no stop
                // counterpart in the catalogue — honestly unsupported.
                return this.#unsupported(echo);
            case "conversation.get": {
                const bad = needConv();
                if (bad)
                    return bad;
                const api = zalo.getApi();
                if (!api)
                    return this.#notLoggedIn(echo);
                if (address?.conversation_kind === "group") {
                    const info = await api.getGroupInfo(convId);
                    const g = info?.gridInfoMap?.[convId] ?? {};
                    const data = {
                        title: str(g.name ?? g.groupName ?? ""),
                        kind: "group",
                    };
                    const mc = Array.isArray(g.memVerList)
                        ? g.memVerList.length
                        : Array.isArray(g.memberIds)
                            ? g.memberIds.length
                            : Array.isArray(g.currentMembers)
                                ? g.currentMembers.length
                                : typeof g.totalMember === "number"
                                    ? g.totalMember
                                    : typeof g.memberCount === "number"
                                        ? g.memberCount
                                        : null;
                    if (mc != null)
                        data.member_count = mc;
                    const av = g.avatar ?? g.fullAvatar;
                    if (av)
                        data.avatar_url = str(av);
                    return this.#ok(echo, data);
                }
                const info = await runAction("get-user-info", { userId: convId });
                const prof = extractProfile(info, convId);
                const data = { title: prof.name, kind: "direct" };
                if (prof.avatar)
                    data.avatar_url = prof.avatar;
                return this.#ok(echo, data);
            }
            case "conversation.members": {
                // Groups only (mirrors the /group/members route logic);
                // a direct conversation has no member list — unsupported.
                if (address?.conversation_kind !== "group") {
                    return this.#unsupported(echo);
                }
                const bad = needConv();
                if (bad)
                    return bad;
                const api = zalo.getApi();
                if (!api)
                    return this.#notLoggedIn(echo);
                const info = await api.getGroupInfo(convId);
                const g = info?.gridInfoMap?.[convId] ?? {};
                let ids = [];
                if (Array.isArray(g.memVerList)) {
                    ids = g.memVerList.map((s) => String(s).split("_")[0]);
                }
                else if (Array.isArray(g.memberIds)) {
                    ids = g.memberIds.map(String);
                }
                else if (Array.isArray(g.currentMembers)) {
                    ids = g.currentMembers.map((m) => str(m.id ?? m.uid ?? ""));
                }
                ids = ids.filter(Boolean);
                let profiles = {};
                if (ids.length) {
                    const mp = await api.getGroupMembersInfo(ids, convId);
                    profiles = mp?.changed_profiles ?? mp?.profiles ?? {};
                }
                const members = ids.map((uid) => {
                    const p = profiles[uid] ?? {};
                    const m = { platform_user_id: uid };
                    const name = p.displayName || p.zaloName || p.username;
                    if (name)
                        m.display_name = str(name);
                    if (p.avatar)
                        m.avatar_url = str(p.avatar);
                    return m;
                });
                return this.#ok(echo, { members });
            }
            case "user.get": {
                const uid = str(params.platform_user_id ?? "");
                if (!uid)
                    return this.#failed(echo, 3002, "platform_user_id is required");
                const info = await runAction("get-user-info", { userId: uid });
                const prof = extractProfile(info, uid);
                const actor = { platform_user_id: uid };
                if (prof.name)
                    actor.display_name = prof.name;
                if (prof.avatar)
                    actor.avatar_url = prof.avatar;
                return this.#ok(echo, actor);
            }
            case "account.status": {
                const data = {
                    login_state: this.mapStatus(state.status),
                    account: null,
                };
                if (state.selfProfile) {
                    const account = {
                        platform_user_id: str(state.selfProfile.userId ?? ""),
                    };
                    const name = state.selfProfile.displayName ||
                        state.selfProfile.zaloName ||
                        state.selfProfile.username ||
                        "";
                    if (name)
                        account.display_name = str(name);
                    if (state.selfProfile.avatar) {
                        account.avatar_url = str(state.selfProfile.avatar);
                    }
                    data.account = account;
                }
                return this.#ok(echo, data);
            }
            case "account.logout": {
                await zalo.logout();
                return this.#ok(echo, {});
            }
            default:
                return this.#unsupported(echo);
        }
    }
    async #sendMessage(echo, params, convId, threadType) {
        const { runAction, config } = this.deps;
        const content = Array.isArray(params.content) ? params.content : [];
        const text = plainText(content);
        // Path-sourced media: image/file segments whose media is a Path
        // under $DIAS_HOME (safePath-checked) are ALSO sent via the
        // send-image/send-file actions, with the derived text of the
        // remaining segments as caption.
        const pathMedia = [];
        const rest = [];
        for (const seg of content) {
            if ((seg?.type === "image" || seg?.type === "file") &&
                seg.media &&
                typeof seg.media.path === "string") {
                const safe = safePath(config, seg.media.path);
                if (!safe) {
                    return this.#failed(echo, 3002, "media path is outside $DIAS_HOME");
                }
                pathMedia.push({ kind: seg.type, path: safe });
            }
            else {
                rest.push(seg);
            }
        }
        const extractMsgId = (r) => {
            const msgId = r?.message?.msgId;
            return msgId != null ? String(msgId) : null;
        };
        if (pathMedia.length > 0) {
            const caption = plainText(rest);
            let messageId = null;
            if (caption) {
                const r = await runAction("send", {
                    threadId: convId,
                    message: caption,
                    thread_type: threadType,
                });
                messageId = extractMsgId(r) ?? messageId;
            }
            for (const pm of pathMedia) {
                const r = await runAction(pm.kind === "image" ? "send-image" : "send-file", {
                    threadId: convId,
                    thread_type: threadType,
                    filePath: pm.path,
                    caption,
                });
                messageId = extractMsgId(r) ?? messageId;
            }
            return this.#ok(echo, { message_id: messageId });
        }
        if (!text)
            return this.#failed(echo, 3002, "empty content");
        // URL-sourced media alone (no text-bearing segment, no path
        // media) cannot be sent: the bridge does not fetch arbitrary
        // URLs for BBP sends. With real text present, the text (whose
        // derived form includes the media placeholders) is sent and the
        // URL media is dropped — degrade, documented here.
        const hasUrlMedia = content.some((s) => s?.media && typeof s.media.url === "string");
        const hasTextBearing = content.some((s) => s?.type === "text" || s?.type === "mention" || s?.type === "reply");
        if (hasUrlMedia && !hasTextBearing) {
            return this.#failed(echo, 3002, "url media cannot be sent without text or a local path");
        }
        const r = await runAction("send", {
            threadId: convId,
            message: text,
            thread_type: threadType,
        });
        return this.#ok(echo, { message_id: extractMsgId(r) });
    }
}
