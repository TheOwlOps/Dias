// Bridge state for the WhatsApp bridge: connection lifecycle, the
// current QR login session, the persisted risk acknowledgement
// (the ack gate), and the BBP taps the surface mirrors traffic
// through (same pattern as the Zalo bridge's BridgeState).

import fs from "node:fs";
import { readJson, saveJson0600 } from "./util.js";
import type { BridgeConfig } from "./util.js";

export const QR_TTL_MS = 120_000;

/** Socket lifecycle, surfaced verbatim as /status `status`. The BBP
 *  surface maps it onto the Rust LoginState vocabulary for hello /
 *  account.status (see BbpSurface.mapLoginState). */
export type WaLoginState =
  | "disconnected"
  | "connecting"
  | "qr"
  | "connected"
  | "logged_out";

/** One inbound message, already mapped to BBP segments by the
 *  Baileys wrapper (src/whatsapp.ts). `ts_ms` is epoch milliseconds
 *  (Baileys messageTimestamp is seconds; the wrapper converts). */
export interface WaInboundMessage {
  id: string;
  conversation_id: string;
  conversation_kind: "direct" | "group";
  author_id: string;
  segments: Array<Record<string, any>>;
  ts_ms: number;
  self?: boolean;
  reply_to?: string;
}

/** One non-message inbound event, already mapped by the wrapper. */
export interface WaInboundEvent {
  kind:
    | "receipt.delivered"
    | "receipt.read"
    | "message.deleted"
    | "reaction.added"
    | "typing";
  conversation_id?: string;
  conversation_kind?: "direct" | "group";
  actor_id?: string;
  message_id?: string;
  message_ids?: string[];
  emoji?: string;
}

export interface RiskAck {
  acknowledged: true;
  at: string;
}

export class BridgeState {
  config: BridgeConfig;
  loginState: WaLoginState;
  error: string | null;
  qrPng: Buffer | null;
  qrIssuedAt: number;
  /** Unguessable id of the current login session; the QR PNG route
   *  (/login/qr/<id>) is keyed by it — the one token exemption
   *  besides hello, exactly because the id itself is the secret. */
  loginSessionId: string | null;
  loginSessionCreatedAt: number;
  /** Own platform id (JID user part) once connected; null before. */
  selfId: string | null;
  /** Latest pairing code issued for the current login session. */
  pairingCode: string | null;

  bbpMessageTap: ((msg: WaInboundMessage) => void) | null;
  bbpEventTap: ((ev: WaInboundEvent) => void) | null;
  bbpStatusTap: ((state: WaLoginState, error: string | null) => void) | null;

  constructor(config: BridgeConfig) {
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

  setLoginState(state: WaLoginState, error: string | null = null): void {
    this.loginState = state;
    this.error = error;
    if (this.bbpStatusTap) {
      try {
        this.bbpStatusTap(state, error);
      } catch {
        // a BBP tap must never break the state path
      }
    }
  }

  setQr(png: Buffer, sessionId: string): void {
    this.qrPng = png;
    this.qrIssuedAt = Date.now();
    this.loginSessionId = sessionId;
    if (this.loginSessionCreatedAt === 0) {
      this.loginSessionCreatedAt = this.qrIssuedAt;
    }
    if (this.loginState !== "connected") this.loginState = "qr";
  }

  clearQr(): void {
    this.qrPng = null;
    this.qrIssuedAt = 0;
  }

  qrAvailable(): boolean {
    return Boolean(this.qrPng) && Date.now() - this.qrIssuedAt <= QR_TTL_MS;
  }

  /** The QR route's session check: the id must be the live session
   *  and the QR inside its ≤120s TTL (the session dies with the QR). */
  qrSessionValid(sessionId: string): boolean {
    return (
      this.loginSessionId !== null &&
      sessionId === this.loginSessionId &&
      this.qrAvailable()
    );
  }

  startLoginSession(sessionId: string): void {
    this.loginSessionId = sessionId;
    this.loginSessionCreatedAt = Date.now();
    this.pairingCode = null;
  }

  endLoginSession(): void {
    this.loginSessionId = null;
    this.loginSessionCreatedAt = 0;
    this.pairingCode = null;
    this.clearQr();
  }

  pushMessage(msg: WaInboundMessage): void {
    if (this.bbpMessageTap) {
      try {
        this.bbpMessageTap(msg);
      } catch {
        // a BBP tap must never break the message path
      }
    }
  }

  pushEvent(ev: WaInboundEvent): void {
    if (this.bbpEventTap) {
      try {
        this.bbpEventTap(ev);
      } catch {
        // a BBP tap must never break the event path
      }
    }
  }

  // -- risk acknowledgement (the ack gate) ---------------------------
  // Persisted at <stateDir>/risk-ack.json (0600):
  // { acknowledged: true, at: <ISO timestamp> }. Read from disk on
  // every check so it survives bridge restarts by construction.

  riskAck(): RiskAck | null {
    const raw = readJson(this.config.riskAckPath);
    if (raw && raw.acknowledged === true && typeof raw.at === "string") {
      return { acknowledged: true, at: raw.at };
    }
    return null;
  }

  riskAcknowledged(): boolean {
    return this.riskAck() !== null;
  }

  ackRisk(): RiskAck {
    const ack: RiskAck = { acknowledged: true, at: new Date().toISOString() };
    saveJson0600(this.config.riskAckPath, ack);
    return ack;
  }

  /** True when a Baileys auth state exists on disk and claims to be
   *  registered — i.e. a restored session, which the ack gate does
   *  NOT guard (the gate only guards STARTING a new login). */
  hasRegisteredAuth(): boolean {
    try {
      const creds = JSON.parse(
        fs.readFileSync(`${this.config.authDir}/creds.json`, "utf8"),
      );
      return creds?.registered === true;
    } catch {
      return false;
    }
  }
}
