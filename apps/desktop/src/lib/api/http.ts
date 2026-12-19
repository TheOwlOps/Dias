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
export const DEFAULT_TIMEOUT_MS = 10_000;

/** Chat (SSE) needs a longer budget — the model streams for a while. */
export const CHAT_TIMEOUT_MS = 120_000;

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
export async function fetchWithTimeout(url: string, init: RequestInit, timeoutMs: number): Promise<Response> {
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

export function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null;
}

export function isStringArray(v: unknown): v is string[] {
  return Array.isArray(v) && v.every((d): d is string => typeof d === 'string');
}

export function reqString(v: unknown, field: string): string {
  if (typeof v !== 'string') throw new Error(`malformed response: ${field} must be a string`);
  return v;
}

export function nullableString(v: unknown, field: string): string | null {
  return v === null ? null : reqString(v, field);
}

/** Extract the server's `{"error"}` message for a failed response. */
export async function readErrorMessage(res: Response): Promise<string> {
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
export async function throwForFailedResponse(res: Response): Promise<never> {
  const { message, code } = await readErrorBody(res);
  if (res.status === 429) throw new AgentBusyError(message);
  throw new ApiHttpError(res.status, message, code);
}

/** GET `path`, validate the JSON body with `parse`. Transport failures
 * throw BackendUnreachableError; HTTP error responses throw ApiHttpError. */
export async function getJson<T>(path: string, parse: (v: unknown) => T): Promise<T> {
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

export function parseErrors(v: unknown, field: string): Record<string, string> {
  if (!isRecord(v)) throw new Error(`malformed response: ${field} must be an object`);
  const out: Record<string, string> = {};
  for (const [k, e] of Object.entries(v)) {
    if (typeof e !== 'string') throw new Error(`malformed response: ${field}["${k}"] must be a string`);
    out[k] = e;
  }
  return out;
}

export function isFiniteNumber(v: unknown): v is number {
  return typeof v === 'number' && Number.isFinite(v);
}

/** Nullable number field: absent/null → null; a finite number → itself; anything else → malformed. */
export function parseNullableNumber(v: unknown): number | null | undefined {
  if (v === undefined || v === null) return null;
  return isFiniteNumber(v) ? v : undefined;
}

/**
 * JSON request with a body (POST/PUT/DELETE). Validates the response with
 * `parse`. Transport failures throw BackendUnreachableError; HTTP error
 * responses throw ApiHttpError. Mirrors getJson conventions.
 */
export async function sendJson<T>(method: 'POST' | 'PUT' | 'DELETE', path: string, parse: (v: unknown) => T, payload?: unknown, opts?: { auth?: boolean }): Promise<T> {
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

export function parseOptionalDigestString(v: unknown): string | null {
  return typeof v === 'string' && v.length > 0 ? v : null;
}

export function parseStringList(v: unknown): string[] {
  if (!Array.isArray(v)) return [];
  return v.filter((x): x is string => typeof x === 'string');
}

export function optFiniteNumber(v: unknown): number | null {
  return typeof v === 'number' && Number.isFinite(v) ? v : null;
}

export function optNonEmptyString(v: unknown): string | null {
  return typeof v === 'string' && v.trim() ? v : null;
}

/** Validate a string→string record (env / headers). Throws on bad shapes. */
export function parseStringRecord(v: unknown, field: string): Record<string, string> {
  if (!isRecord(v)) throw new Error(`malformed response: ${field} must be an object`);
  const out: Record<string, string> = {};
  for (const [k, e] of Object.entries(v)) {
    if (typeof e !== 'string') throw new Error(`malformed response: ${field}["${k}"] must be a string`);
    out[k] = e;
  }
  return out;
}

export function optStringRecord(v: unknown, field: string): Record<string, string> | undefined {
  return v === undefined || v === null ? undefined : parseStringRecord(v, field);
}

export function stringList(v: unknown): string[] {
  return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : [];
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
export function parseOkFlag(v: unknown, path: string): void {
  if (!isRecord(v) || v.ok !== true) throw new Error(`malformed response: ${path}`);
}

export function reqNumber(v: unknown, field: string): number {
  if (!isFiniteNumber(v)) throw new Error(`malformed response: ${field} must be a number`);
  return v;
}

export function reqBoolean(v: unknown, field: string): boolean {
  if (typeof v !== "boolean") throw new Error(`malformed response: ${field} must be a boolean`);
  return v;
}
