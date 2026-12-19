import {
  type ChannelState,
  type SupportLevel,
  type SegmentKind,
  type ChannelCapabilities,
  type ReactionSupport,
  type ChannelSegmentSupport,
  type ChannelStatus,
} from "../types";
import {
  isRecord,
  parseNullableNumber,
  isStringArray,
  isFiniteNumber,
  reqString,
  nullableString,
  getJson,
  sendJson,
} from "./http";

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
