/// <reference types="vite/client" />
/**
 * Thin HTTP client for the Dias gateway API (`braining/core (Rust)`, see API_CONTRACT.md).
 * No retries, no caching — failures surface honestly.
 * Every response is validated at runtime (unknown + narrowing); wrong shapes throw.
 * Failure taxonomy: transport failures (network errors, timeouts — the
 * backend never answered) throw `BackendUnreachableError`; non-2xx HTTP
 * responses (the backend DID answer) throw `ApiHttpError` carrying the
 * status, the server's message and its machine-readable code when one
 * is present. Components should detect them with
 * `isBackendUnreachableError()` / `isApiHttpError()` and render a
 * fallback instead of crashing.
 */
import type {
  Bot, BotDraft, BotMarketplaceInfo, BotPackageDetail, BotPackageExport, BotTemplate, ChannelCapabilities, ChannelSegmentSupport, ChannelState, ChannelStatus,
  ChatReply, ChatRequest, ChatStatus, Health,
  MarketplaceUpdatePreview, MarketplaceUpdateResult,
  McpApprovalDiff, McpApprovalInfo, McpCatalog, McpCatalogEntry, McpImportPreview, McpServerConfig,
  McpServerStatus, McpServerTool, ReactionSupport, SegmentKind, Session, SupportLevel,
  SshDiagReport, SshHost, SshHostDraft, SshImportReport,
} from './types';
import { parseSessionPlanResponse } from './planState';

export const API_BASE: string = import.meta.env.VITE_API_BASE ?? 'http://localhost:18080';

/**
 * The per-install API token. Since the auth-tighten change
 * (2026-11-04) the core's gate is GLOBAL: every owner route requires
 * a valid token regardless of Origin (a bot turn's `shell_run` can
 * forge an Origin with a plain curl, so the old trusted-Origin
 * bypass let it rewrite provider keys, approvals, admission config
 * and every other owner surface). Only health/version probes,
 * browser OAuth callbacks, platform webhooks (own platform auth)
 * and routine webhooks (own per-job secret) are exempt. Every
 * helper and raw call site in the desktop therefore attaches this
 * token via `apiAuthHeaders()`; the two header-less consumers
 * (EventSource browser view, iframe report pages) receive it as a
 * scoped `?token=` query parameter instead.
 *
 * Where the token comes from, in order:
 * 1. Desktop (Tauri): the `api_token` command reads
 *    `$DIAS_HOME/.api_token` — the file dias-core wrote at startup for
 *    the backend this very app spawned. Same hand-off as
 *    `zalo_bridge_token`.
 * 2. Vite dev rig (plain browser, no Tauri): the developer copies the
 *    token out of `$DIAS_HOME/.api_token` once and either sets
 *    `VITE_DIAS_API_TOKEN` in `.env.local` or stores it in
 *    localStorage under `dias.apiToken`. Without one, tools/run
 *    honestly answers 401 in dev too.
 *
 * The result is cached for the page session (the token only changes
 * when dias-core regenerates a corrupt token file, i.e. across
 * restarts — and the page restarts with the app).
 */
let apiTokenPromise: Promise<string> | null = null;
export function getApiToken(): Promise<string> {
  apiTokenPromise ??= (async () => {
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      const token = await invoke<string>('api_token');
      if (token && token.trim()) return token.trim();
    } catch {
      // Not running inside Tauri (vite dev rig) — fall through.
    }
    const envToken = import.meta.env.VITE_DIAS_API_TOKEN as string | undefined;
    if (envToken && envToken.trim()) return envToken.trim();
    try {
      return window.localStorage.getItem('dias.apiToken')?.trim() ?? '';
    } catch {
      return '';
    }
  })();
  return apiTokenPromise;
}
/**
 * Authorization header carrying the per-install token (see
 * getApiToken). Attach it to EVERY core API call — the gate is
 * global now. Empty object when no token is available (vite dev
 * rig without one configured): the server then honestly answers
 * 401.
 */
export async function apiAuthHeaders(): Promise<Record<string, string>> {
  const token = await getApiToken();
  return token ? { Authorization: `Bearer ${token}` } : {};
}
/** Default per-request timeout: fail fast when the backend is not reachable. */
const DEFAULT_TIMEOUT_MS = 10_000;
/** Chat (SSE) needs a longer budget — the model streams for a while. */
const CHAT_TIMEOUT_MS = 120_000;

/**
 * Base message for every backend-outage failure. The desktop app spawns the
 * backend itself, so the fix is a restart — not a shell command.
 */
export const BACKEND_UNREACHABLE_MESSAGE =
  'Dias backend is not running. Please restart the app — it starts automatically.';

/**
 * Help text for backend-outage failures. The frontend always runs inside
 * Tauri now; kept as a function so existing imports keep working.
 */
export function getBackendHelpText(): string {
  return BACKEND_UNREACHABLE_MESSAGE;
}

/**
 * Thrown when the backend never produced a response at all: network
 * errors (connection refused, DNS) and request timeouts. An HTTP
 * error response is NOT this — the backend is up, so it surfaces as
 * `ApiHttpError` instead. Catch it with `isBackendUnreachableError()`.
 */
export class BackendUnreachableError extends Error {
  /** Extra context (HTTP status line, timeout length) — informational only. */
  readonly detail?: string;

  constructor(detail?: string) {
    const base = getBackendHelpText();
    super(detail ? `${base} (${detail})` : base);
    this.name = 'BackendUnreachableError';
    this.detail = detail;
  }
}

/** Type guard so components can react to backend-outage failures specifically. */
export function isBackendUnreachableError(err: unknown): err is BackendUnreachableError {
  return err instanceof BackendUnreachableError;
}

/**
 * Thrown when the backend refuses a turn because that conversation
 * already has one running (HTTP 429 "agent busy" — the server's
 * per-conversation turn lock). This is NOT an outage: the backend is
 * up and the bot is mid-reply. Views catch it with
 * `isAgentBusyError()` and switch into their busy presentation
 * instead of showing the fatal backend-unreachable card. The user's
 * copy for it is the `chat.agentBusy` i18n string, rendered by the
 * views; `detail` keeps the server's raw message for debugging.
 */
export class AgentBusyError extends Error {
  readonly detail?: string;

  constructor(detail?: string) {
    super(detail ? `agent busy (${detail})` : 'agent busy');
    this.name = 'AgentBusyError';
    this.detail = detail;
  }
}

/** Type guard so components can react to busy rejections specifically. */
export function isAgentBusyError(err: unknown): err is AgentBusyError {
  return err instanceof AgentBusyError;
}

/**
 * Thrown for a non-2xx HTTP response: the backend answered, so this is
 * never an outage. Carries the HTTP `status`, the server's `{"error"}`
 * message (`serverMessage`, also the Error's `message` and the `detail`
 * slot existing consumers read to surface it deliberately), and the
 * server's machine-readable `code` when the body carries one — views
 * map known codes to localized copy instead of showing the raw string.
 */
export class ApiHttpError extends Error {
  readonly status: number;
  readonly serverMessage: string;
  readonly code?: string;
  readonly detail: string;

  constructor(status: number, serverMessage: string, code?: string) {
    super(serverMessage || `HTTP ${status}`);
    this.name = 'ApiHttpError';
    this.status = status;
    this.serverMessage = serverMessage;
    this.code = code;
    this.detail = serverMessage;
  }
}

/** Type guard so components can react to HTTP error responses specifically. */
export function isApiHttpError(err: unknown): err is ApiHttpError {
  return err instanceof ApiHttpError;
}

/**
 * Fetch with an AbortController timeout.
 * Transport failures are translated into BackendUnreachableError:
 * - network errors (backend down, connection refused, DNS failure)
 * - AbortError raised by our own timeout
 */
async function fetchWithTimeout(url: string, init: RequestInit, timeoutMs: number): Promise<Response> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    return await fetch(url, { ...init, signal: controller.signal });
  } catch (err) {
    if (err instanceof Error && err.name === 'AbortError') {
      throw new BackendUnreachableError(`request timed out after ${timeoutMs / 1000}s`);
    }
    throw new BackendUnreachableError(err instanceof Error ? err.message : String(err));
  } finally {
    clearTimeout(timer);
  }
}

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null;
}
function isStringArray(v: unknown): v is string[] {
  return Array.isArray(v) && v.every((d): d is string => typeof d === 'string');
}
function reqString(v: unknown, field: string): string {
  if (typeof v !== 'string') throw new Error(`malformed response: ${field} must be a string`);
  return v;
}
function nullableString(v: unknown, field: string): string | null {
  return v === null ? null : reqString(v, field);
}

/** Extract the server's `{"error"}` message for a failed response. */
async function readErrorMessage(res: Response): Promise<string> {
  try {
    const body: unknown = await res.json();
    if (isRecord(body) && typeof body.error === 'string') return body.error;
  } catch { /* body was not JSON */ }
  return `HTTP ${res.status} ${res.statusText}`.trim();
}

/** Extract the server's error body: the `{"error"}` message plus the
 * machine-readable `{"code"}` when the server sends one. */
async function readErrorBody(res: Response): Promise<{ message: string; code?: string }> {
  try {
    const body: unknown = await res.json();
    if (isRecord(body) && typeof body.error === 'string') {
      return {
        message: body.error,
        code: typeof body.code === 'string' ? body.code : undefined,
      };
    }
  } catch { /* body was not JSON */ }
  return { message: `HTTP ${res.status} ${res.statusText}`.trim() };
}

/**
 * Throw the right error for a failed response: HTTP 429 is the
 * server's per-conversation turn lock refusing a second turn —
 * an AgentBusyError, never a backend outage. Every other non-2xx
 * status is an ApiHttpError: the backend answered, so presenting it
 * as "backend is not running" would be a misdiagnosis (the v0.4.0
 * incident: a 400 session-guard rejection rendered as an outage).
 */
async function throwForFailedResponse(res: Response): Promise<never> {
  const { message, code } = await readErrorBody(res);
  if (res.status === 429) throw new AgentBusyError(message);
  throw new ApiHttpError(res.status, message, code);
}

/** GET `path`, validate the JSON body with `parse`. Transport failures
 * throw BackendUnreachableError; HTTP error responses throw ApiHttpError. */
async function getJson<T>(path: string, parse: (v: unknown) => T): Promise<T> {
  const res = await fetchWithTimeout(
    `${API_BASE}${path}`,
    { headers: { ...(await apiAuthHeaders()) } },
    DEFAULT_TIMEOUT_MS,
  );
  if (!res.ok) await throwForFailedResponse(res);
  let body: unknown;
  try {
    body = (await res.json()) as unknown;
  } catch {
    throw new Error(`malformed response: ${path} did not return JSON`);
  }
  return parse(body);
}

function parseErrors(v: unknown, field: string): Record<string, string> {
  if (!isRecord(v)) throw new Error(`malformed response: ${field} must be an object`);
  const out: Record<string, string> = {};
  for (const [k, e] of Object.entries(v)) {
    if (typeof e !== 'string') throw new Error(`malformed response: ${field}["${k}"] must be a string`);
    out[k] = e;
  }
  return out;
}

function parseSessions(v: unknown): Session[] {
  if (!isRecord(v) || !Array.isArray(v.sessions)) throw new Error('malformed response: /api/sessions');
  return v.sessions.map((s: unknown) => {
    if (!isRecord(s)) throw new Error('malformed response: session entry');
    return {
      id: reqString(s.id, 'session.id'),
      title: nullableString(s.title, 'session.title'),
      updated_at: nullableString(s.updated_at, 'session.updated_at'),
      message_count: typeof s.message_count === 'number' ? s.message_count : 0,
    };
  });
}

/**
 * Normalize a raw backend channel state to a ChannelState. Accepts the new
 * contract's `status` string ("connected" | "disconnected" | "not-configured" |
 * "unsupported", separators may be `-` or `_`, case-insensitive) and falls
 * back to the legacy `connected` boolean. Anything unrecognized becomes
 * 'unknown' — never throws, so one bad entry can't blank the whole list.
 */
function parseChannelState(v: unknown): ChannelState {
  if (typeof v === 'string') {
    switch (v.trim().toLowerCase().replace(/[_ ]/g, '-')) {
      case 'connected': return 'connected';
      case 'disconnected': return 'disconnected';
      case 'not-configured': case 'notconfigured': case 'unconfigured': return 'not-configured';
      case 'unsupported': return 'unsupported';
      case 'risk-ack-required': return 'risk-ack-required';
    }
  }
  if (typeof v === 'boolean') return v ? 'connected' : 'disconnected';
  return 'unknown';
}

/**
 * Strip placeholder/dead-text the old backend used to leak through `detail`
 * (e.g. "gateway daemon not wired"). Those strings must never reach the UI —
 * the UI renders its own honest state labels instead.
 */
const PLACEHOLDER_DETAILS = [/gateway daemon not wired/i];
function cleanChannelDetail(detail: string | null): string | null {
  if (detail === null) return null;
  const trimmed = detail.trim();
  if (trimmed === '' || PLACEHOLDER_DETAILS.some((re) => re.test(trimmed))) return null;
  return trimmed;
}

const SUPPORT_LEVELS: readonly SupportLevel[] = ['native', 'degraded', 'unsupported'];
const SEGMENT_KINDS: readonly SegmentKind[] = [
  'text', 'mention', 'reply', 'image', 'voice', 'video', 'file', 'sticker',
  'location', 'contact', 'link', 'face', 'poke', 'forward',
];

function parseSupportLevel(v: unknown): SupportLevel | undefined {
  return typeof v === 'string' && (SUPPORT_LEVELS as readonly string[]).includes(v)
    ? (v as SupportLevel)
    : undefined;
}

function isFiniteNumber(v: unknown): v is number {
  return typeof v === 'number' && Number.isFinite(v);
}

/** Nullable number field: absent/null → null; a finite number → itself; anything else → malformed. */
function parseNullableNumber(v: unknown): number | null | undefined {
  if (v === undefined || v === null) return null;
  return isFiniteNumber(v) ? v : undefined;
}

/**
 * Parse the additive `capabilities` field of a channel row (BBP P7).
 * Tolerant by contract: a well-formed row becomes the typed object;
 * a missing or malformed row yields `undefined` — this never throws,
 * so one bad capabilities payload cannot blank the channel list and
 * the rest of the channel entry keeps parsing exactly as before.
 */
export function parseChannelCapabilities(v: unknown): ChannelCapabilities | undefined {
  if (!isRecord(v)) return undefined;
  const boolFields = [
    'direct_messages', 'groups', 'threads', 'typing', 'presence',
    'receipt_delivered', 'receipt_read', 'multi_account',
  ] as const;
  for (const f of boolFields) {
    if (typeof v[f] !== 'boolean') return undefined;
  }
  const maxTextLen = parseNullableNumber(v.max_text_len);
  if (maxTextLen === undefined) return undefined;
  const mediaMaxBytes = parseNullableNumber(v.media_max_bytes);
  if (mediaMaxBytes === undefined) return undefined;

  if (!isRecord(v.segments)) return undefined;
  const segments = {} as Record<SegmentKind, SupportLevel>;
  for (const kind of SEGMENT_KINDS) {
    const level = parseSupportLevel(v.segments[kind]);
    if (level === undefined) return undefined;
    segments[kind] = level;
  }

  const edit = parseSupportLevel(v.edit);
  const deleteForEveryone = parseSupportLevel(v.delete_for_everyone);
  const historyBackfill = parseSupportLevel(v.history_backfill);
  if (edit === undefined || deleteForEveryone === undefined || historyBackfill === undefined) {
    return undefined;
  }

  let reactions: ReactionSupport;
  if (v.reactions === 'none' || v.reactions === 'any') {
    reactions = v.reactions;
  } else if (isRecord(v.reactions) && isStringArray(v.reactions.fixed)) {
    reactions = { fixed: [...v.reactions.fixed] };
  } else {
    return undefined;
  }

  let replyWindow: ChannelCapabilities['reply_window'] = null;
  if (v.reply_window !== undefined && v.reply_window !== null) {
    if (
      !isRecord(v.reply_window) ||
      !isFiniteNumber(v.reply_window.window_secs) ||
      (v.reply_window.outside_window !== 'template_only' &&
        v.reply_window.outside_window !== 'forbidden')
    ) {
      return undefined;
    }
    replyWindow = {
      window_secs: v.reply_window.window_secs,
      outside_window: v.reply_window.outside_window,
    };
  }

  let pacing: ChannelCapabilities['pacing'] = null;
  if (v.pacing !== undefined && v.pacing !== null) {
    if (
      !isRecord(v.pacing) ||
      !isFiniteNumber(v.pacing.min_interval_ms) ||
      !isFiniteNumber(v.pacing.jitter_ms)
    ) {
      return undefined;
    }
    const daily = parseNullableNumber(v.pacing.daily_soft_cap);
    if (daily === undefined) return undefined;
    pacing = {
      min_interval_ms: v.pacing.min_interval_ms,
      jitter_ms: v.pacing.jitter_ms,
      ...(v.pacing.daily_soft_cap !== undefined ? { daily_soft_cap: daily } : {}),
    };
  }

  return {
    direct_messages: v.direct_messages as boolean,
    groups: v.groups as boolean,
    threads: v.threads as boolean,
    max_text_len: maxTextLen,
    segments: segments as ChannelSegmentSupport,
    edit,
    delete_for_everyone: deleteForEveryone,
    reactions,
    typing: v.typing as boolean,
    presence: v.presence as boolean,
    receipt_delivered: v.receipt_delivered as boolean,
    receipt_read: v.receipt_read as boolean,
    reply_window: replyWindow,
    media_max_bytes: mediaMaxBytes,
    history_backfill: historyBackfill,
    multi_account: v.multi_account as boolean,
    pacing,
  };
}

export function parseChannelEntry(c: unknown): ChannelStatus {
  if (!isRecord(c)) throw new Error('malformed response: channel entry');
  const name = reqString(c.name ?? c.id, 'channel.name');
  const id = typeof c.id === 'string' && c.id.trim() !== '' ? c.id : name;
  const state = 'status' in c ? parseChannelState(c.status) : parseChannelState(c.connected);
  // Capabilities (BBP P7; absent/malformed on the wire → key omitted, never throws).
  const capabilities = parseChannelCapabilities(c.capabilities);
  return {
    id,
    name,
    state,
    detail: cleanChannelDetail(nullableString(c.detail ?? null, 'channel.detail')),
    // Legacy compat: mirror the old boolean so older consumers keep working.
    connected: state === 'connected' || (typeof c.connected === 'boolean' ? c.connected : false),
    // Auto-reply binding (absent on the legacy contract → unbound/off).
    bot_id: typeof c.bot_id === 'string' && c.bot_id.trim() !== '' ? c.bot_id : null,
    auto_reply: c.auto_reply === true,
    // Risk acknowledgement (BBP P2; absent on older backends → not acked).
    risk_acknowledged: c.risk_acknowledged === true,
    risk_acknowledged_at: typeof c.risk_acknowledged_at === 'string' ? c.risk_acknowledged_at : null,
    ...(capabilities ? { capabilities } : {}),
    allowed_senders: parseAllowedSenders(c.allowed_senders),
  };
}

/** Defensive parse of a sender allowlist (IDEA 2); malformed → []. */
export function parseAllowedSenders(v: unknown): { channel: string; sender_id: string }[] {
  if (!Array.isArray(v)) return [];
  const out: { channel: string; sender_id: string }[] = [];
  for (const item of v) {
    if (
      isRecord(item) &&
      typeof item.channel === 'string' &&
      item.channel.trim() !== '' &&
      typeof item.sender_id === 'string' &&
      item.sender_id.trim() !== ''
    ) {
      out.push({ channel: item.channel, sender_id: item.sender_id });
    }
  }
  return out;
}

/**
 * Parse GET /api/channels (new contract) and GET /api/channels/status
 * (legacy contract): { channels: [...] }.
 */
function parseChannels(v: unknown): ChannelStatus[] {
  if (!isRecord(v) || !Array.isArray(v.channels)) throw new Error('malformed response: /api/channels');
  return v.channels.map(parseChannelEntry);
}

/** Result of POST /api/channels/:id/test. */
export interface ChannelTestResult {
  ok: boolean;
  message: string | null;
}

function parseChannelTestResult(v: unknown): ChannelTestResult {
  if (!isRecord(v)) throw new Error('malformed response: /api/channels/:id/test');
  const ok = typeof v.ok === 'boolean' ? v.ok : typeof v.success === 'boolean' ? v.success : true;
  const raw = typeof v.message === 'string' ? v.message : typeof v.detail === 'string' ? v.detail : null;
  return { ok, message: cleanChannelDetail(raw) };
}

function parseChatReply(v: unknown): ChatReply {
  if (!isRecord(v)) throw new Error('malformed response: /api/chat');
  return {
    reply: reqString(v.reply, 'reply'),
    session_id: reqString(v.session_id, 'session_id'),
    strategy: reqString(v.strategy, 'strategy'),
    errors: parseErrors(v.errors, 'errors'),
    // Parallel-chat turn identity: optional — older backends omit it.
    turn_id: typeof v.turn_id === 'string' ? v.turn_id : undefined,
    seq: typeof v.seq === 'number' ? v.seq : undefined,
    reply_to: typeof v.reply_to === 'string' ? v.reply_to : undefined,
  };
}

export function listSessions(): Promise<Session[]> { return getJson('/api/sessions', parseSessions); }

/* ------------------------------------------------------------------ */
/* Providers — single source for model / effort switching.             */
/* Used by ComposerMenu, HeaderModelPill and the command palette's     */
/* nested model/effort pages so every surface issues identical calls.  */
/* ------------------------------------------------------------------ */

/** One provider row from `GET /api/providers`. */
export interface ProviderInfo {
  id: string;
  name: string;
  models: string[];
  has_key: boolean;
  effort?: string | null;
  /** Model saved in the provider config, when the backend reports it. */
  saved_model?: string | null;
}

export interface ProvidersState {
  providers: ProviderInfo[];
  active: string | null;
}

/** GET `{API_BASE}/api/providers` → `{ providers, active }`. */
export async function getProvidersState(): Promise<ProvidersState> {
  const res = await fetch(`${API_BASE}/api/providers`, {
    headers: { ...(await apiAuthHeaders()) },
  });
  if (!res.ok) throw new Error(`GET /api/providers failed: HTTP ${res.status}`);
  const body = (await res.json()) as {
    providers?: ProviderInfo[];
    active?: string | null;
  };
  return { providers: body.providers ?? [], active: body.active ?? null };
}

/**
 * POST /api/providers/config `{ provider_id, api_key: "", model }`.
 * The empty api_key keeps the saved key (same call ComposerMenu and
 * Settings have always made). Resolves to the response's `ok`.
 */
export async function setProviderModel(
  providerId: string,
  model: string,
): Promise<boolean> {
  const res = await fetch(`${API_BASE}/api/providers/config`, {
    method: "POST",
    headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
    body: JSON.stringify({ provider_id: providerId, api_key: "", model }),
  });
  return res.ok;
}

/**
 * POST /api/providers/config `{ provider_id, effort }`.
 * Effort is stored per provider; the route keeps the saved key/model
 * when only the effort is sent.
 */
export async function setProviderEffort(
  providerId: string,
  effort: string,
): Promise<boolean> {
  const res = await fetch(`${API_BASE}/api/providers/config`, {
    method: "POST",
    headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
    body: JSON.stringify({ provider_id: providerId, effort }),
  });
  return res.ok;
}
/**
 * Fetch the channel list. Tries the new contract (GET /api/channels) first
 * and falls back to the legacy GET /api/channels/status during the backend
 * transition — both are parsed by the same tolerant parser.
 */
export async function getChannels(): Promise<ChannelStatus[]> {
  try {
    return await getJson('/api/channels', parseChannels);
  } catch (firstErr) {
    try {
      return await getJson('/api/channels/status', parseChannels);
    } catch {
      throw firstErr; // surface the new-contract error when both fail
    }
  }
}

/**
 * Save credentials and connect a channel.
 * Backend contract: POST /api/channels/:id/connect, body { token? }.
 * Non-2xx responses throw ApiHttpError carrying the server's
 * real `{"error"}` message — callers should display it verbatim.
 */
export function connectChannel(id: string, token?: string): Promise<void> {
  const payload: Record<string, string> = {};
  if (token !== undefined && token.trim() !== '') payload.token = token.trim();
  return sendJson('POST', `/api/channels/${encodeURIComponent(id)}/connect`, () => undefined, payload);
}

/** Disconnect a channel: POST /api/channels/:id/disconnect. */
export function disconnectChannel(id: string): Promise<void> {
  return sendJson('POST', `/api/channels/${encodeURIComponent(id)}/disconnect`, () => undefined);
}

/** Send a test message through a channel: POST /api/channels/:id/test. */
export function testChannel(id: string): Promise<ChannelTestResult> {
  return sendJson('POST', `/api/channels/${encodeURIComponent(id)}/test`, parseChannelTestResult);
}

/** Result of POST /api/channels/:id/binding — the binding as stored. */
export interface ChannelBindingResult {
  bot_id: string | null;
  auto_reply: boolean;
}

function parseChannelBinding(v: unknown): ChannelBindingResult {
  if (!isRecord(v)) throw new Error('malformed response: /api/channels/:id/binding');
  return {
    bot_id: typeof v.bot_id === 'string' && v.bot_id.trim() !== '' ? v.bot_id : null,
    auto_reply: v.auto_reply === true,
  };
}

/**
 * Replace a channel's auto-reply binding: POST /api/channels/:id/binding,
 * body { bot_id, auto_reply }. The backend preserves the channel's
 * stored credential — this only edits which bot answers and whether
 * the runner is on. Non-2xx throws with the server's real message.
 */
export function setChannelBinding(
  id: string,
  botId: string | null,
  autoReply: boolean,
): Promise<ChannelBindingResult> {
  return sendJson(
    'POST',
    `/api/channels/${encodeURIComponent(id)}/binding`,
    parseChannelBinding,
    { bot_id: botId, auto_reply: autoReply },
  );
}

/** Result of POST /api/channels/:id/risk-ack — the updated channel row. */
export interface ChannelRiskAckResult {
  risk_acknowledged: boolean;
  risk_acknowledged_at: string | null;
  status: string | null;
}

function parseChannelRiskAck(v: unknown): ChannelRiskAckResult {
  if (!isRecord(v)) throw new Error('malformed response: /api/channels/:id/risk-ack');
  return {
    risk_acknowledged: v.risk_acknowledged === true,
    risk_acknowledged_at: typeof v.risk_acknowledged_at === 'string' ? v.risk_acknowledged_at : null,
    status: typeof v.status === 'string' ? v.status : null,
  };
}

/**
 * Record (or revoke) the owner's risk acknowledgement for an
 * unofficial channel: POST /api/channels/:id/risk-ack, body
 * { acknowledged }. The backend stores it on the channel config;
 * for whatsapp-personal the supervisor registers the bridge only
 * while this is acknowledged (and conveys it to the bridge).
 * Non-2xx throws with the server's real message.
 */
export function setChannelRiskAck(
  id: string,
  acknowledged: boolean,
): Promise<ChannelRiskAckResult> {
  return sendJson(
    'POST',
    `/api/channels/${encodeURIComponent(id)}/risk-ack`,
    parseChannelRiskAck,
    { acknowledged },
  );
}

/* ---------------- Messenger Facebook OAuth ------------------------------ */

export interface MessengerOAuthConfigStatus {
  configured: boolean;
  app_id: string | null;
}

function parseMessengerOAuthConfig(v: unknown): MessengerOAuthConfigStatus {
  if (!isRecord(v)) throw new Error('malformed response: messenger oauth config');
  return {
    configured: v.configured === true,
    app_id: typeof v.app_id === 'string' ? v.app_id : null,
  };
}

/** GET /api/channels/messenger/oauth/config — app_id is public, the secret is never returned. */
export function getMessengerOAuthConfig(): Promise<MessengerOAuthConfigStatus> {
  return getJson('/api/channels/messenger/oauth/config', parseMessengerOAuthConfig);
}

/** POST /api/channels/messenger/oauth/config — save the Facebook App credentials. */
export function saveMessengerOAuthConfig(appId: string, appSecret: string): Promise<void> {
  return sendJson('POST', '/api/channels/messenger/oauth/config', () => undefined, {
    app_id: appId.trim(),
    app_secret: appSecret,
  });
}

/** GET /api/channels/messenger/oauth/start → the Facebook Login URL to open in the browser. */
export async function getMessengerOAuthUrl(): Promise<string> {
  const v = await getJson<unknown>('/api/channels/messenger/oauth/start', (x) => x);
  if (!isRecord(v) || typeof v.url !== 'string' || !v.url) {
    throw new Error('malformed response: messenger oauth start');
  }
  return v.url;
}

/* ---------------- Google OAuth (one-click browser flow) -------------------- */

export interface GoogleOAuthConfigStatus {
  configured: boolean;
}

function parseGoogleOAuthConfig(v: unknown): GoogleOAuthConfigStatus {
  if (!isRecord(v)) throw new Error('malformed response: google oauth config');
  return { configured: v.configured === true };
}

/** GET /api/connectors/{id}/oauth/config — true when Client ID/Secret are set (env or saved). */
export function getGoogleOAuthConfig(connectorId: string): Promise<GoogleOAuthConfigStatus> {
  return getJson(`/api/connectors/${encodeURIComponent(connectorId)}/oauth/config`, parseGoogleOAuthConfig);
}

/** POST /api/connectors/{id}/oauth/config — save the Google OAuth client credentials (0600). */
export function saveGoogleOAuthConfig(connectorId: string, clientId: string, clientSecret: string): Promise<void> {
  return sendJson('POST', `/api/connectors/${encodeURIComponent(connectorId)}/oauth/config`, () => undefined, {
    client_id: clientId.trim(),
    client_secret: clientSecret.trim(),
  });
}

/** GET /api/connectors/{id}/oauth/url → the Google consent URL to open in the browser. */
export async function getGoogleOAuthUrl(connectorId: string): Promise<string> {
  const v = await getJson<unknown>(`/api/connectors/${encodeURIComponent(connectorId)}/oauth/url`, (x) => x);
  if (!isRecord(v) || typeof v.url !== 'string' || !v.url) {
    throw new Error('malformed response: google oauth url');
  }
  return v.url;
}

/* ---------------- Custom bots ------------------------------------------- */

export function parseBot(v: unknown): Bot {
  if (!isRecord(v)) throw new Error('malformed response: bot entry');
  return {
    id: reqString(v.id, 'bot.id'),
    name: reqString(v.name, 'bot.name'),
    description: typeof v.description === 'string' ? v.description : '',
    system_prompt: typeof v.system_prompt === 'string' ? v.system_prompt : '',
    avatar_emoji: typeof v.avatar_emoji === 'string' ? v.avatar_emoji : '',
    avatar_variant: typeof v.avatar_variant === 'string' ? v.avatar_variant : null,
    avatar_color: typeof v.avatar_color === 'string' ? v.avatar_color : null,
    allowed_tools: isStringArray(v.allowed_tools) ? v.allowed_tools : [],
    denied_tools: isStringArray(v.denied_tools) ? v.denied_tools : [],
    channel_bindings: isStringArray(v.channel_bindings) ? v.channel_bindings : [],
    ssh_host_ids: isStringArray(v.ssh_host_ids) ? v.ssh_host_ids : [],
    skill_names: isStringArray(v.skill_names) ? v.skill_names : [],
    // Per-bot provider/model pinning must round-trip: BotPanel seeds its
    // editor from these and saves them back, where "" means "clear the
    // pin" — dropping them here silently unpinned the bot on any save.
    provider_id: typeof v.provider_id === 'string' ? v.provider_id : null,
    model: typeof v.model === 'string' ? v.model : null,
    sender_allowlist: parseAllowedSenders(v.sender_allowlist),
    initiative_enabled: typeof v.initiative_enabled === 'boolean' ? v.initiative_enabled : null,
    proactive_enabled: typeof v.proactive_enabled === 'boolean' ? v.proactive_enabled : null,
    super_agent: typeof v.super_agent === 'boolean' ? v.super_agent : null,
    is_primary: v.is_primary === true,
    is_active: v.is_active === true,
  };
}

function parseBotTemplate(v: unknown): BotTemplate {
  if (!isRecord(v)) throw new Error('malformed response: bot template entry');
  const systemPrompt = typeof v.system_prompt === 'string' ? v.system_prompt : '';
  return {
    key: reqString(v.key, 'template.key'),
    name: reqString(v.name, 'template.name'),
    description: typeof v.description === 'string' ? v.description : '',
    system_prompt: systemPrompt,
    avatar_variant: typeof v.avatar_variant === 'string' ? v.avatar_variant : 'blob',
    avatar_color: typeof v.avatar_color === 'string' ? v.avatar_color : '#6b7280',
    allowed_tools: isStringArray(v.allowed_tools) ? v.allowed_tools : [],
    skill_names: isStringArray(v.skill_names) ? v.skill_names : [],
    author: typeof v.author === 'string' ? v.author : '',
    category: typeof v.category === 'string' ? v.category : '',
    featured: v.featured === true,
    instructions: typeof v.instructions === 'string' && v.instructions !== '' ? v.instructions : systemPrompt,
    install_count: typeof v.install_count === 'number' ? v.install_count : 0,
    source: typeof v.source === 'string' && v.source !== '' ? v.source : 'builtin',
    version: typeof v.version === 'string' ? v.version : undefined,
    license: typeof v.license === 'string' ? v.license : undefined,
    author_handle: typeof v.author_handle === 'string' ? v.author_handle : undefined,
    author_url: typeof v.author_url === 'string' ? v.author_url : undefined,
    price: isRecord(v.price) && typeof v.price.amount === 'number'
      ? { amount: v.price.amount, currency: typeof v.price.currency === 'string' ? v.price.currency : 'USD' }
      : undefined,
    keywords: isStringArray(v.keywords) ? v.keywords : undefined,
    domains: isStringArray(v.domains) ? v.domains : undefined,
    components: isRecord(v.components)
      ? {
          skills: Array.isArray(v.components.skills)
            ? v.components.skills
                .filter(isRecord)
                .map((s) => ({
                  name: typeof s.name === 'string' ? s.name : '',
                  description: typeof s.description === 'string' ? s.description : '',
                }))
                .filter((s) => s.name !== '')
            : [],
          routines: isStringArray(v.components.routines) ? v.components.routines : [],
          requires: isStringArray(v.components.requires) ? v.components.requires : [],
        }
      : undefined,
  };
}

function parsePublishBotTemplateBody(v: unknown): BotTemplate {
  if (!isRecord(v) || !isRecord(v.template)) throw new Error('malformed response: POST /api/bot-templates/publish');
  return parseBotTemplate(v.template);
}

function parseBotTemplates(v: unknown): BotTemplate[] {
  if (!isRecord(v) || !Array.isArray(v.templates)) throw new Error('malformed response: /api/bot-templates');
  return v.templates.map(parseBotTemplate);
}

/** Parse `GET /api/bots` -> `{bots: Bot[]}`. */
function parseBots(v: unknown): Bot[] {
  if (!isRecord(v) || !Array.isArray(v.bots)) throw new Error('malformed response: /api/bots');
  return v.bots.map(parseBot);
}

/** Parse `{bot: Bot}` bodies returned by POST/PUT /api/bots[/:id]. */
function parseBotBody(v: unknown, path: string): Bot {
  if (!isRecord(v) || !isRecord(v.bot)) throw new Error(`malformed response: ${path}`);
  return parseBot(v.bot);
}

/**
 * JSON request with a body (POST/PUT/DELETE). Validates the response with
 * `parse`. Transport failures throw BackendUnreachableError; HTTP error
 * responses throw ApiHttpError. Mirrors getJson conventions.
 */
async function sendJson<T>(method: 'POST' | 'PUT' | 'DELETE', path: string, parse: (v: unknown) => T, payload?: unknown, opts?: { auth?: boolean }): Promise<T> {
  // The gate is global (auth-tighten): the token rides on EVERY
  // call. `opts.auth` is retained only so pre-gate call sites keep
  // compiling; it no longer changes anything.
  void opts;
  const authHeaders = await apiAuthHeaders();
  const res = await fetchWithTimeout(`${API_BASE}${path}`, {
    method,
    headers: { 'Content-Type': 'application/json', ...authHeaders },
    body: payload === undefined ? undefined : JSON.stringify(payload),
  }, DEFAULT_TIMEOUT_MS);
  if (!res.ok) await throwForFailedResponse(res);
  let body: unknown;
  try {
    body = (await res.json()) as unknown;
  } catch {
    throw new Error(`malformed response: ${path} did not return JSON`);
  }
  return parse(body);
}

export function listBots(): Promise<Bot[]> {
  return getJson('/api/bots', parseBots);
}

/* ---------------- SSH host book ------------------------------------------- */

export function parseSshHost(v: unknown): SshHost {
  if (!isRecord(v)) throw new Error('malformed response: ssh host entry');
  const auth = v.auth === 'password' || v.auth === 'agent' ? v.auth : 'key';
  const shell =
    v.shell === 'sh' || v.shell === 'powershell' || v.shell === 'cmd' ? v.shell : 'auto';
  const str = (x: unknown): string | null => (typeof x === 'string' && x !== '' ? x : null);
  return {
    id: reqString(v.id, 'sshHost.id'),
    label: reqString(v.label, 'sshHost.label'),
    hostname: reqString(v.hostname, 'sshHost.hostname'),
    port: typeof v.port === 'number' ? v.port : 22,
    username: reqString(v.username, 'sshHost.username'),
    auth,
    has_secret: v.has_secret === true,
    key_fingerprint: str(v.key_fingerprint),
    host_key_fingerprint: str(v.host_key_fingerprint),
    host_key_type: str(v.host_key_type),
    jump_host_id: str(v.jump_host_id),
    shell,
    detected_shell: str(v.detected_shell),
    server_version: str(v.server_version),
    enabled: v.enabled !== false,
    note: str(v.note),
    created_at: typeof v.created_at === 'string' ? v.created_at : '',
    updated_at: typeof v.updated_at === 'string' ? v.updated_at : '',
  };
}

function parseSshHostsBody(v: unknown): SshHost[] {
  if (!isRecord(v) || !Array.isArray(v.hosts)) throw new Error('malformed response: GET /api/ssh/hosts');
  return v.hosts.map(parseSshHost);
}

function parseSshHostBody(v: unknown): SshHost {
  if (!isRecord(v)) throw new Error('malformed response: ssh host');
  return parseSshHost(v.host);
}

/** GET /api/ssh/hosts — the whole host book (never any secret material). */
export function listSshHosts(): Promise<SshHost[]> {
  return getJson('/api/ssh/hosts', parseSshHostsBody);
}

/** POST /api/ssh/hosts — create a host; `draft.secret` goes to the core secret store. */
export function createSshHost(draft: SshHostDraft): Promise<SshHost> {
  return sendJson('POST', '/api/ssh/hosts', parseSshHostBody, draft, { auth: true });
}

/** PUT /api/ssh/hosts/{id} — update; omitting `secret` keeps the stored credential. */
export function updateSshHost(id: string, draft: SshHostDraft): Promise<SshHost> {
  return sendJson('PUT', `/api/ssh/hosts/${encodeURIComponent(id)}`, parseSshHostBody, draft, { auth: true });
}

/** DELETE /api/ssh/hosts/{id} — removes the host and its stored credentials. */
export function deleteSshHost(id: string): Promise<void> {
  return sendJson('DELETE', `/api/ssh/hosts/${encodeURIComponent(id)}`, () => undefined, undefined, { auth: true });
}

/** POST /api/ssh/hosts/{id}/test — staged diagnostics (dns → tcp → handshake → auth → exec). */
export function testSshHost(id: string): Promise<SshDiagReport> {
  return sendJson('POST', `/api/ssh/hosts/${encodeURIComponent(id)}/test`, (v) => v as SshDiagReport, {}, { auth: true });
}

/** POST /api/ssh/hosts/{id}/trust-key — record a new host key after a mismatch (owner decision). */
export function trustSshHostKey(id: string, fingerprint: string): Promise<SshHost> {
  return sendJson('POST', `/api/ssh/hosts/${encodeURIComponent(id)}/trust-key`, parseSshHostBody, { fingerprint }, { auth: true });
}

/** POST /api/ssh/import-config — import `~/.ssh/config` (or the given path) into the host book. */
export function importSshConfig(path?: string): Promise<SshImportReport> {
  return sendJson('POST', '/api/ssh/import-config', (v) => v as SshImportReport, path ? { path } : {}, { auth: true });
}

export interface SessionMessage {
  id: number;
  role: string;
  content: string;
  created_at: number;
}

function parseSessionMessages(v: unknown): SessionMessage[] {
  if (!isRecord(v) || !Array.isArray(v.messages)) return [];
  return v.messages
    .filter(isRecord)
    .map((m) => ({
      id: typeof m.id === "number" ? m.id : 0,
      role: typeof m.role === "string" ? m.role : "user",
      content: typeof m.content === "string" ? m.content : "",
      created_at: typeof m.created_at === "number" ? m.created_at : 0,
    }))
    .filter((m) => m.content.length > 0);
}

/** The agent's current plan for a session (update_plan), if any. */
/** All combo definitions (Settings → Plugins → Combos). */
export function getCombos(): Promise<import("./types").ComboDef[]> {
  return getJson(`/api/combos`, (v) => {
    if (!isRecord(v) || !Array.isArray(v.combos)) return [];
    return v.combos.filter(isRecord).map((c) => ({
      name: typeof c.name === "string" ? c.name : "",
      members: Array.isArray(c.members)
        ? c.members.filter((m): m is string => typeof m === "string")
        : [],
      strategy: typeof c.strategy === "string" ? c.strategy : "",
    }));
  });
}

/** Replace the whole combo set. Rejects with the backend's message. */
export function saveCombos(combos: import("./types").ComboDef[]): Promise<void> {
  return sendJson("PUT", "/api/combos", () => undefined, { combos });
}

export function getSessionPlan(sessionId: string): Promise<import("./types").PlanStep[] | null> {
  // The shared parser keeps every status in the PlanStep union —
  // the previous inline mapper whitelisted only in_progress/done and
  // silently rewrote "blocked" steps to "pending" on restore.
  return getJson(`/api/plans/${encodeURIComponent(sessionId)}`, parseSessionPlanResponse);
}

/** Load persisted history for a session (e.g. `botmsg_<bot_id>`). */
export function getSessionMessages(sessionId: string): Promise<SessionMessage[]> {
  return getJson(`/api/sessions/${encodeURIComponent(sessionId)}/messages`, parseSessionMessages);
}

/* ---------------- Last-turn digest (Q4 follow-up, C-G2) ----------------- */

/**
 * One browser action from a turn's digest (core `BrowserActionDigest`,
 * Q4 F5): metadata only — the target is a URL or an element
 * fingerprint, never typed text or snapshot content. `target`,
 * `duration_ms` and `correlation_id` are absent on the wire when the
 * core could not know them, and parse to `null` here.
 */
export interface BrowserActionDigest {
  tool: string;
  method: string;
  target: string | null;
  outcome: string;
  duration_ms: number | null;
  correlation_id: string | null;
}

/**
 * The evidence digest of one agent turn (core `TurnDigest`): what the
 * turn actually did, extracted mechanically from its recorded
 * trajectory. `browser_actions` is absent on the wire when the turn
 * made none and parses to an empty list here.
 */
export interface TurnDigest {
  session_id: string;
  ts: number;
  success: boolean;
  stop_reason: string;
  steps: number;
  tools_used: { name: string; count: number }[];
  files_touched: string[];
  urls_fetched: string[];
  errors: string[];
  subagents: number;
  browser_actions: BrowserActionDigest[];
}

function parseOptionalDigestString(v: unknown): string | null {
  return typeof v === 'string' && v.length > 0 ? v : null;
}

function parseBrowserActionDigest(v: unknown): BrowserActionDigest {
  if (!isRecord(v)) throw new Error('malformed response: browser action entry');
  return {
    tool: reqString(v.tool, 'browser_action.tool'),
    method: reqString(v.method, 'browser_action.method'),
    target: parseOptionalDigestString(v.target),
    outcome: reqString(v.outcome, 'browser_action.outcome'),
    duration_ms: isFiniteNumber(v.duration_ms) ? v.duration_ms : null,
    correlation_id: parseOptionalDigestString(v.correlation_id),
  };
}

function parseStringList(v: unknown): string[] {
  if (!Array.isArray(v)) return [];
  return v.filter((x): x is string => typeof x === 'string');
}

/** Parse `GET /api/sessions/{id}/last-turn` → the digest, or `null`
 * when no agent turn has been recorded for the session yet. */
export function parseLastTurnDigest(v: unknown): TurnDigest | null {
  if (!isRecord(v)) throw new Error('malformed response: /api/sessions/:id/last-turn');
  if (v.digest === null || v.digest === undefined) return null;
  if (!isRecord(v.digest)) throw new Error('malformed response: last-turn digest');
  const d = v.digest;
  return {
    session_id: reqString(d.session_id, 'digest.session_id'),
    ts: isFiniteNumber(d.ts) ? d.ts : 0,
    success: d.success === true,
    stop_reason: typeof d.stop_reason === 'string' ? d.stop_reason : '',
    steps: isFiniteNumber(d.steps) ? d.steps : 0,
    tools_used: Array.isArray(d.tools_used)
      ? d.tools_used.filter(isRecord).map((u) => ({
          name: typeof u.name === 'string' ? u.name : '',
          count: isFiniteNumber(u.count) ? u.count : 0,
        }))
      : [],
    files_touched: parseStringList(d.files_touched),
    urls_fetched: parseStringList(d.urls_fetched),
    errors: parseStringList(d.errors),
    subagents: isFiniteNumber(d.subagents) ? d.subagents : 0,
    browser_actions: Array.isArray(d.browser_actions)
      ? d.browser_actions.map(parseBrowserActionDigest)
      : [],
  };
}

/**
 * The most recent agent turn's digest for a session. Resolves `null`
 * when the session has no recorded agent turn (chitchat fast-path
 * turns record none). Auxiliary evidence — callers treat failures as
 * "no digest", never as a chat error.
 */
export function getLastTurnDigest(sessionId: string): Promise<TurnDigest | null> {
  return getJson(`/api/sessions/${encodeURIComponent(sessionId)}/last-turn`, parseLastTurnDigest);
}

/* ---------------- Per-message feedback (like / dislike) ----------------- */

/** One viewer's verdict on a message. The backend has no "clear": re-posting replaces. */
export type MessageFeedbackValue = 'like' | 'dislike';

function parseMessageFeedback(v: unknown): MessageFeedbackValue | null {
  if (!isRecord(v) || !isRecord(v.feedback)) {
    throw new Error('malformed response: /api/messages/:id/feedback');
  }
  const value = v.feedback.value;
  if (value === null || value === undefined) return null;
  if (value === 'like' || value === 'dislike') return value;
  throw new Error('malformed response: feedback.value must be "like", "dislike" or null');
}

/**
 * Current feedback for one message: GET /api/messages/:id/feedback →
 * `{ok: true, feedback: {message_id, value, updated_at}}`, where `value`
 * is null when the message has no feedback yet. Feedback is keyed by
 * the message id exactly as given (DM and group ids both work).
 */
export function getMessageFeedback(messageId: string): Promise<MessageFeedbackValue | null> {
  return getJson(`/api/messages/${encodeURIComponent(messageId)}/feedback`, parseMessageFeedback);
}

/**
 * Store (or replace) the feedback verdict for one message:
 * POST /api/messages/:id/feedback with `{value}`. There is no delete —
 * posting the other value is how a verdict changes.
 */
export function postMessageFeedback(messageId: string, value: MessageFeedbackValue): Promise<void> {
  return sendJson('POST', `/api/messages/${encodeURIComponent(messageId)}/feedback`, () => undefined, { value });
}

/** Compact a session: LLM summarizes history, replaces it with the summary. */
export function compactSession(sessionId: string): Promise<{ ok: boolean; summary?: string; reason?: string }> {
  return sendJson('POST', `/api/sessions/${encodeURIComponent(sessionId)}/compact`, (v) => {
    if (!isRecord(v)) throw new Error("malformed response");
    return {
      ok: v.ok === true,
      summary: typeof v.summary === "string" ? v.summary : undefined,
      reason: typeof v.reason === "string" ? v.reason : undefined,
    };
  });
}

export function createBot(draft: BotDraft): Promise<Bot> {
  return sendJson('POST', '/api/bots', (v) => parseBotBody(v, 'POST /api/bots'), draft);
}

export function updateBot(id: string, draft: BotDraft): Promise<Bot> {
  // sendJson attaches the token unconditionally (global gate).
  return sendJson('PUT', `/api/bots/${encodeURIComponent(id)}`, (v) => parseBotBody(v, 'PUT /api/bots/:id'), draft, { auth: true });
}

export function deleteBot(id: string): Promise<void> {
  return sendJson('DELETE', `/api/bots/${encodeURIComponent(id)}`, () => undefined);
}

export function setActiveBot(id: string): Promise<void> {
  return sendJson('POST', '/api/bots/active', () => undefined, { bot_id: id });
}

export function listBotTemplates(): Promise<BotTemplate[]> {
  return getJson('/api/bot-templates', parseBotTemplates);
}

/** Publish one of the user's bots as a marketplace template: POST /api/bot-templates/publish. */
export function publishBotTemplate(botId: string, name: string, category: string): Promise<BotTemplate> {
  return sendJson(
    'POST',
    '/api/bot-templates/publish',
    parsePublishBotTemplateBody,
    { bot_id: botId, name, category },
  );
}

function parseBotPackageDetail(v: unknown): BotPackageDetail {
  if (!isRecord(v)) throw new Error('malformed response: bot package detail');
  const named = (arr: unknown, withDescription: boolean) =>
    Array.isArray(arr)
      ? arr.filter(isRecord).map((r) => ({
          name: typeof r.name === 'string' ? r.name : '',
          ...(withDescription
            ? { description: typeof r.description === 'string' ? r.description : '' }
            : { kind: typeof r.kind === 'string' ? r.kind : '' }),
        }))
      : [];
  return {
    key: reqString(v.key, 'package.key'),
    name: typeof v.name === 'string' ? v.name : '',
    description: typeof v.description === 'string' ? v.description : '',
    instructions: typeof v.instructions === 'string' ? v.instructions : '',
    example: typeof v.example === 'string' ? v.example : '',
    does: typeof v.does === 'string' ? v.does : '',
    does_not: typeof v.does_not === 'string' ? v.does_not : '',
    avatar_variant: typeof v.avatar_variant === 'string' ? v.avatar_variant : 'blob',
    avatar_color: typeof v.avatar_color === 'string' ? v.avatar_color : '#6b7280',
    denied_tools: isStringArray(v.denied_tools) ? v.denied_tools : [],
    skill_names: isStringArray(v.skill_names) ? v.skill_names : [],
    skills: named(v.skills, true) as BotPackageDetail['skills'],
    routines: named(v.routines, false) as BotPackageDetail['routines'],
    requires: isStringArray(v.requires) ? v.requires : [],
    author: typeof v.author === 'string' ? v.author : '',
    author_handle: typeof v.author_handle === 'string' ? v.author_handle : '',
    author_url: typeof v.author_url === 'string' ? v.author_url : '',
    category: typeof v.category === 'string' ? v.category : '',
    version: typeof v.version === 'string' ? v.version : '',
    license: typeof v.license === 'string' ? v.license : '',
    price: isRecord(v.price) && typeof v.price.amount === 'number'
      ? { amount: v.price.amount, currency: typeof v.price.currency === 'string' ? v.price.currency : 'USD' }
      : { amount: 0, currency: 'USD' },
    source: typeof v.source === 'string' ? v.source : 'community',
  };
}

/** The verified package behind a community listing: GET /api/bot-templates/package?key= */
export function getBotTemplatePackage(key: string): Promise<BotPackageDetail> {
  return getJson(`/api/bot-templates/package?key=${encodeURIComponent(key)}`, parseBotPackageDetail);
}

function parseBotPackageExport(v: unknown): BotPackageExport {
  if (!isRecord(v) || !isRecord(v.report)) throw new Error('malformed response: bot package export');
  const r = v.report;
  return {
    package_text: reqString(v.package_text, 'export.package_text'),
    package_path: reqString(v.package_path, 'export.package_path'),
    bots_json_entry_text: reqString(v.bots_json_entry_text, 'export.bots_json_entry_text'),
    sha256: reqString(v.sha256, 'export.sha256'),
    warnings: isStringArray(v.warnings) ? v.warnings : [],
    report: {
      skills_included: typeof r.skills_included === 'number' ? r.skills_included : 0,
      routines_included: typeof r.routines_included === 'number' ? r.routines_included : 0,
      memory_facts_stripped: typeof r.memory_facts_stripped === 'number' ? r.memory_facts_stripped : 0,
      channel_bindings_stripped: typeof r.channel_bindings_stripped === 'number' ? r.channel_bindings_stripped : 0,
      provider_model_stripped: r.provider_model_stripped === true,
      ssh_hosts_stripped: typeof r.ssh_hosts_stripped === 'number' ? r.ssh_hosts_stripped : 0,
      webhook_routines_skipped: isStringArray(r.webhook_routines_skipped) ? r.webhook_routines_skipped : [],
      email_routines_skipped: isStringArray(r.email_routines_skipped) ? r.email_routines_skipped : [],
      web_change_routines_skipped: isStringArray(r.web_change_routines_skipped) ? r.web_change_routines_skipped : [],
      routine_delivery_dropped: typeof r.routine_delivery_dropped === 'number' ? r.routine_delivery_dropped : 0,
      source_bot_missing: r.source_bot_missing === true,
    },
  };
}

/**
 * Prepare a community package for a locally published template:
 * POST /api/bot-templates/export-package. The server assembles the
 * package from the template + its source bot, scans it with the
 * seller-side shield (a Block finding fails the request with the
 * finding labels), and returns the package text, the pinned
 * bots.json entry, and the stripped-items report.
 */
function parseBotMarketplace(v: unknown): BotMarketplaceInfo {
  if (!isRecord(v) || v.installed !== true) return { installed: false };
  const withdrawal = isRecord(v.withdrawal)
    ? {
        reason: reqString(v.withdrawal, "reason"),
        at: typeof v.withdrawal.at === "number" ? v.withdrawal.at : 0,
      }
    : null;
  return {
    installed: true,
    key: typeof v.key === "string" ? v.key : undefined,
    version: typeof v.version === "string" ? v.version : undefined,
    author_handle: typeof v.author_handle === "string" ? v.author_handle : undefined,
    installed_at: typeof v.installed_at === "number" ? v.installed_at : undefined,
    update_available: typeof v.update_available === "string" ? v.update_available : null,
    withdrawal,
  };
}

export function getBotMarketplace(botId: string): Promise<BotMarketplaceInfo> {
  return getJson(`/api/bots/${encodeURIComponent(botId)}/marketplace`, parseBotMarketplace);
}

function parseMarketplaceUpdatePreview(v: unknown): MarketplaceUpdatePreview {
  if (!isRecord(v)) throw new Error("invalid marketplace update preview");
  return {
    key: reqString(v, "key"),
    from_version: reqString(v, "from_version"),
    to_version: reqString(v, "to_version"),
    parts: Array.isArray(v.parts)
      ? v.parts.filter(isRecord).map((p) => ({
          part: reqString(p, "part"),
          status: reqString(p, "status"),
          publisher_changed: p.publisher_changed === true,
          user_edited: p.user_edited === true,
        }))
      : [],
  };
}

export function getMarketplaceUpdate(botId: string): Promise<MarketplaceUpdatePreview> {
  return getJson(
    `/api/bots/${encodeURIComponent(botId)}/marketplace-update`,
    parseMarketplaceUpdatePreview,
  );
}

function parseMarketplaceUpdateResult(v: unknown): MarketplaceUpdateResult {
  if (!isRecord(v)) throw new Error("invalid marketplace update result");
  return {
    applied: isStringArray(v.applied) ? v.applied : [],
    skipped: Array.isArray(v.skipped)
      ? v.skipped.filter(isRecord).map((s) => ({
          part: reqString(s, "part"),
          reason: reqString(s, "reason"),
        }))
      : [],
    flagged: isStringArray(v.flagged) ? v.flagged : [],
    version: reqString(v, "version"),
  };
}

export function applyMarketplaceUpdate(botId: string): Promise<MarketplaceUpdateResult> {
  return sendJson("POST", "/api/bot-templates/apply-update", parseMarketplaceUpdateResult, {
    bot_id: botId,
  });
}

export function exportBotPackage(
  key: string,
  opts: { handle: string; authorName?: string; slug?: string; version?: string; license?: string; category?: string },
): Promise<BotPackageExport> {
  return sendJson(
    'POST',
    '/api/bot-templates/export-package',
    parseBotPackageExport,
    {
      key,
      handle: opts.handle,
      author_name: opts.authorName,
      slug: opts.slug,
      version: opts.version,
      license: opts.license,
      category: opts.category,
    },
  );
}

/**
 * Install a community listing: POST /api/bot-templates/use-community
 * {key} → the created bot. The server re-verifies the package
 * (SHA-256 pin, format, safety scan) and lands it with safe
 * defaults — skills/routines off, no connections.
 */
export function useCommunityBotTemplate(key: string): Promise<Bot> {
  return sendJson(
    'POST',
    '/api/bot-templates/use-community',
    (v) => parseBotBody(v, 'POST /api/bot-templates/use-community'),
    { key },
  );
}

/** Add a bot from a marketplace template: POST /api/bot-templates/{key}/use → the created bot. */
export function useBotTemplate(key: string): Promise<Bot> {
  return sendJson(
    'POST',
    `/api/bot-templates/${encodeURIComponent(key)}/use`,
    (v) => parseBotBody(v, 'POST /api/bot-templates/:key/use'),
  );
}

/* ---------------- MCP servers ------------------------------------------- */

function parseMcpServerStatus(v: unknown): McpServerStatus {
  if (!isRecord(v)) throw new Error('malformed response: mcp server entry');
  return {
    name: reqString(v.name, 'mcp.name'),
    command: typeof v.command === 'string' ? v.command : '',
    args: isStringArray(v.args) ? v.args : [],
    transport: typeof v.transport === 'string' ? v.transport : 'stdio',
    ...(typeof v.era === 'string' ? { era: v.era } : {}),
    url: typeof v.url === 'string' ? v.url : '',
    env_keys: isStringArray(v.env_keys) ? v.env_keys : [],
    header_keys: isStringArray(v.header_keys) ? v.header_keys : [],
    // Pre-Phase-1 backends omit disabled_tools — default to [].
    disabled_tools: isStringArray(v.disabled_tools) ? v.disabled_tools : [],
    disabled: v.disabled === true,
    running: v.running === true,
    tool_count: typeof v.tool_count === 'number' ? v.tool_count : 0,
    error: typeof v.error === 'string' ? v.error : null,
    stream_connected: v.stream_connected === true,
    tools_dirty: v.tools_dirty === true,
    recent_log: isStringArray(v.recent_log) ? v.recent_log : [],
    // Phase 1: pre-Phase-1 backends omit the field — those servers were
    // implicitly approved, so default to "approved", never to a state
    // that would nag the user over nothing.
    approval_state: typeof v.approval_state === 'string' ? v.approval_state : 'approved',
    catalog_id: typeof v.catalog_id === 'string' ? v.catalog_id : null,
    publisher: typeof v.publisher === 'string' ? v.publisher : null,
    license: typeof v.license === 'string' ? v.license : null,
    verified: v.verified === true,
    installed_version: typeof v.installed_version === 'string' ? v.installed_version : null,
    catalog_version: typeof v.catalog_version === 'string' ? v.catalog_version : null,
    update_available: v.update_available === true,
    // OAuth: absent unless the server is a hosted remote in the
    // OAuth flow; older backends omit it entirely.
    ...(isRecord(v.auth) && typeof v.auth.state === 'string'
      ? {
          auth: {
            kind: typeof v.auth.kind === 'string' ? v.auth.kind : 'oauth',
            state: v.auth.state,
            client_configured: v.auth.client_configured === true,
          },
        }
      : {}),
  };
}

function parseMcpServers(v: unknown): McpServerStatus[] {
  if (!isRecord(v) || !Array.isArray(v.servers)) throw new Error('malformed response: /api/mcp/servers');
  return v.servers.map(parseMcpServerStatus);
}

export async function getSidebarOrder(): Promise<string[]> {
  const res = await fetch(`${API_BASE}/api/sidebar/order`, {
    headers: { ...(await apiAuthHeaders()) },
  });
  if (!res.ok) return [];
  const body = (await res.json()) as { order?: string[] };
  return Array.isArray(body.order) ? body.order : [];
}

export async function setSidebarOrder(order: string[]): Promise<void> {
  await fetch(`${API_BASE}/api/sidebar/order`, {
    method: "PUT",
    headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
    body: JSON.stringify({ order }),
  });
}

export async function getSidebarPins(): Promise<string[]> {
  const res = await fetch(`${API_BASE}/api/sidebar/pins`, {
    headers: { ...(await apiAuthHeaders()) },
  });
  if (!res.ok) return [];
  const body = (await res.json()) as { pins?: string[] };
  return Array.isArray(body.pins) ? body.pins : [];
}

export async function setSidebarPins(pins: string[]): Promise<void> {
  await fetch(`${API_BASE}/api/sidebar/pins`, {
    method: "PUT",
    headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
    body: JSON.stringify({ pins }),
  });
}

/**
 * Save a connector credential via POST /api/connectors/{id}/token.
 * `access_token` is the manual-entry path (API-key connectors store
 * it directly); `code` runs the connector's verifying exchange step.
 * Throws an Error carrying the server's message on failure. The
 * credential itself is never logged or included in errors.
 */
export async function saveConnectorToken(
  id: string,
  payload: { access_token?: string; code?: string },
): Promise<void> {
  const res = await fetch(`${API_BASE}/api/connectors/${encodeURIComponent(id)}/token`, {
    method: "POST",
    headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
    body: JSON.stringify(payload),
  });
  if (!res.ok) {
    let message = `HTTP ${res.status}`;
    try {
      const body = (await res.json()) as { error?: string; message?: string };
      if (body.error) message = body.error;
      else if (body.message) message = body.message;
    } catch {
      // Keep the status-based message.
    }
    throw new Error(message);
  }
}

/* ------------------------------------------------------------------ */
/* Automatic user location (core contract:                          */
/* GET|PUT|DELETE /api/settings/user-location-auto)                  */
/* ------------------------------------------------------------------ */

export type AutoLocationSource = 'auto-os' | 'auto-browser' | 'auto-ip';

export interface AutoLocationRecord {
  label: string | null;
  lat: number | null;
  lon: number | null;
  source: AutoLocationSource | string | null;
  accuracy_m: number | null;
  accuracy_label: string | null;
  /** Unix seconds. */
  detected_at: number | null;
}

export interface UserLocationAutoState {
  enabled: boolean;
  auto: AutoLocationRecord | null;
  /** True while the core has at least one active location-triggered
   *  routine watching (geofence). Added by the core with location
   *  routines; older cores omit it, which parses as false. The App
   *  shell only polls the OS location while this is true. */
  location_watch_active: boolean;
}

function optFiniteNumber(v: unknown): number | null {
  return typeof v === 'number' && Number.isFinite(v) ? v : null;
}

function optNonEmptyString(v: unknown): string | null {
  return typeof v === 'string' && v.trim() ? v : null;
}

export function parseUserLocationAuto(v: unknown): UserLocationAutoState {
  if (!isRecord(v)) throw new Error('malformed response: /api/settings/user-location-auto');
  // Absent `enabled` defaults to true: no stored preference = enabled,
  // matching the contract's "absent record = enabled" rule.
  const enabled = typeof v.enabled === 'boolean' ? v.enabled : true;
  // Absent / non-boolean `location_watch_active` defaults to false:
  // an older core without location routines must never make the
  // shell poll the OS location.
  const location_watch_active =
    typeof v.location_watch_active === 'boolean' ? v.location_watch_active : false;
  let auto: AutoLocationRecord | null = null;
  if (isRecord(v.auto)) {
    auto = {
      label: optNonEmptyString(v.auto.label),
      lat: optFiniteNumber(v.auto.lat),
      lon: optFiniteNumber(v.auto.lon),
      source: optNonEmptyString(v.auto.source),
      accuracy_m: optFiniteNumber(v.auto.accuracy_m),
      accuracy_label: optNonEmptyString(v.auto.accuracy_label),
      detected_at: optFiniteNumber(v.auto.detected_at),
    };
  }
  return { enabled, auto, location_watch_active };
}

/** GET /api/settings/user-location-auto — auto-detection toggle + last auto record. */
export function getUserLocationAuto(): Promise<UserLocationAutoState> {
  return getJson('/api/settings/user-location-auto', parseUserLocationAuto);
}

/** PUT /api/settings/user-location-auto — report an OS-detected fix; core reverse-geocodes + stamps it. */
export function reportAutoLocation(report: {
  lat: number;
  lon: number;
  accuracy_m?: number | null;
}): Promise<UserLocationAutoState> {
  return sendJson('PUT', '/api/settings/user-location-auto', parseUserLocationAuto, {
    report: {
      source: 'auto-os',
      lat: report.lat,
      lon: report.lon,
      ...(typeof report.accuracy_m === 'number' && Number.isFinite(report.accuracy_m)
        ? { accuracy_m: report.accuracy_m }
        : {}),
    },
  });
}

export interface OsLocation {
  lat: number;
  lon: number;
  accuracy_m: number | null;
}

/**
 * Invoke the Tauri `get_os_location` command (Windows OS geolocation).
 * Follows getApiToken's lazy-import pattern. Returns null outside
 * Tauri, on `ok:false` (denied / unsupported / error), and on any
 * malformed reply — callers treat null as "no OS fix this time".
 */
export async function getOsLocation(): Promise<OsLocation | null> {
  try {
    const { invoke } = await import('@tauri-apps/api/core');
    const raw = await invoke<string>('get_os_location');
    const parsed: unknown = typeof raw === 'string' ? JSON.parse(raw) : raw;
    if (!isRecord(parsed) || parsed.ok !== true) return null;
    const lat = optFiniteNumber(parsed.lat);
    const lon = optFiniteNumber(parsed.lon);
    if (lat === null || lon === null) return null;
    return { lat, lon, accuracy_m: optFiniteNumber(parsed.accuracy_m) };
  } catch {
    return null;
  }
}

/**
 * One best-effort automatic-location refresh: read the core state,
 * and when auto-detection is enabled and the OS yields a fix, report
 * it back to core. Fail-soft by design — a 404 (core half not landed
 * yet), a denied OS prompt, or any other error is swallowed and the
 * promise resolves with whatever state could be read (or null).
 * No polling: the caller invokes this on app mount (App.tsx) — this
 * mount-time supply is how the user's location reaches core directly
 * in code, with no manual location surface in the UI.
 */
export async function refreshAutoLocation(): Promise<UserLocationAutoState | null> {
  try {
    const state = await getUserLocationAuto();
    if (!state.enabled) return state;
    const fix = await getOsLocation();
    if (!fix) return state;
    try {
      return await reportAutoLocation(fix);
    } catch {
      return state;
    }
  } catch {
    return null;
  }
}

export interface FacebookPersonalServerInfo {
  /** Absolute path of the bundled bridge binary (may not exist). */
  path: string | null;
  /** True when the bundled bridge binary is present on disk. */
  available: boolean;
  /** True when a saved Facebook login session (appstate.json) exists. */
  session_present: boolean;
}

/**
 * Where the bundled facebook-personal bridge lives + whether a login
 * session is saved. `available: false` means this build does not bundle
 * the bridge — callers must say so instead of writing an MCP config
 * that can never spawn.
 */
export async function getFacebookPersonalServer(): Promise<FacebookPersonalServerInfo> {
  const res = await fetch(`${API_BASE}/api/mcp/facebook-personal-server`, {
    headers: { ...(await apiAuthHeaders()) },
  });
  if (!res.ok) return { path: null, available: false, session_present: false };
  return (await res.json()) as FacebookPersonalServerInfo;
}

/** Validate a string→string record (env / headers). Throws on bad shapes. */
function parseStringRecord(v: unknown, field: string): Record<string, string> {
  if (!isRecord(v)) throw new Error(`malformed response: ${field} must be an object`);
  const out: Record<string, string> = {};
  for (const [k, e] of Object.entries(v)) {
    if (typeof e !== 'string') throw new Error(`malformed response: ${field}["${k}"] must be a string`);
    out[k] = e;
  }
  return out;
}

function optStringRecord(v: unknown, field: string): Record<string, string> | undefined {
  return v === undefined || v === null ? undefined : parseStringRecord(v, field);
}

/**
 * Parse a raw MCP server config object (catalog template, import-preview
 * result, deeplink payload) into an McpServerConfig. Phase 1: `headers`
 * and `disabled_tools` are carried EXPLICITLY — before this they survived
 * a round-trip only because the backend kept stored headers when the
 * field was empty. Unknown fields are dropped; missing core fields get
 * their transport-appropriate defaults (an http template has no command).
 */
export function parseMcpServerConfig(v: unknown): McpServerConfig {
  if (!isRecord(v)) throw new Error('malformed response: mcp server config');
  const cfg: McpServerConfig = {
    command: typeof v.command === 'string' ? v.command : '',
    args: isStringArray(v.args) ? [...v.args] : [],
    env: v.env === undefined || v.env === null ? {} : parseStringRecord(v.env, 'mcp.config.env'),
    disabled: v.disabled === true,
  };
  if (typeof v.transport === 'string') cfg.transport = v.transport;
  if (typeof v.url === 'string') cfg.url = v.url;
  const headers = optStringRecord(v.headers, 'mcp.config.headers');
  if (headers !== undefined) cfg.headers = headers;
  if (v.disabled_tools !== undefined && v.disabled_tools !== null) {
    if (!isStringArray(v.disabled_tools)) {
      throw new Error('malformed response: mcp.config.disabled_tools must be a string array');
    }
    cfg.disabled_tools = [...v.disabled_tools];
  }
  if (typeof v.vendored === 'string') cfg.vendored = v.vendored;
  return cfg;
}

/**
 * Serialize an McpServerConfig for a PUT/install body. The exact inverse
 * of parseMcpServerConfig: every field the config carries — including
 * `headers` and `disabled_tools` — is emitted, so a fetch → edit → save
 * round-trip is byte-for-value equal instead of silently dropping the
 * Phase 1 fields. Absent optionals stay absent (an omitted `headers`
 * means "keep the stored headers" to the backend, never "clear them").
 */
export function serializeMcpServerConfig(cfg: McpServerConfig): Record<string, unknown> {
  const out: Record<string, unknown> = {
    command: cfg.command,
    args: [...cfg.args],
    env: { ...cfg.env },
    disabled: cfg.disabled,
  };
  if (cfg.transport !== undefined) out.transport = cfg.transport;
  if (cfg.url !== undefined) out.url = cfg.url;
  if (cfg.headers !== undefined) out.headers = { ...cfg.headers };
  if (cfg.disabled_tools !== undefined) out.disabled_tools = [...cfg.disabled_tools];
  if (cfg.vendored !== undefined) out.vendored = cfg.vendored;
  return out;
}

export function listMcpServers(): Promise<McpServerStatus[]> {
  return getJson('/api/mcp/servers', parseMcpServers);
}

/**
 * Export the whole MCP setup as the ecosystem-standard
 * `{mcpServers: {…}}` document: GET /api/mcp/servers/export.
 * The backend blanks every env/header value (key names only), so
 * the document is safe to share or paste into another MCP client.
 */
export function exportMcpServers(): Promise<Record<string, unknown>> {
  return getJson('/api/mcp/servers/export', (v) => {
    if (!isRecord(v) || !isRecord(v.mcpServers)) throw new Error('malformed response: mcp export');
    return v;
  });
}

/**
 * Per-server config save: PUT /api/mcp/servers/{name} with ONE config
 * object (Phase 0 route). Carries `headers` + `disabled_tools` via the
 * serializer — this is the save path for tool toggles and approval-era
 * edits of EXISTING servers.
 */
export function saveMcpServer(name: string, config: McpServerConfig): Promise<void> {
  return sendJson('PUT', `/api/mcp/servers/${encodeURIComponent(name)}`, () => undefined,
    serializeMcpServerConfig(config));
}

export function saveMcpServers(servers: Record<string, McpServerConfig>): Promise<void> {
  return sendJson('PUT', '/api/mcp/servers', () => undefined, { mcp_servers: servers });
}

export function deleteMcpServer(name: string): Promise<void> {
  return sendJson('DELETE', `/api/mcp/servers/${encodeURIComponent(name)}`, () => undefined);
}

/**
 * Start the OAuth connect flow for a hosted MCP server:
 * GET /api/mcp/oauth/url → the vendor authorize URL to open in the
 * system browser. Rejects with the backend's message when the
 * vendor offers no dynamic registration and no client credentials
 * are stored yet (the row then shows the credentials form).
 */
export function getMcpOAuthUrl(name: string): Promise<string> {
  return getJson(`/api/mcp/oauth/url?server=${encodeURIComponent(name)}`, (v) => {
    if (!isRecord(v) || typeof v.url !== 'string') throw new Error('malformed response: mcp oauth url');
    return v.url;
  });
}

/** Store owner-supplied OAuth client credentials for a hosted server. */
export function postMcpOAuthClient(
  name: string,
  clientId: string,
  clientSecret: string,
): Promise<void> {
  return sendJson('POST', '/api/mcp/oauth/client', () => undefined, {
    server: name,
    client_id: clientId,
    client_secret: clientSecret,
  });
}

export function refreshMcpServer(name: string): Promise<number> {
  return sendJson('POST', `/api/mcp/servers/${encodeURIComponent(name)}/refresh`, (v) => {
    if (!isRecord(v) || typeof v.tool_count !== 'number') throw new Error('malformed response: mcp refresh');
    return v.tool_count;
  });
}

/* ---------------- MCP Phase 1: catalog / import / approval -------------- */

function parseMcpCatalogEntry(v: unknown): McpCatalogEntry {
  if (!isRecord(v)) throw new Error('malformed response: mcp catalog entry');
  const badge = typeof v.key_badge === 'string' ? v.key_badge : 'keyless';
  return {
    id: reqString(v.id, 'mcp.catalog.id'),
    name: reqString(v.name, 'mcp.catalog.name'),
    publisher: typeof v.publisher === 'string' ? v.publisher : '',
    verified: v.verified === true,
    featured: v.featured === true,
    category: typeof v.category === 'string' ? v.category : '',
    description: typeof v.description === 'string' ? v.description : '',
    license: typeof v.license === 'string' ? v.license : '',
    ...(typeof v.license_note === 'string' ? { license_note: v.license_note } : {}),
    key_badge: (['keyless', 'free_key', 'freemium', 'paid'] as const).includes(badge as never)
      ? (badge as McpCatalogEntry['key_badge'])
      : 'keyless',
    transport: v.transport === 'http' ? 'http' : v.transport === 'sse' ? 'sse' : 'stdio',
    version: typeof v.version === 'string' ? v.version : '',
    config_template: parseMcpServerConfig(v.config_template),
    required_secrets: Array.isArray(v.required_secrets)
      ? v.required_secrets.filter(isRecord).map((s) => ({
          name: reqString(s.name, 'mcp.catalog.secret.name'),
          description: typeof s.description === 'string' ? s.description : '',
          in: (s.in === 'header' ? 'header' : 'env') as 'env' | 'header',
        }))
      : [],
    risk_notes: isStringArray(v.risk_notes) ? v.risk_notes : [],
    ...(typeof v.tool_count_estimate === 'number' ? { tool_count_estimate: v.tool_count_estimate } : {}),
    ...(typeof v.source_url === 'string' ? { source_url: v.source_url } : {}),
    ...(isStringArray(v.domains) ? { domains: v.domains } : {}),
  };
}

function parseMcpCatalog(v: unknown): McpCatalog {
  if (!isRecord(v) || !Array.isArray(v.entries)) throw new Error('malformed response: /api/mcp/catalog');
  return {
    version: typeof v.version === 'number' ? v.version : 0,
    entries: v.entries.map(parseMcpCatalogEntry),
  };
}

/** The curated MCP catalog: GET /api/mcp/catalog. */
export function getMcpCatalog(): Promise<McpCatalog> {
  return getJson('/api/mcp/catalog', parseMcpCatalog);
}

function parseMcpImportPreview(v: unknown): McpImportPreview {
  if (!isRecord(v)) throw new Error('malformed response: /api/mcp/import/preview');
  return {
    dialect: typeof v.dialect === 'string' ? v.dialect : '',
    servers: Array.isArray(v.servers)
      ? v.servers.filter(isRecord).map((s) => ({
          name: reqString(s.name, 'mcp.import.server.name'),
          config: parseMcpServerConfig(s.config),
        }))
      : [],
    warnings: Array.isArray(v.warnings)
      ? v.warnings.filter(isRecord).map((w) => ({
          ...(typeof w.server === 'string' ? { server: w.server } : {}),
          message: typeof w.message === 'string' ? w.message : '',
        }))
      : [],
    blocked: Array.isArray(v.blocked)
      ? v.blocked.filter(isRecord).map((b) => ({
          ...(typeof b.server === 'string' ? { server: b.server } : {}),
          package: typeof b.package === 'string' ? b.package : '',
          reason: typeof b.reason === 'string' ? b.reason : '',
        }))
      : [],
  };
}

/**
 * Preview a pasted MCP config (any supported dialect, or a
 * dias://mcp/install deeplink — the backend accepts the deeplink text
 * directly): POST /api/mcp/import/preview. Malformed input rejects with
 * the backend's `{error}` message verbatim (via ApiHttpError),
 * exactly like every other sendJson failure in this file.
 */
export function previewMcpImport(text: string): Promise<McpImportPreview> {
  return sendJson('POST', '/api/mcp/import/preview', parseMcpImportPreview, { text });
}

/**
 * Install one NEW MCP server: POST /api/mcp/install. This must only ever
 * be called from the mandatory review modal (McpInstallReview) after the
 * user has seen the full command/URL, secrets and risk notes.
 */
export function installMcpServer(name: string, config: McpServerConfig): Promise<string[]> {
  return sendJson('POST', '/api/mcp/install', (v) => {
    if (!isRecord(v) || v.ok !== true) throw new Error('malformed response: /api/mcp/install');
    return isStringArray(v.warnings) ? v.warnings : [];
  }, { name, config: serializeMcpServerConfig(config) });
}

/* ---------------- CVE gate + 1-click install (plugin-install wave) -- */

/** One OSV finding, as the core's CVE gate reports it. */
export interface CveFinding {
  id: string;
  summary: string;
  /** Severity band: "critical" | "high" | "medium" | "low" | "unknown". */
  band: string;
  fixed_version?: string;
}

/**
 * CVE verdict for one installable config (mirrors the core's
 * `CveCheck`, tagged by `status`). `unchecked` means the check could
 * not be completed — it is never a pass.
 */
export interface CveCheck {
  status: "clean" | "warnings" | "blocked" | "not_applicable" | "unchecked";
  findings?: CveFinding[];
  reason?: string;
}

export function parseCveCheck(v: unknown): CveCheck {
  if (!isRecord(v)) return { status: "unchecked", reason: "malformed CVE response" };
  const status = (["clean", "warnings", "blocked", "not_applicable", "unchecked"] as const).includes(
    v.status as never,
  )
    ? (v.status as CveCheck["status"])
    : "unchecked";
  return {
    status,
    ...(Array.isArray(v.findings)
      ? {
          findings: v.findings.filter(isRecord).map((f) => ({
            id: typeof f.id === "string" ? f.id : "",
            summary: typeof f.summary === "string" ? f.summary : "",
            band: typeof f.band === "string" ? f.band : "unknown",
            ...(typeof f.fixed_version === "string" ? { fixed_version: f.fixed_version } : {}),
          })),
        }
      : {}),
    ...(typeof v.reason === "string" ? { reason: v.reason } : {}),
  };
}

/** Result of POST /api/mcp/install/preflight (200 even when blocked). */
export interface McpPreflight {
  ok: boolean;
  blocked: boolean;
  block_reason?: string;
  warnings: string[];
  cve: CveCheck;
}

function parseMcpPreflight(v: unknown): McpPreflight {
  if (!isRecord(v)) throw new Error('malformed response: /api/mcp/install/preflight');
  return {
    ok: v.ok === true,
    blocked: v.blocked === true,
    ...(typeof v.block_reason === "string" ? { block_reason: v.block_reason } : {}),
    warnings: isStringArray(v.warnings) ? v.warnings : [],
    cve: parseCveCheck(v.cve),
  };
}

/**
 * Preflight for the install review card: hygiene + CVE verdict for a
 * config, installing nothing. POST /api/mcp/install/preflight.
 */
export function preflightMcpInstall(name: string, config: McpServerConfig): Promise<McpPreflight> {
  return sendJson('POST', '/api/mcp/install/preflight', parseMcpPreflight, {
    name,
    config: serializeMcpServerConfig(config),
  });
}

/** Result of POST /api/mcp/install/oneclick. */
export interface McpOneClickResult {
  warnings: string[];
  enabled_for_bot?: string;
}

/**
 * Install through the strict 1-click gate (hygiene + CVE; blocked →
 * 403, unchecked → 409) and, when `botId` is given, enable the server
 * for that bot. POST /api/mcp/install/oneclick. Only ever called from
 * the mandatory review modal, after preflight.
 */
export function installMcpOneClick(
  name: string,
  config: McpServerConfig,
  botId?: string,
): Promise<McpOneClickResult> {
  return sendJson('POST', '/api/mcp/install/oneclick', (v) => {
    if (!isRecord(v) || v.ok !== true) throw new Error('malformed response: /api/mcp/install/oneclick');
    return {
      warnings: isStringArray(v.warnings) ? v.warnings : [],
      ...(typeof v.enabled_for_bot === "string" ? { enabled_for_bot: v.enabled_for_bot } : {}),
    };
  }, {
    name,
    config: serializeMcpServerConfig(config),
    ...(botId ? { bot_id: botId } : {}),
  });
}

/* ---------------- Official MCP Registry ----------------------------- */

export interface RegistryPackage {
  /** "npm" | "pypi" | "oci" | other. */
  ecosystem: string;
  identifier: string;
  version: string;
  transport: string;
  env_names: string[];
}

export interface RegistryRemote {
  transport: string;
  url: string;
  header_names: string[];
}

export interface RegistryServer {
  id: string;
  name?: string;
  description: string;
  repo_url?: string;
  version?: string;
  license?: string;
  packages: RegistryPackage[];
  remotes: RegistryRemote[];
  typosquat_warning?: string;
}

function parseRegistryServer(v: Record<string, unknown>): RegistryServer {
  return {
    id: reqString(v.id, 'mcp.registry.id'),
    ...(typeof v.name === "string" ? { name: v.name } : {}),
    description: typeof v.description === "string" ? v.description : '',
    ...(typeof v.repo_url === "string" ? { repo_url: v.repo_url } : {}),
    ...(typeof v.version === "string" ? { version: v.version } : {}),
    ...(typeof v.license === "string" && v.license !== '' ? { license: v.license } : {}),
    packages: Array.isArray(v.packages)
      ? v.packages.filter(isRecord).map((p) => ({
          ecosystem: typeof p.ecosystem === "string" ? p.ecosystem : '',
          identifier: typeof p.identifier === "string" ? p.identifier : '',
          version: typeof p.version === "string" ? p.version : '',
          transport: typeof p.transport === "string" ? p.transport : '',
          env_names: isStringArray(p.env_names) ? p.env_names : [],
        }))
      : [],
    remotes: Array.isArray(v.remotes)
      ? v.remotes.filter(isRecord).map((r) => ({
          transport: typeof r.transport === "string" ? r.transport : 'http',
          url: typeof r.url === "string" ? r.url : '',
          header_names: isStringArray(r.header_names) ? r.header_names : [],
        }))
      : [],
    ...(typeof v.typosquat_warning === "string" ? { typosquat_warning: v.typosquat_warning } : {}),
  };
}

/** Search the official MCP registry: GET /api/mcp/registry/search. */
export function searchMcpRegistry(query: string, limit = 20): Promise<RegistryServer[]> {
  const qs = `q=${encodeURIComponent(query)}&limit=${encodeURIComponent(String(limit))}`;
  return getJson(`/api/mcp/registry/search?${qs}`, (v) => {
    if (!isRecord(v) || !Array.isArray(v.results)) {
      throw new Error('malformed response: /api/mcp/registry/search');
    }
    return v.results.filter(isRecord).map(parseRegistryServer);
  });
}

/* ---------------- Plugin packages (dias.plugin manifests) ----------- */

export interface PluginComponent {
  name: string;
  /** "mcp" | "skill" | "instructions" | other, as the core labels it. */
  kind: string;
  cve?: CveCheck;
  /** Free-form scan verdict for non-MCP components (skills). */
  verdict?: string;
  detail?: string;
}

export interface PluginPreview {
  name?: string;
  version?: string;
  license?: string;
  description?: string;
  instructions?: string;
  components: PluginComponent[];
}

function parsePluginComponent(v: Record<string, unknown>): PluginComponent {
  const cveRaw = v.cve;
  const verdict =
    typeof v.verdict === "string"
      ? v.verdict
      : typeof v.scan_verdict === "string"
        ? v.scan_verdict
        : typeof v.status === "string"
          ? v.status
          : undefined;
  return {
    name: typeof v.name === "string" ? v.name : '',
    kind: typeof v.kind === "string" ? v.kind : typeof v.type === "string" ? v.type : '',
    ...(isRecord(cveRaw) ? { cve: parseCveCheck(cveRaw) } : {}),
    ...(verdict ? { verdict } : {}),
    ...(typeof v.detail === "string" ? { detail: v.detail } : {}),
  };
}

function parsePluginPreview(v: unknown): PluginPreview {
  if (!isRecord(v)) throw new Error('malformed response: plugin package');
  return {
    ...(typeof v.name === "string" ? { name: v.name } : {}),
    ...(typeof v.version === "string" ? { version: v.version } : {}),
    ...(typeof v.license === "string" ? { license: v.license } : {}),
    ...(typeof v.description === "string" ? { description: v.description } : {}),
    ...(typeof v.instructions === "string" ? { instructions: v.instructions } : {}),
    components: Array.isArray(v.components) ? v.components.filter(isRecord).map(parsePluginComponent) : [],
  };
}

/** Preview a plugin package manifest by URL: POST /api/plugins/preview. */
export function previewPluginPackage(url: string, botId: string): Promise<PluginPreview> {
  return sendJson('POST', '/api/plugins/preview', parsePluginPreview, { url, bot_id: botId });
}

/** Install a plugin package by URL (re-checked server-side): POST /api/plugins/install. */
export function installPluginPackage(url: string, botId: string): Promise<PluginPreview> {
  return sendJson('POST', '/api/plugins/install', parsePluginPreview, { url, bot_id: botId });
}

/** Result of POST /api/mcp/validate: a live connect + tools/list check. */
export interface McpValidation {
  ok: boolean;
  transport: string;
  /** Negotiated protocol era ("modern" | "legacy") when a connection was established. */
  era?: string;
  tools: string[];
  tool_count: number;
  warnings: string[];
  error?: string;
}

function parseMcpValidation(v: unknown, route: string): McpValidation {
  if (!isRecord(v)) throw new Error(`malformed response: ${route}`);
  return {
    ok: v.ok === true,
    transport: typeof v.transport === 'string' ? v.transport : '',
    ...(typeof v.era === 'string' ? { era: v.era } : {}),
    tools: isStringArray(v.tools) ? v.tools : [],
    tool_count: typeof v.tool_count === 'number' ? v.tool_count : 0,
    warnings: isStringArray(v.warnings) ? v.warnings : [],
    ...(typeof v.error === 'string' ? { error: v.error } : {}),
  };
}

/**
 * Live-validate one server config BEFORE install (real connect +
 * initialize + tools/list + schema sanity server-side; installs
 * nothing, writes no approval baseline): POST /api/mcp/validate.
 */
export function validateMcpServer(name: string, config: McpServerConfig): Promise<McpValidation> {
  return sendJson('POST', '/api/mcp/validate', (v) => parseMcpValidation(v, '/api/mcp/validate'),
    { name, config: serializeMcpServerConfig(config) });
}

/**
 * Health-check one INSTALLED server (live connect + tools/list
 * against its stored config): POST /api/mcp/servers/{name}/health.
 * Returns the same shape as validateMcpServer.
 */
export function testMcpServerInstalled(name: string): Promise<McpValidation> {
  return sendJson('POST', `/api/mcp/servers/${encodeURIComponent(name)}/health`,
    (v) => parseMcpValidation(v, '/api/mcp/servers/:name/health'));
}

/* ---------------- Skill marketplace (DiasMarketplace skills.json) ------ */

export interface SkillMarketEntry {
  name: string;
  publisher: string;
  description: string;
  license: string;
  category: string;
  source: string;
  kind: 'skill' | 'pack';
}

/** GET /api/skills/marketplace — the catalog repo's skills section. */
export function getSkillMarketplace(): Promise<{ skills: SkillMarketEntry[]; error?: string }> {
  return getJson('/api/skills/marketplace', (v) => {
    if (!isRecord(v) || !Array.isArray(v.skills)) throw new Error('malformed response: /api/skills/marketplace');
    return {
      skills: v.skills.filter(isRecord).map((s) => ({
        name: reqString(s.name, 'skills.marketplace.name'),
        publisher: typeof s.publisher === 'string' ? s.publisher : '',
        description: typeof s.description === 'string' ? s.description : '',
        license: typeof s.license === 'string' ? s.license : '',
        category: typeof s.category === 'string' ? s.category : '',
        source: reqString(s.source, 'skills.marketplace.source'),
        kind: (s.kind === 'pack' ? 'pack' : 'skill') as 'skill' | 'pack',
      })),
      ...(typeof v.error === 'string' ? { error: v.error } : {}),
    };
  });
}

/* ------------------------------------------------------------------ */
/* Per-bot custom skills ("add a skill from anywhere")                 */
/* ------------------------------------------------------------------ */

export interface BotCustomSkill {
  name: string;
  description: string;
  source: string;
  installed_at: number;
  enabled: boolean;
  file_count: number;
}

export interface SkillReviewFinding {
  severity: 'block' | 'warn';
  label: string;
  file: string | null;
}

export interface SkillReview {
  name: string;
  description: string;
  license: string | null;
  compatibility: string | null;
  allowed_tools: string | null;
  file_paths: string[];
  notes: string[];
  findings: SkillReviewFinding[];
  skipped: string[];
}

export interface RejectedSkillCandidate {
  name: string | null;
  folder: string | null;
  errors: string[];
  findings: SkillReviewFinding[];
}

export interface SkillPreview {
  preview_id: string | null;
  source: string;
  candidates: SkillReview[];
  rejected: RejectedSkillCandidate[];
}

function parseSkillFinding(v: unknown): SkillReviewFinding {
  if (!isRecord(v)) throw new Error('malformed response: skill finding');
  return {
    severity: v.severity === 'block' ? 'block' : 'warn',
    label: reqString(v.label, 'skill.finding.label'),
    file: typeof v.file === 'string' ? v.file : null,
  };
}

function stringList(v: unknown): string[] {
  return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : [];
}

function parseBotCustomSkill(v: unknown): BotCustomSkill {
  if (!isRecord(v)) throw new Error('malformed response: custom skill');
  return {
    name: reqString(v.name, 'customSkill.name'),
    description: typeof v.description === 'string' ? v.description : '',
    source: typeof v.source === 'string' ? v.source : '',
    installed_at: typeof v.installed_at === 'number' ? v.installed_at : 0,
    enabled: v.enabled === true,
    file_count: typeof v.file_count === 'number' ? v.file_count : 0,
  };
}

function parseSkillPreview(v: unknown): SkillPreview {
  if (!isRecord(v)) throw new Error('malformed response: skill preview');
  const candidates = Array.isArray(v.candidates)
    ? v.candidates.map((c) => {
        if (!isRecord(c)) throw new Error('malformed response: skill candidate');
        return {
          name: reqString(c.name, 'skill.candidate.name'),
          description: typeof c.description === 'string' ? c.description : '',
          license: typeof c.license === 'string' ? c.license : null,
          compatibility: typeof c.compatibility === 'string' ? c.compatibility : null,
          allowed_tools: typeof c.allowed_tools === 'string' ? c.allowed_tools : null,
          file_paths: Array.isArray(c.files)
            ? c.files
                .filter(isRecord)
                .map((f) => reqString(f.path, 'skill.candidate.file.path'))
            : [],
          notes: stringList(c.notes),
          findings: Array.isArray(c.findings) ? c.findings.map(parseSkillFinding) : [],
          skipped: stringList(c.skipped),
        } as SkillReview;
      })
    : [];
  const rejected = Array.isArray(v.rejected)
    ? v.rejected.map((r) => {
        if (!isRecord(r)) throw new Error('malformed response: rejected candidate');
        return {
          name: typeof r.name === 'string' ? r.name : null,
          folder: typeof r.folder === 'string' ? r.folder : null,
          errors: stringList(r.errors),
          findings: Array.isArray(r.findings) ? r.findings.map(parseSkillFinding) : [],
        } as RejectedSkillCandidate;
      })
    : [];
  return {
    preview_id: typeof v.preview_id === 'string' ? v.preview_id : null,
    source: typeof v.source === 'string' ? v.source : '',
    candidates,
    rejected,
  };
}

/** One evidence claim from a subagent result contract. */
export interface SubagentEvidence {
  claim: string;
  /** true = harness-verified; false = checked and did not hold;
   * null = not mechanically checkable. */
  verified: boolean | null;
}

/** A finished subagent's result contract (the only thing a parent
 * ever receives from a child run). */
export interface SubagentReportView {
  status: string;
  summary: string;
  evidence: SubagentEvidence[];
  errors: string[];
}

/** One background subagent job of a bot, from
 * GET /api/bots/{id}/subagent-jobs. Times are unix seconds. */
export interface BotSubagentJob {
  subagent_id: string;
  /** running | done | failed | interrupted */
  status: string;
  task: string;
  started_at: number;
  finished_at: number | null;
  report: SubagentReportView | null;
}

function parseSubagentReport(v: unknown): SubagentReportView | null {
  if (!isRecord(v)) return null;
  const evidence = Array.isArray(v.evidence)
    ? v.evidence.flatMap((e) => {
        if (!isRecord(e) || typeof e.claim !== 'string') return [];
        return [
          {
            claim: e.claim,
            verified: typeof e.verified === 'boolean' ? e.verified : null,
          },
        ];
      })
    : [];
  return {
    status: typeof v.status === 'string' ? v.status : '',
    summary: typeof v.summary === 'string' ? v.summary : '',
    evidence,
    errors: Array.isArray(v.errors)
      ? v.errors.filter((x): x is string => typeof x === 'string')
      : [],
  };
}

function parseBotSubagentJob(v: unknown): BotSubagentJob {
  if (!isRecord(v)) throw new Error('malformed response: subagent job');
  return {
    subagent_id: reqString(v.subagent_id, 'subagentJob.subagent_id'),
    status: typeof v.status === 'string' ? v.status : '',
    task: typeof v.task === 'string' ? v.task : '',
    started_at: typeof v.started_at === 'number' ? v.started_at : 0,
    finished_at: typeof v.finished_at === 'number' ? v.finished_at : null,
    report: parseSubagentReport(v.report),
  };
}

/** GET /api/bots/{id}/subagent-jobs — background jobs THIS bot spawned. */
export function getBotSubagentJobs(botId: string): Promise<BotSubagentJob[]> {
  return getJson(`/api/bots/${encodeURIComponent(botId)}/subagent-jobs`, (v) => {
    if (!isRecord(v) || !Array.isArray(v.jobs)) {
      throw new Error('malformed response: /subagent-jobs');
    }
    return v.jobs.map(parseBotSubagentJob);
  });
}

/* ---------------- Initiative-lite (proactive suggestion cards) ---------- */

/**
 * One proactive suggestion card (Initiative-lite), from
 * GET /api/bots/{id}/initiative. Grown server-side ONLY from durable
 * trouble signals (a failed/interrupted/partial background job, a
 * failing routine); at most one per conversation per day-part.
 * Accepting runs nothing by itself — the client sends `prompt`
 * through the ordinary message path as a normal turn.
 */
export interface InitiativeSuggestion {
  id: string;
  bot_id: string;
  session_id: string;
  /** job_failed | job_interrupted | job_partial | routine_failing | routine_reconnect */
  kind: string;
  title: string;
  detail: string;
  /** The exact user-message text Accept sends as a normal turn. */
  prompt: string;
  /** Unix seconds. */
  created_at: number;
  status: string;
}

export interface InitiativeSurface {
  enabled: boolean;
  suggestion: InitiativeSuggestion | null;
}

function parseInitiativeSuggestion(v: unknown): InitiativeSuggestion | null {
  if (!isRecord(v)) return null;
  return {
    id: reqString(v.id, 'initiative.id'),
    bot_id: typeof v.bot_id === 'string' ? v.bot_id : '',
    session_id: typeof v.session_id === 'string' ? v.session_id : '',
    kind: typeof v.kind === 'string' ? v.kind : '',
    title: typeof v.title === 'string' ? v.title : '',
    detail: typeof v.detail === 'string' ? v.detail : '',
    prompt: typeof v.prompt === 'string' ? v.prompt : '',
    created_at: typeof v.created_at === 'number' ? v.created_at : 0,
    status: typeof v.status === 'string' ? v.status : '',
  };
}

/**
 * GET /api/bots/{id}/initiative?session=… — the conversation's
 * current suggestion (the read itself materializes one when the
 * gates allow). `enabled: false` = suggestions are off for this
 * bot (global default + per-bot override resolved server-side).
 */
export function getInitiativeSuggestion(
  botId: string,
  sessionId: string,
): Promise<InitiativeSurface> {
  const q = `?session=${encodeURIComponent(sessionId)}`;
  return getJson(`/api/bots/${encodeURIComponent(botId)}/initiative${q}`, (v) => {
    if (!isRecord(v)) throw new Error('malformed response: /initiative');
    return {
      enabled: v.enabled === true,
      suggestion: parseInitiativeSuggestion(v.suggestion),
    };
  });
}

/**
 * POST …/initiative/{sid}/accept|dismiss — records the decision
 * ONLY. Accept deliberately has no server-side execution: the
 * caller sends the suggestion's prompt as a normal chat turn.
 */
export function decideInitiativeSuggestion(
  botId: string,
  suggestionId: string,
  decision: 'accept' | 'dismiss',
): Promise<void> {
  return sendJson(
    'POST',
    `/api/bots/${encodeURIComponent(botId)}/initiative/${encodeURIComponent(suggestionId)}/${decision}`,
    () => undefined,
    {},
    { auth: true },
  );
}

/** GET /api/settings/initiative — the global default (default off). */
export function getInitiativeSettings(): Promise<{ enabled: boolean }> {
  return getJson('/api/settings/initiative', (v) => {
    if (!isRecord(v) || !isRecord(v.config)) {
      throw new Error('malformed response: /settings/initiative');
    }
    return { enabled: v.config.enabled === true };
  });
}

/** PUT /api/settings/initiative — set the global default. */
export function setInitiativeSettings(enabled: boolean): Promise<{ enabled: boolean }> {
  return sendJson('PUT', '/api/settings/initiative', (v) => {
    if (!isRecord(v) || !isRecord(v.config)) {
      throw new Error('malformed response: PUT /settings/initiative');
    }
    return { enabled: v.config.enabled === true };
  }, { enabled }, { auth: true });
}

/**
 * PUT /api/bots/{id} with ONLY the initiative override — true/false
 * sets an explicit per-bot choice, null clears back to "follow the
 * global default". (The update route applies single-field patches;
 * BotPanel's full-draft save does not carry this field.)
 */
export function setBotInitiativeOverride(
  botId: string,
  enabled: boolean | null,
): Promise<Bot> {
  return sendJson(
    'PUT',
    `/api/bots/${encodeURIComponent(botId)}`,
    (v) => parseBotBody(v, 'PUT /api/bots/:id (initiative)'),
    { initiative_enabled: enabled },
    { auth: true },
  );
}

/** The global Proactive Messages config (core `ProactiveConfig`). */
export interface ProactiveSettings {
  enabled: boolean;
  /** Per-bot daily cap for proactive messages (server clamps 1..=50). */
  daily_cap: number;
}

function parseProactiveSettings(v: unknown, path: string): ProactiveSettings {
  if (!isRecord(v) || !isRecord(v.config)) {
    throw new Error(`malformed response: ${path}`);
  }
  return {
    enabled: v.config.enabled === true,
    daily_cap:
      typeof v.config.daily_cap === 'number' && Number.isFinite(v.config.daily_cap)
        ? v.config.daily_cap
        : 5,
  };
}

/** GET /api/settings/proactive — the global default (default off) + daily cap. */
export function getProactiveSettings(): Promise<ProactiveSettings> {
  return getJson('/api/settings/proactive', (v) =>
    parseProactiveSettings(v, '/settings/proactive'),
  );
}

/**
 * PUT /api/settings/proactive — REPLACES the whole config, so the
 * caller always sends both fields (the settings body is flat
 * `{enabled, daily_cap}`; the response nests it under `config`).
 * The server clamps `daily_cap` to 1..=50.
 */
export function setProactiveSettings(
  enabled: boolean,
  dailyCap: number,
): Promise<ProactiveSettings> {
  return sendJson(
    'PUT',
    '/api/settings/proactive',
    (v) => parseProactiveSettings(v, 'PUT /settings/proactive'),
    { enabled, daily_cap: dailyCap },
    { auth: true },
  );
}

/**
 * PUT /api/bots/{id} with ONLY the proactive override — true/false
 * sets an explicit per-bot choice, null clears back to "follow the
 * effective default" (Super Agent package, else the global setting).
 * Same single-field patch mechanism as setBotInitiativeOverride.
 */
export function setBotProactiveOverride(
  botId: string,
  enabled: boolean | null,
): Promise<Bot> {
  return sendJson(
    'PUT',
    `/api/bots/${encodeURIComponent(botId)}`,
    (v) => parseBotBody(v, 'PUT /api/bots/:id (proactive)'),
    { proactive_enabled: enabled },
    { auth: true },
  );
}

/**
 * PUT /api/bots/{id}/primary — designate this bot as the roster's
 * Primary Bot (the team's main point of contact), replacing any
 * previous designation. Owner action only; no bot tool can do this.
 */
export function setBotPrimary(botId: string): Promise<Bot> {
  return sendJson(
    'PUT',
    `/api/bots/${encodeURIComponent(botId)}/primary`,
    (v) => parseBotBody(v, 'PUT /api/bots/:id/primary'),
    undefined,
    { auth: true },
  );
}

/**
 * DELETE /api/bots/{id}/primary — clear the Primary Bot designation
 * when this bot holds it (no-op when another bot is primary).
 */
export function clearBotPrimary(botId: string): Promise<Bot> {
  return sendJson(
    'DELETE',
    `/api/bots/${encodeURIComponent(botId)}/primary`,
    (v) => parseBotBody(v, 'DELETE /api/bots/:id/primary'),
    undefined,
    { auth: true },
  );
}

/**
 * The Super Agent package as the server reports it after a toggle:
 * the profile flag plus the live state of each layer it bundles
 * (Goal Runner, initiative, external-agent dispatch grants).
 */
export interface SuperAgentView {
  enabled: boolean;
  goal_runner_enabled: boolean;
  initiative_enabled: boolean;
  external_agent_ids: string[];
}

function parseSuperAgentView(v: unknown): SuperAgentView {
  if (!isRecord(v)) throw new Error('malformed response: super_agent view');
  return {
    enabled: v.enabled === true,
    goal_runner_enabled: v.goal_runner_enabled === true,
    initiative_enabled: v.initiative_enabled === true,
    external_agent_ids: isStringArray(v.external_agent_ids) ? v.external_agent_ids : [],
  };
}

/**
 * PUT /api/bots/{id}/super-agent — flip the bot's whole Super Agent
 * package in one owner action: enabling turns the Goal Runner on,
 * sets the initiative override, and grants dispatch to every
 * registered external agent; disabling removes the whole package
 * (Goal Runner off with budgets kept, initiative override false,
 * dispatch grants cleared). Owner action only; no bot tool can do
 * this.
 */
export function setBotSuperAgent(
  botId: string,
  enabled: boolean,
): Promise<{ bot: Bot; superAgent: SuperAgentView }> {
  return sendJson(
    'PUT',
    `/api/bots/${encodeURIComponent(botId)}/super-agent`,
    (v) => {
      if (!isRecord(v) || !isRecord(v.bot) || !isRecord(v.super_agent)) {
        throw new Error('malformed response: PUT /api/bots/:id/super-agent');
      }
      return { bot: parseBot(v.bot), superAgent: parseSuperAgentView(v.super_agent) };
    },
    { enabled },
    { auth: true },
  );
}

/** GET /api/bots/{id}/custom-skills — skills installed on THIS bot only. */
export function getBotCustomSkills(botId: string): Promise<BotCustomSkill[]> {
  return getJson(`/api/bots/${encodeURIComponent(botId)}/custom-skills`, (v) => {
    if (!isRecord(v) || !Array.isArray(v.skills)) {
      throw new Error('malformed response: /custom-skills');
    }
    return v.skills.map(parseBotCustomSkill);
  });
}

export type SkillPreviewInput =
  | { url: string }
  | { text: string }
  | { local_path: string }
  | { files: Array<{ path: string; content: string }>; folder?: string };

/** POST /api/bots/{id}/custom-skills/preview — fetch + validate + scan. */
export function previewBotCustomSkill(
  botId: string,
  input: SkillPreviewInput,
): Promise<SkillPreview> {
  return sendJson(
    'POST',
    `/api/bots/${encodeURIComponent(botId)}/custom-skills/preview`,
    parseSkillPreview,
    input,
  );
}

/** POST /api/bots/{id}/custom-skills/install — installs DISABLED. */
export function installBotCustomSkill(
  botId: string,
  previewId: string,
  name: string,
): Promise<BotCustomSkill> {
  return sendJson(
    'POST',
    `/api/bots/${encodeURIComponent(botId)}/custom-skills/install`,
    parseBotCustomSkill,
    { preview_id: previewId, name },
  );
}

/** Result of the skill 1-click install route. */
export interface CustomSkillOneClickResult {
  installed: string[];
  rejected: Array<{ name?: string; reason: string }>;
}

/**
 * Install + enable every passing candidate from a skill source URL in
 * one step (same preview/stage/scan pipeline as the staged flow —
 * shield-blocked candidates still come back rejected):
 * POST /api/bots/{id}/custom-skills/install-oneclick.
 */
export function installCustomSkillOneClick(
  botId: string,
  url: string,
): Promise<CustomSkillOneClickResult> {
  return sendJson(
    'POST',
    `/api/bots/${encodeURIComponent(botId)}/custom-skills/install-oneclick`,
    (v) => {
      if (!isRecord(v)) throw new Error('malformed response: /custom-skills/install-oneclick');
      return {
        installed: Array.isArray(v.installed)
          ? v.installed
              .map((s) => (typeof s === "string" ? s : isRecord(s) && typeof s.name === "string" ? s.name : null))
              .filter((s): s is string => s !== null)
          : [],
        rejected: Array.isArray(v.rejected)
          ? v.rejected.filter(isRecord).map((r) => ({
              ...(typeof r.name === "string" ? { name: r.name } : {}),
              reason:
                typeof r.reason === "string"
                  ? r.reason
                  : Array.isArray(r.errors) && isStringArray(r.errors)
                    ? r.errors.join("; ")
                    : "",
            }))
          : [],
      };
    },
    { url },
  );
}

/** POST /api/bots/{id}/custom-skills/{name}/enabled */
export function setBotCustomSkillEnabled(
  botId: string,
  name: string,
  enabled: boolean,
): Promise<BotCustomSkill> {
  return sendJson(
    'POST',
    `/api/bots/${encodeURIComponent(botId)}/custom-skills/${encodeURIComponent(name)}/enabled`,
    parseBotCustomSkill,
    { enabled },
  );
}

/** DELETE /api/bots/{id}/custom-skills/{name} */
export function removeBotCustomSkill(botId: string, name: string): Promise<void> {
  return sendJson(
    'DELETE',
    `/api/bots/${encodeURIComponent(botId)}/custom-skills/${encodeURIComponent(name)}`,
    () => undefined,
  );
}

/**
 * Stage a marketplace skill through the EXISTING pipeline
 * (POST /api/skills/install or /install-pack): clone → security
 * scan → staging. Nothing is installed until approveStagedSkill.
 * Returns the staged skill names.
 */
export function stageMarketplaceSkill(entry: SkillMarketEntry): Promise<string[]> {
  const path = entry.kind === 'pack' ? '/api/skills/install-pack' : '/api/skills/install';
  return sendJson('POST', path, (v) => {
    if (!isRecord(v) || v.ok !== true) throw new Error(`malformed response: ${path}`);
    if (entry.kind === 'pack') {
      return Array.isArray(v.staged_skills)
        ? v.staged_skills.filter(isRecord).map((s) => reqString(s.name, 'skills.pack.staged.name'))
        : [];
    }
    return [reqString(v.name, 'skills.install.name')];
  }, { source: entry.source });
}

/** Approve one staged skill (the pipeline's human gate): POST /api/skills/staging/{name}/approve. */
export function approveStagedSkill(name: string): Promise<void> {
  return sendJson('POST', `/api/skills/staging/${encodeURIComponent(name)}/approve`, (v) => {
    if (!isRecord(v)) throw new Error('malformed response: skills staging approve');
  }, {});
}

/** One skill waiting in the staging area (GET /api/skills/staging). */
export interface StagedSkillInfo {
  name: string;
  source: string;
  staged_at: number;
  scan_verdict: string;
  scan_findings: string[];
}

function parseStagedSkills(v: unknown): StagedSkillInfo[] {
  if (!isRecord(v) || !Array.isArray(v.skills)) throw new Error('malformed response: /api/skills/staging');
  return v.skills.filter(isRecord).map((s) => ({
    name: reqString(s.name, 'staging.name'),
    source: typeof s.source === 'string' ? s.source : '',
    staged_at: typeof s.staged_at === 'number' ? s.staged_at : 0,
    scan_verdict: typeof s.scan_verdict === 'string' ? s.scan_verdict : '',
    scan_findings: Array.isArray(s.scan_findings) ? s.scan_findings.filter((f): f is string => typeof f === 'string') : [],
  }));
}

/** GET /api/skills/staging — every staged skill awaiting the owner's review (the Learnings queue). */
export function getStagedSkills(): Promise<StagedSkillInfo[]> {
  return getJson('/api/skills/staging', parseStagedSkills);
}

/** Reject one staged skill (deletes the staged files): POST /api/skills/staging/{name}/reject. */
export function rejectStagedSkill(name: string): Promise<void> {
  return sendJson('POST', `/api/skills/staging/${encodeURIComponent(name)}/reject`, (v) => {
    if (!isRecord(v)) throw new Error('malformed response: skills staging reject');
  }, {});
}

/* ---------------- Learned lessons (closed learning loop) ---------------- */

/** One durable per-bot lesson, as served by GET /api/bots/{id}/lessons. */
export interface BotLesson {
  id: string;
  text: string;
  kind: string;
  status: 'draft' | 'active' | 'archived' | string;
  source: string;
  tags: string[];
  created_at: number;
  updated_at: number;
  last_used_at: number;
  use_count: number;
  confidence: number;
}

/** A bot's lessons plus its learning on/off state. */
export interface BotLessonsResult {
  bot_id: string;
  learning_enabled: boolean;
  lessons: BotLesson[];
}

function parseBotLessons(v: unknown): BotLessonsResult {
  if (!isRecord(v) || !Array.isArray(v.lessons)) throw new Error('malformed response: /api/bots/{id}/lessons');
  return {
    bot_id: typeof v.bot_id === 'string' ? v.bot_id : '',
    learning_enabled: v.learning_enabled !== false,
    lessons: v.lessons.filter(isRecord).map((l) => ({
      id: reqString(l.id, 'lessons.id'),
      text: typeof l.text === 'string' ? l.text : '',
      kind: typeof l.kind === 'string' ? l.kind : '',
      status: typeof l.status === 'string' ? l.status : '',
      source: typeof l.source === 'string' ? l.source : '',
      tags: Array.isArray(l.tags) ? l.tags.filter((t): t is string => typeof t === 'string') : [],
      created_at: typeof l.created_at === 'number' ? l.created_at : 0,
      updated_at: typeof l.updated_at === 'number' ? l.updated_at : 0,
      last_used_at: typeof l.last_used_at === 'number' ? l.last_used_at : 0,
      use_count: typeof l.use_count === 'number' ? l.use_count : 0,
      confidence: typeof l.confidence === 'number' ? l.confidence : 0,
    })),
  };
}

/** GET /api/bots/{id}/lessons — every lesson this bot has learned, plus its learning switch. */
export function getBotLessons(botId: string): Promise<BotLessonsResult> {
  return getJson(`/api/bots/${encodeURIComponent(botId)}/lessons`, parseBotLessons);
}

/** Approve a draft lesson so it can be injected into future turns. */
export function approveBotLesson(botId: string, lessonId: string): Promise<void> {
  return sendJson('POST', `/api/bots/${encodeURIComponent(botId)}/lessons/${encodeURIComponent(lessonId)}/approve`, (v) => {
    if (!isRecord(v)) throw new Error('malformed response: lesson approve');
  }, {});
}

/** Reject a draft lesson (deletes it; it can never be injected). */
export function rejectBotLesson(botId: string, lessonId: string): Promise<void> {
  return sendJson('POST', `/api/bots/${encodeURIComponent(botId)}/lessons/${encodeURIComponent(lessonId)}/reject`, (v) => {
    if (!isRecord(v)) throw new Error('malformed response: lesson reject');
  }, {});
}

/** Delete one lesson of any status. */
export function deleteBotLesson(botId: string, lessonId: string): Promise<void> {
  return sendJson('DELETE', `/api/bots/${encodeURIComponent(botId)}/lessons/${encodeURIComponent(lessonId)}`, (v) => {
    if (!isRecord(v)) throw new Error('malformed response: lesson delete');
  });
}

/** Switch learning on/off for one bot (POST /api/bots/{id}/learning). */
export function setBotLearning(botId: string, enabled: boolean): Promise<void> {
  return sendJson('POST', `/api/bots/${encodeURIComponent(botId)}/learning`, (v) => {
    if (!isRecord(v)) throw new Error('malformed response: bot learning');
  }, { enabled });
}

/** One row of the unified Tasks view (GET /api/tasks). */
export interface TaskEntry {
  kind: 'subagent' | 'mcp_task' | 'routine' | 'shell' | 'meeting' | 'long_run' | 'goal_run' | string;
  id: string;
  title: string;
  bot_id: string | null;
  status: string;
  started_at: number;
  updated_at: number;
  budget_mins?: number;
  elapsed_work_secs?: number;
  remaining_budget_secs?: number;
  resume_count?: number;
  auto_resume?: boolean;
  can_resume?: boolean;
}

function parseTasks(v: unknown): TaskEntry[] {
  if (!isRecord(v) || !Array.isArray(v.tasks)) throw new Error('malformed response: /api/tasks');
  return v.tasks.filter(isRecord).map((t) => ({
    kind: typeof t.kind === 'string' ? t.kind : 'unknown',
    id: reqString(t.id, 'tasks.id'),
    title: typeof t.title === 'string' ? t.title : '',
    bot_id: typeof t.bot_id === 'string' ? t.bot_id : null,
    status: typeof t.status === 'string' ? t.status : '',
    started_at: typeof t.started_at === 'number' ? t.started_at : 0,
    updated_at: typeof t.updated_at === 'number' ? t.updated_at : 0,
    budget_mins: typeof t.budget_mins === 'number' ? t.budget_mins : undefined,
    elapsed_work_secs: typeof t.elapsed_work_secs === 'number' ? t.elapsed_work_secs : undefined,
    remaining_budget_secs: typeof t.remaining_budget_secs === 'number' ? t.remaining_budget_secs : undefined,
    resume_count: typeof t.resume_count === 'number' ? t.resume_count : undefined,
    auto_resume: typeof t.auto_resume === 'boolean' ? t.auto_resume : undefined,
    can_resume: typeof t.can_resume === 'boolean' ? t.can_resume : undefined,
  }));
}

/** GET /api/tasks — subagent jobs, MCP tasks, routines, shell jobs and meeting watches in one list. */
export function getTasks(): Promise<TaskEntry[]> {
  return getJson('/api/tasks', parseTasks);
}

/** POST /api/long-runs/{id}/resume — manually resume a stopped/interrupted long run. */
export function resumeLongRun(runId: string, extraMins?: number): Promise<{ ok: boolean }> {
  return sendJson(
    'POST',
    `/api/long-runs/${encodeURIComponent(runId)}/resume`,
    (v) => ({ ok: isRecord(v) && v.ok === true }),
    extraMins !== undefined ? { extra_mins: extraMins } : {},
  );
}

export interface DesktopStatus {
  paused: boolean;
  permissions: Record<string, 'allow' | 'deny'>;
}

export interface DesktopPreview {
  image_base64: string;
  mime: string;
  width: number;
  height: number;
  bytes: number;
  paused: boolean;
}

export interface DesktopElementInfo {
  element_id: string;
  name: string;
  control_type: string;
  automation_id: string;
  bounds: [number, number, number, number];
  center: [number, number];
}

/** GET /api/desktop/elements — accessibility snapshot for the Skydive overlay. */
export function getDesktopElements(): Promise<DesktopElementInfo[]> {
  return getJson('/api/desktop/elements', (v) => {
    if (!isRecord(v) || !isRecord(v.snapshot) || !Array.isArray(v.snapshot.elements)) {
      return [];
    }
    return v.snapshot.elements.filter(isRecord).map((e) => ({
      element_id: typeof e.element_id === 'string' ? e.element_id : '',
      name: typeof e.name === 'string' ? e.name : '',
      control_type: typeof e.control_type === 'string' ? e.control_type : '',
      automation_id: typeof e.automation_id === 'string' ? e.automation_id : '',
      bounds: (Array.isArray(e.bounds) ? e.bounds : [0, 0, 0, 0]) as [number, number, number, number],
      center: (Array.isArray(e.center) ? e.center : [0, 0]) as [number, number],
    }));
  });
}

export interface SkydiveSessionInfo {
  app?: { name: string; index: number; total: number; status: string; at: number };
  paused?: boolean;
  pointer?: [number, number, number];
  active: boolean;
  teach: boolean;
  actions: number;
  blocked: number;
}

function parseAppProgress(v: unknown): SkydiveSessionInfo["app"] {
  if (!isRecord(v)) return;
  const { name, index, total, status, at } = v;
  if (typeof name === "string" && typeof index === "number" && typeof total === "number" &&
      index >= 1 && index <= total && total <= 8 && typeof status === "string" && typeof at === "number") {
    return { name, index, total, status, at };
  }
}

function parseSkydiveSession(v: unknown): SkydiveSessionInfo {
  const s = isRecord(v) && isRecord(v.session) ? v.session : {};
  return {
    app: parseAppProgress(s.app_progress),
    paused: s.paused === true,
    pointer: Array.isArray(s.pointer) && s.pointer.length === 3 && s.pointer.every(Number.isFinite)
      ? [s.pointer[0], s.pointer[1], s.pointer[2]] : undefined,
    active: s.active === true,
    teach: s.teach === true,
    actions: typeof s.actions === 'number' ? s.actions : 0,
    blocked: typeof s.blocked === 'number' ? s.blocked : 0,
  };
}

export function skydiveStart(botId: string, teach: boolean, badge?: string, animate?: boolean): Promise<SkydiveSessionInfo> {
  return sendJson('POST', '/api/desktop/skydive/start', parseSkydiveSession, { bot_id: botId, teach, badge, animate });
}
export function skydiveStop(): Promise<SkydiveSessionInfo> {
  return sendJson('POST', '/api/desktop/skydive/stop', parseSkydiveSession, {});
}
export function skydiveSetTeach(teach: boolean): Promise<SkydiveSessionInfo> {
  return sendJson('POST', '/api/desktop/skydive/teach', parseSkydiveSession, { teach });
}
export function skydiveStatus(): Promise<SkydiveSessionInfo> {
  return getJson('/api/desktop/skydive/status', parseSkydiveSession);
}

export function getDesktopStatus(): Promise<DesktopStatus> {
  return getJson('/api/desktop/status', (v) => {
    if (!isRecord(v)) throw new Error('malformed response: /api/desktop/status');
    const perms: Record<string, 'allow' | 'deny'> = {};
    if (isRecord(v.permissions)) {
      for (const [k, val] of Object.entries(v.permissions)) {
        perms[k] = val === 'deny' ? 'deny' : 'allow';
      }
    }
    return { paused: v.paused === true, permissions: perms };
  });
}

export function setDesktopKillSwitch(paused: boolean): Promise<{ paused: boolean }> {
  return sendJson(
    'POST',
    '/api/desktop/kill-switch',
    (v) => ({ paused: isRecord(v) && v.paused === true }),
    { paused },
  );
}

export function updateDesktopPermissions(
  permissions: Record<string, 'allow' | 'deny'>,
): Promise<Record<string, 'allow' | 'deny'>> {
  return sendJson(
    'PUT',
    '/api/desktop/permissions',
    (v) => {
      const perms: Record<string, 'allow' | 'deny'> = {};
      if (isRecord(v) && isRecord(v.permissions)) {
        for (const [k, val] of Object.entries(v.permissions)) {
          perms[k] = val === 'deny' ? 'deny' : 'allow';
        }
      }
      return perms;
    },
    { permissions },
  );
}

export function captureDesktopPreview(): Promise<DesktopPreview> {
  return sendJson('POST', '/api/desktop/screenshot', (v) => {
    if (!isRecord(v) || !isRecord(v.preview)) throw new Error('malformed response: /api/desktop/screenshot');
    const p = v.preview;
    return {
      image_base64: typeof p.image_base64 === 'string' ? p.image_base64 : '',
      mime: typeof p.mime === 'string' ? p.mime : 'image/png',
      width: typeof p.width === 'number' ? p.width : 0,
      height: typeof p.height === 'number' ? p.height : 0,
      bytes: typeof p.bytes === 'number' ? p.bytes : 0,
      paused: p.paused === true,
    };
  }, {});
}

export interface CuaStatusInfo {
  reachable: boolean;
  docker_available: boolean;
  config: {
    endpoint: string;
    docker_image: string;
    container_name: string | null;
    has_api_key: boolean;
    vnc_url: string | null;
  };
}

export function getCuaStatus(): Promise<CuaStatusInfo> {
  return getJson('/api/cua/status', (v) => {
    if (!isRecord(v)) throw new Error('malformed response: /api/cua/status');
    const c = isRecord(v.config) ? v.config : {};
    return {
      reachable: v.reachable === true,
      docker_available: v.docker_available === true,
      config: {
        endpoint: typeof c.endpoint === 'string' ? c.endpoint : 'http://127.0.0.1:3211',
        docker_image: typeof c.docker_image === 'string' ? c.docker_image : 'trycua/cua-xfce:latest',
        container_name: typeof c.container_name === 'string' ? c.container_name : null,
        has_api_key: c.has_api_key === true,
        vnc_url: typeof c.vnc_url === 'string' ? c.vnc_url : null,
      },
    };
  });
}

export function saveCuaConfig(patch: {
  endpoint?: string;
  docker_image?: string;
  container_name?: string | null;
  api_key?: string | null;
  vnc_url?: string | null;
}): Promise<CuaStatusInfo['config']> {
  return sendJson(
    'PUT',
    '/api/cua/config',
    (v) => {
      const c = isRecord(v) && isRecord(v.config) ? v.config : {};
      return {
        endpoint: typeof c.endpoint === 'string' ? c.endpoint : 'http://127.0.0.1:3211',
        docker_image: typeof c.docker_image === 'string' ? c.docker_image : 'trycua/cua-xfce:latest',
        container_name: typeof c.container_name === 'string' ? c.container_name : null,
        has_api_key: c.has_api_key === true,
        vnc_url: typeof c.vnc_url === 'string' ? c.vnc_url : null,
      };
    },
    patch,
  );
}

export function startCuaSandbox(dockerImage?: string): Promise<{ ok: boolean; vnc_url: string | null }> {
  return sendJson(
    'POST',
    '/api/cua/sandbox/start',
    (v) => {
      const sb = isRecord(v) && isRecord(v.sandbox) ? v.sandbox : null;
      return {
        ok: isRecord(v) && v.ok === true,
        vnc_url: sb && typeof sb.vnc_url === 'string' ? sb.vnc_url : null,
      };
    },
    dockerImage ? { docker_image: dockerImage } : {},
  );
}

export function stopCuaSandbox(): Promise<{ ok: boolean }> {
  return sendJson(
    'POST',
    '/api/cua/sandbox/stop',
    (v) => ({ ok: isRecord(v) && v.ok === true }),
    {},
  );
}

export interface CodeExecResult {
  language: string;
  sandbox_used?: string;
  exit_code: number;
  success: boolean;
  duration_ms: number;
  stdout: string;
  stderr: string;
  artifacts: Array<{ path: string; bytes: number }>;
  error?: string;
}

/** POST /api/tools/run — invoke `code_exec` directly from the Studio drawer. */
export function runStudioCode(
  language: 'python' | 'javascript' | 'shell',
  code: string,
  sandbox: 'host' | 'docker' | 'auto' = 'host',
): Promise<CodeExecResult> {
  return sendJson(
    'POST',
    '/api/tools/run',
    (v) => {
      if (!isRecord(v)) throw new Error('malformed response: /api/tools/run');
      const r = isRecord(v.result) ? v.result : v;
      const arts = Array.isArray(r.artifacts)
        ? r.artifacts.filter(isRecord).map((a) => ({
            path: typeof a.path === 'string' ? a.path : '',
            bytes: typeof a.bytes === 'number' ? a.bytes : 0,
          }))
        : [];
      return {
        language: typeof r.language === 'string' ? r.language : language,
        sandbox_used: typeof r.sandbox_used === 'string' ? r.sandbox_used : undefined,
        exit_code: typeof r.exit_code === 'number' ? r.exit_code : -1,
        success: r.success === true,
        duration_ms: typeof r.duration_ms === 'number' ? r.duration_ms : 0,
        stdout: typeof r.stdout === 'string' ? r.stdout : '',
        stderr: typeof r.stderr === 'string' ? r.stderr : '',
        artifacts: arts,
        error: typeof r.error === 'string' ? r.error : typeof v.error === 'string' ? v.error : undefined,
      };
    },
    { name: 'code_exec', args: { language, code, sandbox } },
  );
}

function parseMcpServerTools(v: unknown): McpServerTool[] {
  if (!isRecord(v) || !Array.isArray(v.tools)) throw new Error('malformed response: mcp server tools');
  return v.tools.filter(isRecord).map((t) => ({
    name: reqString(t.name, 'mcp.tool.name'),
    dias_name: typeof t.dias_name === 'string' ? t.dias_name : '',
    description: typeof t.description === 'string' ? t.description : '',
    disabled: t.disabled === true,
  }));
}

/** Tools of one installed server, with per-tool disabled state. */
export function getMcpServerTools(name: string): Promise<McpServerTool[]> {
  return getJson(`/api/mcp/servers/${encodeURIComponent(name)}/tools`, parseMcpServerTools);
}

function parseMcpApproval(v: unknown): McpApprovalInfo {
  if (!isRecord(v)) throw new Error('malformed response: mcp server approval');
  let diff: McpApprovalDiff | undefined;
  if (isRecord(v.diff)) {
    const d = v.diff;
    diff = {
      config_changes: Array.isArray(d.config_changes)
        ? d.config_changes.filter(isRecord).map((c) => ({
            field: typeof c.field === 'string' ? c.field : '',
            from: typeof c.from === 'string' ? c.from : '',
            to: typeof c.to === 'string' ? c.to : '',
          }))
        : [],
      tools_added: isStringArray(d.tools_added) ? d.tools_added : [],
      tools_removed: isStringArray(d.tools_removed) ? d.tools_removed : [],
      tools_changed: isStringArray(d.tools_changed) ? d.tools_changed : [],
    };
  }
  return { state: typeof v.state === 'string' ? v.state : 'approved', ...(diff ? { diff } : {}) };
}

/** Approval state + pending diff for one installed server. */
export function getMcpApproval(name: string): Promise<McpApprovalInfo> {
  return getJson(`/api/mcp/servers/${encodeURIComponent(name)}/approval`, parseMcpApproval);
}

/** Approve the pending config/tool changes of one installed server. */
export function approveMcpServer(name: string): Promise<void> {
  return sendJson('POST', `/api/mcp/servers/${encodeURIComponent(name)}/approve`, (v) => {
    if (!isRecord(v) || v.ok !== true) throw new Error('malformed response: mcp approve');
  });
}

/* ---------------- Provider setup wizard ----------------------------------- */

/**
 * Backend contract (braining/core (Rust), extends webui API_CONTRACT.md):
 *   POST /api/providers/config -> { provider_id, api_key, model, base_url? } -> { ok: true }
 *   POST /api/providers/test   -> { provider_id } -> { ok: boolean, message: string }
 *
 * Keys are only ever sent to the backend; the client never persists them
 * (localStorage included).
 */
function parseOkFlag(v: unknown, path: string): void {
  if (!isRecord(v) || v.ok !== true) throw new Error(`malformed response: ${path}`);
}

/* ---------------- Provider-not-configured detection --------------------- */

/**
 * Exact `error` string the gateway returns from POST /api/chat when the
 * backend runs degraded because no AI provider key is configured
 * (`self._error(503, "agent brain not configured")` in braining/core (Rust) —
 * see `build_real_api`). The error-body reader keeps it intact on
 * `ApiHttpError.serverMessage`.
 */
export const PROVIDER_NOT_CONFIGURED_ERROR = 'agent brain not configured';

/**
 * True when `err` is the backend honestly reporting that chat cannot run
 * because no AI provider is configured (HTTP 503). The chat view uses this
 * to show a gentle "open Settings" prompt instead of the generic
 * backend-unreachable error.
 */
export function isProviderNotConfiguredError(err: unknown): err is ApiHttpError {
  return (
    isApiHttpError(err) &&
    err.status === 503 &&
    err.serverMessage === PROVIDER_NOT_CONFIGURED_ERROR
  );
}

/* ---------------- Ollama ----------------------------------------------- */

/**
 * Backend contract (braining/core (Rust), extends webui API_CONTRACT.md):
 *   GET /api/providers/ollama/status -> { running: boolean, models: string[] }
 *
 * Always answers 200 — `running: false` means Ollama is not installed,
 * not running, or unreachable on localhost:11434.
 */
export interface OllamaStatus {
  /** Whether the local Ollama daemon answered. */
  running: boolean;
  /** Installed model names (e.g. ["llama3.1", "codellama:7b"]). */
  models: string[];
}

function parseOllamaStatus(v: unknown): OllamaStatus {
  const path = 'GET /api/providers/ollama/status';
  if (!isRecord(v)) throw new Error(`malformed response: ${path}`);
  if (typeof v.running !== 'boolean') throw new Error(`malformed response: ${path} — running must be a boolean`);
  if (!isStringArray(v.models)) throw new Error(`malformed response: ${path} — models must be string[]`);
  return { running: v.running, models: v.models };
}

export function getOllamaStatus(): Promise<OllamaStatus> {
  return getJson('/api/providers/ollama/status', parseOllamaStatus);
}

interface SseState {
  text: string | null;
  sessionId: string;
  strategy: string;
  errors: Record<string, string>;
  /** Parallel-chat turn identity, captured from whichever event carries it. */
  turnId: string | null;
  seq: number | null;
  replyTo: string | null;
}

function captureTurnIdentity(data: Record<string, unknown>, st: SseState): void {
  if (typeof data.turn_id === 'string') st.turnId = data.turn_id;
  if (typeof data.seq === 'number') st.seq = data.seq;
  if (typeof data.reply_to === 'string') st.replyTo = data.reply_to;
}

/** Handle one parsed SSE event. Returns true on terminal `done`; throws on `error`. */
function handleSseEvent(name: string, data: unknown, onStatus: ((s: ChatStatus) => void) | undefined, st: SseState): boolean {
  if (name === 'status') {
    if (isRecord(data) && typeof data.phase === 'string') {
      captureTurnIdentity(data, st);
      onStatus?.({
        phase: data.phase,
        detail: typeof data.detail === 'string' ? data.detail : undefined,
        kind: typeof data.kind === 'string' ? data.kind : undefined,
        object: typeof data.object === 'string' ? data.object : undefined,
        turn_id: typeof data.turn_id === 'string' ? data.turn_id : undefined,
        seq: typeof data.seq === 'number' ? data.seq : undefined,
        reply_to: typeof data.reply_to === 'string' ? data.reply_to : undefined,
      });
    }
  } else if (name === 'message') {
    if (isRecord(data)) captureTurnIdentity(data, st);
    if (isRecord(data) && typeof data.text === 'string') st.text = data.text;
  } else if (name === 'done') {
    if (isRecord(data)) {
      captureTurnIdentity(data, st);
      if (typeof data.session_id === 'string') st.sessionId = data.session_id;
      if (typeof data.strategy === 'string') st.strategy = data.strategy;
      if (isRecord(data.errors)) st.errors = parseErrors(data.errors, 'errors');
    }
    return true;
  } else if (name === 'error') {
    throw new Error(isRecord(data) && typeof data.error === 'string' ? data.error : 'agent error');
  }
  return false;
}

/** Consume an SSE stream and resolve a ChatReply from its events. */
async function readSseReply(res: Response, req: ChatRequest, onStatus?: (s: ChatStatus) => void): Promise<ChatReply> {
  if (!res.body) throw new Error('server closed the stream');
  const reader = res.body.getReader();
  const decoder = new TextDecoder();
  const st: SseState = { text: null, sessionId: '', strategy: '', errors: {}, turnId: null, seq: null, replyTo: null };
  let eventName = '';
  let dataLines: string[] = [];
  let buffer = '';
  let finished = false;

  const dispatch = (): void => {
    const raw = dataLines.join('\n');
    dataLines = [];
    const name = eventName;
    eventName = '';
    if (name === '') return;
    let data: unknown;
    try {
      data = raw === '' ? undefined : (JSON.parse(raw) as unknown);
    } catch {
      throw new Error('malformed SSE event data');
    }
    if (handleSseEvent(name, data, onStatus, st)) finished = true;
  };

  try {
    while (!finished) {
      const { done, value } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });
      const lines = buffer.split('\n');
      buffer = lines.pop() ?? '';
      for (const rawLine of lines) {
        const line = rawLine.endsWith('\r') ? rawLine.slice(0, -1) : rawLine;
        if (line === '') dispatch();
        else if (line.startsWith('event:')) eventName = line.slice(6).trim();
        else if (line.startsWith('data:')) dataLines.push(line.startsWith('data: ') ? line.slice(6) : line.slice(5));
        /* `: comments` and other lines are ignored */
      }
    }
    dispatch(); // trailing event without a final blank line
  } finally {
    try { await reader.cancel(); } catch { /* already closed */ }
    reader.releaseLock();
  }

  if (st.text === null && !finished) throw new Error('stream ended before the reply completed');
  return {
    reply: st.text ?? '',
    session_id: st.sessionId || req.session_id || '',
    strategy: st.strategy || req.strategy || 'auto',
    errors: st.errors,
    turn_id: st.turnId ?? undefined,
    seq: st.seq ?? undefined,
    reply_to: st.replyTo ?? undefined,
  };
}

/**
 * POST /api/chat (SSE stream). Chat keeps its own 120s budget — a 10s default
 * would kill legitimate long model responses. Network/timeout failures throw
 * BackendUnreachableError (the timeout detail says "after 120s"); HTTP error
 * responses throw ApiHttpError.
 */
export async function postChat(req: ChatRequest, onStatus?: (s: ChatStatus) => void): Promise<ChatReply> {
  const res = await fetchWithTimeout(`${API_BASE}/api/chat`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', Accept: 'text/event-stream', ...(await apiAuthHeaders()) },
    body: JSON.stringify(req),
  }, CHAT_TIMEOUT_MS);
  if (!res.ok) await throwForFailedResponse(res);
  if ((res.headers.get('content-type') ?? '').includes('text/event-stream')) {
    return await readSseReply(res, req, onStatus);
  }
  let body: unknown;
  try {
    body = (await res.json()) as unknown;
  } catch {
    throw new Error('malformed response: /api/chat did not return JSON');
  }
  return parseChatReply(body);
}

/**
 * Ask a running turn to stop. With `turn_id` (parallel-chat), exactly
 * that one turn stops and its parallel siblings keep running; with
 * conversation ids only (`session_id` / `bot_id` / `group_id`), EVERY
 * turn flying for that conversation stops — the header/composer
 * Stop-all semantics. The server ends a turn at its next step
 * boundary — immediately while it is generating. Resolves false when
 * nothing is running under the given ids. Never throws: a failed
 * cancel just leaves the turn running.
 */
export async function cancelTurn(ids: {
  bot_id?: string;
  group_id?: string;
  session_id?: string;
  turn_id?: string;
}): Promise<boolean> {
  try {
    const res = await fetch(`${API_BASE}/api/turns/cancel`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', ...(await apiAuthHeaders()) },
      body: JSON.stringify(ids),
    });
    if (!res.ok) return false;
    const body = (await res.json()) as { cancelled?: unknown };
    return body.cancelled === true;
  } catch {
    return false;
  }
}

/** Whether a turn is currently running for a conversation. */
export interface TurnStatus {
  running: boolean;
}

export function parseTurnStatus(v: unknown): TurnStatus {
  if (!isRecord(v)) throw new Error('malformed response: /api/turns/status');
  return { running: v.running === true };
}

/**
 * GET /api/turns/status — is a turn running for this conversation
 * right now? Backed server-side by the same per-conversation turn
 * locks the chat/group routes acquire, so it sees turns started from
 * anywhere (another view, a channel, a cron fire). Conversation
 * views poll it on entry and lightly while open to render their
 * remote-busy state. Unknown ids answer `running: false`.
 */
export function getTurnStatus(ids: {
  bot_id?: string;
  group_id?: string;
  session_id?: string;
}): Promise<TurnStatus> {
  const params = new URLSearchParams();
  if (ids.session_id) params.set('session_id', ids.session_id);
  if (ids.group_id) params.set('group_id', ids.group_id);
  if (ids.bot_id) params.set('bot_id', ids.bot_id);
  const qs = params.toString();
  return getJson(`/api/turns/status${qs ? `?${qs}` : ''}`, parseTurnStatus);
}

/* ------------------------------------------------------------------ */
/* Interactive report pages (bot-created HTML artifacts)               */
/* ------------------------------------------------------------------ */

export interface ReportPage {
  title: string;
  slug: string;
  created_at: number;
  bytes: number;
}

function parseReportPage(v: unknown): ReportPage {
  if (!isRecord(v)) throw new Error('malformed response: page must be an object');
  return {
    title: reqString(v.title, 'page.title'),
    slug: reqString(v.slug, 'page.slug'),
    created_at: typeof v.created_at === 'number' ? v.created_at : 0,
    bytes: typeof v.bytes === 'number' ? v.bytes : 0,
  };
}

function parseReportPages(v: unknown): ReportPage[] {
  if (!isRecord(v)) throw new Error('malformed response: /api/pages');
  if (!Array.isArray(v.pages)) throw new Error('malformed response: /api/pages pages must be an array');
  return v.pages.map(parseReportPage);
}

/** List all bot-created report pages, newest first. */
export function listPages(): Promise<ReportPage[]> {
  return getJson('/api/pages', parseReportPages);
}

/** Delete a report page by slug. */
export function deletePage(slug: string): Promise<void> {
  return sendJson('DELETE', `/api/pages/${encodeURIComponent(slug)}`, () => undefined);
}

/**
 * Direct URL to view a page (also used by the PageViewer iframe).
 * An iframe cannot set headers, so when `token` is given it rides
 * as the scoped `?token=` parameter the core accepts on exactly
 * this GET shape (auth-tighten). Callers resolve the token via
 * getApiToken() first; without one the core honestly answers 401.
 */
export function pageUrl(slug: string, token?: string): string {
  const base = `${API_BASE}/api/pages/${encodeURIComponent(slug)}`;
  return token ? `${base}?token=${encodeURIComponent(token)}` : base;
}

/** Where the backend keeps all user data (provider keys, bots, channels). */
export function getDataDir(): Promise<string> {
  return getJson('/api/version', (v) => {
    if (!isRecord(v)) throw new Error('malformed response: /api/version');
    if (typeof v.data_dir !== 'string') throw new Error('malformed response: /api/version data_dir must be a string');
    return v.data_dir;
  });
}

/* ------------------------------------------------------------------ */
/* Bot Browser v2: pool status, live-view input/control, saved logins  */
/* ------------------------------------------------------------------ */

/** One bot's entry in the browser pool status (sidecar shape, read defensively). */
export interface BrowserBotStatus {
  bot_id: string;
  /** Pool tier: "hot" (page open), "warm" (context alive, no page), "cold"
   *  (profile on disk only — synthesized by `parseBrowserStatus` from the
   *  sidecar's cold report), or a future value. */
  tier: string;
  has_page: boolean;
  last_url?: string;
  /** Current page title (live entries; null when no page / unreadable). */
  title?: string | null;
  /** Last activity (live entries: the sidecar's `used_at_ms`). */
  used_at_ms?: number;
  /** Last activity for a cold entry: its saved session's mtime. */
  last_active_ms?: number;
  /** True while a human holds the controls for this bot. */
  control_held?: boolean;
  /** Pending help request (e.g. a login wall or 2FA the bot cannot pass alone). */
  help?: { reason: string; since_ms: number } | null;
  /** Wave 6: how the last help request ended when the user handed
   *  control back with an explicit outcome. Absent/null when no
   *  marked hand-back has happened (unmarked releases record
   *  nothing, exactly as before). */
  last_help_resolution?: {
    outcome: "done" | "skipped";
    reason: string;
    at_ms: number;
  } | null;
}

/** One cold bot's detail row from the sidecar's `cold_details`. */
export interface BrowserColdDetail {
  bot_id: string;
  last_url?: string;
  last_active_ms?: number | null;
}

/** Verbatim sidecar pool status; fields beyond `bots` are optional by contract. */
export interface BrowserPoolStatus {
  bots: BrowserBotStatus[];
  cold_bots?: unknown;
  cold_details?: BrowserColdDetail[];
  shards?: number;
  caps?: Record<string, unknown>;
  counts?: Record<string, unknown>;
  downloads?: unknown;
  help_requests?: unknown;
  control_held_bots?: unknown;
  last_help_resolutions?: unknown;
}

/** Parse one `last_help_resolution` record (Wave 6), defensively:
 *  an outcome that is not exactly "done"/"skipped" is not a
 *  resolution — it parses to null rather than being trusted. */
export function parseHelpResolution(
  raw: unknown,
): { outcome: "done" | "skipped"; reason: string; at_ms: number } | null {
  if (!isRecord(raw)) return null;
  if (raw.outcome !== "done" && raw.outcome !== "skipped") return null;
  return {
    outcome: raw.outcome,
    reason: typeof raw.reason === "string" ? raw.reason : "",
    at_ms: typeof raw.at_ms === "number" ? raw.at_ms : 0,
  };
}

export function parseBrowserStatus(v: unknown): BrowserPoolStatus {
  if (!isRecord(v)) return { bots: [] };
  const bots: BrowserBotStatus[] = [];
  if (Array.isArray(v.bots)) {
    for (const raw of v.bots) {
      if (!isRecord(raw) || typeof raw.bot_id !== 'string') continue;
      const help =
        isRecord(raw.help) && typeof raw.help.reason === 'string'
          ? {
              reason: raw.help.reason,
              since_ms: typeof raw.help.since_ms === 'number' ? raw.help.since_ms : 0,
            }
          : null;
      bots.push({
        bot_id: raw.bot_id,
        tier: typeof raw.tier === 'string' ? raw.tier : 'unknown',
        has_page: raw.has_page === true,
        ...(typeof raw.last_url === 'string' ? { last_url: raw.last_url } : {}),
        ...(typeof raw.title === 'string' || raw.title === null ? { title: raw.title } : {}),
        ...(typeof raw.used_at_ms === 'number' ? { used_at_ms: raw.used_at_ms } : {}),
        ...(typeof raw.control_held === 'boolean' ? { control_held: raw.control_held } : {}),
        help,
        // Only present when a marked hand-back actually happened —
        // entries without one keep their pre-Wave-6 shape exactly.
        ...(parseHelpResolution(raw.last_help_resolution)
          ? { last_help_resolution: parseHelpResolution(raw.last_help_resolution) }
          : {}),
      });
    }
  }
  // Cold bots (profile on disk, nothing live): the sidecar lists them
  // separately (`cold_bots` ids + `cold_details` rows), so synthesize
  // per-bot entries and merge them into `bots` — otherwise every
  // consumer's `bots.find(bot_id)` misses the most common state (an
  // idle bot with saved logins). A LIVE entry always wins: cold rows
  // for a bot that is also live are dropped. Malformed detail rows
  // are ignored individually.
  const coldDetails: BrowserColdDetail[] = [];
  if (Array.isArray(v.cold_details)) {
    for (const raw of v.cold_details) {
      if (!isRecord(raw) || typeof raw.bot_id !== 'string') continue;
      coldDetails.push({
        bot_id: raw.bot_id,
        ...(typeof raw.last_url === 'string' ? { last_url: raw.last_url } : {}),
        ...(typeof raw.last_active_ms === 'number' || raw.last_active_ms === null
          ? { last_active_ms: raw.last_active_ms }
          : {}),
      });
    }
  }
  // Pool-wide help/control state also exists for cold bots (it
  // survives cooling in the sidecar), but cold entries are
  // synthesized here and would otherwise lose it: merge the
  // top-level `help_requests` / `control_held_bots` into the cold
  // entries below. Malformed rows are ignored individually.
  const helpByBot = new Map<string, { reason: string; since_ms: number }>();
  if (Array.isArray(v.help_requests)) {
    for (const raw of v.help_requests) {
      if (!isRecord(raw) || typeof raw.bot_id !== 'string') continue;
      if (typeof raw.reason !== 'string') continue;
      helpByBot.set(raw.bot_id, {
        reason: raw.reason,
        since_ms: typeof raw.since_ms === 'number' ? raw.since_ms : 0,
      });
    }
  }
  const heldBots = new Set<string>();
  if (Array.isArray(v.control_held_bots)) {
    for (const raw of v.control_held_bots) {
      if (typeof raw === 'string') heldBots.add(raw);
    }
  }
  // Wave 6: hand-back resolutions are also pool-wide state (they
  // survive cooling in the sidecar), so merge them into the
  // synthesized cold entries the same way.
  const resolutionByBot = new Map<
    string,
    { outcome: "done" | "skipped"; reason: string; at_ms: number }
  >();
  if (Array.isArray(v.last_help_resolutions)) {
    for (const raw of v.last_help_resolutions) {
      if (!isRecord(raw) || typeof raw.bot_id !== 'string') continue;
      const parsed = parseHelpResolution(raw);
      if (parsed) resolutionByBot.set(raw.bot_id, parsed);
    }
  }
  const coldHelpControl = (botId: string) => ({
    help: helpByBot.get(botId) ?? null,
    ...(resolutionByBot.has(botId)
      ? { last_help_resolution: resolutionByBot.get(botId) }
      : {}),
    ...(heldBots.has(botId) ? { control_held: true } : {}),
  });
  const liveIds = new Set(bots.map((b) => b.bot_id));
  const detailedIds = new Set<string>();
  for (const detail of coldDetails) {
    if (liveIds.has(detail.bot_id) || detailedIds.has(detail.bot_id)) continue;
    detailedIds.add(detail.bot_id);
    bots.push({
      bot_id: detail.bot_id,
      tier: 'cold',
      has_page: false,
      ...(detail.last_url !== undefined ? { last_url: detail.last_url } : {}),
      ...(typeof detail.last_active_ms === 'number'
        ? { last_active_ms: detail.last_active_ms }
        : {}),
      ...coldHelpControl(detail.bot_id),
    });
  }
  if (Array.isArray(v.cold_bots)) {
    for (const raw of v.cold_bots) {
      if (typeof raw !== 'string' || liveIds.has(raw) || detailedIds.has(raw)) continue;
      detailedIds.add(raw);
      bots.push({
        bot_id: raw,
        tier: 'cold',
        has_page: false,
        ...coldHelpControl(raw),
      });
    }
  }
  return {
    bots,
    ...(v.cold_bots !== undefined ? { cold_bots: v.cold_bots } : {}),
    ...(v.cold_details !== undefined ? { cold_details: coldDetails } : {}),
    ...(typeof v.shards === 'number' ? { shards: v.shards } : {}),
    ...(isRecord(v.caps) ? { caps: v.caps } : {}),
    ...(isRecord(v.counts) ? { counts: v.counts } : {}),
    ...(v.downloads !== undefined ? { downloads: v.downloads } : {}),
    ...(v.help_requests !== undefined ? { help_requests: v.help_requests } : {}),
    ...(v.control_held_bots !== undefined ? { control_held_bots: v.control_held_bots } : {}),
    ...(v.last_help_resolutions !== undefined
      ? { last_help_resolutions: v.last_help_resolutions }
      : {}),
  };
}

/** GET /api/browser/status — the sidecar pool status, verbatim. */
export function getBrowserStatus(): Promise<BrowserPoolStatus> {
  return getJson('/api/browser/status', parseBrowserStatus);
}

/**
 * SSE URL for one bot's live browser frames (`event: frame`, JSON
 * data). EventSource cannot set headers, so when `token` is given
 * it rides as the scoped `?token=` parameter the core accepts on
 * exactly this GET shape (auth-tighten). Callers resolve the token
 * via getApiToken() first.
 */
/** SSE URL for the Skydive live desktop stream (`event: frame`). */
export function desktopStreamUrl(token?: string): string {
  const base = `${API_BASE}/api/desktop/stream`;
  return token ? `${base}?token=${encodeURIComponent(token)}` : base;
}

export function browserViewUrl(botId: string, token?: string): string {
  const base = `${API_BASE}/api/browser/view?bot_id=${encodeURIComponent(botId)}`;
  return token ? `${base}&token=${encodeURIComponent(token)}` : base;
}

/** Pointer/keyboard/takeover messages accepted by POST /api/browser/view/input. */
export type BrowserViewInput =
  | {
      bot_id: string;
      type: 'input';
      kind: 'mouse';
      action: 'down' | 'up' | 'move' | 'wheel';
      x: number;
      y: number;
      button?: string;
      deltaX?: number;
      deltaY?: number;
    }
  | { bot_id: string; type: 'input'; kind: 'key'; key: string; text?: string }
  | { bot_id: string; type: 'take' }
  | {
      bot_id: string;
      type: 'release';
      /** Wave 6 hand-back outcome: present only from the hand-back
       *  window's two buttons; a plain release omits it entirely. */
      help_outcome?: 'done' | 'skipped';
    };

/** POST /api/browser/view/input — one viewer input or control message. */
export function postBrowserViewInput(input: BrowserViewInput): Promise<void> {
  return sendJson('POST', '/api/browser/view/input', (v) => parseOkFlag(v, 'POST /api/browser/view/input'), input);
}

/** A saved site login as the API exposes it — passwords are never returned. */
export interface BrowserLogin {
  host: string;
  username: string;
}

/** GET /api/browser/logins — saved site logins (host + username only). */
export function listBrowserLogins(): Promise<BrowserLogin[]> {
  return getJson('/api/browser/logins', (v) => {
    if (!Array.isArray(v)) throw new Error('malformed response: /api/browser/logins');
    return v.filter(isRecord).map((e) => ({
      host: reqString(e.host, 'login.host'),
      username: reqString(e.username, 'login.username'),
    }));
  });
}

/** POST /api/browser/logins — save (or replace) one site login. */
export function saveBrowserLogin(host: string, username: string, password: string): Promise<void> {
  return sendJson('POST', '/api/browser/logins', (v) => parseOkFlag(v, 'POST /api/browser/logins'), { host, username, password });
}

/** DELETE /api/browser/logins/{host} — forget one saved site login. */
export function deleteBrowserLogin(host: string): Promise<void> {
  return sendJson('DELETE', `/api/browser/logins/${encodeURIComponent(host)}`, (v) => parseOkFlag(v, 'DELETE /api/browser/logins'));
}

/* ---------------- Bot-to-bot DMs (cold-DM inbox) ---------------- */

/**
 * One bot-to-bot DM from `GET /api/bot-dms` (the global inbox: DMs
 * between bots that share no group). Most persisted rows are DMs
 * that were actually sent; a send the secret shield blocks now also
 * persists — as a metadata-only refusal record with status
 * "blocked", empty task/context and a null reply — so the owner can
 * see it here. The blocked message's content is never stored; only
 * the secret's class (`block_class`) and where the send started
 * (`block_origin`) are kept. Read-only: the owner observes
 * bot-to-bot traffic; there is no reply/intervene verb on this
 * surface.
 */
export interface BotDmView {
  id: string;
  from_bot_id: string;
  from_bot_name: string;
  to_bot_id: string;
  to_bot_name: string;
  task: string;
  context: string;
  reply: string | null;
  /** "pending" | "replied" | "timeout" | "failed" | "blocked" (core DmStatus). */
  status: string;
  created_at: number;
  ack_text: string | null;
  /** Secret class the shield detected on a blocked send, else null. */
  block_class: string | null;
  /** Where a blocked send started ("direct" | "routine"), else null. */
  block_origin: string | null;
}

export function parseBotDms(v: unknown): BotDmView[] {
  if (!isRecord(v)) throw new Error("malformed response: /api/bot-dms");
  return (Array.isArray(v.dms) ? v.dms : [])
    .filter(isRecord)
    .map((d) => ({
      id: typeof d.id === "string" ? d.id : "",
      from_bot_id: typeof d.from_bot_id === "string" ? d.from_bot_id : "",
      from_bot_name: typeof d.from_bot_name === "string" ? d.from_bot_name : "",
      to_bot_id: typeof d.to_bot_id === "string" ? d.to_bot_id : "",
      to_bot_name: typeof d.to_bot_name === "string" ? d.to_bot_name : "",
      task: typeof d.task === "string" ? d.task : "",
      context: typeof d.context === "string" ? d.context : "",
      reply: typeof d.reply === "string" && d.reply !== "" ? d.reply : null,
      status: typeof d.status === "string" ? d.status : "",
      created_at: typeof d.created_at === "number" ? d.created_at : 0,
      ack_text: typeof d.ack_text === "string" && d.ack_text !== "" ? d.ack_text : null,
      block_class: typeof d.block_class === "string" ? d.block_class : null,
      block_origin: typeof d.block_origin === "string" ? d.block_origin : null,
    }))
    .filter((d) => d.id !== "");
}

/** GET /api/bot-dms — the global cold-DM inbox, oldest first. */
export function getBotDms(): Promise<BotDmView[]> {
  return getJson("/api/bot-dms", parseBotDms);
}

/* ---------------- Price watches (Deal Watcher owner surface) ------------- */

export interface PriceWatchView {
  id: string;
  url: string;
  note: string;
  created_at: number;
  last_checked_at: number | null;
  last_price: number | null;
  last_currency: string | null;
  last_status: string | null;
  last_error: string | null;
  target_price: number | null;
  /** Latest observed stock state; null when the core has not recorded one. */
  last_stock: "in_stock" | "out_of_stock" | null;
}

export interface PriceRestockView {
  id: string;
  watch_id: string;
  bot_id: string;
  url: string;
  note: string;
  price: number | null;
  currency: string | null;
  created_at: number;
  seen: boolean;
}

export interface PriceAlertView {
  id: string;
  watch_id: string;
  url: string;
  note: string;
  old_price: number | null;
  new_price: number | null;
  target_price: number | null;
  currency: string | null;
  created_at: number;
  seen: boolean;
}

function parsePriceWatch(v: unknown): PriceWatchView | null {
  if (!isRecord(v) || typeof v.id !== "string" || typeof v.url !== "string") return null;
  const num = (x: unknown): number | null => (typeof x === "number" ? x : null);
  const str = (x: unknown): string | null => (typeof x === "string" ? x : null);
  return {
    id: v.id,
    url: v.url,
    note: str(v.note) ?? "",
    created_at: num(v.created_at) ?? 0,
    last_checked_at: num(v.last_checked_at),
    last_price: num(v.last_price),
    last_currency: str(v.last_currency),
    last_status: str(v.last_status),
    last_error: str(v.last_error),
    target_price: num(v.target_price),
    last_stock:
      v.last_stock === "in_stock" || v.last_stock === "out_of_stock"
        ? v.last_stock
        : null,
  };
}

function parsePriceRestock(v: unknown): PriceRestockView | null {
  if (!isRecord(v) || typeof v.id !== "string") return null;
  const num = (x: unknown): number | null => (typeof x === "number" ? x : null);
  const str = (x: unknown): string | null => (typeof x === "string" ? x : null);
  return {
    id: v.id,
    watch_id: str(v.watch_id) ?? "",
    bot_id: str(v.bot_id) ?? "",
    url: str(v.url) ?? "",
    note: str(v.note) ?? "",
    price: num(v.price),
    currency: str(v.currency),
    created_at: num(v.created_at) ?? 0,
    seen: v.seen === true,
  };
}

function parsePriceAlert(v: unknown): PriceAlertView | null {
  if (!isRecord(v) || typeof v.id !== "string") return null;
  const num = (x: unknown): number | null => (typeof x === "number" ? x : null);
  const str = (x: unknown): string | null => (typeof x === "string" ? x : null);
  return {
    id: v.id,
    watch_id: str(v.watch_id) ?? "",
    url: str(v.url) ?? "",
    note: str(v.note) ?? "",
    old_price: num(v.old_price),
    new_price: num(v.new_price),
    target_price: num(v.target_price),
    currency: str(v.currency),
    created_at: num(v.created_at) ?? 0,
    seen: v.seen === true,
  };
}

function parsePriceWatchesBody(v: unknown): {
  watches: PriceWatchView[];
  alerts: PriceAlertView[];
  restocks: PriceRestockView[];
} {
  if (!isRecord(v)) throw new Error("malformed response: /api/bots/:id/price-watches");
  const watches = Array.isArray(v.watches)
    ? v.watches.map(parsePriceWatch).filter((w): w is PriceWatchView => w !== null)
    : [];
  const alerts = Array.isArray(v.alerts)
    ? v.alerts.map(parsePriceAlert).filter((a): a is PriceAlertView => a !== null)
    : [];
  // Older cores do not send `restocks` yet — default to none.
  const restocks = Array.isArray(v.restocks)
    ? v.restocks.map(parsePriceRestock).filter((r): r is PriceRestockView => r !== null)
    : [];
  return { watches, alerts, restocks };
}

/** GET /api/bots/{id}/price-watches — the bot's deal watches + alerts. */
export function getBotPriceWatches(
  botId: string,
): Promise<{ watches: PriceWatchView[]; alerts: PriceAlertView[]; restocks: PriceRestockView[] }> {
  return getJson(`/api/bots/${encodeURIComponent(botId)}/price-watches`, parsePriceWatchesBody);
}

/** POST …/price-watches/alerts/{alertId}/seen — recording only. */
export function markPriceAlertSeen(botId: string, alertId: string): Promise<void> {
  return sendJson(
    "POST",
    `/api/bots/${encodeURIComponent(botId)}/price-watches/alerts/${encodeURIComponent(alertId)}/seen`,
    () => undefined,
    {},
  );
}

/* ---------------- Approvals: permission broker + consent ---------------- */

/**
 * A pending decision from `GET /api/approvals`. Broker pendings carry
 * the rich fields (bot_id, class, kind, summary — core-authored text,
 * never a raw args dump); legacy gate pendings carry only
 * id/tool/args_digest, normalized here to kind "broker" with a null
 * summary (the card then shows the tool name alone, never the legacy
 * args digest).
 */
export interface ApprovalPending {
  id: string;
  tool: string;
  bot_id: string | null;
  session_id: string | null;
  /** Brokered class ("shell", "outbound_send", …) or null for legacy pendings. */
  class: string | null;
  kind: "broker" | "consent";
  /** Server-provided summary: broker = class summary; consent = bare hostname token. */
  summary: string | null;
  /** Structured payment facts (class "payment" only; null otherwise). */
  payment: ApprovalPaymentDetails | null;
  /** Plan steps awaiting approval (class "plan_gate" only, P3; null otherwise). */
  plan_steps: string[] | null;
  created_at: number;
  expires_at: number;
  review: ApprovalReview | null;
}

/**
 * Structured payment facts the core extracted from the call args
 * (payment-card polish, 2026-11-08). Every field is nullable: the
 * amount is the call's own value verbatim (never rescaled — a
 * connector's minor units stay as given), the currency an ISO-style
 * code, the description one plain line (falling back server-side to
 * the human action phrase, e.g. "Charge a card via Stripe").
 */
export interface ApprovalPaymentDetails {
  amount: string | null;
  currency: string | null;
  description: string | null;
}

export function parseApprovalPayment(v: unknown): ApprovalPaymentDetails | null {
  if (!isRecord(v)) return null;
  const str = (x: unknown): string | null =>
    typeof x === "string" && x.trim() !== "" ? x : null;
  const details: ApprovalPaymentDetails = {
    amount: str(v.amount),
    currency: str(v.currency),
    description: str(v.description),
  };
  return details.amount === null && details.currency === null && details.description === null
    ? null
    : details;
}

export type ApprovalReview =
  | { status: "ok"; verdict: string; reason: string; rules: string[] }
  | { status: "unavailable" };

export function parseApprovalReview(v: unknown): ApprovalReview | null {
  if (!isRecord(v)) return null;
  if (v.status === "unavailable") return { status: "unavailable" };
  if (v.status === "ok") {
    return {
      status: "ok",
      verdict: typeof v.verdict === "string" ? v.verdict : "",
      reason: typeof v.reason === "string" ? v.reason : "",
      rules: Array.isArray(v.rules) ? v.rules.filter((r): r is string => typeof r === "string") : [],
    };
  }
  return null;
}

/**
 * One answerable field of an owner question, parsed from an
 * elicitation `requestedSchema` property. `enum` properties carry
 * their options (the exact JSON value to send back + a display
 * label from `enumNames` when the server provided one).
 */
export interface ApprovalQuestionField {
  /** Schema property name — the response is keyed by it. */
  name: string;
  /** Display label: the schema `title`, else the property name. */
  label: string;
  kind: "enum" | "boolean" | "number" | "text";
  options: { value: unknown; label: string }[] | null;
  required: boolean;
  description: string | null;
}

/**
 * One entry of a question's `input_requests` map (MRTR): an
 * elicitation-style request from the MCP server, keyed by the
 * server-chosen request key. `fields` is null when the request
 * carries no `requestedSchema` — the owner then answers with one
 * free-text value. `url` is set for URL-mode elicitations (the
 * owner completes the step at that address; the answer itself is
 * an optional note).
 */
export interface ApprovalQuestionRequest {
  key: string;
  message: string | null;
  url: string | null;
  fields: ApprovalQuestionField[] | null;
}

/**
 * A parked owner question from the snapshot's additive `questions`
 * key (MRTR, MCP dual-era Wave 3): a tool asked its owner for more
 * input mid-call. NOT an approval — answering sends the owner's
 * input back so the call can retry; declining fails the call.
 * Mirrors `questions_snapshot()` in
 * braining/core/src/server/approvals.rs.
 */
export interface ApprovalQuestion {
  id: string;
  bot_id: string | null;
  session_id: string | null;
  tool: string;
  /** Server-extracted prompt lines (one per request, in key order). */
  messages: string[];
  requests: ApprovalQuestionRequest[];
  created_at: number;
  expires_at: number;
}

function enumOptionLabel(value: unknown): string {
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  if (value === null) return "null";
  return JSON.stringify(value);
}

function parseQuestionField(
  name: string,
  raw: unknown,
  required: boolean,
): ApprovalQuestionField {
  const rec = isRecord(raw) ? raw : {};
  const label =
    typeof rec.title === "string" && rec.title.trim() !== "" ? rec.title : name;
  const description =
    typeof rec.description === "string" && rec.description.trim() !== ""
      ? rec.description
      : null;
  if (Array.isArray(rec.enum) && rec.enum.length > 0) {
    const names = Array.isArray(rec.enumNames) ? rec.enumNames : [];
    return {
      name,
      label,
      kind: "enum",
      required,
      description,
      options: rec.enum.map((value, i) => ({
        value,
        label:
          typeof names[i] === "string" && names[i] !== ""
            ? (names[i] as string)
            : enumOptionLabel(value),
      })),
    };
  }
  const type = typeof rec.type === "string" ? rec.type : "";
  const kind =
    type === "boolean"
      ? ("boolean" as const)
      : type === "number" || type === "integer"
        ? ("number" as const)
        : ("text" as const);
  return { name, label, kind, options: null, required, description };
}

function parseQuestionRequest(key: string, raw: unknown): ApprovalQuestionRequest {
  const rec = isRecord(raw) ? raw : {};
  const params = isRecord(rec.params) ? rec.params : {};
  const message =
    typeof params.message === "string" && params.message !== "" ? params.message : null;
  const url = typeof params.url === "string" && params.url !== "" ? params.url : null;
  let fields: ApprovalQuestionField[] | null = null;
  const schema = isRecord(params.requestedSchema) ? params.requestedSchema : null;
  if (schema && isRecord(schema.properties)) {
    const required = new Set(
      (Array.isArray(schema.required) ? schema.required : []).filter(
        (r): r is string => typeof r === "string",
      ),
    );
    const parsed = Object.entries(schema.properties).map(([name, prop]) =>
      parseQuestionField(name, prop, required.has(name)),
    );
    fields = parsed.length > 0 ? parsed : null;
  }
  return { key, message, url, fields };
}

/**
 * Parse one snapshot question entry. Returns null for a malformed
 * entry — questions are an additive key, so a bad entry is skipped
 * rather than failing the whole approvals snapshot.
 */
export function parseApprovalQuestion(v: unknown): ApprovalQuestion | null {
  if (!isRecord(v)) return null;
  if (typeof v.id !== "string" || v.id === "") return null;
  return {
    id: v.id,
    bot_id: typeof v.bot_id === "string" && v.bot_id !== "" ? v.bot_id : null,
    session_id: typeof v.session_id === "string" ? v.session_id : null,
    tool: typeof v.tool === "string" ? v.tool : "",
    messages: Array.isArray(v.messages)
      ? v.messages.filter((m): m is string => typeof m === "string")
      : [],
    requests: isRecord(v.input_requests)
      ? Object.entries(v.input_requests).map(([key, req]) =>
          parseQuestionRequest(key, req),
        )
      : [],
    created_at: typeof v.created_at === "number" ? v.created_at : 0,
    expires_at: typeof v.expires_at === "number" ? v.expires_at : 0,
  };
}

/** The follow-up turn a LATE decision on an expired settled record
 *  opened server-side (Q11/Q18): a fresh bot turn told what was
 *  parked and what the owner just decided. The late decision itself
 *  executes NOTHING — if the bot re-attempts the work, it goes
 *  through the normal approval path again (a fresh card). The
 *  client only reports the continuation's progress. */
export interface ApprovalContinuation {
  state: "queued" | "running" | "done" | "failed" | "skipped";
  error: string | null;
  finished_at: number | null;
}

/**
 * One SETTLED approval from the snapshot's additive `settled` key
 * (Q11/Q18): a broker pending that already reached its final state —
 * approved/denied by the owner, or expired when its park window ran
 * out. The card stays in the transcript as the decision's receipt.
 * An EXPIRED record can still be decided inside its late window
 * (`late_decidable` until `late_window_ends_at`): deciding it posts
 * to the same decide route, and the server opens a continuation
 * turn (see `continuation`). Mirrors the settled record core serves
 * from `GET /api/approvals` (server/approvals.rs).
 */
export interface ApprovalSettled {
  id: string;
  bot_id: string | null;
  session_id: string | null;
  turn_id: string | null;
  tool: string;
  /** Brokered class ("payment", …) or null for legacy records. */
  class: string | null;
  kind: "broker" | "consent";
  summary: string | null;
  payment: ApprovalPaymentDetails | null;
  review: ApprovalReview | null;
  created_at: number;
  expires_at: number;
  state: "approved" | "denied" | "expired";
  /** How the record settled: the owner decided, the park timed out,
   *  or the owning turn ended first. */
  resolution: "decided" | "timeout" | "turn_end";
  decided_at: number | null;
  /** The owner's late decision on an expired record, once made. */
  late_decision: "allow" | "deny" | null;
  late_decided_at: number | null;
  /** True while an expired record can still take a late decision. */
  late_decidable: boolean;
  late_window_ends_at: number | null;
  continuation: ApprovalContinuation | null;
}

function parseApprovalContinuation(v: unknown): ApprovalContinuation | null {
  if (!isRecord(v)) return null;
  const states = ["queued", "running", "done", "failed", "skipped"];
  if (typeof v.state !== "string" || !states.includes(v.state)) return null;
  return {
    state: v.state as ApprovalContinuation["state"],
    error: typeof v.error === "string" && v.error !== "" ? v.error : null,
    finished_at: typeof v.finished_at === "number" ? v.finished_at : null,
  };
}

/**
 * Parse one snapshot settled entry. Returns null for a malformed
 * entry — `settled` is an additive key, so a bad entry is skipped
 * rather than failing the whole approvals snapshot (the same
 * discipline as parseApprovalQuestion).
 */
export function parseApprovalSettled(v: unknown): ApprovalSettled | null {
  if (!isRecord(v)) return null;
  if (typeof v.id !== "string" || v.id === "") return null;
  if (v.state !== "approved" && v.state !== "denied" && v.state !== "expired") {
    return null;
  }
  const num = (x: unknown): number | null => (typeof x === "number" ? x : null);
  return {
    id: v.id,
    bot_id: typeof v.bot_id === "string" && v.bot_id !== "" ? v.bot_id : null,
    session_id: typeof v.session_id === "string" ? v.session_id : null,
    turn_id: typeof v.turn_id === "string" ? v.turn_id : null,
    tool: typeof v.tool === "string" ? v.tool : "",
    class: typeof v.class === "string" ? v.class : null,
    kind: v.kind === "consent" ? ("consent" as const) : ("broker" as const),
    summary: typeof v.summary === "string" && v.summary !== "" ? v.summary : null,
    payment: parseApprovalPayment(v.payment),
    review: parseApprovalReview(v.review),
    created_at: typeof v.created_at === "number" ? v.created_at : 0,
    expires_at: typeof v.expires_at === "number" ? v.expires_at : 0,
    state: v.state,
    resolution:
      v.resolution === "timeout"
        ? "timeout"
        : v.resolution === "turn_end"
          ? "turn_end"
          : "decided",
    decided_at: num(v.decided_at),
    late_decision:
      v.late_decision === "allow"
        ? "allow"
        : v.late_decision === "deny"
          ? "deny"
          : null,
    late_decided_at: num(v.late_decided_at),
    late_decidable: v.late_decidable === true,
    late_window_ends_at: num(v.late_window_ends_at),
    continuation: parseApprovalContinuation(v.continuation),
  };
}

/**
 * One durable owner-waiting park from the snapshot's `park_questions`
 * key (core `server/park_questions.rs`): a payment approval, a human
 * check (CAPTCHA), a tool question, or a plan gate, still waiting.
 * Display data only — resolving a park happens on its own surface
 * (the transcript approval card), never from this record.
 */
export interface ParkQuestionView {
  id: string;
  /** "payment" | "challenge" | "question" | "plan" (core KIND_*). */
  kind: string;
  bot_id: string;
  session_id: string;
  tool: string;
  text: string;
  created_at: number;
  expires_at: number;
}

export interface ApprovalsSnapshot {
  pending: ApprovalPending[];
  questions: ApprovalQuestion[];
  /** Settled approvals (Q11/Q18 receipts) — additive key; an older
   *  server simply never sends it, so this parses to []. */
  settled: ApprovalSettled[];
  broker_timeout_secs: number | null;
  park_questions: ParkQuestionView[];
}

/**
 * Decisions the desktop can send (payments-only policy, 2026-11-07):
 * a parked payment is allowed once or denied — remembered approvals
 * retired, so there is no `allow_remember` anymore.
 */
export type ApprovalDecision = "allow_once" | "deny";

export function parseApprovalsSnapshot(v: unknown): ApprovalsSnapshot {
  if (!isRecord(v)) throw new Error("malformed response: /api/approvals");
  const pending: ApprovalPending[] = (Array.isArray(v.pending) ? v.pending : [])
    .filter(isRecord)
    .map((p) => ({
      id: reqString(p.id, "approval.id"),
      tool: typeof p.tool === "string" ? p.tool : "",
      bot_id: typeof p.bot_id === "string" && p.bot_id !== "" ? p.bot_id : null,
      session_id: typeof p.session_id === "string" ? p.session_id : null,
      class: typeof p.class === "string" ? p.class : null,
      kind: p.kind === "consent" ? ("consent" as const) : ("broker" as const),
      summary: typeof p.summary === "string" && p.summary !== "" ? p.summary : null,
      payment: parseApprovalPayment(p.payment),
      plan_steps: Array.isArray(p.plan_steps)
        ? p.plan_steps.filter((s): s is string => typeof s === "string")
        : null,
      created_at: typeof p.created_at === "number" ? p.created_at : 0,
      expires_at: typeof p.expires_at === "number" ? p.expires_at : 0,
      review: parseApprovalReview(p.review),
    }));
  const questions: ApprovalQuestion[] = (Array.isArray(v.questions) ? v.questions : [])
    .map(parseApprovalQuestion)
    .filter((q): q is ApprovalQuestion => q !== null);
  const settled: ApprovalSettled[] = (Array.isArray(v.settled) ? v.settled : [])
    .map(parseApprovalSettled)
    .filter((s): s is ApprovalSettled => s !== null);
  const park_questions: ParkQuestionView[] = (Array.isArray(v.park_questions) ? v.park_questions : [])
    .filter(isRecord)
    .map((p) => ({
      id: typeof p.id === "string" ? p.id : "",
      kind: typeof p.kind === "string" ? p.kind : "",
      bot_id: typeof p.bot_id === "string" ? p.bot_id : "",
      session_id: typeof p.session_id === "string" ? p.session_id : "",
      tool: typeof p.tool === "string" ? p.tool : "",
      text: typeof p.text === "string" ? p.text : "",
      created_at: typeof p.created_at === "number" ? p.created_at : 0,
      expires_at: typeof p.expires_at === "number" ? p.expires_at : 0,
    }))
    .filter((p) => p.id !== "" && p.bot_id !== "");
  return {
    pending,
    questions,
    settled,
    broker_timeout_secs: typeof v.broker_timeout_secs === "number" ? v.broker_timeout_secs : null,
    park_questions,
  };
}

/** GET /api/approvals — pendings (legacy + broker) + persisted exact grants. */
export function getApprovals(): Promise<ApprovalsSnapshot> {
  return getJson("/api/approvals", parseApprovalsSnapshot);
}

/**
 * A decide failure with the HTTP status kept: 404 means the request
 * expired or was already resolved. The card surfaces a
 * locale-authored note for these — never a dead button.
 */
export class ApprovalRequestError extends Error {
  readonly status: number;
  constructor(status: number, message: string) {
    super(message);
    this.name = "ApprovalRequestError";
    this.status = status;
  }
}

async function postApproval(path: string, payload: unknown): Promise<void> {
  const res = await fetchWithTimeout(
    `${API_BASE}${path}`,
    {
      method: "POST",
      headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
      body: JSON.stringify(payload),
    },
    DEFAULT_TIMEOUT_MS,
  );
  if (!res.ok) {
    throw new ApprovalRequestError(res.status, await readErrorMessage(res));
  }
}

/**
 * POST /api/approvals/decide `{id, decision}` — resolve one parked
 * payment (allow once / deny).
 */
export function decideApproval(id: string, decision: ApprovalDecision): Promise<void> {
  return postApproval("/api/approvals/decide", { id, decision });
}

/** Decisions for a parked plan (P3 plan-approval gate). */
export type PlanApprovalDecision = "approve" | "edit" | "decline";

/**
 * POST /api/approvals/decide for a plan pending (class
 * "plan_gate"): approve executes the published plan, decline
 * stops the turn without executing, edit replaces the steps with
 * the owner's list and executes that. 404 when the plan expired
 * or was already decided.
 */
export function decidePlanApproval(
  id: string,
  decision: PlanApprovalDecision,
  steps?: string[],
): Promise<void> {
  return postApproval("/api/approvals/decide", {
    id,
    decision,
    ...(decision === "edit" ? { steps: steps ?? [] } : {}),
  });
}

/**
 * POST /api/approvals/answer `{id, input_responses}` — answer a
 * parked owner question (MRTR): the responses value is handed to
 * the waiting call verbatim and the original call retries with it.
 * Per request key the owner answers `{answer: <value>}` — the
 * convention the core's question store round-trips (see
 * server/approvals.rs tests). 404 when the question expired or was
 * already resolved.
 */
export function answerApprovalQuestion(id: string, inputResponses: unknown): Promise<void> {
  return postApproval("/api/approvals/answer", { id, input_responses: inputResponses });
}

/**
 * POST /api/approvals/answer `{id, deny: true}` — decline to answer
 * a parked question. Declining fails the waiting call; it approves
 * nothing (a question is not an approval).
 */
export function denyApprovalQuestion(id: string): Promise<void> {
  return postApproval("/api/approvals/answer", { id, deny: true });
}

/* ---------------- Tickets: durable work + needs-human surface ---------------- */

/**
 * One durable ticket from `GET /api/tickets` (IDEA 1). Only the
 * fields the needs-human surface renders are kept; the record
 * itself holds no credential material by construction.
 */
export interface TicketSummary {
  id: string;
  kind: string;
  state: string;
  bot_id: string;
  /** Why the ticket needs a human (`blocked_reason`), when set. */
  reason: string | null;
  last_error: string | null;
  channel: string | null;
  attempts: number;
  created_at: number;
  updated_at: number;
  /** Routine tickets only: the cron job this ticket fires. */
  job_id: string | null;
  /** Epoch seconds of the next pump attempt, when one is scheduled. */
  next_attempt_at: number | null;
  /** Note of the most recent attempt record (`deferred_*`, …). */
  last_note: string | null;
  /** Error of the most recent attempt record, when it carried one. */
  last_note_error: string | null;
}

export function parseTicketsList(v: unknown): TicketSummary[] {
  if (!isRecord(v)) throw new Error("malformed response: /api/tickets");
  return (Array.isArray(v.tickets) ? v.tickets : [])
    .filter(isRecord)
    .map((tk) => {
      const history = Array.isArray(tk.history) ? tk.history.filter(isRecord) : [];
      const lastAttempt = history.length > 0 ? history[history.length - 1] : null;
      return {
        id: reqString(tk.id, "ticket.id"),
        kind: typeof tk.kind === "string" ? tk.kind : "",
        state: typeof tk.state === "string" ? tk.state : "",
        bot_id: typeof tk.bot_id === "string" ? tk.bot_id : "",
        reason: typeof tk.blocked_reason === "string" && tk.blocked_reason !== "" ? tk.blocked_reason : null,
        last_error: typeof tk.last_error === "string" && tk.last_error !== "" ? tk.last_error : null,
        channel: typeof tk.channel === "string" && tk.channel !== "" ? tk.channel : null,
        attempts: typeof tk.attempts === "number" ? tk.attempts : 0,
        created_at: typeof tk.created_at === "number" ? tk.created_at : 0,
        updated_at: typeof tk.updated_at === "number" ? tk.updated_at : 0,
        job_id: typeof tk.job_id === "string" && tk.job_id !== "" ? tk.job_id : null,
        next_attempt_at: typeof tk.next_attempt_at === "number" ? tk.next_attempt_at : null,
        last_note:
          lastAttempt && typeof lastAttempt.note === "string" && lastAttempt.note !== ""
            ? lastAttempt.note
            : null,
        last_note_error:
          lastAttempt && typeof lastAttempt.error === "string" && lastAttempt.error !== ""
            ? lastAttempt.error
            : null,
      };
    });
}

/** GET /api/tickets?state=needs_human — work waiting on the owner. */
export function getNeedsHumanTickets(): Promise<TicketSummary[]> {
  return getJson("/api/tickets?state=needs_human&limit=50", parseTicketsList);
}

/** GET /api/tickets?state=<state>&bot_id=<bot> — one bot's tickets in one state. */
export function getBotTickets(botId: string, state: string): Promise<TicketSummary[]> {
  return getJson(
    `/api/tickets?state=${encodeURIComponent(state)}&bot_id=${encodeURIComponent(botId)}&limit=50`,
    parseTicketsList,
  );
}

async function postTicketAction(path: string): Promise<void> {
  const res = await fetchWithTimeout(
    `${API_BASE}${path}`,
    {
      method: "POST",
      headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
      body: "{}",
    },
    DEFAULT_TIMEOUT_MS,
  );
  if (!res.ok) {
    throw new ApprovalRequestError(res.status, await readErrorMessage(res));
  }
}

/** POST /api/tickets/{id}/requeue — needs_human/failed → pending, attempts reset. */
export function requeueTicket(id: string): Promise<void> {
  return postTicketAction(`/api/tickets/${encodeURIComponent(id)}/requeue`);
}

/** POST /api/tickets/{id}/discard — give up on the ticket (→ done). */
export function discardTicket(id: string): Promise<void> {
  return postTicketAction(`/api/tickets/${encodeURIComponent(id)}/discard`);
}

/* ---------------- Routine drafts (Wave 3 staging, Wave 4 cards) ---------------- */

/**
 * One staged routine draft from `GET /api/bots/{id}/routine-drafts`
 * (Wave 3): written by the bot's `routine_draft` tool, NEVER a live
 * job — the owner reviews and saves it in the Routines editor. Only
 * the fields the transcript draft card needs are parsed here; the
 * editor keeps its full shape in BotPanel.
 */
export interface RoutineDraftSummary {
  id: string;
  bot_id: string;
  name: string | null;
  prompt: string;
  /** Epoch seconds. */
  created_at: number;
}

export function parseRoutineDrafts(v: unknown): RoutineDraftSummary[] {
  if (!isRecord(v) || !Array.isArray(v.drafts)) return [];
  return v.drafts.filter(isRecord).map((d) => ({
    id: reqString(d.id, "draft.id"),
    bot_id: typeof d.bot_id === "string" ? d.bot_id : "",
    name: typeof d.name === "string" && d.name !== "" ? d.name : null,
    prompt: typeof d.prompt === "string" ? d.prompt : "",
    created_at: typeof d.created_at === "number" ? d.created_at : 0,
  }));
}

/** GET /api/bots/{id}/routine-drafts — the bot's staged chat drafts. */
export function getRoutineDrafts(botId: string): Promise<RoutineDraftSummary[]> {
  return getJson(
    `/api/bots/${encodeURIComponent(botId)}/routine-drafts`,
    parseRoutineDrafts,
  );
}


/* ---------------- Goals, Goal Runner, work-until-done (P1/P2/P3/P6) ---------------- */

/** One step of a bot's durable goal, as served by GET /api/bots/{id}/goal. */
export interface BotGoalStep {
  n: number;
  text: string;
  done: boolean;
  /** Evidence pointer backing a completed step (P4); null while unbacked. */
  evidence: string | null;
}

export interface BotGoalNote {
  text: string;
  at: number;
  label: string;
}

/** A bot's live durable goal (status "active" | "paused" as served live). */
export interface BotGoal {
  id: string;
  title: string;
  detail: string;
  status: string;
  steps: BotGoalStep[];
  steps_done: number;
  steps_total: number;
  notes: BotGoalNote[];
  created_at: number;
  updated_at: number;
}

export function parseBotGoal(v: unknown): BotGoal | null {
  if (!isRecord(v)) return null;
  const steps: BotGoalStep[] = (Array.isArray(v.steps) ? v.steps : [])
    .filter(isRecord)
    .map((s) => ({
      n: typeof s.n === "number" ? s.n : 0,
      text: typeof s.text === "string" ? s.text : "",
      done: s.done === true,
      evidence: typeof s.evidence === "string" && s.evidence !== "" ? s.evidence : null,
    }));
  const notes: BotGoalNote[] = (Array.isArray(v.notes) ? v.notes : [])
    .filter(isRecord)
    .map((n) => ({
      text: typeof n.text === "string" ? n.text : "",
      at: typeof n.at === "number" ? n.at : 0,
      label: typeof n.label === "string" ? n.label : "",
    }));
  return {
    id: typeof v.id === "string" ? v.id : "",
    title: typeof v.title === "string" ? v.title : "",
    detail: typeof v.detail === "string" ? v.detail : "",
    status: typeof v.status === "string" ? v.status : "",
    steps,
    steps_done: typeof v.steps_done === "number" ? v.steps_done : steps.filter((s) => s.done).length,
    steps_total: typeof v.steps_total === "number" ? v.steps_total : steps.length,
    notes,
    created_at: typeof v.created_at === "number" ? v.created_at : 0,
    updated_at: typeof v.updated_at === "number" ? v.updated_at : 0,
  };
}

/** GET /api/bots/{id}/goal — the bot's live goal, or null. */
export function getBotGoal(botId: string): Promise<BotGoal | null> {
  return getJson(`/api/bots/${encodeURIComponent(botId)}/goal`, (v) => {
    if (!isRecord(v)) throw new Error("malformed response: /goal");
    return parseBotGoal(v.goal);
  });
}

/** PUT /api/bots/{id}/goal/notes — replace the goal's notes with the edited list. */
export function setBotGoalNotes(botId: string, notes: string[]): Promise<BotGoal | null> {
  return sendJson(
    "PUT",
    `/api/bots/${encodeURIComponent(botId)}/goal/notes`,
    (v) => {
      if (!isRecord(v)) throw new Error("malformed response: PUT /goal/notes");
      return parseBotGoal(v.goal);
    },
    { notes },
    { auth: true },
  );
}

/** POST /api/bots/{id}/goal/pause — pause or resume the live goal. */
export function setBotGoalPaused(botId: string, paused: boolean): Promise<BotGoal | null> {
  return sendJson(
    "POST",
    `/api/bots/${encodeURIComponent(botId)}/goal/pause`,
    (v) => {
      if (!isRecord(v)) throw new Error("malformed response: POST /goal/pause");
      return parseBotGoal(v.goal);
    },
    { paused },
    { auth: true },
  );
}

/** DELETE /api/bots/{id}/goal — drop the live goal (kept in history as dropped). */
export function dropBotGoal(botId: string): Promise<void> {
  return sendJson(
    "DELETE",
    `/api/bots/${encodeURIComponent(botId)}/goal`,
    () => undefined,
    {},
    { auth: true },
  );
}

/** Per-bot Goal Runner configuration (P1). */
export interface GoalRunnerConfig {
  enabled: boolean;
  daily_turn_budget: number;
  daily_token_budget: number;
  quiet_start: string | null;
  quiet_end: string | null;
}

export interface GoalRunnerRun {
  id: string;
  bot_id: string;
  goal_id: string;
  goal_title: string;
  session_id: string;
  status: string;
  started_at: number;
  ended_at: number | null;
  outcome: string | null;
}

export interface GoalRunnerPause {
  reason: string;
  since: number;
  goal_title: string;
}

/**
 * Today's remaining-budget accounting for one bot, as served in the
 * `budget` block of GET /api/bots/{id}/goal-runner.
 *
 * Honest semantics the UI must keep: the daily budgets gate Goal
 * Runner self-runs only. `tokens_used` is the bot's whole token
 * total for today from the usage ledger, and work-until-done long
 * runs budget separately (minutes/steps) — the daily token budget
 * does NOT stop them, so a long run can push today's tokens past
 * the cap; then `tokens_remaining` is 0 and `tokens_over` carries
 * the excess. `enabled: false` means the bot has no self-running,
 * so no daily cap is in force at all.
 */
export interface GoalRunnerBudget {
  enabled: boolean;
  /** Epoch seconds of the start of the accounting day. */
  day_start: number;
  turn_budget: number;
  token_budget: number;
  turns_used: number;
  tokens_used: number;
  turns_remaining: number;
  tokens_remaining: number;
  turns_over: number;
  tokens_over: number;
  /** Tokens spent today by long runs, which the daily cap never gates. */
  long_run_tokens_today: number;
}

/** GET /api/bots/{id}/goal-runner — config + today's accounting + last run. */
export interface GoalRunnerView {
  config: GoalRunnerConfig;
  turns_today: number;
  tokens_today: number;
  pause: GoalRunnerPause | null;
  last_run: GoalRunnerRun | null;
  budget: GoalRunnerBudget;
}

function parseGoalRunnerBudget(v: unknown): GoalRunnerBudget {
  // Strict like the shift-report parsers: the budget block is new
  // and the server always sends all of it, so a missing or mistyped
  // field is a malformed response — never a silent default, which
  // would render invented "remaining" figures.
  if (!isRecord(v)) {
    throw new Error("malformed response: goalRunner.budget must be an object");
  }
  return {
    enabled: reqBoolean(v.enabled, "goalRunner.budget.enabled"),
    day_start: reqNumber(v.day_start, "goalRunner.budget.day_start"),
    turn_budget: reqNumber(v.turn_budget, "goalRunner.budget.turn_budget"),
    token_budget: reqNumber(v.token_budget, "goalRunner.budget.token_budget"),
    turns_used: reqNumber(v.turns_used, "goalRunner.budget.turns_used"),
    tokens_used: reqNumber(v.tokens_used, "goalRunner.budget.tokens_used"),
    turns_remaining: reqNumber(v.turns_remaining, "goalRunner.budget.turns_remaining"),
    tokens_remaining: reqNumber(v.tokens_remaining, "goalRunner.budget.tokens_remaining"),
    turns_over: reqNumber(v.turns_over, "goalRunner.budget.turns_over"),
    tokens_over: reqNumber(v.tokens_over, "goalRunner.budget.tokens_over"),
    long_run_tokens_today: reqNumber(
      v.long_run_tokens_today,
      "goalRunner.budget.long_run_tokens_today",
    ),
  };
}

export function parseGoalRunnerView(v: unknown): GoalRunnerView {
  if (!isRecord(v) || !isRecord(v.config)) {
    throw new Error("malformed response: /goal-runner");
  }
  const c = v.config;
  const run = isRecord(v.last_run) ? v.last_run : null;
  const pause = isRecord(v.pause) ? v.pause : null;
  return {
    config: {
      enabled: c.enabled === true,
      daily_turn_budget: typeof c.daily_turn_budget === "number" ? c.daily_turn_budget : 0,
      daily_token_budget: typeof c.daily_token_budget === "number" ? c.daily_token_budget : 0,
      quiet_start: typeof c.quiet_start === "string" ? c.quiet_start : null,
      quiet_end: typeof c.quiet_end === "string" ? c.quiet_end : null,
    },
    turns_today: typeof v.turns_today === "number" ? v.turns_today : 0,
    tokens_today: typeof v.tokens_today === "number" ? v.tokens_today : 0,
    budget: parseGoalRunnerBudget(v.budget),
    pause: pause
      ? {
          reason: typeof pause.reason === "string" ? pause.reason : "",
          since: typeof pause.since === "number" ? pause.since : 0,
          goal_title: typeof pause.goal_title === "string" ? pause.goal_title : "",
        }
      : null,
    last_run: run
      ? {
          id: typeof run.id === "string" ? run.id : "",
          bot_id: typeof run.bot_id === "string" ? run.bot_id : "",
          goal_id: typeof run.goal_id === "string" ? run.goal_id : "",
          goal_title: typeof run.goal_title === "string" ? run.goal_title : "",
          session_id: typeof run.session_id === "string" ? run.session_id : "",
          status: typeof run.status === "string" ? run.status : "",
          started_at: typeof run.started_at === "number" ? run.started_at : 0,
          ended_at: typeof run.ended_at === "number" ? run.ended_at : null,
          outcome: typeof run.outcome === "string" ? run.outcome : null,
        }
      : null,
  };
}

export function getBotGoalRunner(botId: string): Promise<GoalRunnerView> {
  return getJson(`/api/bots/${encodeURIComponent(botId)}/goal-runner`, parseGoalRunnerView);
}

// ---------------------------------------------------------------------------
// Per-bot usage (Q1): GET /api/usage/bot — the same ledger aggregation
// the bot's own my_usage tool reads, so the owner's per-bot view and
// the bot's self-view never drift apart.
// ---------------------------------------------------------------------------

export type BotUsageWindow = "today" | "7d" | "30d";

export interface BotModelUsage {
  provider: string;
  model: string;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  turns: number;
  /** 0..1 — share of prompt tokens served from the prompt cache. */
  cache_read_share: number;
  /** Null when the model has no known price — never a guess. */
  cost_usd: number | null;
}

export interface BotUsageDetail {
  bot_id: string;
  bot_name: string | null;
  window: string;
  since: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  turns: number;
  cache_read_share: number;
  /** Null unless every model row is priced (or the window is empty). */
  total_cost_usd: number | null;
  /** Always true server-side: list-price estimates, not a bill. */
  cost_is_estimate: boolean;
  by_model: BotModelUsage[];
  pricing_as_of: number | null;
}

function parseBotModelUsage(v: unknown): BotModelUsage | null {
  if (!isRecord(v)) return null;
  return {
    provider: typeof v.provider === "string" ? v.provider : "",
    model: typeof v.model === "string" ? v.model : "",
    input_tokens: typeof v.input_tokens === "number" ? v.input_tokens : 0,
    output_tokens: typeof v.output_tokens === "number" ? v.output_tokens : 0,
    cache_read_tokens: typeof v.cache_read_tokens === "number" ? v.cache_read_tokens : 0,
    cache_write_tokens: typeof v.cache_write_tokens === "number" ? v.cache_write_tokens : 0,
    turns: typeof v.turns === "number" ? v.turns : 0,
    cache_read_share: typeof v.cache_read_share === "number" ? v.cache_read_share : 0,
    cost_usd: typeof v.cost_usd === "number" ? v.cost_usd : null,
  };
}

export function parseBotUsageDetail(v: unknown): BotUsageDetail {
  if (!isRecord(v)) throw new Error("malformed response: /api/usage/bot");
  return {
    bot_id: typeof v.bot_id === "string" ? v.bot_id : "",
    bot_name: typeof v.bot_name === "string" ? v.bot_name : null,
    window: typeof v.window === "string" ? v.window : "7d",
    since: typeof v.since === "number" ? v.since : 0,
    input_tokens: typeof v.input_tokens === "number" ? v.input_tokens : 0,
    output_tokens: typeof v.output_tokens === "number" ? v.output_tokens : 0,
    cache_read_tokens: typeof v.cache_read_tokens === "number" ? v.cache_read_tokens : 0,
    cache_write_tokens: typeof v.cache_write_tokens === "number" ? v.cache_write_tokens : 0,
    turns: typeof v.turns === "number" ? v.turns : 0,
    cache_read_share: typeof v.cache_read_share === "number" ? v.cache_read_share : 0,
    total_cost_usd: typeof v.total_cost_usd === "number" ? v.total_cost_usd : null,
    cost_is_estimate: v.cost_is_estimate === true,
    by_model: (Array.isArray(v.by_model) ? v.by_model : [])
      .map(parseBotModelUsage)
      .filter((m): m is BotModelUsage => m !== null),
    pricing_as_of: typeof v.pricing_as_of === "number" ? v.pricing_as_of : null,
  };
}

/** GET /api/usage/bot?bot_id=..&window=.. — one bot's usage detail. */
export function getBotUsage(botId: string, window: BotUsageWindow): Promise<BotUsageDetail> {
  return getJson(
    `/api/usage/bot?bot_id=${encodeURIComponent(botId)}&window=${window}`,
    parseBotUsageDetail,
  );
}

/** A partial Goal Runner config update; absent fields keep their values. */
export interface GoalRunnerPatch {
  enabled?: boolean;
  daily_turn_budget?: number;
  daily_token_budget?: number;
  quiet_start?: string | null;
  quiet_end?: string | null;
}

/** PUT /api/bots/{id}/goal-runner — partial config update; returns the fresh view. */
export function putBotGoalRunner(botId: string, patch: GoalRunnerPatch): Promise<GoalRunnerView> {
  return sendJson(
    "PUT",
    `/api/bots/${encodeURIComponent(botId)}/goal-runner`,
    parseGoalRunnerView,
    patch as unknown as Record<string, unknown>,
    { auth: true },
  );
}

/** POST /api/goal-runner/runs/{id}/cancel — stop a running continuation. */
export function cancelGoalRun(runId: string): Promise<void> {
  return sendJson(
    "POST",
    `/api/goal-runner/runs/${encodeURIComponent(runId)}/cancel`,
    () => undefined,
    {},
    { auth: true },
  );
}

/** One work-until-done run (P2), as served by GET /api/bots/{id}/long-runs. */
export interface LongRun {
  id: string;
  bot_id: string;
  session_id: string;
  task: string;
  budget_mins: number;
  status: string;
  started_at: number;
  ended_at: number | null;
  report: string | null;
}

export function parseLongRun(v: unknown): LongRun | null {
  if (!isRecord(v)) return null;
  return {
    id: typeof v.id === "string" ? v.id : "",
    bot_id: typeof v.bot_id === "string" ? v.bot_id : "",
    session_id: typeof v.session_id === "string" ? v.session_id : "",
    task: typeof v.task === "string" ? v.task : "",
    budget_mins: typeof v.budget_mins === "number" ? v.budget_mins : 0,
    status: typeof v.status === "string" ? v.status : "",
    started_at: typeof v.started_at === "number" ? v.started_at : 0,
    ended_at: typeof v.ended_at === "number" ? v.ended_at : null,
    report: typeof v.report === "string" ? v.report : null,
  };
}

/** GET /api/bots/{id}/long-runs — the bot's work-until-done runs, newest first. */
export function getBotLongRuns(botId: string): Promise<LongRun[]> {
  return getJson(`/api/bots/${encodeURIComponent(botId)}/long-runs`, (v) => {
    if (!isRecord(v) || !Array.isArray(v.runs)) {
      throw new Error("malformed response: /long-runs");
    }
    return v.runs.map(parseLongRun).filter((r): r is LongRun => r !== null);
  });
}

/** POST /api/bots/{id}/long-runs — start a work-until-done run (budget clamps to 60–120). */
export function startBotLongRun(
  botId: string,
  task: string,
  budgetMins: number,
): Promise<LongRun | null> {
  return sendJson(
    "POST",
    `/api/bots/${encodeURIComponent(botId)}/long-runs`,
    (v) => {
      if (!isRecord(v)) throw new Error("malformed response: POST /long-runs");
      return parseLongRun(v.run);
    },
    { task, budget_mins: budgetMins },
    { auth: true },
  );
}

/** POST /api/long-runs/{id}/stop — stop a running work-until-done run. */
export function stopLongRun(runId: string): Promise<void> {
  return sendJson(
    "POST",
    `/api/long-runs/${encodeURIComponent(runId)}/stop`,
    () => undefined,
    {},
    { auth: true },
  );
}

/* ---------------- Shift reports (per-run owner reports) ---------------- */

/** One step a shift closed, with the evidence pointer backing it when the run recorded one. */
export interface ShiftReportStepClosed {
  n: number;
  text: string;
  evidence: string | null;
}

/** One step a shift left open; `note` carries the run's own remark when it left one. */
export interface ShiftReportStepOpen {
  n: number;
  text: string;
  note: string | null;
}

export interface ShiftReportGoalProgress {
  done: number;
  total: number;
  status: string;
}

export type ShiftReportParkKind = "payment" | "challenge" | "question" | "plan";

/** One item the shift left parked, waiting on the owner. */
export interface ShiftReportPark {
  id: string;
  kind: ShiftReportParkKind;
  tool: string;
  text: string;
  created_at: number;
  expires_at: number;
}

/** One owner denial recorded during the shift. */
export interface ShiftReportDeny {
  request_id: string;
  tool: string;
  summary: string;
  at: number;
}

export type ShiftReportRunKind = "goal_runner" | "long_run";

/**
 * The durable end-of-run report for one autonomous shift (a Goal
 * Runner run or a work-until-done long run), as served by
 * GET /api/bots/{id}/shift-reports. Times are epoch seconds.
 * `status` is the run's final status, verbatim ("done" | "stopped"
 * | "failed" | "skipped" | "interrupted" | "budget_exhausted").
 */
export interface ShiftReport {
  id: string;
  bot_id: string;
  run_id: string;
  run_kind: ShiftReportRunKind;
  goal_id: string | null;
  goal_title: string;
  session_id: string;
  status: string;
  started_at: number;
  ended_at: number;
  turns: number;
  input_tokens: number;
  output_tokens: number;
  total_tokens: number;
  steps_closed: ShiftReportStepClosed[];
  steps_open: ShiftReportStepOpen[];
  goal_progress: ShiftReportGoalProgress | null;
  parks_waiting: ShiftReportPark[];
  denies: ShiftReportDeny[];
  zero_progress: boolean;
  outcome: string | null;
  generated_at: number;
}

function reqNumber(v: unknown, field: string): number {
  if (!isFiniteNumber(v)) throw new Error(`malformed response: ${field} must be a number`);
  return v;
}

function reqBoolean(v: unknown, field: string): boolean {
  if (typeof v !== "boolean") throw new Error(`malformed response: ${field} must be a boolean`);
  return v;
}

function reqArray(v: unknown, field: string): unknown[] {
  if (!Array.isArray(v)) throw new Error(`malformed response: ${field} must be an array`);
  return v;
}

function parseShiftReportStepClosed(v: unknown): ShiftReportStepClosed {
  if (!isRecord(v)) throw new Error("malformed response: shift report closed step");
  return {
    n: reqNumber(v.n, "shiftReport.steps_closed.n"),
    text: reqString(v.text, "shiftReport.steps_closed.text"),
    evidence: nullableString(v.evidence, "shiftReport.steps_closed.evidence"),
  };
}

function parseShiftReportStepOpen(v: unknown): ShiftReportStepOpen {
  if (!isRecord(v)) throw new Error("malformed response: shift report open step");
  return {
    n: reqNumber(v.n, "shiftReport.steps_open.n"),
    text: reqString(v.text, "shiftReport.steps_open.text"),
    note: nullableString(v.note, "shiftReport.steps_open.note"),
  };
}

function parseShiftReportPark(v: unknown): ShiftReportPark {
  if (!isRecord(v)) throw new Error("malformed response: shift report park");
  if (
    v.kind !== "payment" &&
    v.kind !== "challenge" &&
    v.kind !== "question" &&
    v.kind !== "plan"
  ) {
    throw new Error("malformed response: shiftReport.parks_waiting.kind");
  }
  return {
    id: reqString(v.id, "shiftReport.parks_waiting.id"),
    kind: v.kind,
    tool: reqString(v.tool, "shiftReport.parks_waiting.tool"),
    text: reqString(v.text, "shiftReport.parks_waiting.text"),
    created_at: reqNumber(v.created_at, "shiftReport.parks_waiting.created_at"),
    expires_at: reqNumber(v.expires_at, "shiftReport.parks_waiting.expires_at"),
  };
}

function parseShiftReportDeny(v: unknown): ShiftReportDeny {
  if (!isRecord(v)) throw new Error("malformed response: shift report deny");
  return {
    request_id: reqString(v.request_id, "shiftReport.denies.request_id"),
    tool: reqString(v.tool, "shiftReport.denies.tool"),
    summary: reqString(v.summary, "shiftReport.denies.summary"),
    at: reqNumber(v.at, "shiftReport.denies.at"),
  };
}

export function parseShiftReport(v: unknown): ShiftReport {
  if (!isRecord(v)) throw new Error("malformed response: shift report entry");
  if (v.run_kind !== "goal_runner" && v.run_kind !== "long_run") {
    throw new Error("malformed response: shiftReport.run_kind");
  }
  const progress = v.goal_progress;
  return {
    id: reqString(v.id, "shiftReport.id"),
    bot_id: reqString(v.bot_id, "shiftReport.bot_id"),
    run_id: reqString(v.run_id, "shiftReport.run_id"),
    run_kind: v.run_kind,
    goal_id: nullableString(v.goal_id, "shiftReport.goal_id"),
    goal_title: reqString(v.goal_title, "shiftReport.goal_title"),
    session_id: reqString(v.session_id, "shiftReport.session_id"),
    status: reqString(v.status, "shiftReport.status"),
    started_at: reqNumber(v.started_at, "shiftReport.started_at"),
    ended_at: reqNumber(v.ended_at, "shiftReport.ended_at"),
    turns: reqNumber(v.turns, "shiftReport.turns"),
    input_tokens: reqNumber(v.input_tokens, "shiftReport.input_tokens"),
    output_tokens: reqNumber(v.output_tokens, "shiftReport.output_tokens"),
    total_tokens: reqNumber(v.total_tokens, "shiftReport.total_tokens"),
    steps_closed: reqArray(v.steps_closed, "shiftReport.steps_closed").map(
      parseShiftReportStepClosed,
    ),
    steps_open: reqArray(v.steps_open, "shiftReport.steps_open").map(
      parseShiftReportStepOpen,
    ),
    goal_progress:
      progress === null
        ? null
        : isRecord(progress)
          ? {
              done: reqNumber(progress.done, "shiftReport.goal_progress.done"),
              total: reqNumber(progress.total, "shiftReport.goal_progress.total"),
              status: reqString(progress.status, "shiftReport.goal_progress.status"),
            }
          : (() => {
              throw new Error("malformed response: shiftReport.goal_progress");
            })(),
    parks_waiting: reqArray(v.parks_waiting, "shiftReport.parks_waiting").map(
      parseShiftReportPark,
    ),
    denies: reqArray(v.denies, "shiftReport.denies").map(parseShiftReportDeny),
    zero_progress: reqBoolean(v.zero_progress, "shiftReport.zero_progress"),
    outcome: nullableString(v.outcome, "shiftReport.outcome"),
    generated_at: reqNumber(v.generated_at, "shiftReport.generated_at"),
  };
}

export function parseBotShiftReports(v: unknown): ShiftReport[] {
  if (!isRecord(v) || !Array.isArray(v.reports)) {
    throw new Error("malformed response: /shift-reports");
  }
  return v.reports.map(parseShiftReport);
}

/** GET /api/bots/{id}/shift-reports — the bot's shift reports, newest first (max 50). */
export function getBotShiftReports(botId: string): Promise<ShiftReport[]> {
  return getJson(
    `/api/bots/${encodeURIComponent(botId)}/shift-reports`,
    parseBotShiftReports,
  );
}

/** GET /api/bots/{id}/plan-gate — the bot's plan-approval gate switch (P3, default off). */
export function getBotPlanGate(botId: string): Promise<{ enabled: boolean }> {
  return getJson(`/api/bots/${encodeURIComponent(botId)}/plan-gate`, (v) => {
    if (!isRecord(v)) throw new Error("malformed response: /plan-gate");
    return { enabled: v.enabled === true };
  });
}

/** PUT /api/bots/{id}/plan-gate — set the bot's plan-approval gate switch. */
export function setBotPlanGate(botId: string, enabled: boolean): Promise<{ enabled: boolean }> {
  return sendJson(
    "PUT",
    `/api/bots/${encodeURIComponent(botId)}/plan-gate`,
    (v) => {
      if (!isRecord(v)) throw new Error("malformed response: PUT /plan-gate");
      return { enabled: v.enabled === true };
    },
    { enabled },
    { auth: true },
  );
}

/** Video mimes the core's attachment validation accepts. */
export const VIDEO_ATTACHMENT_MIMES = ["video/mp4", "video/webm", "video/quicktime"];

export function isVideoAttachmentMime(mime: string): boolean {
  return VIDEO_ATTACHMENT_MIMES.includes(mime);
}

/** Effective mime for a picked image/video attachment, falling back to file extension. */
export function effectiveAttachmentMime(file: File): string | null {
  const type = file.type.trim().toLowerCase();
  if (type.startsWith("image/") || isVideoAttachmentMime(type)) return type;
  const name = file.name.toLowerCase();
  if (name.endsWith(".mp4")) return "video/mp4";
  if (name.endsWith(".webm")) return "video/webm";
  if (name.endsWith(".mov")) return "video/quicktime";
  if (name.endsWith(".png")) return "image/png";
  if (name.endsWith(".jpg") || name.endsWith(".jpeg")) return "image/jpeg";
  if (name.endsWith(".webp")) return "image/webp";
  if (name.endsWith(".gif")) return "image/gif";
  return null;
}
