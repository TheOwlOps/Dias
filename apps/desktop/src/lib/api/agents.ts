import { isRecord, reqString, getJson, sendJson, isStringArray } from "./http";
import { type Bot } from "../types";
import { parseBotBody, parseBot } from "./bots";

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
