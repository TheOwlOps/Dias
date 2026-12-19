import {
  isRecord,
  reqString,
  getJson,
  sendJson,
  fetchWithTimeout,
  API_BASE,
  apiAuthHeaders,
  DEFAULT_TIMEOUT_MS,
  readErrorMessage,
  reqBoolean,
  reqNumber,
  nullableString,
} from "./http";
import { ApprovalRequestError } from "./approvals";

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
