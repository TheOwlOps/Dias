// Bridge state for the WhatsApp bridge: connection lifecycle, the
// current QR login session, the persisted risk acknowledgement
// (the ack gate), and the BBP taps the surface mirrors traffic
// through (same pattern as the Zalo bridge's BridgeState).
import fs from "node:fs";
import { readJson, saveJson0600 } from "./util.js";
export const QR_TTL_MS = 120_000;
export class BridgeState {
    config;
    loginState;
    error;
    qrPng;
    qrIssuedAt;
    /** Unguessable id of the current login session; the QR PNG route
     *  (/login/qr/<id>) is keyed by it — the one token exemption
     *  besides hello, exactly because the id itself is the secret. */
    loginSessionId;
    loginSessionCreatedAt;
    /** Own platform id (JID user part) once connected; null before. */
    selfId;
    /** Latest pairing code issued for the current login session. */
    pairingCode;
    bbpMessageTap;
    bbpEventTap;
    bbpStatusTap;
    constructor(config) {
        this.config = config;
        this.loginState = "disconnected";
        this.error = null;
        this.qrPng = null;
        this.qrIssuedAt = 0;
        this.loginSessionId = null;
        this.loginSessionCreatedAt = 0;
        this.selfId = null;
        this.pairingCode = null;
        this.bbpMessageTap = null;
        this.bbpEventTap = null;
        this.bbpStatusTap = null;
    }
    setLoginState(state, error = null) {
        this.loginState = state;
        this.error = error;
        if (this.bbpStatusTap) {
            try {
                this.bbpStatusTap(state, error);
            }
            catch {
                // a BBP tap must never break the state path
            }
        }
    }
    setQr(png, sessionId) {
        this.qrPng = png;
        this.qrIssuedAt = Date.now();
        this.loginSessionId = sessionId;
        if (this.loginSessionCreatedAt === 0) {
            this.loginSessionCreatedAt = this.qrIssuedAt;
        }
        if (this.loginState !== "connected")
            this.loginState = "qr";
    }
    clearQr() {
        this.qrPng = null;
        this.qrIssuedAt = 0;
    }
    qrAvailable() {
        return Boolean(this.qrPng) && Date.now() - this.qrIssuedAt <= QR_TTL_MS;
    }
    /** The QR route's session check: the id must be the live session
     *  and the QR inside its ≤120s TTL (the session dies with the QR). */
    qrSessionValid(sessionId) {
        return (this.loginSessionId !== null &&
            sessionId === this.loginSessionId &&
            this.qrAvailable());
    }
    startLoginSession(sessionId) {
        this.loginSessionId = sessionId;
        this.loginSessionCreatedAt = Date.now();
        this.pairingCode = null;
    }
    endLoginSession() {
        this.loginSessionId = null;
        this.loginSessionCreatedAt = 0;
        this.pairingCode = null;
        this.clearQr();
    }
    pushMessage(msg) {
        if (this.bbpMessageTap) {
            try {
                this.bbpMessageTap(msg);
            }
            catch {
                // a BBP tap must never break the message path
            }
        }
    }
    pushEvent(ev) {
        if (this.bbpEventTap) {
            try {
                this.bbpEventTap(ev);
            }
            catch {
                // a BBP tap must never break the event path
            }
        }
    }
    // -- risk acknowledgement (the ack gate) ---------------------------
    // Persisted at <stateDir>/risk-ack.json (0600):
    // { acknowledged: true, at: <ISO timestamp> }. Read from disk on
    // every check so it survives bridge restarts by construction.
    riskAck() {
        const raw = readJson(this.config.riskAckPath);
        if (raw && raw.acknowledged === true && typeof raw.at === "string") {
            return { acknowledged: true, at: raw.at };
        }
        return null;
    }
    riskAcknowledged() {
        return this.riskAck() !== null;
    }
    ackRisk() {
        const ack = { acknowledged: true, at: new Date().toISOString() };
        saveJson0600(this.config.riskAckPath, ack);
        return ack;
    }
    /** True when a Baileys auth state exists on disk and claims to be
     *  registered — i.e. a restored session, which the ack gate does
     *  NOT guard (the gate only guards STARTING a new login). */
    hasRegisteredAuth() {
        try {
            const creds = JSON.parse(fs.readFileSync(`${this.config.authDir}/creds.json`, "utf8"));
            return creds?.registered === true;
        }
        catch {
            return false;
        }
    }
}
