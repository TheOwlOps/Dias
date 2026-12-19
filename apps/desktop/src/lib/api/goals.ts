import { isRecord, getJson, sendJson, reqBoolean, reqNumber } from "./http";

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
