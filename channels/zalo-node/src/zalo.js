// Zalo client manager: owns the zca-js session for the bridge.
//
// Login paths (same UX as the Python bridge):
//   1. Saved credentials ($BOOM_HOME/zalo_personal/credentials.json,
//      mode 0600, zca-js format {imei, cookie, userAgent, language})
//      -> zalo.login().
//   2. Otherwise QR login -> zalo.loginQR(); the QR PNG is kept in
//      state for GET /qr, and the credentials from the GotLoginInfo
//      event are persisted so the next boot skips the QR.
//
// Inbound traffic: zca-js listener is push-based (WebSocket), unlike
// the Python bridge's 5s polling. Messages are normalised into the
// queue shape the Python bridge produced (plus additive optional
// fields for media/quote/mentions); group events, friend events,
// reactions, typing, seen/delivered receipts and recalls are
// mirrored to the SSE event stream.
import fs from "node:fs";
import { Zalo, ThreadType, CloseReason, LoginQRCallbackEventType } from "zca-js";
import QRCode from "qrcode";
import { THREAD_GROUP, MAX_TEXT_LEN, readJson, saveJson0600, imageMetadataGetter, cloneJsonSafe, } from "./util.js";
const log = (...args) => console.log(new Date().toISOString(), "[zalo-node]", ...args);
const nowSec = () => Math.floor(Date.now() / 1000);
/** Relogin backoff ladder (ms): 15s -> 30s -> 60s cap. */
const RELOGIN_BACKOFF_MS = [15_000, 30_000, 60_000];
function errMsg(e) {
    return e instanceof Error ? e.message : String(e);
}
function tsToSec(ts) {
    const n = Number(ts);
    if (!Number.isFinite(n) || n <= 0)
        return nowSec();
    return n > 1e12 ? Math.floor(n / 1000) : Math.floor(n);
}
export class ZaloManager {
    config;
    state;
    api;
    stopped;
    reloginTimer;
    reloginGuard;
    reloginAttempts;
    #everConnected;
    constructor(config, state) {
        this.config = config;
        this.state = state;
        this.api = null;
        this.stopped = true;
        this.reloginTimer = null;
        this.reloginGuard = false;
        this.reloginAttempts = 0;
        this.#everConnected = false;
    }
    getApi() {
        return this.api;
    }
    async start() {
        this.stopped = false;
        const creds = readJson(this.config.credentialsPath);
        if (creds?.imei && creds?.cookie) {
            try {
                await this.#loginWithCredentials(creds);
                return;
            }
            catch (e) {
                log("saved-credentials login failed:", errMsg(e));
                this.state.setStatus("error", `saved login failed: ${errMsg(e).slice(0, 200)}`);
            }
        }
        await this.#loginWithQR();
    }
    async stop() {
        this.stopped = true;
        if (this.reloginTimer) {
            clearTimeout(this.reloginTimer);
            this.reloginTimer = null;
        }
        try {
            this.api?.listener?.stop();
        }
        catch {
            // already stopped
        }
        this.api = null;
        if (this.state.status === "connected") {
            this.state.setStatus("qr_pending");
        }
    }
    async logout() {
        await this.stop();
        try {
            fs.unlinkSync(this.config.credentialsPath);
        }
        catch {
            // no credentials file — already logged out
        }
        this.state.selfProfile = null;
        this.state.clearQr();
        this.state.setStatus("qr_pending");
    }
    #newZalo() {
        return new Zalo({
            logging: false,
            imageMetadataGetter,
            selfListen: this.config.selfListen,
        });
    }
    async #loginWithCredentials(creds) {
        const zalo = this.#newZalo();
        const api = await zalo.login({
            imei: creds.imei,
            cookie: creds.cookie,
            userAgent: creds.userAgent || this.config.userAgent,
            language: creds.language || this.config.language,
        });
        await this.#onLoggedIn(api);
    }
    async #loginWithQR() {
        const zalo = this.#newZalo();
        this.state.setStatus("qr_pending");
        const api = await zalo.loginQR({ userAgent: this.config.userAgent, language: this.config.language }, (event) => {
            this.#onQrEvent(event).catch((e) => log("QR event handler failed:", errMsg(e)));
        });
        await this.#onLoggedIn(api);
    }
    async #onQrEvent(event) {
        const type = event?.type;
        const typeName = String(type ?? "");
        const data = event?.data ?? {};
        // GotLoginInfo carries the reusable credentials.
        if (data.cookie && data.imei) {
            saveJson0600(this.config.credentialsPath, {
                imei: data.imei,
                cookie: data.cookie,
                userAgent: data.userAgent || this.config.userAgent,
                language: this.config.language,
            });
            log("QR login confirmed; credentials saved.");
            return;
        }
        // QRCodeGenerated carries the image (base64) and/or content code.
        if (data.image || data.code) {
            let png = null;
            if (typeof data.image === "string" && data.image) {
                const b64 = data.image.replace(/^data:image\/[a-z]+;base64,/i, "");
                try {
                    const buf = Buffer.from(b64, "base64");
                    if (buf.length > 8 && buf[0] === 0x89 && buf[1] === 0x50)
                        png = buf;
                }
                catch {
                    png = null;
                }
            }
            if (!png) {
                const content = String(data.code || data.image || "");
                if (content) {
                    png = await QRCode.toBuffer(content, { type: "png", width: 512 });
                }
            }
            if (png)
                this.state.setQr(png);
            return;
        }
        if (type === LoginQRCallbackEventType.QRCodeExpired || /expired/i.test(typeName)) {
            // zca-js generates a fresh QR; the next generated event replaces it.
            log("QR expired; waiting for a fresh one.");
            return;
        }
        if (type === LoginQRCallbackEventType.QRCodeDeclined || /declined/i.test(typeName)) {
            this.state.setStatus("error", "QR scan was declined on the phone");
            return;
        }
        if (type === LoginQRCallbackEventType.QRCodeScanned || /scanned/i.test(typeName)) {
            log("QR scanned; waiting for phone confirmation.");
        }
    }
    async #onLoggedIn(api) {
        this.api = api;
        this.reloginAttempts = 0;
        this.state.clearQr();
        try {
            const raw = await api.fetchAccountInfo();
            this.state.selfProfile = raw?.profile ?? null;
        }
        catch (e) {
            log("fetchAccountInfo failed (non-critical):", errMsg(e));
        }
        this.state.setStatus("connected");
        log("Connected as", this.state.selfProfile?.userId ?? "(unknown uid)");
        this.#attachListener(api);
        api.listener.start({ retryOnClose: true });
    }
    #attachListener(api) {
        const listener = api.listener;
        listener.on("message", (m) => {
            try {
                this.#onMessage(m);
            }
            catch (e) {
                log("message handler failed:", errMsg(e));
            }
        });
        // Replay after a reconnect: the server answers with old_messages
        // events, which flow through the same #onMessage path.
        listener.on("old_messages", (messages) => {
            for (const m of Array.isArray(messages) ? messages : []) {
                try {
                    this.#onMessage(m);
                }
                catch (e) {
                    log("old_messages handler failed:", errMsg(e));
                }
            }
        });
        listener.on("connected", () => {
            // Only a REconnect needs backfill; the first connect starts
            // from "now" (and the library already retries/rotates the
            // socket internally before giving up to `closed`).
            if (!this.#everConnected) {
                this.#everConnected = true;
                return;
            }
            try {
                listener.requestOldMessages(ThreadType.User);
                listener.requestOldMessages(ThreadType.Group);
            }
            catch (e) {
                log("requestOldMessages failed:", errMsg(e));
            }
        });
        listener.on("group_event", (e) => {
            try {
                this.#onGroupEvent(e);
            }
            catch (err) {
                log("group_event handler failed:", errMsg(err));
            }
        });
        listener.on("friend_event", (e) => {
            this.state.pushEvent({
                type: "friend_event",
                event: String(e?.type ?? ""),
                data: cloneJsonSafe(e?.data ?? {}),
                ts: nowSec(),
            });
        });
        listener.on("reaction", (r) => {
            const data = r?.data ?? {};
            this.state.pushEvent({
                type: "reaction",
                thread_id: String(r?.threadId ?? data.threadId ?? ""),
                data: cloneJsonSafe(data),
                ts: nowSec(),
            });
        });
        listener.on("typing", (t) => {
            this.state.pushEvent({
                type: "typing",
                thread_id: String(t?.threadId ?? ""),
                thread_type: t?.type === THREAD_GROUP ? "group" : "user",
                data: cloneJsonSafe(t?.data ?? {}),
                ts: nowSec(),
            });
        });
        listener.on("seen_messages", (messages) => {
            this.state.pushEvent({
                type: "seen_messages",
                messages: cloneJsonSafe(messages ?? []),
                ts: nowSec(),
            });
        });
        listener.on("delivered_messages", (messages) => {
            this.state.pushEvent({
                type: "delivered_messages",
                messages: cloneJsonSafe(messages ?? []),
                ts: nowSec(),
            });
        });
        listener.on("undo", (u) => {
            this.state.pushEvent({
                type: "undo",
                thread_id: String(u?.threadId ?? ""),
                data: cloneJsonSafe(u?.data ?? {}),
                ts: nowSec(),
            });
        });
        const onGone = (what) => (code) => {
            if (this.stopped)
                return;
            // 3000 DuplicateConnection / 3003 KickConnection: another
            // login replaced this session. Relogging in here would kick
            // that session, which kicks us back — an endless fight over
            // the account. Surface it and stay down instead.
            if (code === CloseReason.DuplicateConnection ||
                code === CloseReason.KickConnection) {
                log(`listener ${what} with code ${code}: session replaced by another login; not relogging in`);
                this.api = null;
                this.state.setStatus("error", `Zalo session was replaced by another login (listener ${what}, code ${code}); log in again from the device that should own the session`);
                return;
            }
            log(`listener ${what} (code ${code}); scheduling re-login`);
            this.api = null;
            this.state.setStatus("error", `listener ${what}`);
            this.#scheduleRelogin();
        };
        listener.on("disconnected", onGone("disconnected"));
        listener.on("closed", onGone("closed"));
        listener.on("error", (e) => {
            log("listener error:", errMsg(e).slice(0, 200));
        });
    }
    #scheduleRelogin() {
        if (this.reloginGuard || this.stopped)
            return;
        this.reloginGuard = true;
        const delay = RELOGIN_BACKOFF_MS[Math.min(this.reloginAttempts, RELOGIN_BACKOFF_MS.length - 1)];
        this.reloginAttempts += 1;
        this.reloginTimer = setTimeout(() => {
            this.reloginGuard = false;
            if (this.stopped || this.api)
                return;
            this.start().catch((e) => {
                log("re-login failed:", errMsg(e));
                this.state.setStatus("error", `re-login failed: ${errMsg(e).slice(0, 200)}`);
                // A failed relogin earns the next backoff step, not a hot loop.
                this.#scheduleRelogin();
            });
        }, delay);
    }
    #onMessage(m) {
        const data = m?.data ?? {};
        const content = data.content;
        const text = typeof content === "string" ? content : "";
        const authorId = String(data.uidFrom ?? "");
        const selfUid = this.state.selfProfile?.userId
            ? String(this.state.selfProfile.userId)
            : null;
        const isSelf = Boolean(m?.isSelf) || (selfUid !== null && authorId === selfUid);
        // Self-messages only arrive at all when selfListen is enabled
        // (zca-js drops them otherwise); keep the explicit gate so the
        // default behaviour matches the Python bridge exactly.
        if (isSelf && !this.config.selfListen)
            return;
        // Media content: zca-js delivers an object (attachment payload)
        // instead of a string. Record what the payload really carries —
        // never invent fields.
        let attachments;
        if (content && typeof content === "object") {
            const c = content;
            const att = {
                kind: String(c.type ?? data.msgType ?? "attachment"),
            };
            const url = c.href ?? c.url;
            if (typeof url === "string" && url)
                att.url = url;
            const thumb = c.thumb ?? c.thumbnail;
            if (typeof thumb === "string" && thumb)
                att.thumb = thumb;
            if (typeof c.title === "string" && c.title)
                att.title = c.title;
            attachments = [att];
        }
        if (!text && !attachments)
            return;
        const msg = {
            id: data.msgId != null ? String(data.msgId) : null,
            cli_msg_id: data.cliMsgId != null ? String(data.cliMsgId) : null,
            thread_id: String(m.threadId ?? data.idTo ?? ""),
            thread_type: m.type === THREAD_GROUP ? "group" : "user",
            author_id: authorId,
            author_name: typeof data.dName === "string" ? data.dName : "",
            text: text.slice(0, MAX_TEXT_LEN),
            ts: tsToSec(data.ts),
        };
        if (attachments)
            msg.attachments = attachments;
        if (data.quote)
            msg.quote = cloneJsonSafe(data.quote);
        if (Array.isArray(data.mentions) && data.mentions.length > 0) {
            msg.mentions = data.mentions.map((mn) => ({
                uid: String(mn.uid ?? ""),
                pos: Number(mn.pos ?? 0),
                len: Number(mn.len ?? 0),
            }));
        }
        if (isSelf)
            msg.self = true;
        this.state.pushMessage(msg);
        this.state.passiveLog(msg);
    }
    #onGroupEvent(e) {
        const typeName = String(e?.type ?? "");
        const rawData = e?.data ?? {};
        this.state.pushEvent({
            type: "group_event",
            event: typeName,
            data: cloneJsonSafe(rawData),
            ts: nowSec(),
        });
        // Auto-welcome new members (parity with the Python bridge).
        if (/join/i.test(typeName) &&
            !/request/i.test(typeName) &&
            this.config.welcomeTemplate &&
            this.api) {
            const groupId = String(rawData.groupId ?? e?.threadId ?? "");
            if (!groupId)
                return;
            const members = rawData.updateMembers ?? rawData.members ?? rawData.newMembers ?? [];
            for (const mem of Array.isArray(members) ? members : []) {
                const rec = (mem ?? {});
                const name = rec.dName || rec.displayName || rec.zaloName || "bạn mới";
                const text = this.config.welcomeTemplate.replaceAll("{name}", String(name));
                this.api
                    .sendMessage({ msg: text }, groupId, THREAD_GROUP)
                    .catch((err) => log("welcome send failed:", errMsg(err)));
            }
        }
    }
}
