// BBP v1 surface for the Facebook Personal bridge (design:
// bridge-protocol-design.md §3, §5.2, §8, §10; Amendment A:
// ADDITIVE ONLY — this module adds a /bbp/v1/* HTTP surface beside
// the existing MCP stdio server and changes no MCP behaviour, no
// tool, and no CLI).
//
// Unlike Zalo/WhatsApp, this bridge's primary transport is MCP over
// stdio and its session layer is a module singleton (src/session.ts)
// rather than a manager class. The BBP listener therefore runs
// IN-PROCESS in the same Node process as the MCP server, sharing
// the exact same session singleton: one login, one MQTT listener,
// one session owner. Nothing here constructs a second session.
//
// stdout is the MCP transport: this module NEVER writes to stdout
// (all diagnostics go to stderr via console.error).
//
// Wire shapes satisfy the Rust serde model in
// braining/dias-core/src/server/channels/model.rs exactly, mirroring
// channels/zalo-node/src/bbp.ts:
//   * EventEnvelope — optional fields OMITTED when absent; `data`
//     omitted when null.
//   * ChannelMessage / MessageSegment — adjacently-shaped segment
//     objects tagged by "type"; Option fields of segment variants
//     serialize as explicit null.
//   * ActionResponse — {status, retcode, data?, echo}; `data` is
//     omitted when null (unsupported responses carry no data).
//   * HelloResponse — no account field, no uid/name anywhere (§3.7).
//
// INDEPENDENT CURSOR: events reach this surface through the session
// tap (session.setBbpTap), a fan-out at the same ingest point that
// feeds the persisted MCP inbox. The tap copies each normalised
// event into this module's OWN ring buffer. drainInbox (the MCP
// poll path) never sees BBP state, and this module never reads,
// advances, or drains the MCP inbox — a message is deliverable to
// the BBP consumer exactly once per cursor AND independently
// visible to the MCP inbox tools.

import * as crypto from "crypto";
import * as fs from "fs";
import * as http from "http";
import * as path from "path";
import type { ServerResponse } from "http";
import { appStatePath, bbpEndpointPath, bbpPort } from "./config";
import {
  callApi,
  ensureApi,
  logoutSession,
  selfUserId,
  setBbpStatusTap,
  setBbpTap,
} from "./session";
import type { BbpIngestHints, InboxEvent } from "./session";
import { TOOLS } from "./tools";
import type { ToolDef } from "./tools";
import type { FbOutgoingMessage } from "./types/ws3-fca-augment";

/**
 * BBP surface version — the manifest version shared by every BBP
 * bridge (bridge.json + the core's builtin manifest both declare
 * "0.1.0" for the v1 surface). This is deliberately NOT the bridge
 * package version (0.2.0), which the MCP serverInfo keeps reporting
 * unchanged.
 */
export const BRIDGE_VERSION = "0.1.0";
export const CHANNEL_ID = "facebook-personal";
export const ACCOUNT_ID = "default";
/**
 * Ring-buffer capacity. The Zalo/WhatsApp surfaces use 500; this
 * bridge uses 2000, deliberately: the core runner dedupes
 * redelivered message.created envelopes by claiming the platform
 * message_id in a persistent seen-set capped at 5000 ids
 * (channel_runner MAX_SEEN_IDS), so a stale-cursor redelivery is
 * harmless exactly while the redelivered ids remain inside that
 * horizon. A 2000-deep ring (a) quadruples the churn a slow
 * consumer can fall behind by before its cursor is evicted, and
 * (b) keeps even a FULL-buffer redelivery (2000 envelopes, of
 * which only a fraction are messages) comfortably inside the
 * core's 5000-id claim horizon, so eviction can never re-deliver
 * a message the runner has forgotten. Memory stays bounded by
 * this constant.
 */
const RING_CAP = 2000;
const MAX_BODY_BYTES = 65536;

/**
 * The §5.1-shaped capabilities declaration for facebook-personal —
 * a verbatim JSON translation of Rust's
 * `facebook_personal_capabilities()` (model.rs). Key order matches
 * the Rust struct field order so the canonical JSON.stringify below
 * is stable. bridge.json embeds this exact object; a test asserts
 * the two never drift.
 */
export const BBP_CAPABILITIES = {
  direct_messages: true,
  groups: true,
  threads: false,
  max_text_len: null,
  segments: {
    text: "native",
    mention: "native",
    reply: "native",
    image: "native",
    voice: "degraded",
    video: "native",
    file: "native",
    sticker: "native",
    location: "native",
    contact: "unsupported",
    link: "native",
    face: "degraded",
    poke: "unsupported",
    forward: "unsupported",
  },
  edit: "degraded",
  delete_for_everyone: "native",
  // Rust ReactionSupport::Any serializes as the bare string "any".
  reactions: "any",
  typing: true,
  presence: true,
  receipt_delivered: true,
  receipt_read: true,
  reply_window: null,
  media_max_bytes: null,
  history_backfill: "degraded",
  multi_account: false,
  pacing: null,
} as const;

/** sha256 hex of the canonical JSON.stringify of the capabilities. */
export const CAPABILITIES_HASH = crypto
  .createHash("sha256")
  .update(JSON.stringify(BBP_CAPABILITIES))
  .digest("hex");

/** BBP action names this bridge actually implements (bridge.json).
 *  Messaging scope only, per the facebook-personal capability
 *  table. Deliberately absent (they stay excluded, as in tools.ts):
 *  story.create, comments, follow, friend.accept / friend.suggest
 *  and every other non-messaging action. */
export const BBP_ACTIONS = [
  "message.send",
  "message.edit",
  "message.delete",
  "message.react",
  "message.unreact",
  "typing.start",
  "typing.stop",
  "conversation.get",
  "conversation.members",
  "user.get",
  "history.list",
  "account.logout",
  "account.status",
];

/** BBP event kinds this bridge actually emits (bridge.json). */
export const BBP_EVENTS = [
  "message.created",
  "message.deleted",
  "reaction.added",
  "reaction.removed",
  "typing",
  "receipt.read",
  "member.added",
  "member.left",
  "conversation.renamed",
  "login.state_changed",
  "meta.heartbeat",
  "meta.error",
];

// ---------------------------------------------------------------------
// Derived plain text — a bridge-side mirror of Rust
// MessageContent::plain_text() (model.rs, §4.2), identical to the
// Zalo/WhatsApp surfaces' copy. Keep in sync.
// ---------------------------------------------------------------------

type Seg = Record<string, any>;
type Envelope = Record<string, any>;
type ActionBody = Record<string, any>;

function truncateChars(s: string, max: number): string {
  const chars = [...s];
  if (chars.length <= max) return s;
  return chars.slice(0, max).join("") + "…";
}

function segmentPlainText(seg: Seg): string {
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
      if (seg.keyword != null) return `[sticker: ${seg.keyword}]`;
      if (seg.native_id != null) return `[sticker: ${seg.native_id}]`;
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

export function plainText(content: unknown): string {
  if (!Array.isArray(content)) return "";
  let out = "";
  content.forEach((seg, i) => {
    if (seg?.type === "reply") {
      if (out && !out.endsWith("\n")) out += "\n";
      out += segmentPlainText(seg);
      if (i + 1 < content.length) out += "\n";
    } else {
      out += segmentPlainText(seg as Seg);
    }
  });
  return out;
}

// ---------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------

function str(v: unknown): string {
  return v == null ? "" : String(v);
}

/**
 * InboxEvent timestamps arrive as string | number | null. Facebook
 * listen timestamps are epoch MILLISECONDS; history timestamps can
 * be epoch seconds in some formatters. Heuristic: >= 1e11 is ms,
 * anything smaller that is a plausible epoch (>= 1e8) is seconds.
 */
function toIso(ts: string | number | null | undefined): string {
  if (ts === null || ts === undefined || ts === "") return new Date().toISOString();
  const n = typeof ts === "number" ? ts : Number(ts);
  if (!Number.isFinite(n) || n <= 0) {
    const d = new Date(String(ts));
    return Number.isNaN(d.getTime()) ? new Date().toISOString() : d.toISOString();
  }
  if (n >= 1e11) return new Date(n).toISOString();
  if (n >= 1e8) return new Date(n * 1000).toISOString();
  return new Date(n).toISOString();
}

function tool(name: string): ToolDef {
  const t = TOOLS.find((x) => x.name === name);
  if (!t) throw new Error(`internal: tool ${name} missing`);
  return t;
}

/**
 * Run one existing fb_* tool and translate a "not logged in"
 * failure into the marker #mapError recognises. Reusing the tool
 * layer keeps BBP actions byte-identical in behaviour to the MCP
 * tools (same validation, same library calls, same session).
 */
async function runTool(name: string, args: Record<string, unknown>): Promise<any> {
  return tool(name).run(args);
}

// ---------------------------------------------------------------------
// The BBP surface
// ---------------------------------------------------------------------

export class BbpSurface {
  instanceId: string;
  #seq = 0;
  #buffer: Envelope[] = [];
  /** BBP-only SSE subscribers (never any MCP/session state). */
  sseClients: Set<ServerResponse> = new Set();
  /** Serialises ingest so per-thread kind resolution cannot
   *  reorder envelopes. */
  #chain: Promise<void> = Promise.resolve();
  /** thread_id -> conversation kind, resolved once per thread via
   *  the session's own thread-info call and cached. */
  #kindCache = new Map<string, "direct" | "group">();

  constructor(instanceId: string) {
    this.instanceId = instanceId;
  }

  /** Wire the session taps (called once from startBbpServer / the
   *  server bootstrap). The ingest tap feeds ONLY this surface's
   *  ring buffer; the MCP inbox is a separate consumer of the same
   *  fan-out (see session.ts). */
  registerTaps(): void {
    setBbpTap((item, hints) => this.ingestInboxEvent(item, hints));
    setBbpStatusTap((state) => this.ingestStatus(state));
  }

  #loginAttempt: Promise<void> | null = null;
  #loginFailed = false;

  /**
   * Background login attempt, kicked once at BBP boot when a saved
   * appState exists. This reuses the existing lazy-login machinery
   * (ensureApi, with the existing login options — autoMarkRead /
   * autoMarkDelivery stay false, so connecting never marks the
   * owner's inbox read); it exists because the core supervisor
   * adopts this bridge only once hello reports login_state
   * "connected" (the P5 connected-login gate), and a purely lazy
   * hello could never get there before the first MCP tool call.
   * With NO appState it does nothing at all: events yield nothing
   * and actions fail cleanly with 5001 — no retry loop, no spam
   * (a failure is remembered, not retried, until an action or a
   * fresh boot tries again).
   */
  kickLogin(): void {
    if (this.#loginAttempt || selfUserId()) return;
    let exists = false;
    try {
      exists = fs.existsSync(appStatePath());
    } catch {
      exists = false;
    }
    if (!exists) return;
    this.#loginFailed = false;
    this.#loginAttempt = (async () => {
      try {
        await ensureApi();
      } catch {
        this.#loginFailed = true;
      } finally {
        this.#loginAttempt = null;
      }
    })();
  }

  /** Resolves when every queued ingest has been mapped + emitted.
   *  Tests (and graceful shutdown) use this; the live path is
   *  fire-and-forget through the tap. */
  whenIdle(): Promise<void> {
    return this.#chain;
  }

  // -- hello (§3.7: no account PII by construction) -------------------

  /**
   * Login state for hello, derived from the session singleton
   * WITHOUT hello itself forcing a login: a live session id means
   * connected; a saved appState with a boot login attempt in
   * flight (or not yet kicked) means starting; no appState — or a
   * remembered failed attempt — means logged_out.
   */
  loginState(): string {
    if (selfUserId()) return "connected";
    let exists = false;
    try {
      exists = fs.existsSync(appStatePath());
    } catch {
      exists = false;
    }
    if (!exists) return "logged_out";
    if (this.#loginAttempt) return "starting";
    if (this.#loginFailed) return "logged_out";
    return "starting";
  }

  hello(): Envelope {
    return {
      bridge_id: CHANNEL_ID,
      bridge_version: BRIDGE_VERSION,
      protocol_versions: [1],
      instance_id: this.instanceId,
      manifest_version: 1,
      login_state: this.loginState(),
      capabilities_hash: CAPABILITIES_HASH,
    };
  }

  // -- envelope factory + ring buffer ---------------------------------

  #envelope(
    kind: string,
    opts: {
      address?: Envelope;
      actor?: Envelope;
      message?: Envelope;
      data?: unknown;
      raw?: unknown;
    } = {},
  ): Envelope {
    this.#seq += 1;
    const env: Envelope = {
      protocol: "bbp",
      version: 1,
      type: "event",
      event_id: `${this.instanceId}:${this.#seq}`,
      ts: new Date().toISOString(),
      channel_id: CHANNEL_ID,
      account_id: ACCOUNT_ID,
      kind,
    };
    if (opts.address) env.address = opts.address;
    if (opts.actor) env.actor = opts.actor;
    if (opts.message) env.message = opts.message;
    if (opts.data !== undefined) env.data = opts.data;
    if (opts.raw !== undefined) env.raw = opts.raw;
    return env;
  }

  /** A meta.heartbeat envelope for the SSE stream. Heartbeats are
   *  SSE-only: minted on demand and never ring-buffered. */
  heartbeatEnvelope(): Envelope {
    return this.#envelope("meta.heartbeat");
  }

  #emit(env: Envelope): void {
    this.#buffer.push(env);
    if (this.#buffer.length > RING_CAP) {
      this.#buffer.splice(0, this.#buffer.length - RING_CAP);
    }
    const line = `data: ${JSON.stringify(env)}\n\n`;
    for (const res of this.sseClients) {
      try {
        res.write(line);
      } catch {
        this.sseClients.delete(res);
      }
    }
  }

  /**
   * Cursor drain (NON-destructive — same delivery semantics as the
   * Zalo surface): unknown/null cursor -> all buffered events; a
   * known cursor -> the events after it; an unknown STALE cursor
   * (already evicted) -> all buffered events (consumers dedupe by
   * event_id). Draining never mutates the buffer, so delivery is
   * exactly-once PER CURSOR by construction: a consumer that
   * advances its cursor to the last event_id it saw never sees
   * that event again, and no other consumer (MCP poll included)
   * can advance this cursor.
   */
  drain(after?: string | null): Envelope[] {
    return this.drainWithMeta(after).events;
  }

  /**
   * Drain with cursor-eviction signalling. `evicted` is true
   * exactly when a non-null cursor was supplied, is NOT in the
   * ring (it fell off the back under churn — or names a previous
   * instance), and the ring is non-empty: the consumer has missed
   * the events between its cursor and `first_event_id` and is
   * being re-offered the whole surviving buffer.
   *
   * The HTTP drain route surfaces this as the
   * `X-BBP-Cursor-Evicted: true` response header (plus
   * `X-BBP-Buffer-First` / `X-BBP-Buffer-Last`). It is a header,
   * NOT an in-band envelope, on purpose: the core's BridgeClient
   * advances its cursor to the event_id of EVERY envelope it
   * receives, so a synthetic in-band marker — whose id is by
   * construction absent from the ring — would itself look evicted
   * on the next poll and retrigger the signal (and a full
   * redelivery) on every cycle. A header is invisible to the
   * current client and readable by any future one.
   */
  drainWithMeta(after?: string | null): {
    events: Envelope[];
    evicted: boolean;
    first_event_id: string | null;
    last_event_id: string | null;
  } {
    const first = this.#buffer[0]?.event_id ?? null;
    const last = this.#buffer[this.#buffer.length - 1]?.event_id ?? null;
    if (after == null || after === "") {
      return { events: [...this.#buffer], evicted: false, first_event_id: first, last_event_id: last };
    }
    const idx = this.#buffer.findIndex((e) => e.event_id === after);
    if (idx === -1) {
      return {
        events: [...this.#buffer],
        evicted: this.#buffer.length > 0,
        first_event_id: first,
        last_event_id: last,
      };
    }
    return { events: this.#buffer.slice(idx + 1), evicted: false, first_event_id: first, last_event_id: last };
  }

  // -- address / actor builders ----------------------------------------

  #address(conversationId: string, kind: "direct" | "group"): Envelope {
    // thread_id is omitted (Rust: skip_serializing_if = None).
    return {
      channel_id: CHANNEL_ID,
      account_id: ACCOUNT_ID,
      conversation_id: conversationId,
      conversation_kind: kind,
    };
  }

  #actor(userId: string, displayName?: string): Envelope {
    const actor: Envelope = { platform_user_id: userId };
    if (displayName) actor.display_name = displayName;
    return actor;
  }

  /**
   * Resolve a thread's conversation kind. Facebook listen events
   * do not reliably carry a group flag, so — after the ingest
   * hints — the bridge asks its own session (getThreadInfo, the
   * fb_thread_info code path) once per thread and caches the
   * answer. Any failure (not logged in, unknown thread) degrades
   * to "direct" for that event WITHOUT caching, so a later event
   * can retry once a session exists.
   */
  async #resolveKind(
    threadId: string | undefined,
    hints?: BbpIngestHints,
  ): Promise<"direct" | "group"> {
    if (hints?.isGroup !== undefined) {
      const kind = hints.isGroup ? "group" : "direct";
      if (threadId) this.#kindCache.set(threadId, kind);
      return kind;
    }
    if (!threadId) return "direct";
    const cached = this.#kindCache.get(threadId);
    if (cached) return cached;
    try {
      const info: any = await runTool("fb_thread_info", { thread_id: threadId });
      const t = info && info.threads ? info.threads[threadId] : info;
      const kind = t && t.is_group ? "group" : "direct";
      this.#kindCache.set(threadId, kind);
      return kind;
    } catch {
      return "direct";
    }
  }

  // -- event ingestion --------------------------------------------------
  //
  // Session InboxEvent -> BBP taxonomy (model.rs §3.3):
  //   message          -> message.created (Text + attachment segs)
  //   message_reply    -> message.created (Reply seg first, reply_to)
  //   message_reaction -> reaction.added (reaction.removed when the
  //                       reaction string is empty = removal)
  //   message_unsend   -> message.deleted (the taxonomy's revoked/
  //                       unsent equivalent)
  //   event log:thread-name    -> conversation.renamed
  //   event log:subscribe      -> member.added
  //   event log:unsubscribe    -> member.left
  //   event (other log types)  -> skipped in v1 (no taxonomy peer)
  //   read_receipt     -> receipt.read
  //   typ              -> typing (data.active mirrors is_typing)
  // Own-account messages (sender == logged-in account) carry
  // data {self: true}, exactly like the Zalo/WhatsApp surfaces —
  // the core's self-echo gate keys on it.

  ingestInboxEvent(item: InboxEvent, hints?: BbpIngestHints): void {
    this.#chain = this.#chain
      .then(async () => {
        const env = await this.#mapEvent(item, hints);
        if (env) this.#emit(env);
      })
      .catch(() => {
        /* mapping failures drop one event, never the chain */
      });
  }

  #lastLoginState: string | null = null;

  /**
   * Login-state transitions only: a repeated notification of the
   * state the ring already ends with is dropped. Without this, an
   * auth-error flap (dropSession fires the tap on every failed
   * call) could flood the ring with duplicate login.state_changed
   * envelopes and evict real messages under exactly the churn the
   * ring cap is sized against.
   */
  ingestStatus(state: "connected" | "logged_out"): void {
    if (state === this.#lastLoginState) return;
    this.#lastLoginState = state;
    this.#emit(
      this.#envelope("login.state_changed", { data: { state } }),
    );
  }

  /** Emit a meta.error envelope (e.g. a failed action-side login). */
  emitError(message: string): void {
    this.#emit(
      this.#envelope("meta.error", { data: { message: message.slice(0, 300) } }),
    );
  }

  async #mapEvent(
    item: InboxEvent,
    hints?: BbpIngestHints,
  ): Promise<Envelope | null> {
    const threadId = item.thread_id ? String(item.thread_id) : undefined;
    const kind = await this.#resolveKind(threadId, hints);
    const address = threadId ? this.#address(threadId, kind) : undefined;
    const selfId = selfUserId();
    const isSelf = !!selfId && !!item.sender_id && String(item.sender_id) === selfId;
    const tsIso = toIso(item.timestamp);
    const raw = item as unknown as Record<string, unknown>;

    switch (item.type) {
      case "message":
      case "message_reply": {
        if (!threadId || !item.message_id) return null;
        const author = this.#actor(String(item.sender_id ?? ""));
        const segments: Seg[] = [];
        let replyTo: string | undefined;
        if (item.type === "message_reply" && item.message_reply?.message_id) {
          replyTo = String(item.message_reply.message_id);
          segments.push({
            type: "reply",
            message_id: replyTo,
            quote: item.message_reply.body
              ? [{ type: "text", text: item.message_reply.body }]
              : null,
          });
        }
        if (item.body) segments.push({ type: "text", text: item.body });
        // Mentions deliberately stay in raw (the mentions map is on
        // the raw item): appending Mention segments would change
        // the derived plain text away from the original body — the
        // same call the Zalo surface makes.
        for (const att of item.attachments ?? []) {
          const seg = this.#attachmentSegment(att);
          if (seg) segments.push(seg);
        }
        if (segments.length === 0) return null;
        const message: Envelope = {
          message_id: String(item.message_id),
          address: address ?? this.#address(threadId, "direct"),
          author,
          content: segments,
          ts: tsIso,
        };
        if (replyTo) message.reply_to = replyTo;
        message.raw = raw;
        return this.#envelope("message.created", {
          address,
          actor: author,
          message,
          data: isSelf ? { self: true } : undefined,
          raw,
        });
      }
      case "message_reaction": {
        if (!threadId || !item.message_id) return null;
        const reactor = item.user_id ?? item.sender_id;
        const actor = reactor ? this.#actor(String(reactor)) : undefined;
        const emoji = str(item.reaction ?? "");
        const message: Envelope = {
          message_id: String(item.message_id),
          address: address ?? this.#address(threadId, "direct"),
          author: { platform_user_id: "" },
          content: [],
          ts: tsIso,
        };
        return this.#envelope(emoji ? "reaction.added" : "reaction.removed", {
          address,
          actor,
          message,
          data: { emoji, message_id: String(item.message_id) },
          raw,
        });
      }
      case "message_unsend": {
        if (!threadId || !item.message_id) return null;
        const actor = item.sender_id
          ? this.#actor(String(item.sender_id))
          : undefined;
        const message: Envelope = {
          message_id: String(item.message_id),
          address: address ?? this.#address(threadId, "direct"),
          author: { platform_user_id: "" },
          content: [],
          ts: tsIso,
        };
        const data: Envelope = { message_id: String(item.message_id) };
        if (item.deletion_timestamp !== undefined) {
          data.deletion_timestamp = item.deletion_timestamp;
        }
        return this.#envelope("message.deleted", {
          address,
          actor,
          message,
          data,
          raw,
        });
      }
      case "event": {
        // Thread-log rows: only the kinds with a direct taxonomy
        // equivalent are mapped in v1; colour/icon/etc. rows are
        // skipped (they remain visible via the MCP inbox).
        const logType = str(item.log_message_type ?? "");
        let kindOut: string | null = null;
        if (logType === "log:thread-name") kindOut = "conversation.renamed";
        else if (logType === "log:subscribe") kindOut = "member.added";
        else if (logType === "log:unsubscribe") kindOut = "member.left";
        if (!kindOut || !threadId) return null;
        const data: Envelope = { event: logType };
        const logData = item.log_message_data as Record<string, any> | undefined;
        if (kindOut === "conversation.renamed") {
          const title =
            logData && typeof logData.name === "string" ? logData.name : "";
          if (title) data.title = title;
        }
        return this.#envelope(kindOut, {
          address: this.#address(threadId, "group"),
          actor: item.sender_id
            ? this.#actor(String(item.sender_id))
            : undefined,
          data,
          raw,
        });
      }
      case "read_receipt": {
        if (!threadId) return null;
        const reader = item.reader ?? item.sender_id;
        return this.#envelope("receipt.read", {
          address,
          actor: reader ? this.#actor(String(reader)) : undefined,
          // Facebook read receipts are per-thread, not per-message:
          // there is no message id list to report (unlike Zalo's
          // seen_messages), so data carries the reader instead.
          data: reader ? { reader_id: String(reader) } : {},
          raw,
        });
      }
      case "typ": {
        if (!threadId) return null;
        return this.#envelope("typing", {
          address,
          actor: item.sender_id
            ? this.#actor(String(item.sender_id))
            : undefined,
          data: { active: !!item.is_typing },
          raw,
        });
      }
      default:
        return null;
    }
  }

  #attachmentSegment(att: unknown): Seg | null {
    if (!att || typeof att !== "object") return null;
    const a = att as Record<string, any>;
    const type = str(a.type ?? "").toLowerCase();
    const url = str(a.url ?? a.largePreviewUrl ?? "");
    if (type.includes("photo") || type.includes("image")) {
      if (!url) return null;
      return { type: "image", media: { url }, caption: null };
    }
    if (type.includes("video")) {
      if (!url) return null;
      return {
        type: "video",
        media: { url },
        duration_ms: null,
        thumb: a.previewUrl ? { url: str(a.previewUrl) } : null,
      };
    }
    if (type.includes("audio") || type.includes("voice")) {
      if (!url) return null;
      return { type: "voice", media: { url }, duration_ms: null };
    }
    if (type.includes("sticker")) {
      const nativeId = a.ID ?? a.stickerID ?? a.stickerId ?? a.id;
      return {
        type: "sticker",
        media: url ? { url } : null,
        native_id: nativeId != null ? String(nativeId) : null,
        keyword: null,
      };
    }
    if (type.includes("share") || type.includes("link")) {
      if (!url) return null;
      return { type: "link", url, title: a.title ? str(a.title) : null, media: null };
    }
    if (type.includes("location")) {
      const lat = Number(a.latitude ?? a.lat);
      const lon = Number(a.longitude ?? a.lon ?? a.lng);
      if (!Number.isFinite(lat) || !Number.isFinite(lon)) return null;
      return { type: "location", lat, lon, label: null };
    }
    // "file" and every unknown kind with a URL degrade to File.
    if (!url) return null;
    const media: Envelope = { url };
    const name = a.filename ?? a.name;
    if (name) media.name = str(name);
    return { type: "file", media };
  }

  // -- actions (§3.4/§3.5) ----------------------------------------------
  //
  // Retcode bands (model.rs §3.5, same as Zalo/WhatsApp):
  //   0 ok · 1001 transport (missing action_id) · 2000 platform /
  //   generic failure · 3002 validation · 4001 unsupported ·
  //   5001 not_logged_in.

  #ok(echo: string, data: unknown): Envelope {
    return { status: "ok", retcode: 0, data, echo };
  }

  #failed(echo: string, retcode: number, message: string, extra?: Envelope): Envelope {
    return {
      status: "failed",
      retcode,
      data: { message, ...(extra ?? {}) },
      echo,
    };
  }

  #unsupported(echo: string): Envelope {
    // Rust ActionResponse::unsupported carries data: Null, which
    // serde skips — so no `data` key on the wire.
    return { status: "unsupported", retcode: 4001, echo };
  }

  #notLoggedIn(echo: string): Envelope {
    return this.#failed(echo, 5001, "not_logged_in");
  }

  /**
   * Handle one POST /bbp/v1/actions body. ALWAYS resolves to an
   * ActionResponse envelope (never throws): the server answers
   * HTTP 200 for every well-formed actions call. With no appState
   * (not logged in), messaging actions fail with the clean 5001
   * not_logged_in retcode — no crash loop, no error spam.
   */
  async handleAction(body: ActionBody): Promise<Envelope> {
    const echo =
      body && typeof body.action_id === "string" ? body.action_id : "";
    if (!echo) {
      return this.#failed("", 1001, "missing action_id");
    }
    try {
      return await this.#dispatch(echo, body);
    } catch (e) {
      return this.#mapError(echo, e);
    }
  }

  #mapError(echo: string, e: unknown): Envelope {
    const rawMsg = e instanceof Error ? e.message : String(e);
    if (/not logged in/i.test(rawMsg)) {
      return this.#notLoggedIn(echo);
    }
    // Error text is capped and must never contain credentials; the
    // bridge token is never part of action error messages.
    return this.#failed(echo, 2000, rawMsg.slice(0, 300));
  }

  /** Gate for actions that need the live session: resolves to a
   *  5001 envelope when ensureApi cannot produce an api. */
  async #needSession(echo: string): Promise<Envelope | null> {
    try {
      await ensureApi();
      // A successful session call proves the login is live again —
      // clear any latched boot-login failure so hello/status stop
      // reporting logged_out.
      this.#loginFailed = false;
      return null;
    } catch (e) {
      return this.#mapError(echo, e);
    }
  }

  async #dispatch(echo: string, body: ActionBody): Promise<Envelope> {
    const action = str(body.action ?? "");
    const params = (body.params ?? {}) as Record<string, any>;
    const address = (body.address ?? undefined) as Record<string, any> | undefined;
    const convId =
      address?.conversation_id != null ? String(address.conversation_id) : "";
    const needConv = (): Envelope | null =>
      convId ? null : this.#failed(echo, 3002, "address.conversation_id is required");

    switch (action) {
      case "message.send": {
        const bad = needConv();
        if (bad) return bad;
        const gate = await this.#needSession(echo);
        if (gate) return gate;
        return this.#sendMessage(echo, params, convId);
      }
      case "message.react":
      case "message.unreact": {
        const bad = needConv();
        if (bad) return bad;
        const messageId = str(params.message_id ?? "");
        if (!messageId) return this.#failed(echo, 3002, "message_id is required");
        // Facebook reactions are "any" (capabilities): no fixed-set
        // check like Zalo's. Unreact is a react with an empty
        // reaction — the fb_react tool's documented removal path,
        // so (unlike Zalo) it is honestly supported here.
        const emoji =
          action === "message.unreact" ? "" : str(params.emoji ?? "");
        if (action === "message.react" && typeof params.emoji !== "string") {
          return this.#failed(echo, 3002, "emoji is required");
        }
        const gate = await this.#needSession(echo);
        if (gate) return gate;
        await runTool("fb_react", { message_id: messageId, reaction: emoji });
        return this.#ok(echo, {});
      }
      case "message.delete": {
        const bad = needConv();
        if (bad) return bad;
        const messageId = str(params.message_id ?? "");
        if (!messageId) return this.#failed(echo, 3002, "message_id is required");
        const gate = await this.#needSession(echo);
        if (gate) return gate;
        // fb_unsend recalls for everyone (capabilities:
        // delete_for_everyone native) and falls back to
        // delete-for-self inside the tool when the build lacks a
        // true unsend; either way the removal the platform offers
        // has happened, so the envelope is ok.
        await runTool("fb_unsend", { message_id: messageId });
        return this.#ok(echo, {});
      }
      case "message.edit": {
        const messageId = str(params.message_id ?? "");
        if (!messageId) return this.#failed(echo, 3002, "message_id is required");
        const content: Seg[] = Array.isArray(params.content) ? params.content : [];
        const text = plainText(content);
        if (!text) return this.#failed(echo, 3002, "empty content");
        const gate = await this.#needSession(echo);
        if (gate) return gate;
        // fb_edit_message is fire-and-forget (capabilities: edit
        // degraded); its {sent, confirmed:false} result is passed
        // through verbatim so the core never over-claims.
        const r = await runTool("fb_edit_message", {
          message_id: messageId,
          text,
        });
        return this.#ok(echo, r ?? {});
      }
      case "typing.start":
      case "typing.stop": {
        const bad = needConv();
        if (bad) return bad;
        const gate = await this.#needSession(echo);
        if (gate) return gate;
        // sendTypingIndicator takes an explicit boolean, so (unlike
        // Zalo's one-shot event) typing.stop is genuinely supported.
        await runTool("fb_typing", {
          thread_id: convId,
          typing: action === "typing.start",
        });
        return this.#ok(echo, {});
      }
      case "conversation.get": {
        const bad = needConv();
        if (bad) return bad;
        const gate = await this.#needSession(echo);
        if (gate) return gate;
        const info: any = await runTool("fb_thread_info", { thread_id: convId });
        const t = info && info.threads ? info.threads[convId] : info;
        if (!t) return this.#failed(echo, 4004, "unknown conversation");
        const data: Envelope = {
          title: str(t.name ?? ""),
          kind: t.is_group ? "group" : "direct",
        };
        if (Array.isArray(t.participant_ids)) {
          data.member_count = t.participant_ids.length;
        }
        return this.#ok(echo, data);
      }
      case "conversation.members": {
        // Groups only (mirrors the Zalo/WhatsApp surfaces); a
        // direct conversation has no member list — unsupported.
        if (address?.conversation_kind !== "group") {
          return this.#unsupported(echo);
        }
        const bad = needConv();
        if (bad) return bad;
        const gate = await this.#needSession(echo);
        if (gate) return gate;
        const info: any = await runTool("fb_thread_info", { thread_id: convId });
        const t = info && info.threads ? info.threads[convId] : info;
        if (!t) return this.#failed(echo, 4004, "unknown conversation");
        const ids: string[] = Array.isArray(t.participant_ids)
          ? t.participant_ids.map(String)
          : [];
        // fb_thread_info exposes participant ids only; display
        // names would need one profile call per member, so members
        // are honestly id-only in v1.
        return this.#ok(echo, {
          members: ids.map((uid) => ({ platform_user_id: uid })),
        });
      }
      case "user.get": {
        const uid = str(params.platform_user_id ?? "");
        if (!uid) return this.#failed(echo, 3002, "platform_user_id is required");
        const gate = await this.#needSession(echo);
        if (gate) return gate;
        const prof: any = await runTool("fb_profile", { user_id: uid });
        const actor: Envelope = { platform_user_id: uid };
        if (prof?.name) actor.display_name = str(prof.name);
        if (prof?.thumb_src) actor.avatar_url = str(prof.thumb_src);
        return this.#ok(echo, actor);
      }
      case "history.list": {
        const bad = needConv();
        if (bad) return bad;
        const gate = await this.#needSession(echo);
        if (gate) return gate;
        const limitRaw =
          typeof params.limit === "number" && Number.isFinite(params.limit)
            ? Math.floor(params.limit)
            : 20;
        const limit = Math.min(50, Math.max(1, limitRaw));
        const rows: any[] = await runTool("fb_history", {
          thread_id: convId,
          limit,
        });
        const kind: "direct" | "group" =
          address?.conversation_kind === "group" ? "group" : "direct";
        const addr = this.#address(convId, kind);
        const messages: Envelope[] = [];
        for (const row of rows ?? []) {
          if (!row || (row.type !== "message" && row.type !== "message_reply")) {
            continue; // event rows have no ChannelMessage shape here
          }
          const author = this.#actor(str(row.sender_id ?? ""));
          const segments: Seg[] = [];
          let replyTo: string | undefined;
          if (row.type === "message_reply" && row.message_reply?.message_id) {
            replyTo = String(row.message_reply.message_id);
            segments.push({
              type: "reply",
              message_id: replyTo,
              quote: row.message_reply.body
                ? [{ type: "text", text: String(row.message_reply.body) }]
                : null,
            });
          }
          if (row.body) segments.push({ type: "text", text: String(row.body) });
          const message: Envelope = {
            message_id: str(row.message_id ?? ""),
            address: addr,
            author,
            content: segments,
            ts: toIso(row.timestamp ?? null),
          };
          if (replyTo) message.reply_to = replyTo;
          messages.push(message);
        }
        return this.#ok(echo, { messages });
      }
      case "account.status": {
        // Diagnostic action: answers ok even when logged out (the
        // Zalo surface's shape), with account identity ONLY here —
        // never in hello. Attempts the lazy login whenever a
        // session file exists so a live session reports connected —
        // INCLUDING after a failed boot-time login: the failed
        // state must not latch for the life of the process, or the
        // core's connect() (which polls this action) could never
        // recover a bridge whose session was repaired out-of-band
        // (fresh cookie import, transient network at boot) without
        // a restart. fb_status has the same attempt-per-call
        // semantics; one attempt per call, never a loop.
        let state = this.loginState();
        let account: Envelope | null = null;
        let fileExists = false;
        try {
          fileExists = fs.existsSync(appStatePath());
        } catch {
          fileExists = false;
        }
        if (state !== "logged_out" || fileExists) {
          try {
            const api = await ensureApi();
            this.#loginFailed = false;
            state = "connected";
            const uid = selfUserId() ?? str((api as any)?.userID ?? "");
            account = uid ? { platform_user_id: uid } : null;
          } catch {
            state = "logged_out";
            account = null;
            this.#loginFailed = true;
          }
        } else if (selfUserId()) {
          state = "connected";
          account = { platform_user_id: selfUserId() as string };
        }
        return this.#ok(echo, { login_state: state, account });
      }
      case "account.logout": {
        const gate = await this.#needSession(echo);
        if (gate) return gate;
        const r = await logoutSession();
        return this.#ok(echo, { server_confirmed: r.server_confirmed });
      }
      default:
        return this.#unsupported(echo);
    }
  }

  async #sendMessage(
    echo: string,
    params: Record<string, any>,
    convId: string,
  ): Promise<Envelope> {
    const content: Seg[] = Array.isArray(params.content) ? params.content : [];
    if (content.length === 0) {
      return this.#failed(echo, 3002, "empty content");
    }

    // Path-sourced media: image segments whose media is a local
    // path are sent via fb_send_image (which enforces the
    // DIAS_HOME confinement rule). Non-image path media has no
    // confined send path in this bridge, so it is refused with
    // 3002 rather than sent unchecked.
    const pathMedia: Array<{ kind: string; path: string }> = [];
    const rest: Seg[] = [];
    for (const seg of content) {
      if (
        (seg?.type === "image" || seg?.type === "file" ||
          seg?.type === "voice" || seg?.type === "video") &&
        seg.media &&
        typeof seg.media.path === "string"
      ) {
        pathMedia.push({ kind: seg.type, path: seg.media.path });
      } else {
        rest.push(seg);
      }
    }
    for (const pm of pathMedia) {
      if (pm.kind !== "image") {
        return this.#failed(
          echo,
          3002,
          `local ${pm.kind} media cannot be sent by this bridge (image paths only)`,
        );
      }
    }

    // Segment-derived send arguments for fb_send_message — the one
    // library call that covers text, mentions, quote-reply, sticker,
    // link share, big emoji and location together.
    const args: Record<string, unknown> = { thread_id: convId };
    const mentions: Array<{ tag: string; user_id: string }> = [];
    let replyTo: string | undefined;
    const bodySegs: Seg[] = [];
    for (const seg of rest) {
      switch (seg?.type) {
        case "reply":
          if (typeof seg.message_id === "string" && seg.message_id) {
            replyTo = seg.message_id;
          }
          break; // the quote itself is not re-sent as body text
        case "mention": {
          const tag = `@${seg.display_name ?? seg.user_id ?? ""}`;
          mentions.push({ tag, user_id: str(seg.user_id ?? "") });
          bodySegs.push(seg);
          break;
        }
        case "sticker":
          if (seg.native_id != null && seg.native_id !== "") {
            args.sticker_id = String(seg.native_id);
          }
          break;
        case "link":
          if (typeof seg.url === "string" && seg.url && args.url === undefined) {
            args.url = seg.url;
          }
          bodySegs.push(seg);
          break;
        case "location":
          if (
            typeof seg.lat === "number" &&
            typeof seg.lon === "number" &&
            args.location === undefined
          ) {
            args.location = { latitude: seg.lat, longitude: seg.lon };
          }
          break;
        default:
          bodySegs.push(seg);
          break;
      }
    }
    const text = plainText(bodySegs);

    // URL-sourced media alone (no text-bearing segment, no path
    // media, no sticker/link/location payload) cannot be sent: the
    // bridge does not fetch arbitrary URLs for BBP sends — the same
    // degrade rule as the Zalo surface. With real text present the
    // text (whose derived form includes the media placeholders) is
    // sent and the URL media is dropped, documented here.
    const hasUrlMedia = rest.some(
      (s) => s?.media && typeof s.media.url === "string",
    );
    const hasPayload =
      !!text ||
      pathMedia.length > 0 ||
      args.sticker_id !== undefined ||
      args.url !== undefined ||
      args.location !== undefined;
    if (hasUrlMedia && !hasPayload) {
      return this.#failed(
        echo,
        3002,
        "url media cannot be sent without text or a local path",
      );
    }
    if (!hasPayload) {
      return this.#failed(echo, 3002, "empty content");
    }

    let messageId: string | null = null;
    if (text || args.sticker_id !== undefined || args.url !== undefined || args.location !== undefined) {
      if (text) {
        args.text = text;
        if (mentions.length) args.mentions = mentions;
        if (replyTo) args.reply_to = replyTo;
        const r = await runTool("fb_send_message", args);
        if (r && r.message_id != null) messageId = String(r.message_id);
      } else {
        // Payload-only send (sticker / link / location with no body
        // text): fb_send_message requires a text argument, so this
        // goes through the session api directly — the exact library
        // call fb_send_message itself makes, with the same runtime
        // props (sticker, url, location, reply-to).
        const api = await ensureApi();
        const msg: FbOutgoingMessage = {};
        if (args.sticker_id !== undefined) msg.sticker = String(args.sticker_id);
        if (args.url !== undefined) msg.url = String(args.url);
        if (args.location !== undefined) {
          msg.location = args.location as { latitude: number; longitude: number };
        }
        const info = await callApi(api.sendMessage(msg, convId, replyTo));
        if (info && info.messageID != null) messageId = String(info.messageID);
      }
    }
    for (const pm of pathMedia) {
      const r = await runTool("fb_send_image", {
        thread_id: convId,
        file_path: pm.path,
        text,
      });
      if (r && r.message_id != null) messageId = String(r.message_id);
    }
    return this.#ok(echo, { message_id: messageId });
  }
}

// ---------------------------------------------------------------------
// HTTP listener (mirrors the WhatsApp bridge's server routing for
// the BBP routes: Host guard on every request, token checked BEFORE
// routing on every route except hello — an unknown path without a
// token gets 401, not 404, so route existence is not leaked).
// ---------------------------------------------------------------------

export interface BbpServerHandle {
  server: http.Server;
  port: number;
  instanceId: string;
  bridgeToken: string;
  bbp: BbpSurface;
  endpointPath: string;
  close: () => Promise<void>;
}

function json(res: ServerResponse, obj: unknown, code = 200): void {
  const body = JSON.stringify(obj);
  res.writeHead(code, {
    "Content-Type": "application/json",
    "Content-Length": Buffer.byteLength(body),
  });
  res.end(body);
}

function errJson(res: ServerResponse, msg: string, code: number): void {
  json(res, { error: msg }, code);
}

async function readJsonBody(req: http.IncomingMessage): Promise<ActionBody> {
  const chunks: Buffer[] = [];
  let total = 0;
  for await (const chunk of req) {
    const buf = chunk as Buffer;
    total += buf.length;
    if (total > MAX_BODY_BYTES) {
      throw Object.assign(new Error("request body too large"), { status: 413 });
    }
    chunks.push(buf);
  }
  if (total === 0) throw Object.assign(new Error("invalid JSON body"), { status: 400 });
  try {
    const parsed: unknown = JSON.parse(Buffer.concat(chunks).toString("utf8"));
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      throw Object.assign(new Error("invalid JSON body"), { status: 400 });
    }
    return parsed as ActionBody;
  } catch (e) {
    if (e && typeof e === "object" && "status" in e) throw e;
    throw Object.assign(new Error("invalid JSON body"), { status: 400 });
  }
}

/** Write a JSON file atomically with mode 0600 (0600 also enforced
 *  after rename, like the other bridges' saveJson0600). */
function saveJson0600(file: string, obj: unknown): void {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const tmp = `${file}.tmp-${process.pid}`;
  fs.writeFileSync(tmp, JSON.stringify(obj, null, 2), { mode: 0o600 });
  fs.renameSync(tmp, file);
  try {
    fs.chmodSync(file, 0o600);
  } catch {
    /* best effort on filesystems without POSIX modes */
  }
}

/**
 * Start the BBP HTTP listener on 127.0.0.1 and wire the session
 * taps. Called once from the MCP server bootstrap (server.ts) in
 * the SAME process — and directly by tests with an ephemeral port.
 * Generates the per-boot instance id + bridge token, and announces
 * them in bbp-endpoint.json (0600) beside the bridge's other state
 * files. Following the Zalo/WhatsApp reference implementations,
 * the endpoint file is NOT deleted on shutdown (the core
 * supervisor treats a stale file as a failed hello/instance
 * mismatch, never as a live bridge).
 */
export async function startBbpServer(
  overrides: { port?: number } = {},
): Promise<BbpServerHandle> {
  const instanceId = crypto.randomBytes(16).toString("hex");
  const bridgeToken = crypto.randomBytes(32).toString("hex");
  const bbp = new BbpSurface(instanceId);
  bbp.registerTaps();

  const tokenOk = (req: http.IncomingMessage): boolean => {
    const token = req.headers["x-bridge-token"] || "";
    const expected = Buffer.from(bridgeToken);
    const got = Buffer.from(String(token));
    return got.length === expected.length && crypto.timingSafeEqual(got, expected);
  };

  const server = http.createServer(async (req, res) => {
    try {
      const url = new URL(req.url ?? "/", "http://127.0.0.1");
      const pathname = url.pathname;
      const addr = server.address();
      const actualPort =
        addr && typeof addr === "object" ? addr.port : overrides.port ?? bbpPort();

      // Host check on every request (anti DNS-rebinding).
      const host = (req.headers.host || "").trim().toLowerCase();
      if (host !== `127.0.0.1:${actualPort}` && host !== `localhost:${actualPort}`) {
        errJson(res, "forbidden: unexpected Host header", 403);
        return;
      }

      // Token BEFORE routing (fail-closed), hello exempt — the
      // WhatsApp bridge's gate: unknown /bbp/v1/* paths without a
      // token get 401, not 404.
      const isExempt = pathname === "/bbp/v1/hello";
      if (!isExempt && !tokenOk(req)) {
        errJson(res, "unauthorized: missing or invalid X-Bridge-Token", 401);
        return;
      }

      if (req.method === "GET") {
        if (pathname === "/bbp/v1/hello") {
          json(res, bbp.hello());
          return;
        }
        if (pathname === "/bbp/v1/events") {
          res.writeHead(200, {
            "Content-Type": "text/event-stream",
            "Cache-Control": "no-cache",
            Connection: "keep-alive",
          });
          for (const env of bbp.drain()) {
            res.write(`data: ${JSON.stringify(env)}\n\n`);
          }
          bbp.sseClients.add(res);
          const hb = setInterval(() => {
            try {
              res.write(`data: ${JSON.stringify(bbp.heartbeatEnvelope())}\n\n`);
            } catch {
              clearInterval(hb);
            }
          }, 15_000);
          req.on("close", () => {
            clearInterval(hb);
            bbp.sseClients.delete(res);
          });
          return;
        }
        if (pathname === "/bbp/v1/events/drain") {
          const drained = bbp.drainWithMeta(url.searchParams.get("after"));
          if (drained.evicted) {
            // Cursor-evicted signal (see drainWithMeta): the
            // caller's cursor fell off the ring; this response is
            // a resync from the oldest surviving envelope.
            res.setHeader("X-BBP-Cursor-Evicted", "true");
            if (drained.first_event_id) {
              res.setHeader("X-BBP-Buffer-First", drained.first_event_id);
            }
            if (drained.last_event_id) {
              res.setHeader("X-BBP-Buffer-Last", drained.last_event_id);
            }
          }
          json(res, drained.events);
          return;
        }
        errJson(res, "not found", 404);
        return;
      }

      if (req.method === "POST") {
        const ctype = ((req.headers["content-type"] || "").split(";")[0] ?? "")
          .trim()
          .toLowerCase();
        if (ctype !== "application/json") {
          errJson(res, "unsupported media type: Content-Type must be application/json", 415);
          return;
        }
        if (pathname === "/bbp/v1/actions") {
          const body = await readJsonBody(req);
          // handleAction always resolves to a response envelope;
          // every well-formed actions call answers HTTP 200.
          json(res, await bbp.handleAction(body), 200);
          return;
        }
        errJson(res, "not found", 404);
        return;
      }

      errJson(res, "method not allowed", 405);
    } catch (e) {
      const status =
        e && typeof e === "object" && "status" in e
          ? Number((e as { status: unknown }).status)
          : 500;
      if (status === 413 || status === 400) {
        errJson(res, e instanceof Error ? e.message : "bad request", status);
      } else {
        console.error(
          "fb-personal: BBP request failed",
          String(e instanceof Error ? e.message : e).slice(0, 200),
        );
        if (!res.headersSent) errJson(res, "internal error", 500);
      }
    }
  });

  const listenPort = overrides.port ?? bbpPort();
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(listenPort, "127.0.0.1", resolve);
  });
  const addr = server.address();
  const actualPort = addr && typeof addr === "object" ? addr.port : listenPort;

  // BBP endpoint file (§9.2 mechanism 2): port + instance + token,
  // 0600, next to appstate.json / inbox.json. A failure here is
  // logged (stderr only), never fatal to the MCP server.
  const endpointPath = bbpEndpointPath();
  try {
    saveJson0600(endpointPath, {
      port: actualPort,
      instance_id: instanceId,
      token: bridgeToken,
    });
  } catch (e) {
    console.error(
      "fb-personal: could not write bbp endpoint file:",
      String(e instanceof Error ? e.message : e).slice(0, 200),
    );
  }
  console.error(`fb-personal: BBP v1 listening on http://127.0.0.1:${actualPort}`);

  // Establish the session in the background when a saved appState
  // exists, so hello can report "connected" for the supervisor's
  // adoption gate (see BbpSurface.kickLogin). No appState -> no-op.
  bbp.kickLogin();

  return {
    server,
    port: actualPort,
    instanceId,
    bridgeToken,
    bbp,
    endpointPath,
    close: () =>
      new Promise<void>((resolve) => {
        for (const res of bbp.sseClients) {
          try {
            res.end();
          } catch {
            /* already gone */
          }
        }
        bbp.sseClients.clear();
        server.close(() => resolve());
      }),
  };
}
