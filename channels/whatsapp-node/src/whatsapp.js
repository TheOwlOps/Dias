// Baileys client wrapper for the WhatsApp Personal bridge.
//
// Spike-proven facts this code is built around (P2 spike, see
// channels/whatsapp-node/spike/RESULTS.md):
//   * Auth persistence via useMultiFileAuthState(<stateDir>/auth)
//     works — save/load round-trips byte-identically and a
//     registered state reloads intact. creds.update only fires once
//     the socket works, so saveCreds is wired to creds.update and
//     nothing in the state path depends on the network.
//   * Fetching the latest WA version at runtime is slow (~78s
//     through this VM's proxy) → the version is PINNED
//     (PINNED_WA_VERSION) with an env override to re-enable fetching.
//   * The socket takes an optional HttpsProxyAgent built from
//     HTTPS_PROXY/https_proxy when present (on user machines a
//     direct connection is normal and no agent is set).
// No live WhatsApp session has been established from this
// development VM; pairing against a real account is user-gated and
// remains unverified (see README).
import fs from "node:fs";
import path from "node:path";
import makeWASocket, { useMultiFileAuthState, fetchLatestBaileysVersion, } from "@whiskeysockets/baileys";
import { HttpsProxyAgent } from "https-proxy-agent";
import pino from "pino";
import QRCode from "qrcode";
import { PINNED_WA_VERSION, newSessionId, ensureDir } from "./util.js";
import { classifyClose } from "./classify.js";
import { HttpError, RiskNotAcknowledgedError } from "./errors.js";
const log = (...args) => console.log(new Date().toISOString(), "[whatsapp-node]", ...args);
function errMsg(e) {
    return e instanceof Error ? e.message : String(e);
}
/** Reconnect ladder for transient drops (classifier verdict
 *  "reconnect"): 5s -> 15s -> 30s -> 60s cap. */
const RECONNECT_BACKOFF_MS = [5_000, 15_000, 30_000, 60_000];
/** User part of a JID: "12345:6@s.whatsapp.net" -> "12345". */
export function jidUser(jid) {
    return String(jid ?? "").split("@")[0].split(":")[0];
}
/** Bare id or full JID -> a DM JID. */
export function toJid(id) {
    if (id.includes("@"))
        return id;
    return `${id}@s.whatsapp.net`;
}
function numTs(v) {
    if (typeof v === "number")
        return v;
    if (typeof v === "string")
        return Number(v) || 0;
    if (v && typeof v === "object") {
        const o = v;
        if (typeof o.toNumber === "function")
            return o.toNumber();
        if (typeof o.low === "number")
            return (o.high ?? 0) * 2 ** 32 + (o.low >>> 0);
    }
    return 0;
}
/** MediaRef (§4.1): exactly one source key. Real Baileys media
 *  messages carry an (encrypted) direct `url`; when it is absent the
 *  media is referenced by the platform message id as native_id —
 *  downloading/decrypting media is out of scope for v1 (the
 *  capability table's media story is send-side native, ingress
 *  references are degraded but well-formed). */
function mediaRef(sub, messageId) {
    const media = {};
    if (sub?.mimetype)
        media.mime = String(sub.mimetype);
    if (sub?.fileName)
        media.name = String(sub.fileName);
    const len = numTs(sub?.fileLength);
    if (len > 0)
        media.size = len;
    if (typeof sub?.url === "string" && sub.url)
        media.url = sub.url;
    else
        media.native_id = messageId;
    return media;
}
function durationMs(sub) {
    const s = Number(sub?.seconds);
    return Number.isFinite(s) && s > 0 ? Math.round(s * 1000) : null;
}
/** Segments for one Baileys message content object. `ctxInfo` comes
 *  from whichever sub-message carries it (extended text / media). */
export function segmentsFromBaileysMessage(message, messageId) {
    const segments = [];
    if (!message || typeof message !== "object")
        return { segments };
    let ctx = null;
    const pickCtx = (sub) => {
        if (sub?.contextInfo)
            ctx = sub.contextInfo;
    };
    if (typeof message.conversation === "string" && message.conversation) {
        segments.push({ type: "text", text: message.conversation });
    }
    const ext = message.extendedTextMessage;
    if (ext) {
        pickCtx(ext);
        if (ext.text)
            segments.push({ type: "text", text: String(ext.text) });
    }
    const img = message.imageMessage;
    if (img) {
        pickCtx(img);
        segments.push({
            type: "image",
            media: mediaRef(img, messageId),
            caption: img.caption ?? null,
        });
    }
    const vid = message.videoMessage;
    if (vid) {
        pickCtx(vid);
        segments.push({
            type: "video",
            media: mediaRef(vid, messageId),
            duration_ms: durationMs(vid),
            thumb: null,
        });
        if (vid.caption)
            segments.push({ type: "text", text: String(vid.caption) });
    }
    const aud = message.audioMessage;
    if (aud) {
        pickCtx(aud);
        segments.push({
            type: "voice",
            media: mediaRef(aud, messageId),
            duration_ms: durationMs(aud),
        });
    }
    const doc = message.documentMessage;
    if (doc) {
        pickCtx(doc);
        segments.push({ type: "file", media: mediaRef(doc, messageId) });
        if (doc.caption)
            segments.push({ type: "text", text: String(doc.caption) });
    }
    const stk = message.stickerMessage;
    if (stk) {
        pickCtx(stk);
        segments.push({
            type: "sticker",
            media: mediaRef(stk, messageId),
            native_id: null,
            keyword: null,
        });
    }
    const loc = message.locationMessage;
    if (loc) {
        segments.push({
            type: "location",
            lat: Number(loc.degreesLatitude ?? 0),
            lon: Number(loc.degreesLongitude ?? 0),
            label: loc.name ?? loc.address ?? null,
        });
    }
    const contact = message.contactMessage;
    if (contact) {
        const vcard = String(contact.vcard ?? "");
        const waid = /waid=(\d+)/.exec(vcard);
        segments.push({
            type: "contact",
            user_id: waid ? waid[1] : "",
            display_name: String(contact.displayName ?? ""),
        });
    }
    // Reply (quoted message) goes FIRST, like the Zalo mapping.
    let replyTo;
    if (ctx?.stanzaId) {
        replyTo = String(ctx.stanzaId);
        let quote = null;
        if (ctx.quotedMessage) {
            const q = segmentsFromBaileysMessage(ctx.quotedMessage, replyTo);
            quote = q.segments.length ? q.segments : null;
        }
        segments.unshift({ type: "reply", message_id: replyTo, quote });
    }
    // Mentions append after the body segments (explicit §mapping:
    // mentionedJid -> Mention segments).
    if (Array.isArray(ctx?.mentionedJid)) {
        for (const jid of ctx.mentionedJid) {
            segments.push({
                type: "mention",
                user_id: jidUser(jid),
                display_name: null,
            });
        }
    }
    return { segments, replyTo };
}
/** Map one messages.upsert entry. Returns a message, an event
 *  (revoke / reaction), or null (status broadcasts, empty payloads). */
export function mapUpsertMessage(m) {
    const key = m?.key ?? {};
    const remoteJid = String(key.remoteJid ?? "");
    if (!remoteJid || remoteJid === "status@broadcast")
        return null;
    const kind = remoteJid.endsWith("@g.us") ? "group" : "direct";
    const authorId = jidUser(key.participant ?? remoteJid);
    const message = m?.message ?? {};
    // Revoke (delete for everyone) arrives as a protocol message.
    const proto = message.protocolMessage;
    if (proto && (proto.type === 0 || proto.type === "REVOKE")) {
        const targetId = proto.key?.id != null ? String(proto.key.id) : "";
        if (!targetId)
            return null;
        return {
            event: {
                kind: "message.deleted",
                conversation_id: remoteJid,
                conversation_kind: kind,
                actor_id: authorId,
                message_id: targetId,
            },
        };
    }
    // A reaction can also arrive wrapped as a message.
    const reaction = message.reactionMessage;
    if (reaction) {
        const targetId = reaction.key?.id != null ? String(reaction.key.id) : "";
        if (!targetId)
            return null;
        return {
            event: {
                kind: "reaction.added",
                conversation_id: remoteJid,
                conversation_kind: kind,
                actor_id: authorId,
                message_id: targetId,
                emoji: String(reaction.text ?? ""),
            },
        };
    }
    const id = key.id != null ? String(key.id) : "";
    if (!id)
        return null;
    const { segments, replyTo } = segmentsFromBaileysMessage(message, id);
    if (segments.length === 0)
        return null;
    const msg = {
        id,
        conversation_id: remoteJid,
        conversation_kind: kind,
        author_id: authorId,
        segments,
        ts_ms: numTs(m.messageTimestamp) * 1000 || Date.now(),
    };
    if (key.fromMe)
        msg.self = true;
    if (replyTo)
        msg.reply_to = replyTo;
    return { message: msg };
}
// ---------------------------------------------------------------------
// Outbound mapping (BBP segments -> Baileys sendMessage payload)
// ---------------------------------------------------------------------
export function buildSendPayload(content, conversationId) {
    const body = {};
    let text = "";
    const mentions = [];
    let quoted;
    const addMedia = (seg) => {
        const media = seg.media ?? {};
        const caption = typeof seg.caption === "string" ? seg.caption : undefined;
        let source = null;
        if (typeof media.path === "string") {
            source = fs.readFileSync(media.path);
        }
        else if (typeof media.url === "string") {
            source = { url: media.url };
        }
        if (source == null)
            return false;
        switch (seg.type) {
            case "image":
                body.image = source;
                if (caption)
                    body.caption = caption;
                return true;
            case "video":
                body.video = source;
                if (caption)
                    body.caption = caption;
                return true;
            case "voice":
                body.audio = source;
                body.ptt = true;
                return true;
            case "file":
                body.document = source;
                body.fileName = media.name ?? (media.path ? path.basename(media.path) : "file");
                if (media.mime)
                    body.mimetype = media.mime;
                if (caption)
                    body.caption = caption;
                return true;
            case "sticker":
                body.sticker = source;
                return true;
            default:
                return false;
        }
    };
    for (const seg of content) {
        switch (seg?.type) {
            case "text":
                text += String(seg.text ?? "");
                break;
            case "mention": {
                const uid = String(seg.user_id ?? "");
                if (!uid)
                    break;
                mentions.push(toJid(uid));
                const tag = `@${jidUser(uid)}`;
                if (!text.includes(tag))
                    text += (text && !text.endsWith(" ") ? " " : "") + tag;
                break;
            }
            case "reply": {
                const quoteText = Array.isArray(seg.quote)
                    ? seg.quote
                        .filter((s) => s?.type === "text")
                        .map((s) => String(s.text ?? ""))
                        .join("")
                    : "";
                quoted = {
                    key: {
                        remoteJid: conversationId,
                        fromMe: false,
                        id: String(seg.message_id ?? ""),
                    },
                    message: { conversation: quoteText },
                };
                break;
            }
            case "image":
            case "video":
            case "voice":
            case "file":
            case "sticker":
                addMedia(seg);
                break;
            case "location":
                body.location = {
                    degreesLatitude: Number(seg.lat ?? 0),
                    degreesLongitude: Number(seg.lon ?? 0),
                    name: seg.label ?? undefined,
                };
                break;
            default:
                // Unsupported segment kinds degrade to nothing on the wire;
                // the derived text (if any) still carries the message.
                break;
        }
    }
    if (text)
        body.text = text;
    if (mentions.length)
        body.mentions = mentions;
    return quoted ? { body, quoted } : { body };
}
export class WhatsAppManager {
    config;
    state;
    sock;
    saveCreds;
    stopped;
    /** Test seam: replaces the real Baileys socket creation. */
    socketFactory;
    #reconnectTimer;
    #reconnectAttempts;
    #creating;
    /** Recent inbound message keys by message_id, so react/delete/
     *  edit can address the original message correctly (participant /
     *  fromMe). Bounded; falls back to an own-message key. */
    #knownKeys = new Map();
    constructor(config, state) {
        this.config = config;
        this.state = state;
        this.sock = null;
        this.saveCreds = null;
        this.stopped = true;
        this.socketFactory = null;
        this.#reconnectTimer = null;
        this.#reconnectAttempts = 0;
        this.#creating = null;
    }
    getSocket() {
        return this.sock;
    }
    /** Gate check shared by every NEW-login entry point. Restored
     *  sessions never pass through here. */
    #requireAck() {
        if (!this.state.riskAcknowledged())
            throw new RiskNotAcknowledgedError();
    }
    // -- lifecycle -------------------------------------------------------
    /** Boot path for a restored (already-paired) session — NOT
     *  ack-gated: the gate guards starting a new login only. */
    async startRestored() {
        if (this.sock || !this.state.hasRegisteredAuth())
            return;
        this.stopped = false;
        this.state.setLoginState("connecting");
        await this.#ensureSocket();
    }
    /** Start a NEW login (QR flow). Ack-gated: pre-ack this throws
     *  RiskNotAcknowledgedError before any session or socket exists —
     *  no QR is generated and no login attempt starts. */
    async startLogin() {
        this.#requireAck();
        if (this.sock && this.state.loginState === "connected") {
            return { session_id: this.state.loginSessionId ?? "" };
        }
        this.stopped = false;
        const sessionId = newSessionId();
        this.state.startLoginSession(sessionId);
        this.state.setLoginState("connecting");
        await this.#ensureSocket();
        return { session_id: sessionId };
    }
    /** Pairing-code login. Ack-gated like startLogin. */
    async requestPairing(phone) {
        this.#requireAck();
        const digits = String(phone ?? "").replace(/\D/g, "");
        if (digits.length < 7)
            throw new HttpError(400, "phone number invalid");
        let sessionId = this.state.loginSessionId;
        if (!this.sock) {
            const r = await this.startLogin();
            sessionId = r.session_id;
        }
        if (!this.sock || typeof this.sock.requestPairingCode !== "function") {
            throw new HttpError(502, "pairing is not available on this socket");
        }
        // Baileys expects the pairing request while the socket is still
        // pre-registration; if the socket is already registered the call
        // throws and the caller sees the platform error (retcode 2000).
        const code = await this.sock.requestPairingCode(digits);
        this.state.pairingCode = String(code);
        return { session_id: sessionId ?? "", code: String(code) };
    }
    async stop() {
        this.stopped = true;
        if (this.#reconnectTimer) {
            clearTimeout(this.#reconnectTimer);
            this.#reconnectTimer = null;
        }
        const sock = this.sock;
        this.sock = null;
        this.saveCreds = null;
        try {
            sock?.end?.(undefined);
        }
        catch {
            // already closed
        }
        if (this.state.loginState === "connected") {
            this.state.setLoginState("disconnected");
        }
    }
    /** account.logout: real disconnect + wipe the Baileys auth dir. */
    async logout() {
        const sock = this.sock;
        this.stopped = true;
        if (this.#reconnectTimer) {
            clearTimeout(this.#reconnectTimer);
            this.#reconnectTimer = null;
        }
        this.sock = null;
        this.saveCreds = null;
        try {
            await sock?.logout?.();
        }
        catch {
            // socket may already be gone; the auth wipe below is the point
        }
        try {
            fs.rmSync(this.config.authDir, { recursive: true, force: true });
        }
        catch {
            // nothing to wipe
        }
        this.state.selfId = null;
        this.state.endLoginSession();
        this.state.setLoginState("logged_out");
    }
    // -- socket creation ---------------------------------------------------
    async #ensureSocket() {
        if (this.sock)
            return;
        if (this.#creating)
            return this.#creating;
        this.#creating = this.#createSocket().finally(() => {
            this.#creating = null;
        });
        return this.#creating;
    }
    async #createSocket() {
        ensureDir(this.config.authDir);
        let sock;
        let saveCreds;
        if (this.socketFactory) {
            ({ sock, saveCreds } = await this.socketFactory(this.config.authDir));
        }
        else {
            const { state: authState, saveCreds: sc } = await useMultiFileAuthState(this.config.authDir);
            saveCreds = sc;
            // Pinned WA version (spike: the runtime fetch took ~78s
            // through the proxy). Env override re-enables the fetch.
            let version = PINNED_WA_VERSION;
            if (this.config.fetchLatestVersion) {
                try {
                    const fetched = await fetchLatestBaileysVersion({});
                    version = fetched.version;
                }
                catch (e) {
                    log("fetchLatestBaileysVersion failed, keeping pinned:", errMsg(e));
                }
            }
            // Optional proxy agent from env (this VM needs it; user
            // machines normally connect directly).
            const agent = this.config.proxyUrl
                ? new HttpsProxyAgent(this.config.proxyUrl)
                : undefined;
            sock = makeWASocket({
                auth: authState,
                version,
                agent,
                fetchAgent: agent,
                printQRInTerminal: false,
                markOnlineOnConnect: false,
                syncFullHistory: false,
                browser: ["Boom WhatsApp Bridge", "Chrome", "1.0.0"],
                logger: pino({ level: "silent" }),
                getMessage: async () => undefined,
            });
        }
        this.attachSocket(sock, saveCreds);
    }
    /** Wire a socket's events into state (public: the test seam and
     *  the reconnect path both go through here). */
    attachSocket(sock, saveCreds) {
        this.sock = sock;
        this.saveCreds = saveCreds;
        const ev = sock?.ev;
        if (!ev || typeof ev.on !== "function")
            return;
        ev.on("creds.update", () => {
            // Spike finding: creds.update only fires once the socket
            // works — persist immediately when it does.
            Promise.resolve(saveCreds()).catch((e) => log("saveCreds failed:", errMsg(e)));
        });
        ev.on("connection.update", (update) => {
            this.#onConnectionUpdate(update).catch((e) => log("connection.update handler failed:", errMsg(e)));
        });
        ev.on("messages.upsert", (payload) => {
            if (payload?.type !== "notify")
                return;
            for (const m of Array.isArray(payload.messages) ? payload.messages : []) {
                try {
                    this.#onUpsert(m);
                }
                catch (e) {
                    log("messages.upsert handler failed:", errMsg(e));
                }
            }
        });
        ev.on("messages.update", (updates) => {
            for (const upd of Array.isArray(updates) ? updates : []) {
                try {
                    this.#onMessageUpdate(upd);
                }
                catch (e) {
                    log("messages.update handler failed:", errMsg(e));
                }
            }
        });
        ev.on("presence.update", (payload) => {
            // Baileys presence: { id: remoteJid, presences: { [jid]:
            // { lastKnownPresence } } } — "composing" maps to BBP typing.
            try {
                const remoteJid = String(payload?.id ?? "");
                if (!remoteJid)
                    return;
                for (const [jid, presence] of Object.entries(payload?.presences ?? {})) {
                    if (presence?.lastKnownPresence === "composing") {
                        this.state.pushEvent({
                            kind: "typing",
                            conversation_id: remoteJid,
                            conversation_kind: remoteJid.endsWith("@g.us") ? "group" : "direct",
                            actor_id: jidUser(jid),
                        });
                    }
                }
            }
            catch (e) {
                log("presence.update handler failed:", errMsg(e));
            }
        });
        ev.on("messages.reaction", (reactions) => {
            for (const item of Array.isArray(reactions) ? reactions : []) {
                try {
                    const key = item?.key ?? {};
                    const reaction = item?.reaction ?? {};
                    const targetId = reaction.key?.id ?? key.id;
                    if (targetId == null)
                        continue;
                    const remoteJid = String(key.remoteJid ?? reaction.key?.remoteJid ?? "");
                    this.state.pushEvent({
                        kind: "reaction.added",
                        conversation_id: remoteJid,
                        conversation_kind: remoteJid.endsWith("@g.us") ? "group" : "direct",
                        actor_id: jidUser(key.participant ?? remoteJid),
                        message_id: String(targetId),
                        emoji: String(reaction.text ?? ""),
                    });
                }
                catch (e) {
                    log("messages.reaction handler failed:", errMsg(e));
                }
            }
        });
    }
    async #onConnectionUpdate(update) {
        const { connection, qr, lastDisconnect } = update ?? {};
        if (qr) {
            // QR login: render the QR string to a PNG for
            // GET /login/qr/<sessionId>. The session id already exists
            // (startLogin created it); create one defensively otherwise.
            let sessionId = this.state.loginSessionId;
            if (!sessionId) {
                sessionId = newSessionId();
                this.state.startLoginSession(sessionId);
            }
            const png = await QRCode.toBuffer(String(qr), { type: "png", width: 512 });
            this.state.setQr(png, sessionId);
            this.state.setLoginState("qr");
            return;
        }
        if (connection === "open") {
            this.#reconnectAttempts = 0;
            const self = jidUser(this.sock?.user?.id);
            if (self)
                this.state.selfId = self;
            this.state.clearQr();
            this.state.endLoginSession();
            this.state.setLoginState("connected");
            log("WhatsApp socket connected");
            return;
        }
        if (connection === "close") {
            const cls = classifyClose(lastDisconnect?.error);
            this.sock = null;
            this.saveCreds = null;
            if (this.stopped)
                return;
            if (cls.verdict === "logged_out") {
                // 401: the saved auth state is dead — never retry with it.
                this.state.endLoginSession();
                this.state.setLoginState("logged_out", "WhatsApp session logged out (401); the saved auth state is dead, log in again");
                return;
            }
            if (cls.verdict === "restart") {
                // 515: immediate socket restart with the SAME auth state
                // (normal right after pairing).
                this.state.setLoginState("connecting");
                await this.#ensureSocket();
                return;
            }
            // Transient: reconnect with backoff, auth untouched.
            this.state.setLoginState("connecting");
            this.#scheduleReconnect();
        }
    }
    #scheduleReconnect() {
        if (this.stopped || this.#reconnectTimer)
            return;
        const delay = RECONNECT_BACKOFF_MS[Math.min(this.#reconnectAttempts, RECONNECT_BACKOFF_MS.length - 1)];
        this.#reconnectAttempts += 1;
        this.#reconnectTimer = setTimeout(() => {
            this.#reconnectTimer = null;
            if (this.stopped || this.sock)
                return;
            this.#ensureSocket().catch((e) => {
                log("reconnect failed:", errMsg(e));
                this.#scheduleReconnect();
            });
        }, delay);
        this.#reconnectTimer.unref?.();
    }
    // -- inbound -----------------------------------------------------------
    #onUpsert(m) {
        const key = m?.key;
        if (key?.id != null) {
            this.#knownKeys.set(String(key.id), key);
            if (this.#knownKeys.size > 500) {
                const first = this.#knownKeys.keys().next().value;
                if (first !== undefined)
                    this.#knownKeys.delete(first);
            }
        }
        const mapped = mapUpsertMessage(m);
        if (!mapped)
            return;
        if (mapped.message)
            this.state.pushMessage(mapped.message);
        if (mapped.event)
            this.state.pushEvent(mapped.event);
    }
    #onMessageUpdate(upd) {
        const status = upd?.update?.status;
        const key = upd?.key ?? {};
        const remoteJid = String(key.remoteJid ?? "");
        const id = key.id != null ? String(key.id) : "";
        if (!id)
            return;
        // Baileys WAMessageStatus: 2 server ack, 3 delivery ack,
        // 4 read, 5 played (read for voice).
        if (status === 3) {
            this.state.pushEvent({
                kind: "receipt.delivered",
                conversation_id: remoteJid,
                conversation_kind: remoteJid.endsWith("@g.us") ? "group" : "direct",
                message_ids: [id],
            });
        }
        else if (status === 4 || status === 5) {
            this.state.pushEvent({
                kind: "receipt.read",
                conversation_id: remoteJid,
                conversation_kind: remoteJid.endsWith("@g.us") ? "group" : "direct",
                message_ids: [id],
            });
        }
    }
    #keyFor(conversationId, messageId, own) {
        const known = this.#knownKeys.get(messageId);
        if (known)
            return known;
        return { remoteJid: conversationId, fromMe: own, id: messageId };
    }
    // -- outbound (all callers route sends through the Pacer) --------------
    #needSock() {
        if (!this.sock)
            throw new HttpError(503, "not connected to WhatsApp");
        return this.sock;
    }
    async sendSegments(conversationId, content) {
        const sock = this.#needSock();
        const { body, quoted } = buildSendPayload(content, conversationId);
        if (!body.text && !body.image && !body.video && !body.audio &&
            !body.document && !body.sticker && !body.location) {
            throw new HttpError(400, "empty content");
        }
        const res = await sock.sendMessage(conversationId, body, quoted ? { quoted } : undefined);
        const id = res?.key?.id;
        if (id != null)
            this.#knownKeys.set(String(id), res.key);
        return { message_id: id != null ? String(id) : null };
    }
    async react(conversationId, messageId, emoji) {
        const sock = this.#needSock();
        await sock.sendMessage(conversationId, {
            react: { text: emoji, key: this.#keyFor(conversationId, messageId, true) },
        });
    }
    async deleteMessage(conversationId, messageId) {
        const sock = this.#needSock();
        await sock.sendMessage(conversationId, {
            delete: this.#keyFor(conversationId, messageId, true),
        });
    }
    async editMessage(conversationId, messageId, text) {
        const sock = this.#needSock();
        const res = await sock.sendMessage(conversationId, {
            text,
            edit: this.#keyFor(conversationId, messageId, true),
        });
        return { message_id: res?.key?.id != null ? String(res.key.id) : messageId };
    }
    async sendPresence(conversationId, presence) {
        const sock = this.#needSock();
        if (typeof sock.sendPresenceUpdate !== "function") {
            throw new HttpError(502, "presence updates are not available on this socket");
        }
        await sock.sendPresenceUpdate(presence, conversationId);
    }
    async conversationGet(conversationId, kind) {
        const sock = this.#needSock();
        if (kind === "group") {
            const meta = await sock.groupMetadata(conversationId);
            const data = {
                title: String(meta?.subject ?? ""),
                kind: "group",
            };
            if (Array.isArray(meta?.participants))
                data.member_count = meta.participants.length;
            return data;
        }
        const data = { title: "", kind: "direct" };
        try {
            const url = await sock.profilePictureUrl(conversationId, "image");
            if (url)
                data.avatar_url = String(url);
        }
        catch {
            // no picture / privacy — title stays empty, honestly
        }
        return data;
    }
    async conversationMembers(conversationId) {
        const sock = this.#needSock();
        const meta = await sock.groupMetadata(conversationId);
        const members = (Array.isArray(meta?.participants) ? meta.participants : []).map((p) => {
            const m = { platform_user_id: jidUser(p?.id) };
            if (p?.admin)
                m.role = String(p.admin);
            return m;
        });
        return { members };
    }
    async userGet(uid) {
        const sock = this.#needSock();
        const actor = { platform_user_id: uid };
        try {
            const url = await sock.profilePictureUrl(toJid(uid), "image");
            if (url)
                actor.avatar_url = String(url);
        }
        catch {
            // no picture available — the bare actor is the honest answer
        }
        return actor;
    }
}
