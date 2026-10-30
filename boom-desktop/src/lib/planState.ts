/**
 * Plan-state helpers for the 1:1 chat view (update_plan tool).
 *
 * Pure functions only — no React, no I/O — so the plan lifecycle that
 * used to live as ad-hoc `useState`/`useRef` juggling inside
 * ChatView.tsx is testable in isolation:
 *
 * - Parsing: every plan payload (SSE `plan` phase detail, the
 *   `GET /api/plans/:id` restore body) goes through the ONE lenient
 *   parser here. Step statuses are normalized against the full
 *   `PlanStep` union — including "blocked", which the old inline
 *   parser in `getSessionPlan` silently rewrote to "pending".
 * - Progress: the card's counter is DERIVED from the step statuses
 *   (`planProgress`), never read from a stored counter field.
 * - Lifecycle: a small state machine (`PlanSessionState`) owns the
 *   session's plan. A newly published plan REPLACES the previous one
 *   wholesale (the backend `update_plan` tool does the same), a
 *   session switch clears the previous session's plan synchronously,
 *   and only a plan published during the CURRENT turn may be attached
 *   to that turn's reply — a plan-free turn must not re-attach an
 *   older plan (that is what stacked stale plan cards, blocked steps
 *   included, onto every later reply).
 */
import type { PlanStep } from "./types";

/** Every status a plan step may carry (mirrors the backend plan tool;
 * `failed` is harness-recorded at the end-of-turn settle, never
 * published by the model). */
export const PLAN_STEP_STATUSES: readonly PlanStep["status"][] = [
  "pending",
  "in_progress",
  "blocked",
  "done",
  "failed",
];

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

/**
 * Normalize a raw wire status to the `PlanStep` union. Known statuses
 * (including "blocked") pass through untouched; anything unknown or
 * missing coerces to "pending" rather than dropping the step.
 */
export function normalizePlanStatus(v: unknown): PlanStep["status"] {
  return typeof v === "string" &&
    (PLAN_STEP_STATUSES as readonly string[]).includes(v)
    ? (v as PlanStep["status"])
    : "pending";
}

/**
 * Lenient parser for a raw plan-steps array (SSE detail payload or a
 * persisted plan): non-array input, non-record entries and entries
 * without non-empty string `text` are dropped; an empty result is
 * `null` (no plan), never an empty array.
 */
export function parsePlanSteps(raw: unknown): PlanStep[] | null {
  if (!Array.isArray(raw)) return null;
  const steps: PlanStep[] = [];
  for (const entry of raw) {
    if (!isRecord(entry)) continue;
    if (typeof entry.text !== "string" || entry.text.length === 0) continue;
    const step: PlanStep = {
      text: entry.text,
      status: normalizePlanStatus(entry.status),
    };
    // The recorded failure/block reason rides along — dropping it
    // here is what made a failed step indistinguishable from a
    // passed one in the card.
    if (typeof entry.error === "string" && entry.error.trim().length > 0) {
      step.error = entry.error;
    }
    steps.push(step);
  }
  return steps.length > 0 ? steps : null;
}

/**
 * Parser for the `GET /api/plans/:session_id` body
 * (`{ ok, session_id, plan: { steps, updated_at } | null }`).
 * Returns the session's steps, or `null` when there is no plan.
 */
export function parseSessionPlanResponse(raw: unknown): PlanStep[] | null {
  if (!isRecord(raw) || !isRecord(raw.plan)) return null;
  return parsePlanSteps(raw.plan.steps);
}

/** Progress counters derived from the step statuses themselves. */
export interface PlanProgress {
  done: number;
  blocked: number;
  failed: number;
  total: number;
}

/** Count done/blocked/failed steps from their statuses — the only
 * source of truth for the plan card's counters. `done` counts
 * SUCCEEDED steps only: a failed step is never folded into it. */
export function planProgress(steps: readonly PlanStep[]): PlanProgress {
  let done = 0;
  let blocked = 0;
  let failed = 0;
  for (const s of steps) {
    if (s.status === "done") done += 1;
    else if (s.status === "blocked") blocked += 1;
    else if (s.status === "failed") failed += 1;
  }
  return { done, blocked, failed, total: steps.length };
}

/**
 * Format a millisecond duration as a clock string "m:ss": seconds are
 * zero-padded, minutes are not, and minutes simply overflow past 59
 * (there is no hours form — 72 minutes renders "72:03"). Negative
 * input clamps to "0:00"; sub-second remainders floor away.
 */
export function formatElapsedClock(ms: number): string {
  const totalSeconds = Math.max(0, Math.floor(ms / 1000));
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return `${minutes}:${String(seconds).padStart(2, "0")}`;
}

/**
 * The 1-based position of the step the plan is currently on: the
 * in-progress step when there is one (preferred even if an earlier
 * step is still pending/blocked), else the first step that is not
 * done (pending or blocked). When every step is done this is the
 * total step count; an empty plan yields 0.
 */
export function currentStepNumber(steps: readonly PlanStep[]): number {
  const inProgress = steps.findIndex((s) => s.status === "in_progress");
  if (inProgress >= 0) return inProgress + 1;
  const firstOpen = steps.findIndex((s) => s.status !== "done");
  if (firstOpen >= 0) return firstOpen + 1;
  return steps.length;
}

/**
 * Whether the plan has settled: no step is still pending or
 * in_progress. Blocked and failed count as resolved here (both are
 * terminal states for the plan) — callers that summarize a resolved
 * plan name those counts separately (see `planProgress`).
 */
export function planAllResolved(steps: readonly PlanStep[]): boolean {
  return steps.every(
    (s) => s.status !== "pending" && s.status !== "in_progress",
  );
}

/* ------------------------------------------------------------------ */
/* Session plan lifecycle                                              */
/* ------------------------------------------------------------------ */

export interface PlanSessionState {
  /** Identity of the session the plan belongs to (ChatView's
   * `sessionIdForBot`); a different key means a different session. */
  sessionKey: string | null;
  /** The session's current plan — drives the pinned plan card.
   * Replaced wholesale by each newly published/loaded plan. */
  steps: PlanStep[] | null;
  /** The plan published during the CURRENT turn, if any. Only this
   * may be attached to the turn's reply (see `planToAttach`). */
  turnSteps: PlanStep[] | null;
}

export const initialPlanSessionState: PlanSessionState = {
  sessionKey: null,
  steps: null,
  turnSteps: null,
};

/**
 * Move to another session: the previous session's plan (and any
 * in-flight turn plan) is dropped synchronously, so a stale card —
 * blocked steps included — can never render in the new session while
 * its own plan is still loading. Same key = no-op (same reference).
 */
export function switchPlanSession(
  state: PlanSessionState,
  sessionKey: string | null,
): PlanSessionState {
  if (state.sessionKey === sessionKey) return state;
  return { sessionKey, steps: null, turnSteps: null };
}

/**
 * Apply a plan loaded from the backend for `sessionKey`. A load that
 * resolves after the user already switched sessions is stale and is
 * ignored. A `null` plan clears the card (the session has no plan).
 */
export function applyLoadedPlan(
  state: PlanSessionState,
  sessionKey: string | null,
  steps: PlanStep[] | null,
): PlanSessionState {
  if (state.sessionKey !== sessionKey) return state;
  return { ...state, steps };
}

/**
 * Start a new turn: forget what any earlier turn published, so the
 * reply that ends this turn attaches a plan only if THIS turn
 * published one. The session's pinned plan (`steps`) is untouched —
 * it stays until a new plan replaces it.
 */
export function beginPlanTurn(state: PlanSessionState): PlanSessionState {
  return state.turnSteps === null ? state : { ...state, turnSteps: null };
}

/**
 * A plan was published mid-turn (`update_plan`): it REPLACES the
 * session's previous plan wholesale (no stacking, no merging) and is
 * remembered as this turn's plan for the reply attachment.
 */
export function applyPublishedPlan(
  state: PlanSessionState,
  steps: PlanStep[],
): PlanSessionState {
  return { ...state, steps, turnSteps: steps };
}

/** The plan to attach to the reply that ends the current turn:
 * the plan this turn published, or `undefined` (attach nothing). */
export function planToAttach(
  state: PlanSessionState,
): PlanStep[] | undefined {
  return state.turnSteps ?? undefined;
}
