// Session lifecycle: lazy login from the saved appState, the MQTT
// listener, and the inbound-event inbox the poll tool drains.
//
// The inbox is no longer message-only and no longer memory-only
// (Wave 2-F): every listen event type the library emits — messages,
// replies, reactions, unsends, thread log events, read receipts,
// typing notifications — is normalised into one InboxEvent shape
// discriminated by `type`, and the queue is persisted to
// facebook_personal/inbox.json (atomic write, mode 0600) so a bridge
// restart does not silently drop everything received so far.

import * as fs from "fs";
import * as path from "path";
import { appStatePath, inboxPath, loginOptions, proxyFromEnv } from "./config";
import { appStateOf, currentUserID, fbLogin } from "./lib";
import type {
  FbApi,
  FbListenEmitter,
  FbListenEvent,
} from "./types/ws3-fca-augment";

export { currentUserID };

export const INBOX_CAP = 200;

/** Per-call ceiling for every library call a tool makes. */
export const TOOL_CALL_TIMEOUT_MS = 30_000;

export interface InboxEvent {
  type: string;
  thread_id: string | undefined;
  sender_id: string | undefined;
  body: string;
  message_id: string | undefined;
  timestamp: string | number | null;
  /**
   * The library's formatted attachment payloads, kept whole (the
   * pre-Wave-2 bridge reduced them to {type,url} and lost sticker
   * ids, dimensions, playable URLs…) after a JSON-safe clone that
   * strips buffers, functions and circular references.
   */
  attachments: unknown[];
  mentions?: Record<string, string>;
  message_reply?: {
    message_id: string | undefined;
    sender_id: string | undefined;
    body: string;
  };
  // message_reaction
  reaction?: string;
  user_id?: string;
  // message_unsend
  deletion_timestamp?: string | number;
  // event (thread log)
  log_message_type?: string;
  log_message_body?: string;
  log_message_data?: unknown;
  // read_receipt
  reader?: string;
  // typ
  is_typing?: boolean;
}

/** Backwards-compatible alias for the Wave 1 name. */
export type InboxMessage = InboxEvent;

/** Shorten a text field for quoted/original-message summaries. */
export function trimText(s: string | undefined, max = 300): string {
  if (!s) return "";
  return s.length > max ? s.slice(0, max) + "…" : s;
}

/**
 * Deep-clone a value keeping only JSON-safe plain data: buffers,
 * functions, symbols and circular references are dropped, nesting is
 * capped. Library payloads (attachments, log data) go through this
 * before entering the inbox so the persisted file can never contain
 * something JSON.stringify would choke on or loop over.
 */
export function safeDataClone(value: unknown, depth = 0, seen?: Set<object>): unknown {
  if (value === null || value === undefined) return value;
  const t = typeof value;
  if (t === "string" || t === "number" || t === "boolean") return value;
  if (t !== "object") return undefined;
  if (Buffer.isBuffer(value)) return undefined;
  if (value instanceof Date) return value.toISOString();
  if (depth >= 6) return undefined;
  const tracker = seen ?? new Set<object>();
  if (tracker.has(value as object)) return "[circular]";
  tracker.add(value as object);
  try {
    if (Array.isArray(value)) {
      const out: unknown[] = [];
      for (const item of value.slice(0, 50)) {
        const cloned = safeDataClone(item, depth + 1, tracker);
        out.push(cloned === undefined ? null : cloned);
      }
      return out;
    }
    const out: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(value as Record<string, unknown>).slice(0, 60)) {
      const cloned = safeDataClone(v, depth + 1, tracker);
      if (cloned !== undefined) out[k] = cloned;
    }
    return out;
  } finally {
    tracker.delete(value as object);
  }
}

/** Library errors arrive as Error objects, {error} objects, or strings. */
export function describeError(e: unknown): string {
  if (e instanceof Error) return e.message;
  if (e && typeof e === "object" && "error" in e) {
    return String((e as { error: unknown }).error);
  }
  return String(e);
}

/**
 * Error texts that mean the SESSION is dead, as opposed to the call
 * failing: parseAndCheckLogin produces exactly "Not logged in." (and
 * flips ctx.loggedIn), and Meta's checkpoint flow surfaces
 * "checkpoint" wording through the login helpers.
 */
const AUTH_ERROR_RE =
  /not logged in|checkpoint|session (expired|invalid|terminated)/i;

function isAuthError(e: unknown): boolean {
  return AUTH_ERROR_RE.test(describeError(e));
}

/**
 * Await one library call with a hard timeout. ws3-fca 3.5.2's core
 * APIs are Promise-only; the pre-TS bridge promisified them through
 * a callback that never fires, so calls hung until the MCP client
 * gave up. Tools now await the promise directly, bounded by this.
 *
 * Side effect: when the call fails with an auth/session error the
 * cached login is dropped, so the NEXT tool call re-logins from the
 * appState file (which may have been refreshed meanwhile) instead of
 * every later call failing against the same dead session object.
 * (The Wave 1 cache fix only reset when the LOGIN itself failed.)
 */
export async function callApi<T>(p: Promise<T>): Promise<T> {
  let timer: NodeJS.Timeout | undefined;
  try {
    return await Promise.race([
      p,
      new Promise<never>((_resolve, reject) => {
        timer = setTimeout(
          () =>
            reject(
              new Error(
                `facebook call timed out after ${TOOL_CALL_TIMEOUT_MS}ms`
              )
            ),
          TOOL_CALL_TIMEOUT_MS
        );
      }),
    ]);
  } catch (e) {
    if (isAuthError(e)) dropSession();
    throw new Error(describeError(e).slice(0, 300));
  } finally {
    if (timer) clearTimeout(timer);
  }
}

let apiPromise: Promise<FbApi> | null = null;
let listener: FbListenEmitter | null = null;
let lastEventAt: number | null = null;
// Cached logged-in user id, refreshed on every successful login
// (ensureApi) and on the test seam. Lets synchronous consumers —
// the BBP surface's self-message marking — know the account id
// without forcing a login attempt.
let selfIdCache: string | null = null;

/** The logged-in account's user id when a session is live, else null. */
export function selfUserId(): string | null {
  return selfIdCache;
}

// ----- BBP v1 fan-out (additive, P5) --------------------------------------
//
// The BBP surface (src/bbp.ts) keeps its OWN ring buffer + cursor.
// It is fed from the same ingest point as the MCP inbox via this
// tap: every event ingestEvent queues is ALSO handed to the tap,
// synchronously, with best-effort group hints derived from the raw
// listen event. The tap never touches the inbox array, and the
// inbox drain never touches BBP state — the two consumers are
// fully independent (a dedicated test pins this).

export interface BbpIngestHints {
  /** Best-effort group flag from the raw event, when derivable. */
  isGroup?: boolean;
}

type BbpTap = (item: InboxEvent, hints: BbpIngestHints) => void;
let bbpTap: BbpTap | null = null;

/** Register (or clear, with null) the BBP ingest tap. */
export function setBbpTap(tap: BbpTap | null): void {
  bbpTap = tap;
}

type BbpStatusTap = (state: "connected" | "logged_out") => void;
let bbpStatusTap: BbpStatusTap | null = null;

/** Register (or clear, with null) the BBP login-state tap. */
export function setBbpStatusTap(tap: BbpStatusTap | null): void {
  bbpStatusTap = tap;
}

function notifyBbpStatus(state: "connected" | "logged_out"): void {
  if (!bbpStatusTap) return;
  try {
    bbpStatusTap(state);
  } catch {
    /* a BBP consumer must never break the session */
  }
}
let inbox: InboxEvent[] = [];
let inboxLoaded = false;
let persistTimer: NodeJS.Timeout | null = null;
// Dedupe window for inbound message ids: after an MQTT reconnect the
// library replays recent deltas, and without this the same message
// would be delivered to bots twice.
const seenIds: string[] = [];
const seenSet = new Set<string>();
const SEEN_CAP = 1000;

function rememberSeen(id: string): void {
  seenSet.add(id);
  seenIds.push(id);
  if (seenIds.length > SEEN_CAP) {
    const drop = seenIds.splice(0, seenIds.length - SEEN_CAP);
    for (const d of drop) seenSet.delete(d);
  }
}

// ----- inbox persistence -------------------------------------------------

function writeFileAtomic(file: string, contents: string): void {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const tmp = `${file}.tmp-${process.pid}`;
  fs.writeFileSync(tmp, contents, { mode: 0o600 });
  fs.renameSync(tmp, file);
}

/** Load the persisted inbox once, on first use. Never throws. */
function loadInbox(): void {
  if (inboxLoaded) return;
  inboxLoaded = true;
  try {
    const file = inboxPath();
    if (!fs.existsSync(file)) return;
    const parsed: unknown = JSON.parse(fs.readFileSync(file, "utf8"));
    if (!Array.isArray(parsed)) return;
    const items = parsed.filter(
      (x): x is InboxEvent =>
        !!x && typeof x === "object" && typeof (x as InboxEvent).type === "string"
    );
    inbox = items.slice(items.length - INBOX_CAP);
    // Seed the dedupe window with what survived the restart, so an
    // MQTT replay of the same deltas does not deliver them twice.
    for (const item of inbox) {
      if (
        (item.type === "message" || item.type === "message_reply") &&
        item.message_id &&
        !seenSet.has(item.message_id)
      ) {
        rememberSeen(item.message_id);
      }
    }
  } catch {
    /* a corrupt inbox file must not take the bridge down */
  }
}

function persistInboxNow(): void {
  if (persistTimer) {
    clearTimeout(persistTimer);
    persistTimer = null;
  }
  try {
    writeFileAtomic(inboxPath(), JSON.stringify(inbox));
  } catch {
    /* persistence is best-effort; the in-memory queue still works */
  }
}

/** Debounced persist for the ingest hot path. */
function schedulePersist(): void {
  if (persistTimer) return;
  persistTimer = setTimeout(() => {
    persistTimer = null;
    persistInboxNow();
  }, 100);
  if (typeof persistTimer.unref === "function") persistTimer.unref();
}

// ----- listen-event ingestion ---------------------------------------------

function asId(v: unknown): string | undefined {
  return v === undefined || v === null || v === "" ? undefined : String(v);
}

function pushInbox(item: InboxEvent): void {
  inbox.push(item);
  if (inbox.length > INBOX_CAP) inbox = inbox.slice(inbox.length - INBOX_CAP);
  lastEventAt = Date.now();
  schedulePersist();
}

/**
 * Queue one normalised event: the MCP inbox push PLUS the BBP tap
 * fan-out (same event, independent consumer). The tap runs after
 * the inbox push and is fully guarded — a throwing BBP consumer
 * can never lose or corrupt the MCP delivery.
 */
function queue(item: InboxEvent, hints: BbpIngestHints): InboxEvent {
  pushInbox(item);
  if (bbpTap) {
    try {
      bbpTap(item, hints);
    } catch {
      /* BBP is additive: its failures never affect the inbox */
    }
  }
  return item;
}

/**
 * Normalise one raw listen event into the inbox. Returns the item
 * queued, or null when the event type is not one the bridge tracks
 * (or a replayed message was deduped). Exported so tests can drive
 * the exact code path the MQTT listener uses.
 */
export function ingestEvent(event: FbListenEvent): InboxEvent | null {
  loadInbox();
  const type = event.type || "";
  // BBP group hints (not stored on the inbox item — the MCP poll
  // output shape is unchanged): a listen event carrying more than
  // two participants is a group thread, and thread-log ("event")
  // rows only occur in group threads.
  const hints: BbpIngestHints = {};
  if (Array.isArray(event.participantIDs)) {
    hints.isGroup = event.participantIDs.length > 2;
  }
  if (type === "event") hints.isGroup = true;
  const base = {
    thread_id: asId(event.threadID),
    sender_id: asId(event.senderID),
    body: "",
    message_id: asId(event.messageID),
    timestamp: event.timestamp ?? null,
    attachments: [] as unknown[],
  };
  switch (type) {
    case "message":
    case "message_reply": {
      if (event.messageID) {
        if (seenSet.has(event.messageID)) return null;
        rememberSeen(event.messageID);
      }
      const item: InboxEvent = {
        ...base,
        type,
        body: event.body || "",
        attachments: (safeDataClone(event.attachments || []) as unknown[]) || [],
      };
      if (event.mentions && Object.keys(event.mentions).length) {
        item.mentions = { ...event.mentions };
      }
      if (event.messageReply) {
        item.message_reply = {
          message_id: asId(event.messageReply.messageID),
          sender_id: asId(event.messageReply.senderID),
          body: trimText(event.messageReply.body),
        };
      }
      return queue(item, hints);
    }
    case "message_reaction": {
      const item: InboxEvent = {
        ...base,
        type,
        reaction: event.reaction,
        user_id: asId(event.userID),
      };
      return queue(item, hints);
    }
    case "message_unsend": {
      const item: InboxEvent = {
        ...base,
        type,
        deletion_timestamp: event.deletionTimestamp,
      };
      return queue(item, hints);
    }
    case "event": {
      const item: InboxEvent = {
        ...base,
        type,
        sender_id: asId(event.author) ?? base.sender_id,
        log_message_type: event.logMessageType,
        log_message_body: event.logMessageBody
          ? trimText(event.logMessageBody)
          : undefined,
        log_message_data: safeDataClone(event.logMessageData),
      };
      return queue(item, hints);
    }
    case "read_receipt": {
      const reader = asId(event.reader);
      const item: InboxEvent = {
        ...base,
        type,
        sender_id: reader,
        reader,
        timestamp: event.time ?? null,
      };
      return queue(item, hints);
    }
    case "typ": {
      const item: InboxEvent = {
        ...base,
        type,
        sender_id: asId(event.from) ?? base.sender_id,
        timestamp: null,
        is_typing: !!event.isTyping,
      };
      return queue(item, hints);
    }
    default:
      return null;
  }
}

function startListening(api: FbApi): void {
  try {
    listener = api.listenMqtt((err, event) => {
      if (err) {
        console.error("fb-personal: listen error", String(err).slice(0, 200));
        return;
      }
      if (event) ingestEvent(event);
    });
  } catch (e) {
    console.error("fb-personal: listenMqtt failed", String(e).slice(0, 200));
  }
}

/** Stop the MQTT listener (called when the MCP transport closes). */
export function stopListening(): void {
  if (listener) {
    try {
      listener.stop();
    } catch {
      /* already stopped */
    }
    listener = null;
  }
}

/** Forget the cached login + listener (files on disk untouched). */
function dropSession(): void {
  stopListening();
  apiPromise = null;
  selfIdCache = null;
  notifyBbpStatus("logged_out");
}

export interface SessionLiveness {
  listening: boolean;
  mqtt_connected: boolean;
  last_event_at: number | null;
}

/**
 * Liveness for fb_status. mqtt_connected comes primarily from the
 * library's own session ctx: loginHelper assigns `api.ctx = ctx`
 * and listenMqtt stores the mqtt.js client at `ctx.mqttClient`,
 * whose `connected` flag is the ground truth. When a build does not
 * expose the client, this falls back to the emitter state — the
 * bridge holding a listener means listenMqtt started and has not
 * been stopped, the best signal available in that case.
 */
export function sessionLiveness(api: FbApi | null): SessionLiveness {
  let mqttConnected = false;
  const client = api && api.ctx ? api.ctx.mqttClient : undefined;
  if (client && typeof client.connected === "boolean") {
    mqttConnected = client.connected;
  } else {
    mqttConnected = listener !== null;
  }
  return {
    listening: listener !== null,
    mqtt_connected: mqttConnected,
    last_event_at: lastEventAt,
  };
}

/**
 * Test seam: substitute the api object ensureApi() hands out (a
 * fake FbApi), or clear the substitution with null. Production code
 * never calls this.
 */
export function setApiForTest(api: FbApi | null): void {
  apiPromise = api ? Promise.resolve(api) : null;
  if (api) {
    try {
      selfIdCache = currentUserID(api);
    } catch {
      selfIdCache = null;
    }
  } else {
    selfIdCache = null;
  }
}

/**
 * Full local teardown used by fb_logout: end the session
 * server-side, then wipe every local trace (cached login, listener,
 * inbox, appState + inbox files). The local wipe happens even when
 * the server-side logout fails — leaving a half-dead session behind
 * would be worse — and `server_confirmed` reports which happened.
 */
export async function logoutSession(): Promise<{ server_confirmed: boolean }> {
  let api: FbApi | null = null;
  try {
    api = await ensureApi();
  } catch {
    api = null;
  }
  let serverConfirmed = false;
  if (api && typeof api.logout === "function") {
    try {
      await callApi(api.logout());
      serverConfirmed = true;
    } catch {
      /* the local wipe below still proceeds */
    }
  }
  stopListening();
  apiPromise = null;
  selfIdCache = null;
  notifyBbpStatus("logged_out");
  inbox = [];
  inboxLoaded = true;
  seenIds.length = 0;
  seenSet.clear();
  lastEventAt = null;
  if (persistTimer) {
    clearTimeout(persistTimer);
    persistTimer = null;
  }
  for (const file of [appStatePath(), inboxPath()]) {
    try {
      fs.rmSync(file, { force: true });
    } catch {
      /* already gone */
    }
  }
  return { server_confirmed: serverConfirmed };
}

export function ensureApi(): Promise<FbApi> {
  if (apiPromise) return apiPromise;
  const p = (async (): Promise<FbApi> => {
    const file = appStatePath();
    if (!fs.existsSync(file)) {
      throw new Error(
        `not logged in: no session at ${file} — run the Facebook Personal login first (channels/facebook-personal: import-cookies or login-browser)`
      );
    }
    let appState: unknown;
    try {
      appState = JSON.parse(fs.readFileSync(file, "utf8"));
    } catch (e) {
      throw new Error(`session file unreadable: ${describeError(e)}`);
    }
    const api = await new Promise<FbApi>((resolve, reject) => {
      fbLogin({ appState }, loginOptions(), (err, loggedIn) => {
        if (err) {
          reject(
            new Error(
              `facebook session rejected: ${describeError(err).slice(0, 200)}`
            )
          );
          return;
        }
        resolve(loggedIn);
      });
    });
    const proxy = proxyFromEnv();
    if (proxy) {
      try {
        api.setOptions({ proxy });
      } catch {
        /* older builds lack setOptions proxy — login proxy already applied */
      }
    }
    startListening(api);
    try {
      selfIdCache = currentUserID(api);
    } catch {
      selfIdCache = null;
    }
    notifyBbpStatus("connected");
    // Persist the library-normalised appState back to disk: Meta
    // rotates session cookies, and the pre-Wave-2 bridge kept using
    // the originally imported set until it died — the rotated set
    // the library holds in memory was lost on every restart.
    try {
      const fresh = appStateOf(api, appState);
      if (Array.isArray(fresh) && fresh.length) {
        writeFileAtomic(file, JSON.stringify(fresh));
      }
    } catch {
      /* best-effort: a failed persist must not fail the login */
    }
    return api;
  })();
  apiPromise = p;
  // THE cache fix: the pre-TS bridge only reset its cached promise
  // inside the login-error callback, so a missing or corrupt session
  // file rejected once and the bridge stayed broken forever — even
  // after the user logged in — until the process restarted. Any
  // rejection now clears the cache so the next call retries fresh.
  p.catch(() => {
    if (apiPromise === p) apiPromise = null;
  });
  return p;
}

export function drainInbox(
  limit: number
): { messages: InboxEvent[]; remaining: number } {
  loadInbox();
  const out = inbox.slice(0, limit);
  inbox = inbox.slice(limit);
  // Draining mutates the persisted queue — flush synchronously so a
  // crash right after a poll cannot redeliver what was just drained.
  if (out.length) persistInboxNow();
  return { messages: out, remaining: inbox.length };
}
