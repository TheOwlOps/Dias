/**
 * PlanCard — the agent's step plan (update_plan tool) as a checklist:
 * what the bot intends to do, which step it is on, what is done.
 * Rendered pinned above the composer while a session has a live
 * plan, and attached to the reply that produced it.
 *
 * Phase-2 surface (narration ladder + plan hygiene): while the plan
 * is LIVE the header names the current step ("Step n of m") plus an
 * elapsed clock once the turn runs past 10s, and a step that has
 * been running with no narration change is flagged as stalled. A
 * settled (non-live) card never shows a spinning loader — an
 * interrupted plan is not "working" — and blocked steps carry a
 * text chip, not color alone. A finished plan from a >10s turn can
 * collapse to a one-line summary the user clicks to expand.
 */
import { useState } from "react";
import {
  Ban,
  CheckCircle2,
  Circle,
  CircleDot,
  ListChecks,
  Loader2,
} from "lucide-react";
import type { PlanStep } from "../lib/types";
import {
  currentStepNumber,
  formatElapsedClock,
  planAllResolved,
  planProgress,
} from "../lib/planState";
import { useLanguage } from "../lib/language";

/**
 * Status -> icon (internal labels: done / in_progress / blocked / pending).
 *
 * `blocked` comes from the backend plan tool — see
 * crates/boom-core/src/tools/plan.rs, where the step status enum is
 * `pending | in_progress | blocked | done`. The frontend `PlanStep`
 * union in lib/types.ts includes "blocked", and every plan payload is
 * normalized against that full union by `parsePlanSteps` in
 * lib/planState.ts, so a blocked step renders here with its Ban icon
 * and counts toward the header's blocked label — the raw status
 * string itself is never shown to the user.
 *
 * An in_progress step spins ONLY while the card is live. On a settled
 * card (plan attached to a finished/interrupted reply) it renders a
 * half-done CircleDot instead: a spinner there would claim work is
 * still happening when it is not.
 */
function stepIcon(status: PlanStep["status"], live: boolean) {
  if (status === "done") return <CheckCircle2 size={13} />;
  if (status === "in_progress")
    return live ? (
      <Loader2 size={13} className="thoughts-spin" />
    ) : (
      <CircleDot size={13} />
    );
  if (status === "blocked") return <Ban size={13} />;
  return <Circle size={13} />;
}

export function PlanCard({
  steps,
  compact = false,
  live = false,
  elapsedMs,
  stalled = false,
  turnMs,
  collapsibleSummary = false,
}: {
  steps: PlanStep[];
  compact?: boolean;
  /** True while the plan is streaming/updating live: shows a small
   * spinner next to the progress and marks the root `plan-card-live`.
   * Optional — callers that omit it render exactly as before. */
  live?: boolean;
  /** Elapsed time of the current turn in ms. On a live card it is
   * appended to the header as a clock once it exceeds 10s; it also
   * fills the stall note's elapsed placeholder. */
  elapsedMs?: number;
  /** True when the in-progress step has been running ~60s with no
   * narration change: that step is flagged and a stall note renders
   * under it. */
  stalled?: boolean;
  /** Total duration of the finished turn in ms — drives the
   * completion-summary collapse together with `collapsibleSummary`. */
  turnMs?: number;
  /** When true (and the turn ran >10s and every step resolved) the
   * card starts collapsed to a one-line summary button. */
  collapsibleSummary?: boolean;
}) {
  const { t } = useLanguage();
  const [expanded, setExpanded] = useState(false);
  if (steps.length === 0) return null;
  // The counter is derived from the step statuses themselves (never a
  // stored counter), so it always matches the checklist being shown.
  const { done, blocked, total } = planProgress(steps);

  // Completion summary collapse: a finished plan from a long turn is
  // history, not a working surface — show one line ("✓ N steps ·
  // m:ss", plus the blocked count when any) until the user expands.
  const canCollapse =
    collapsibleSummary &&
    turnMs != null &&
    turnMs > 10000 &&
    planAllResolved(steps);
  if (canCollapse && !expanded) {
    const summary = t("chat.planSummaryLine", {
      done,
      elapsed: formatElapsedClock(turnMs ?? 0),
    });
    const line =
      blocked > 0
        ? `${summary} · ${t("chat.planBlockedCount", { count: blocked })}`
        : summary;
    return (
      <button
        type="button"
        className={`plan-card-summary${compact ? " plan-card-compact" : ""}`}
        aria-expanded={false}
        onClick={() => setExpanded(true)}
      >
        {line}
      </button>
    );
  }

  let baseProgress: string;
  if (live) {
    // Live header: where the plan IS, not where it ended up — the
    // current step number, plus the elapsed clock once the turn has
    // run long enough for the wait to be worth naming (>10s).
    baseProgress = t("chat.planCurrentStep", {
      n: currentStepNumber(steps),
      m: total,
    });
    if (elapsedMs != null && elapsedMs > 10000) {
      baseProgress = `${baseProgress} · ${formatElapsedClock(elapsedMs)}`;
    }
  } else {
    baseProgress = t("chat.planProgress", { done, total });
  }
  const progress =
    blocked > 0
      ? `${baseProgress} · ${t("chat.planBlockedCount", { count: blocked })}`
      : baseProgress;
  const headInner = (
    <>
      <ListChecks size={13} aria-hidden="true" />
      <span className="plan-card-title">{t("chat.planTitle")}</span>
      <span className="plan-card-progress" aria-label={progress}>
        {progress}
      </span>
      {live && (
        <Loader2 size={12} className="thoughts-spin" aria-hidden="true" />
      )}
    </>
  );
  return (
    <div
      className={`plan-card${compact ? " plan-card-compact" : ""}${live ? " plan-card-live" : ""}`}
    >
      {canCollapse ? (
        // Expanded from the summary line: the header itself is the
        // toggle that re-collapses the card.
        <button
          type="button"
          className="plan-card-head plan-card-head-toggle"
          aria-expanded={true}
          onClick={() => setExpanded(false)}
        >
          {headInner}
        </button>
      ) : (
        <div className="plan-card-head">{headInner}</div>
      )}
      <ol className="plan-card-steps">
        {steps.map((s, i) => {
          const isStalled = stalled && s.status === "in_progress";
          return (
            <li
              key={`${i}-${s.text}`}
              className={`plan-step plan-step-${s.status}${isStalled ? " plan-step-stalled" : ""}`}
            >
              <span className="plan-step-icon" aria-hidden="true">
                {stepIcon(s.status, live)}
              </span>
              <span className="plan-step-text">{s.text}</span>
              {s.status === "blocked" && (
                <span className="plan-step-blocked-chip">
                  {t("chat.planBlockedStep")}
                </span>
              )}
              {isStalled && (
                <span className="plan-step-stall-note">
                  {t("chat.stallWaiting", {
                    elapsed: formatElapsedClock(elapsedMs ?? 0),
                  })}
                </span>
              )}
            </li>
          );
        })}
      </ol>
    </div>
  );
}
