// Bridge state: connection status, inbound queues, SSE subscribers,
// and the bridge-local access lists (the Dias equivalent of zaloclaw's
// OpenClaw-level block/allow actions — enforced locally on inbound
// messages, persisted under $DIAS_HOME/zalo_personal/access.json).
import fs from "node:fs";
import path from "node:path";
import { BoundedQueue, readJson, saveJson0600, ensureDir, REACTIONS } from "./util.js";
export const MSG_QUEUE_CAP = 500;
export const EVENT_QUEUE_CAP = 200;
export const QR_TTL_MS = 120_000;
export class BridgeState {
    config;
    status;
    error;
    qrPng;
    qrIssuedAt;
    selfProfile;
    messages;
    events;
    sseClients;
    access;
    // BBP v1 taps (additive, optional): when set by server.ts, they are
    // invoked at the end of pushMessage/pushEvent/setStatus so the BBP
    // surface can mirror traffic into its own ring buffer. Unset (the
    // default) means zero behaviour change for legacy consumers.
    bbpMessageTap;
    bbpEventTap;
    bbpStatusTap;
    constructor(config) {
        this.config = config;
        /** "starting" | "qr_pending" | "connected" | "error" */
        this.status = "starting";
        this.error = null;
        this.qrPng = null; // Buffer
        this.qrIssuedAt = 0;
        this.selfProfile = null; // { userId, displayName, avatar, ... }
        this.messages = new BoundedQueue(MSG_QUEUE_CAP);
        this.events = new BoundedQueue(EVENT_QUEUE_CAP);
        this.sseClients = new Set();
        this.access = this.#loadAccess();
        this.bbpMessageTap = null;
        this.bbpEventTap = null;
        this.bbpStatusTap = null;
    }
    setStatus(status, error = null) {
        this.status = status;
        this.error = error;
        if (this.bbpStatusTap) {
            try {
                this.bbpStatusTap(status, error);
            }
            catch {
                // a BBP tap must never break the legacy state path
            }
        }
    }
    setQr(pngBuffer) {
        this.qrPng = pngBuffer;
        this.qrIssuedAt = Date.now();
        if (this.status !== "connected")
            this.status = "qr_pending";
    }
    clearQr() {
        this.qrPng = null;
        this.qrIssuedAt = 0;
    }
    qrAvailable() {
        return Boolean(this.qrPng) && Date.now() - this.qrIssuedAt <= QR_TTL_MS;
    }
    pushMessage(msg) {
        if (!this.accessAllows(msg))
            return;
        this.messages.push(msg);
        this.pushEvent({
            type: "message",
            thread_id: msg.thread_id,
            thread_type: msg.thread_type,
            author_id: msg.author_id,
            ts: msg.ts,
        });
        // Only access-allowed messages reach this point (pushMessage is
        // the gate), so the BBP message tap sees exactly the allowed set.
        if (this.bbpMessageTap) {
            try {
                this.bbpMessageTap(msg);
            }
            catch {
                // a BBP tap must never break the legacy message path
            }
        }
    }
    pushEvent(ev) {
        this.events.push(ev);
        const line = `data: ${JSON.stringify(ev)}\n\n`;
        for (const res of this.sseClients) {
            try {
                res.write(line);
            }
            catch {
                this.sseClients.delete(res);
            }
        }
        if (this.bbpEventTap) {
            try {
                this.bbpEventTap(ev);
            }
            catch {
                // a BBP tap must never break the legacy event path
            }
        }
    }
    drainMessages() {
        return this.messages.drain();
    }
    drainEvents() {
        return this.events.drain();
    }
    statusPayload(instanceId) {
        return {
            status: this.status,
            error: this.error,
            qr_available: this.qrAvailable(),
            // Same 14-emoji list the Python bridge advertises (single
            // source: REACTIONS in util.ts).
            reactions: [...REACTIONS],
            instance_id: instanceId,
            bridge: "node-zca",
            account: this.selfProfile
                ? {
                    uid: String(this.selfProfile.userId ?? ""),
                    name: this.selfProfile.displayName ||
                        this.selfProfile.zaloName ||
                        this.selfProfile.username ||
                        "",
                }
                : null,
        };
    }
    // -- access lists (bridge-local block/allow) ------------------------
    #loadAccess() {
        const raw = readJson(this.config.accessPath);
        const rawBlockedInGroups = (raw?.blockedInGroups ?? {});
        const rawAllowedInGroups = (raw?.allowedInGroups ?? {});
        const toSetMap = (obj) => new Map(Object.entries(obj).map(([g, list]) => [
            String(g),
            new Set((list ?? []).map(String)),
        ]));
        return {
            blockedUsers: new Set((raw?.blockedUsers ?? []).map(String)),
            blockedInGroups: toSetMap(rawBlockedInGroups),
            allowedInGroups: toSetMap(rawAllowedInGroups),
        };
    }
    #saveAccess() {
        const ser = (map) => Object.fromEntries([...map.entries()].map(([k, v]) => [k, [...v]]));
        saveJson0600(this.config.accessPath, {
            blockedUsers: [...this.access.blockedUsers],
            blockedInGroups: ser(this.access.blockedInGroups),
            allowedInGroups: ser(this.access.allowedInGroups),
        });
    }
    /** Inbound gate: blocked users are dropped; a non-empty group
     *  allowlist means only listed authors pass in that group. */
    accessAllows(msg) {
        const author = String(msg.author_id ?? "");
        if (this.access.blockedUsers.has(author))
            return false;
        if (msg.thread_type === "group") {
            const gid = String(msg.thread_id ?? "");
            const blocked = this.access.blockedInGroups.get(gid);
            if (blocked?.has(author))
                return false;
            const allowed = this.access.allowedInGroups.get(gid);
            if (allowed && allowed.size > 0 && !allowed.has(author))
                return false;
        }
        return true;
    }
    blockUser(uid) {
        this.access.blockedUsers.add(String(uid));
        this.#saveAccess();
    }
    unblockUser(uid) {
        this.access.blockedUsers.delete(String(uid));
        this.#saveAccess();
    }
    blockUserInGroup(uid, gid) {
        const key = String(gid);
        if (!this.access.blockedInGroups.has(key)) {
            this.access.blockedInGroups.set(key, new Set());
        }
        this.access.blockedInGroups.get(key).add(String(uid));
        this.#saveAccess();
    }
    unblockUserInGroup(uid, gid) {
        this.access.blockedInGroups.get(String(gid))?.delete(String(uid));
        this.#saveAccess();
    }
    allowUserInGroup(uid, gid) {
        const key = String(gid);
        if (!this.access.allowedInGroups.has(key)) {
            this.access.allowedInGroups.set(key, new Set());
        }
        this.access.allowedInGroups.get(key).add(String(uid));
        this.#saveAccess();
    }
    unallowUserInGroup(uid, gid) {
        this.access.allowedInGroups.get(String(gid))?.delete(String(uid));
        this.#saveAccess();
    }
    listAccess() {
        const ser = (map) => Object.fromEntries([...map.entries()].map(([k, v]) => [k, [...v]]));
        return {
            blockedUsers: [...this.access.blockedUsers],
            blockedInGroups: ser(this.access.blockedInGroups),
            allowedInGroups: ser(this.access.allowedInGroups),
        };
    }
    /** Passive collector: append a group message to its JSONL log. */
    passiveLog(msg) {
        if (!this.config.passive || msg.thread_type !== "group")
            return;
        try {
            ensureDir(this.config.passiveDir);
            const file = path.join(this.config.passiveDir, `${String(msg.thread_id).replace(/[^0-9A-Za-z_-]/g, "_")}.jsonl`);
            fs.appendFileSync(file, JSON.stringify(msg) + "\n", { mode: 0o600 });
        }
        catch {
            // passive logging must never break the message path
        }
    }
}
