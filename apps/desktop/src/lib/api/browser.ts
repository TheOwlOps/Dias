import { isRecord, getJson, API_BASE, sendJson, parseOkFlag, reqString } from "./http";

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
