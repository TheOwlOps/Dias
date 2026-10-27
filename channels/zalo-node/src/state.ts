// Bridge state: connection status, inbound queues, SSE subscribers,
// and the bridge-local access lists (the Boom equivalent of zaloclaw's
// OpenClaw-level block/allow actions — enforced locally on inbound
// messages, persisted under $BOOM_HOME/zalo_personal/access.json).

import fs from "node:fs";
import path from "node:path";
import type { ServerResponse } from "node:http";
import { BoundedQueue, readJson, saveJson0600, ensureDir, REACTIONS } from "./util.js";
import type { BridgeConfig } from "./util.js";

export const MSG_QUEUE_CAP = 500;
export const EVENT_QUEUE_CAP = 200;
export const QR_TTL_MS = 120_000;

/** Connection lifecycle, mirrored verbatim in the /status payload. */
export type BridgeStatus = "starting" | "qr_pending" | "connected" | "error";

/** One attachment descriptor on an inbound message (fields are only
 *  present when the zca-js payload actually carries them). */
export interface BridgeAttachment {
  kind: string;
  url?: string;
  thumb?: string;
  title?: string;
}

/**
 * One inbound message in the /messages queue. The base shape is the
 * exact one the Python bridge produced (text + ts in seconds); the
 * optional fields below are additive only — media messages carry
 * `attachments`, quoted/group messages may carry `quote`/`mentions`,
 * and self-messages (only delivered with BOOM_ZALO_SELF_LISTEN=1)
 * carry `self: true`.
 */
export interface BridgeMessage {
  id: string | null;
  cli_msg_id: string | null;
  thread_id: string;
  thread_type: "user" | "group";
  author_id: string;
  author_name: string;
  text: string;
  ts: number;
  attachments?: BridgeAttachment[];
  quote?: unknown;
  mentions?: Array<{ uid: string; pos: number; len: number }>;
  self?: boolean;
}

/**
 * One event for the /events queue + SSE stream. `type` discriminates
 * ("message" | "friend_event" | "group_event" | "reaction" | …); the
 * remaining fields vary per type and stay open on purpose — payloads
 * are cloneJsonSafe() output, not a fixed schema.
 */
export interface BridgeEvent {
  type: string;
  [key: string]: unknown;
}

/** Logged-in account profile (zca-js User), fields the bridge reads. */
export interface SelfProfile {
  userId?: string | number;
  displayName?: string;
  zaloName?: string;
  username?: string;
  avatar?: string;
  [key: string]: unknown;
}

/** GET /status response body (contract shape, do not rename keys). */
export interface StatusPayload {
  status: BridgeStatus;
  error: string | null;
  qr_available: boolean;
  reactions: string[];
  instance_id: string;
  bridge: "node-zca";
  account: { uid: string; name: string } | null;
}

/** Bridge-local block/allow lists (access.json on disk). */
export interface AccessLists {
  blockedUsers: Set<string>;
  blockedInGroups: Map<string, Set<string>>;
  allowedInGroups: Map<string, Set<string>>;
}

export class BridgeState {
  config: BridgeConfig;
  status: BridgeStatus;
  error: string | null;
  qrPng: Buffer | null;
  qrIssuedAt: number;
  selfProfile: SelfProfile | null;
  messages: BoundedQueue<BridgeMessage>;
  events: BoundedQueue<BridgeEvent>;
  sseClients: Set<ServerResponse>;
  access: AccessLists;
  // BBP v1 taps (additive, optional): when set by server.ts, they are
  // invoked at the end of pushMessage/pushEvent/setStatus so the BBP
  // surface can mirror traffic into its own ring buffer. Unset (the
  // default) means zero behaviour change for legacy consumers.
  bbpMessageTap: ((msg: BridgeMessage) => void) | null;
  bbpEventTap: ((ev: BridgeEvent) => void) | null;
  bbpStatusTap: ((status: BridgeStatus, error: string | null) => void) | null;

  constructor(config: BridgeConfig) {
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

  setStatus(status: BridgeStatus, error: string | null = null): void {
    this.status = status;
    this.error = error;
    if (this.bbpStatusTap) {
      try {
        this.bbpStatusTap(status, error);
      } catch {
        // a BBP tap must never break the legacy state path
      }
    }
  }

  setQr(pngBuffer: Buffer): void {
    this.qrPng = pngBuffer;
    this.qrIssuedAt = Date.now();
    if (this.status !== "connected") this.status = "qr_pending";
  }

  clearQr(): void {
    this.qrPng = null;
    this.qrIssuedAt = 0;
  }

  qrAvailable(): boolean {
    return Boolean(this.qrPng) && Date.now() - this.qrIssuedAt <= QR_TTL_MS;
  }

  pushMessage(msg: BridgeMessage): void {
    if (!this.accessAllows(msg)) return;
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
      } catch {
        // a BBP tap must never break the legacy message path
      }
    }
  }

  pushEvent(ev: BridgeEvent): void {
    this.events.push(ev);
    const line = `data: ${JSON.stringify(ev)}\n\n`;
    for (const res of this.sseClients) {
      try {
        res.write(line);
      } catch {
        this.sseClients.delete(res);
      }
    }
    if (this.bbpEventTap) {
      try {
        this.bbpEventTap(ev);
      } catch {
        // a BBP tap must never break the legacy event path
      }
    }
  }

  drainMessages(): BridgeMessage[] {
    return this.messages.drain();
  }

  drainEvents(): BridgeEvent[] {
    return this.events.drain();
  }

  statusPayload(instanceId: string): StatusPayload {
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
            name:
              this.selfProfile.displayName ||
              this.selfProfile.zaloName ||
              this.selfProfile.username ||
              "",
          }
        : null,
    };
  }

  // -- access lists (bridge-local block/allow) ------------------------

  #loadAccess(): AccessLists {
    const raw = readJson(this.config.accessPath);
    const rawBlockedInGroups = (raw?.blockedInGroups ?? {}) as Record<
      string,
      unknown
    >;
    const rawAllowedInGroups = (raw?.allowedInGroups ?? {}) as Record<
      string,
      unknown
    >;
    const toSetMap = (
      obj: Record<string, unknown>,
    ): Map<string, Set<string>> =>
      new Map(
        Object.entries(obj).map(([g, list]): [string, Set<string>] => [
          String(g),
          new Set(((list ?? []) as unknown[]).map(String)),
        ]),
      );
    return {
      blockedUsers: new Set((raw?.blockedUsers ?? []).map(String)),
      blockedInGroups: toSetMap(rawBlockedInGroups),
      allowedInGroups: toSetMap(rawAllowedInGroups),
    };
  }

  #saveAccess(): void {
    const ser = (map: Map<string, Set<string>>): Record<string, string[]> =>
      Object.fromEntries([...map.entries()].map(([k, v]) => [k, [...v]]));
    saveJson0600(this.config.accessPath, {
      blockedUsers: [...this.access.blockedUsers],
      blockedInGroups: ser(this.access.blockedInGroups),
      allowedInGroups: ser(this.access.allowedInGroups),
    });
  }

  /** Inbound gate: blocked users are dropped; a non-empty group
   *  allowlist means only listed authors pass in that group. */
  accessAllows(msg: BridgeMessage): boolean {
    const author = String(msg.author_id ?? "");
    if (this.access.blockedUsers.has(author)) return false;
    if (msg.thread_type === "group") {
      const gid = String(msg.thread_id ?? "");
      const blocked = this.access.blockedInGroups.get(gid);
      if (blocked?.has(author)) return false;
      const allowed = this.access.allowedInGroups.get(gid);
      if (allowed && allowed.size > 0 && !allowed.has(author)) return false;
    }
    return true;
  }

  blockUser(uid: string | number): void {
    this.access.blockedUsers.add(String(uid));
    this.#saveAccess();
  }
  unblockUser(uid: string | number): void {
    this.access.blockedUsers.delete(String(uid));
    this.#saveAccess();
  }
  blockUserInGroup(uid: string | number, gid: string | number): void {
    const key = String(gid);
    if (!this.access.blockedInGroups.has(key)) {
      this.access.blockedInGroups.set(key, new Set());
    }
    this.access.blockedInGroups.get(key)!.add(String(uid));
    this.#saveAccess();
  }
  unblockUserInGroup(uid: string | number, gid: string | number): void {
    this.access.blockedInGroups.get(String(gid))?.delete(String(uid));
    this.#saveAccess();
  }
  allowUserInGroup(uid: string | number, gid: string | number): void {
    const key = String(gid);
    if (!this.access.allowedInGroups.has(key)) {
      this.access.allowedInGroups.set(key, new Set());
    }
    this.access.allowedInGroups.get(key)!.add(String(uid));
    this.#saveAccess();
  }
  unallowUserInGroup(uid: string | number, gid: string | number): void {
    this.access.allowedInGroups.get(String(gid))?.delete(String(uid));
    this.#saveAccess();
  }
  listAccess(): {
    blockedUsers: string[];
    blockedInGroups: Record<string, string[]>;
    allowedInGroups: Record<string, string[]>;
  } {
    const ser = (map: Map<string, Set<string>>): Record<string, string[]> =>
      Object.fromEntries([...map.entries()].map(([k, v]) => [k, [...v]]));
    return {
      blockedUsers: [...this.access.blockedUsers],
      blockedInGroups: ser(this.access.blockedInGroups),
      allowedInGroups: ser(this.access.allowedInGroups),
    };
  }

  /** Passive collector: append a group message to its JSONL log. */
  passiveLog(msg: BridgeMessage): void {
    if (!this.config.passive || msg.thread_type !== "group") return;
    try {
      ensureDir(this.config.passiveDir);
      const file = path.join(
        this.config.passiveDir,
        `${String(msg.thread_id).replace(/[^0-9A-Za-z_-]/g, "_")}.jsonl`,
      );
      fs.appendFileSync(file, JSON.stringify(msg) + "\n", { mode: 0o600 });
    } catch {
      // passive logging must never break the message path
    }
  }
}
