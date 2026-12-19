import { type ChatReply, type ChatStatus, type ChatRequest } from "../types";
import {
  isRecord,
  reqString,
  parseErrors,
  ApiHttpError,
  isApiHttpError,
  isStringArray,
  getJson,
  fetchWithTimeout,
  API_BASE,
  apiAuthHeaders,
  CHAT_TIMEOUT_MS,
  throwForFailedResponse,
} from "./http";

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
