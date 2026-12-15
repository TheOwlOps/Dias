// BBP v1 surface for the WhatsApp Personal bridge — the same
// dual-stack shape as the Zalo reference bridge (src/bbp.ts there):
// hello (no PII), a 500-deep ring buffer with cursor drain, an SSE
// client set, and an action dispatcher that ALWAYS resolves to an
// ActionResponse envelope. Retcode bands match Zalo's surface:
//   0 ok · 1001 transport (missing action_id) · 2000 generic failure
//   3xxx client errors (3002 validation, 3003 RISK_NOT_ACKNOWLEDGED)
//   4001 unsupported · 5xxx availability (5001 not_logged_in,
//   5003 PACING_DAILY_CAP)
//
// The wire shapes satisfy the Rust serde model in
// braining/dias-core/src/server/channels/model.rs exactly (optional
// fields omitted when absent; segment Option fields as explicit
// null), same as the Zalo surface.
import crypto from "node:crypto";
import { BRIDGE_VERSION, CHANNEL_ID, ACCOUNT_ID, BBP_CAPABILITIES, RETCODE_RISK_NOT_ACKNOWLEDGED, RETCODE_PACING_DAILY_CAP, } from "./bbp-constants.js";
import { safePath } from "./util.js";
import { HttpError, RiskNotAcknowledgedError } from "./errors.js";
import { PacingCapError } from "./pacing.js";
export { BRIDGE_VERSION, CHANNEL_ID, ACCOUNT_ID, BBP_CAPABILITIES, PACING, RETCODE_RISK_NOT_ACKNOWLEDGED, RETCODE_PACING_DAILY_CAP, } from "./bbp-constants.js";
const RING_CAP = 500;
/** sha256 hex of the canonical JSON.stringify of the capabilities. */
export const CAPABILITIES_HASH = crypto
    .createHash("sha256")
    .update(JSON.stringify(BBP_CAPABILITIES))
    .digest("hex");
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
function str(v) {
    return v == null ? "" : String(v);
}
export class BbpSurface {
    deps;
    #seq = 0;
    #buffer = [];
    /** BBP-only SSE subscribers. */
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
    // -- hello (§3.7: no account PII by construction — no phone, no
    //    name, no JID of the account anywhere in this payload) --------
    hello() {
        return {
            bridge_id: CHANNEL_ID,
            bridge_version: BRIDGE_VERSION,
            protocol_versions: [1],
            instance_id: this.deps.instanceId,
            manifest_version: 1,
            login_state: this.mapLoginState(this.deps.state.loginState),
            capabilities_hash: CAPABILITIES_HASH,
        };
    }
    /** WaLoginState -> Rust LoginState vocabulary. */
    mapLoginState(state) {
        switch (state) {
            case "connected":
                return "connected";
            case "qr":
                return "qr_pending";
            case "connecting":
                return "starting";
            case "logged_out":
                return "logged_out";
            case "disconnected":
            default:
                return "logged_out";
        }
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
    /** meta.heartbeat envelope for the SSE stream (SSE-only, never
     *  ring-buffered — minted on demand, like Zalo's). */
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
     * unknown STALE cursor -> all buffered events (consumers dedupe
     * by event_id). Same semantics as the Zalo surface.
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
        const address = this.#address(msg.conversation_id, msg.conversation_kind);
        const author = this.#actor(msg.author_id);
        const message = {
            message_id: msg.id,
            address,
            author,
            content: msg.segments,
            ts: new Date(msg.ts_ms).toISOString(),
        };
        if (msg.reply_to)
            message.reply_to = msg.reply_to;
        this.#emit(this.#envelope("message.created", {
            address,
            actor: author,
            message,
            data: msg.self ? { self: true } : undefined,
        }));
    }
    ingestEvent(ev) {
        const address = ev.conversation_id
            ? this.#address(ev.conversation_id, ev.conversation_kind ?? "direct")
            : undefined;
        const actor = ev.actor_id ? this.#actor(ev.actor_id) : undefined;
        switch (ev.kind) {
            case "receipt.delivered":
            case "receipt.read": {
                const ids = ev.message_ids ?? (ev.message_id ? [ev.message_id] : []);
                this.#emit(this.#envelope(ev.kind, { address, actor, data: { message_ids: ids } }));
                return;
            }
            case "message.deleted": {
                const data = {};
                if (ev.message_id)
                    data.message_id = ev.message_id;
                const message = ev.message_id
                    ? {
                        message_id: ev.message_id,
                        address: address ?? this.#address("", "direct"),
                        author: actor ?? { platform_user_id: "" },
                        content: [],
                        ts: new Date().toISOString(),
                    }
                    : undefined;
                this.#emit(this.#envelope("message.deleted", { address, actor, message, data }));
                return;
            }
            case "reaction.added": {
                const data = {};
                if (ev.emoji != null)
                    data.emoji = ev.emoji;
                if (ev.message_id)
                    data.message_id = ev.message_id;
                const message = ev.message_id
                    ? {
                        message_id: ev.message_id,
                        address: address ?? this.#address("", "direct"),
                        author: actor ?? { platform_user_id: "" },
                        content: [],
                        ts: new Date().toISOString(),
                    }
                    : undefined;
                this.#emit(this.#envelope("reaction.added", { address, actor, message, data }));
                return;
            }
            case "typing": {
                if (!address)
                    return;
                this.#emit(this.#envelope("typing", { address, actor, data: { active: true } }));
                return;
            }
        }
    }
    ingestStatus(status, error) {
        this.#emit(this.#envelope("login.state_changed", {
            data: { state: this.mapLoginState(status) },
        }));
        if (error) {
            this.#emit(this.#envelope("meta.error", { data: { message: error } }));
        }
    }
    /** Emit a meta.error envelope outside a status change. */
    emitError(message) {
        this.#emit(this.#envelope("meta.error", { data: { message: message.slice(0, 300) } }));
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
    #riskNotAcknowledged(echo) {
        return this.#failed(echo, RETCODE_RISK_NOT_ACKNOWLEDGED, "risk_not_acknowledged", {
            code: "RISK_NOT_ACKNOWLEDGED",
        });
    }
    /**
     * Handle one POST /bbp/v1/actions body. ALWAYS resolves to an
     * ActionResponse envelope (never throws): the server answers
     * HTTP 200 for every well-formed actions call.
     */
    async handleAction(body) {
        const echo = body && typeof body.action_id === "string" ? body.action_id : "";
        if (!echo) {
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
        if (e instanceof RiskNotAcknowledgedError) {
            return this.#riskNotAcknowledged(echo);
        }
        if (e instanceof PacingCapError) {
            return this.#failed(echo, RETCODE_PACING_DAILY_CAP, e.message, {
                code: "PACING_DAILY_CAP",
            });
        }
        const rawMsg = e instanceof Error ? e.message : String(e);
        if ((e instanceof HttpError && e.status === 503) || /not connected/i.test(rawMsg)) {
            return this.#notLoggedIn(echo);
        }
        return this.#failed(echo, 2000, rawMsg.slice(0, 300));
    }
    async #dispatch(echo, body) {
        const { state, whatsapp, pacer } = this.deps;
        const action = str(body.action ?? "");
        const params = (body.params ?? {});
        const address = (body.address ?? undefined);
        const convId = address?.conversation_id != null ? String(address.conversation_id) : "";
        const convKind = address?.conversation_kind === "group" ? "group" : "direct";
        const needConv = () => convId ? null : this.#failed(echo, 3002, "address.conversation_id is required");
        const needSocket = () => whatsapp.getSocket() ? null : this.#notLoggedIn(echo);
        switch (action) {
            case "message.send": {
                const bad = needConv() ?? needSocket();
                if (bad)
                    return bad;
                const content = Array.isArray(params.content) ? params.content : [];
                if (content.length === 0) {
                    return this.#failed(echo, 3002, "empty content");
                }
                // Local-path media must stay under $DIAS_HOME (safePath),
                // exactly like the Zalo surface's path-media rule.
                for (const seg of content) {
                    if (seg?.media &&
                        typeof seg.media.path === "string" &&
                        !safePath(this.deps.config, seg.media.path)) {
                        return this.#failed(echo, 3002, "media path is outside $DIAS_HOME");
                    }
                }
                const r = await pacer.run(() => whatsapp.sendSegments(convId, content));
                return this.#ok(echo, { message_id: r.message_id });
            }
            case "message.edit": {
                const bad = needConv() ?? needSocket();
                if (bad)
                    return bad;
                const messageId = str(params.message_id ?? "");
                if (!messageId)
                    return this.#failed(echo, 3002, "message_id is required");
                const content = Array.isArray(params.content) ? params.content : [];
                const text = plainText(content);
                if (!text)
                    return this.#failed(echo, 3002, "empty content");
                const r = await pacer.run(() => whatsapp.editMessage(convId, messageId, text));
                return this.#ok(echo, { message_id: r.message_id });
            }
            case "message.react": {
                const bad = needConv() ?? needSocket();
                if (bad)
                    return bad;
                const messageId = str(params.message_id ?? "");
                if (!messageId)
                    return this.#failed(echo, 3002, "message_id is required");
                if (typeof params.emoji !== "string") {
                    return this.#failed(echo, 3002, "emoji is required");
                }
                // Reactions are "any" on WhatsApp — no fixed-set check.
                await pacer.run(() => whatsapp.react(convId, messageId, params.emoji));
                return this.#ok(echo, {});
            }
            case "message.delete": {
                const bad = needConv() ?? needSocket();
                if (bad)
                    return bad;
                const messageId = str(params.message_id ?? "");
                if (!messageId)
                    return this.#failed(echo, 3002, "message_id is required");
                // WhatsApp's only removal for own messages is revoke
                // (delete for everyone) — capabilities declare it native.
                await pacer.run(() => whatsapp.deleteMessage(convId, messageId));
                return this.#ok(echo, {});
            }
            case "typing.start": {
                const bad = needConv() ?? needSocket();
                if (bad)
                    return bad;
                await whatsapp.sendPresence(convId, "composing");
                return this.#ok(echo, {});
            }
            case "typing.stop":
                // Not in the declared action list for this bridge.
                return this.#unsupported(echo);
            case "history.list":
                return this.#unsupported(echo);
            case "conversation.get": {
                const bad = needConv() ?? needSocket();
                if (bad)
                    return bad;
                const data = await whatsapp.conversationGet(convId, convKind);
                return this.#ok(echo, data);
            }
            case "conversation.members": {
                // Groups only; a direct conversation has no member list.
                if (convKind !== "group")
                    return this.#unsupported(echo);
                const bad = needConv() ?? needSocket();
                if (bad)
                    return bad;
                const data = await whatsapp.conversationMembers(convId);
                return this.#ok(echo, data);
            }
            case "user.get": {
                const bad = needSocket();
                if (bad)
                    return bad;
                const uid = str(params.platform_user_id ?? "");
                if (!uid)
                    return this.#failed(echo, 3002, "platform_user_id is required");
                const data = await whatsapp.userGet(uid);
                return this.#ok(echo, data);
            }
            case "account.status": {
                const data = {
                    login_state: this.mapLoginState(state.loginState),
                    account: state.selfId ? { platform_user_id: state.selfId } : null,
                    risk_acknowledged: state.riskAcknowledged(),
                };
                return this.#ok(echo, data);
            }
            case "account.logout": {
                await whatsapp.logout();
                return this.#ok(echo, {});
            }
            case "account.login.start": {
                // Ack-gated inside the manager (throws
                // RiskNotAcknowledgedError -> retcode 3003): no QR is
                // generated and no socket login attempt starts pre-ack.
                const r = await whatsapp.startLogin();
                return this.#ok(echo, {
                    session_id: r.session_id,
                    login_state: this.mapLoginState(state.loginState),
                });
            }
            case "account.ack_risk": {
                const ack = state.ackRisk();
                return this.#ok(echo, { acknowledged: true, at: ack.at });
            }
            default:
                return this.#unsupported(echo);
        }
    }
}
