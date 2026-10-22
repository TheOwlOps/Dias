/// <reference types="vite/client" />
/**
 * Thin HTTP client for the Boom gateway API (`crates/boom-core (Rust)`, see API_CONTRACT.md).
 * No retries, no caching — failures surface honestly.
 * Every response is validated at runtime (unknown + narrowing); wrong shapes throw.
 * Transport failures (network errors, timeouts) and non-2xx responses throw
 * `BackendUnreachableError` — components should detect it with
 * `isBackendUnreachableError()` and render a fallback instead of crashing.
 */
import type {
  Bot, BotDraft, BotTemplate, ChannelState, ChannelStatus, ChatReply, ChatRequest, ChatStatus, Health,
  McpServerConfig, McpServerStatus, NodeStatus, Session,
} from './types';
import type { MarketplaceItem } from '../data/marketplace';

export const API_BASE: string = import.meta.env.VITE_API_BASE ?? 'http://localhost:18080';
/** Default per-request timeout: fail fast when the backend is not reachable. */
const DEFAULT_TIMEOUT_MS = 10_000;
/** Chat (SSE) needs a longer budget — the model streams for a while. */
const CHAT_TIMEOUT_MS = 120_000;

/**
 * Base message for every backend-outage failure. The desktop app spawns the
 * backend itself, so the fix is a restart — not a shell command.
 */
export const BACKEND_UNREACHABLE_MESSAGE =
  'Boom backend is not running. Please restart the app — it starts automatically.';

/**
 * Help text for backend-outage failures. The frontend always runs inside
 * Tauri now; kept as a function so existing imports keep working.
 */
export function getBackendHelpText(): string {
  return BACKEND_UNREACHABLE_MESSAGE;
}

/**
 * Thrown for every failure to get a usable response from the backend:
 * network errors (connection refused, DNS), request timeouts, and
 * non-2xx HTTP responses. Catch it with `isBackendUnreachableError()`.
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

/** GET `path`, validate the JSON body with `parse`. Failures throw BackendUnreachableError. */
async function getJson<T>(path: string, parse: (v: unknown) => T): Promise<T> {
  const res = await fetchWithTimeout(`${API_BASE}${path}`, {}, DEFAULT_TIMEOUT_MS);
  if (!res.ok) throw new BackendUnreachableError(await readErrorMessage(res));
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

function parseHealth(v: unknown): Health {
  if (!isRecord(v)) throw new Error('malformed response: /api/health');
  return { status: reqString(v.status, 'status'), version: reqString(v.version, 'version'), model: reqString(v.model, 'model') };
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

function parseChannelEntry(c: unknown): ChannelStatus {
  if (!isRecord(c)) throw new Error('malformed response: channel entry');
  const name = reqString(c.name ?? c.id, 'channel.name');
  const id = typeof c.id === 'string' && c.id.trim() !== '' ? c.id : name;
  const state = 'status' in c ? parseChannelState(c.status) : parseChannelState(c.connected);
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
  };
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
  };
}

export function getHealth(): Promise<Health> { return getJson('/api/health', parseHealth); }
export function listSessions(): Promise<Session[]> { return getJson('/api/sessions', parseSessions); }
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
 * Non-2xx responses throw BackendUnreachableError carrying the server's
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

/* ---------------- Custom bots (Grok-style) -------------------------------- */

function parseBot(v: unknown): Bot {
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
    skill_names: isStringArray(v.skill_names) ? v.skill_names : [],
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
 * `parse`. Failures throw BackendUnreachableError. Mirrors getJson conventions.
 */
async function sendJson<T>(method: 'POST' | 'PUT' | 'DELETE', path: string, parse: (v: unknown) => T, payload?: unknown): Promise<T> {
  const res = await fetchWithTimeout(`${API_BASE}${path}`, {
    method,
    headers: { 'Content-Type': 'application/json' },
    body: payload === undefined ? undefined : JSON.stringify(payload),
  }, DEFAULT_TIMEOUT_MS);
  if (!res.ok) throw new BackendUnreachableError(await readErrorMessage(res));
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
  return getJson(`/api/plans/${encodeURIComponent(sessionId)}`, (v) => {
    if (!isRecord(v) || !isRecord(v.plan) || !Array.isArray(v.plan.steps)) return null;
    const steps = v.plan.steps
      .filter(isRecord)
      .map((s) => ({
        text: typeof s.text === "string" ? s.text : "",
        status: (s.status === "in_progress" || s.status === "done" ? s.status : "pending") as
          | "pending"
          | "in_progress"
          | "done",
      }))
      .filter((s) => s.text.length > 0);
    return steps.length > 0 ? steps : null;
  });
}

/** Load persisted history for a session (e.g. `botmsg_<bot_id>`). */
export function getSessionMessages(sessionId: string): Promise<SessionMessage[]> {
  return getJson(`/api/sessions/${encodeURIComponent(sessionId)}/messages`, parseSessionMessages);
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
  return sendJson('PUT', `/api/bots/${encodeURIComponent(id)}`, (v) => parseBotBody(v, 'PUT /api/bots/:id'), draft);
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
    env_keys: isStringArray(v.env_keys) ? v.env_keys : [],
    disabled: v.disabled === true,
    running: v.running === true,
    tool_count: typeof v.tool_count === 'number' ? v.tool_count : 0,
    error: typeof v.error === 'string' ? v.error : null,
  };
}

function parseMcpServers(v: unknown): McpServerStatus[] {
  if (!isRecord(v) || !Array.isArray(v.servers)) throw new Error('malformed response: /api/mcp/servers');
  return v.servers.map(parseMcpServerStatus);
}

export async function getSidebarOrder(): Promise<string[]> {
  const res = await fetch(`${API_BASE}/api/sidebar/order`);
  if (!res.ok) return [];
  const body = (await res.json()) as { order?: string[] };
  return Array.isArray(body.order) ? body.order : [];
}

export async function setSidebarOrder(order: string[]): Promise<void> {
  await fetch(`${API_BASE}/api/sidebar/order`, {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ order }),
  });
}

export interface BoomMcpServerInfo {
  available: boolean;
  command: string | null;
}

/** Where the bundled boom-mcp sidecar lives (null in dev builds). */
export async function getBoomMcpServer(): Promise<BoomMcpServerInfo> {
  const res = await fetch(`${API_BASE}/api/mcp/boom-server`);
  if (!res.ok) return { available: false, command: null };
  return (await res.json()) as BoomMcpServerInfo;
}

export function listMcpServers(): Promise<McpServerStatus[]> {
  return getJson('/api/mcp/servers', parseMcpServers);
}

export function saveMcpServers(servers: Record<string, McpServerConfig>): Promise<void> {
  return sendJson('PUT', '/api/mcp/servers', () => undefined, { mcp_servers: servers });
}

export function deleteMcpServer(name: string): Promise<void> {
  return sendJson('DELETE', `/api/mcp/servers/${encodeURIComponent(name)}`, () => undefined);
}

export function refreshMcpServer(name: string): Promise<number> {
  return sendJson('POST', `/api/mcp/servers/${encodeURIComponent(name)}/refresh`, (v) => {
    if (!isRecord(v) || typeof v.tool_count !== 'number') throw new Error('malformed response: mcp refresh');
    return v.tool_count;
  });
}

function parseNodeStatus(v: unknown): NodeStatus {
  if (!isRecord(v)) throw new Error('malformed response: node status');
  return {
    installed: v.installed === true,
    installing: v.installing === true,
    progress_pct: typeof v.progress_pct === 'number' ? v.progress_pct : null,
    error: typeof v.error === 'string' ? v.error : null,
    version: typeof v.version === 'string' ? v.version : '',
  };
}

export function getNodeStatus(): Promise<NodeStatus> {
  return getJson('/api/mcp/node', parseNodeStatus);
}

export function installNode(): Promise<void> {
  return sendJson('POST', '/api/mcp/node/install', () => undefined);
}

/* ---------------- Marketplace ------------------------------------------- */

function parseMarketplaceKind(v: unknown): MarketplaceItem['kind'] {
  if (v === 'plugin' || v === 'tool' || v === 'bot') return v;
  throw new Error('malformed response: marketplace item.kind must be "plugin", "tool" or "bot"');
}

function parseMarketplaceItem(v: unknown): MarketplaceItem {
  if (!isRecord(v)) throw new Error('malformed response: marketplace item entry');
  return {
    id: reqString(v.id, 'marketplace item.id'),
    name: reqString(v.name, 'marketplace item.name'),
    icon: reqString(v.icon, 'marketplace item.icon'),
    description: reqString(v.description, 'marketplace item.description'),
    category: reqString(v.category, 'marketplace item.category'),
    featured: v.featured === true ? true : undefined,
    kind: parseMarketplaceKind(v.kind),
  };
}

/** Parse `GET /api/marketplace` -> `{items: MarketplaceItem[]}`. */
function parseMarketplace(v: unknown): MarketplaceItem[] {
  if (!isRecord(v) || !Array.isArray(v.items)) throw new Error('malformed response: /api/marketplace');
  return v.items.map(parseMarketplaceItem);
}

/**
 * Parse `GET /api/marketplace/installed`.
 * Accepts `{installed: string[]}` (primary) or `{ids: string[]}`.
 */
function parseMarketplaceInstalled(v: unknown): string[] {
  if (!isRecord(v)) throw new Error('malformed response: /api/marketplace/installed');
  if (isStringArray(v.installed)) return v.installed;
  if (isStringArray(v.ids)) return v.ids;
  throw new Error('malformed response: /api/marketplace/installed must carry an installed/ids string[]');
}

export function getMarketplace(): Promise<MarketplaceItem[]> {
  return getJson('/api/marketplace', parseMarketplace);
}

export function getMarketplaceInstalled(): Promise<string[]> {
  return getJson('/api/marketplace/installed', parseMarketplaceInstalled);
}

export function installMarketplaceItem(id: string): Promise<void> {
  return sendJson('POST', '/api/marketplace/install', () => undefined, { id });
}

export function uninstallMarketplaceItem(id: string): Promise<void> {
  return sendJson('POST', '/api/marketplace/uninstall', () => undefined, { id });
}

/* ---------------- Provider setup wizard ----------------------------------- */

/**
 * Backend contract (crates/boom-core (Rust), extends webui API_CONTRACT.md):
 *   POST /api/providers/config -> { provider_id, api_key, model, base_url? } -> { ok: true }
 *   POST /api/providers/test   -> { provider_id } -> { ok: boolean, message: string }
 *
 * Keys are only ever sent to the backend; the client never persists them
 * (localStorage included).
 */
export interface ProviderConfigDraft {
  /** API key for the provider; omit when the provider needs no key (Ollama). */
  apiKey?: string;
  /** Model id the wizard picked for this provider. */
  model?: string;
  /** Custom base URL (OpenAI-compatible endpoints only). */
  baseUrl?: string;
}

function parseOkFlag(v: unknown, path: string): void {
  if (!isRecord(v) || v.ok !== true) throw new Error(`malformed response: ${path}`);
}

/** Save the wizard's provider choice (writes ~/.boom/providers.json 0600). */
export function saveProviderConfig(providerId: string, draft: ProviderConfigDraft): Promise<void> {
  return sendJson('POST', '/api/providers/config',
    (v) => parseOkFlag(v, 'POST /api/providers/config'),
    {
      provider_id: providerId,
      api_key: draft.apiKey,
      model: draft.model,
      base_url: draft.baseUrl,
    });
}

export interface ProviderTestResult {
  ok: boolean;
  message: string | null;
}

function parseProviderTest(v: unknown): ProviderTestResult {
  if (!isRecord(v)) throw new Error('malformed response: POST /api/providers/test');
  if (typeof v.ok !== 'boolean') throw new Error('malformed response: POST /api/providers/test — ok must be a boolean');
  return { ok: v.ok, message: typeof v.message === 'string' ? v.message : null };
}

/**
 * Test the currently saved config for `providerId`.
 * Call `saveProviderConfig()` first — the backend tests what it has stored.
 */
export function testProviderConnection(providerId: string): Promise<ProviderTestResult> {
  return sendJson('POST', '/api/providers/test', parseProviderTest, { provider_id: providerId });
}

/* ---------------- Provider-not-configured detection --------------------- */

/**
 * Exact `error` string the gateway returns from POST /api/chat when the
 * backend runs degraded because no AI provider key is configured
 * (`self._error(503, "agent brain not configured")` in crates/boom-core (Rust) —
 * see `build_real_api`). `readErrorMessage()` keeps it intact on
 * `BackendUnreachableError.detail`.
 */
export const PROVIDER_NOT_CONFIGURED_ERROR = 'agent brain not configured';

/**
 * True when `err` is the backend honestly reporting that chat cannot run
 * because no AI provider is configured (HTTP 503). The chat view uses this
 * to show a gentle "open Settings" prompt instead of the generic
 * backend-unreachable error.
 */
export function isProviderNotConfiguredError(err: unknown): err is BackendUnreachableError {
  return (
    isBackendUnreachableError(err) &&
    err.detail === PROVIDER_NOT_CONFIGURED_ERROR
  );
}

/* ---------------- Zalo Personal ----------------------------------------- */

/**
 * Backend contract (crates/boom-core (Rust), extends webui API_CONTRACT.md):
 *   GET  /api/channels/zalo-personal/status -> { connected: boolean, phone_masked: string | null }
 *   POST /api/channels/zalo-personal/login  -> { phone, password } -> { connected: boolean, phone_masked: string | null }
 *   POST /api/channels/zalo-personal/logout -> { ok: true }
 *
 * Zalo Personal uses an unofficial API — credentials are only ever sent over
 * this call; the client never stores them (localStorage included).
 */
export interface ZaloPersonalStatus {
  /** Whether the personal Zalo account is currently connected. */
  connected: boolean;
  /** Masked phone number (e.g. "09***1234"), or null when not connected. */
  phoneMasked: string | null;
}

/**
 * Parse GET /api/channels/zalo-personal/status and
 * POST /api/channels/zalo-personal/login responses.
 * `phone_masked` is optional — absent/null means "not masked by the backend".
 */
function parseZaloPersonalStatus(v: unknown, path: string): ZaloPersonalStatus {
  if (!isRecord(v)) throw new Error(`malformed response: ${path}`);
  if (typeof v.connected !== 'boolean') throw new Error(`malformed response: ${path} — connected must be a boolean`);
  return {
    connected: v.connected,
    phoneMasked: v.phone_masked === undefined ? null : nullableString(v.phone_masked, 'zalo-personal.phone_masked'),
  };
}

export function zaloPersonalStatus(): Promise<ZaloPersonalStatus> {
  return getJson('/api/channels/zalo-personal/status', (v) =>
    parseZaloPersonalStatus(v, 'GET /api/channels/zalo-personal/status'));
}

export function zaloPersonalLogin(phone: string, password: string): Promise<ZaloPersonalStatus> {
  return sendJson('POST', '/api/channels/zalo-personal/login',
    (v) => parseZaloPersonalStatus(v, 'POST /api/channels/zalo-personal/login'),
    { phone, password });
}

export function zaloPersonalLogout(): Promise<void> {
  return sendJson('POST', '/api/channels/zalo-personal/logout', () => undefined);
}

/* ---------------- Ollama ----------------------------------------------- */

/**
 * Backend contract (crates/boom-core (Rust), extends webui API_CONTRACT.md):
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

interface SseState { text: string | null; sessionId: string; strategy: string; errors: Record<string, string> }

/** Handle one parsed SSE event. Returns true on terminal `done`; throws on `error`. */
function handleSseEvent(name: string, data: unknown, onStatus: ((s: ChatStatus) => void) | undefined, st: SseState): boolean {
  if (name === 'status') {
    if (isRecord(data) && typeof data.phase === 'string') {
      onStatus?.({
        phase: data.phase,
        detail: typeof data.detail === 'string' ? data.detail : undefined,
      });
    }
  } else if (name === 'message') {
    if (isRecord(data) && typeof data.text === 'string') st.text = data.text;
  } else if (name === 'done') {
    if (isRecord(data)) {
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
  const st: SseState = { text: null, sessionId: '', strategy: '', errors: {} };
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
  };
}

/**
 * POST /api/chat (SSE stream). Chat keeps its own 120s budget — a 10s default
 * would kill legitimate long model responses. Network/timeout/HTTP failures
 * throw BackendUnreachableError (the timeout detail says "after 120s").
 */
export async function postChat(req: ChatRequest, onStatus?: (s: ChatStatus) => void): Promise<ChatReply> {
  const res = await fetchWithTimeout(`${API_BASE}/api/chat`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', Accept: 'text/event-stream' },
    body: JSON.stringify(req),
  }, CHAT_TIMEOUT_MS);
  if (!res.ok) throw new BackendUnreachableError(await readErrorMessage(res));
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

/** Direct URL to view a page (also used by the PageViewer iframe). */
export function pageUrl(slug: string): string {
  return `${API_BASE}/api/pages/${encodeURIComponent(slug)}`;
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
  /** Pool tier: "hot" (page open), "warm" (context alive, no page), or a future value. */
  tier: string;
  has_page: boolean;
  last_url?: string;
  /** True while a human holds the controls for this bot. */
  control_held?: boolean;
  /** Pending help request (e.g. a login wall or 2FA the bot cannot pass alone). */
  help?: { reason: string; since_ms: number } | null;
}

/** Verbatim sidecar pool status; fields beyond `bots` are optional by contract. */
export interface BrowserPoolStatus {
  bots: BrowserBotStatus[];
  cold_bots?: unknown;
  shards?: number;
  caps?: Record<string, unknown>;
  counts?: Record<string, unknown>;
  downloads?: unknown;
  help_requests?: unknown;
  control_held_bots?: unknown;
}

function parseBrowserStatus(v: unknown): BrowserPoolStatus {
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
        ...(typeof raw.control_held === 'boolean' ? { control_held: raw.control_held } : {}),
        help,
      });
    }
  }
  return {
    bots,
    ...(v.cold_bots !== undefined ? { cold_bots: v.cold_bots } : {}),
    ...(typeof v.shards === 'number' ? { shards: v.shards } : {}),
    ...(isRecord(v.caps) ? { caps: v.caps } : {}),
    ...(isRecord(v.counts) ? { counts: v.counts } : {}),
    ...(v.downloads !== undefined ? { downloads: v.downloads } : {}),
    ...(v.help_requests !== undefined ? { help_requests: v.help_requests } : {}),
    ...(v.control_held_bots !== undefined ? { control_held_bots: v.control_held_bots } : {}),
  };
}

/** GET /api/browser/status — the sidecar pool status, verbatim. */
export function getBrowserStatus(): Promise<BrowserPoolStatus> {
  return getJson('/api/browser/status', parseBrowserStatus);
}

/** SSE URL for one bot's live browser frames (`event: frame`, JSON data). */
export function browserViewUrl(botId: string): string {
  return `${API_BASE}/api/browser/view?bot_id=${encodeURIComponent(botId)}`;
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
  | { bot_id: string; type: 'release' };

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
