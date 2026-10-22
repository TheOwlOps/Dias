/**
 * PlanCard — the agent's step plan (update_plan tool) as a checklist:
 * what the bot intends to do, which step it is on, what is done.
 * Rendered pinned above the composer while a session has a live
 * plan, and attached to the reply that produced it.
 */
import { Ban, CheckCircle2, Circle, ListChecks, Loader2 } from "lucide-react";
import type { PlanStep } from "../lib/types";
import { useLanguage } from "../lib/language";

/**
 * Status -> icon (internal labels: done / in_progress / blocked / pending).
 *
 * `blocked` comes from the backend plan tool — see
 * crates/boom-core/src/tools/plan.rs, where the step status enum is
 * `pending | in_progress | blocked | done`. The frontend `PlanStep`
 * union in lib/types.ts has not been widened to include "blocked" yet,
 * so it is recognised here by string comparison: this compiles against
 * the current union and already renders correctly for runtime data
 * (and once the union is widened).
 */
function stepIcon(status: PlanStep["status"]) {
  if (status === "done") return <CheckCircle2 size={13} />;
  if (status === "in_progress")
    return <Loader2 size={13} className="thoughts-spin" />;
  if ((status as string) === "blocked") return <Ban size={13} />;
  return <Circle size={13} />;
}

export function PlanCard({
  steps,
  compact = false,
  live = false,
}: {
  steps: PlanStep[];
  compact?: boolean;
  /** True while the plan is streaming/updating live: shows a small
   * spinner next to the progress and marks the root `plan-card-live`.
   * Optional — callers that omit it render exactly as before. */
  live?: boolean;
}) {
  const { t } = useLanguage();
  if (steps.length === 0) return null;
  const done = steps.filter((s) => s.status === "done").length;
  const blocked = steps.filter(
    (s) => (s.status as string) === "blocked",
  ).length;
  const baseProgress = t("chat.planProgress")
    .replace("{done}", String(done))
    .replace("{total}", String(steps.length));
  // No i18n key exists yet for a "blocked" label (proposed:
  // `chat.planBlocked`, for the main agent to add), so when any step is
  // blocked the count is appended as a plain number only.
  const progress =
    blocked > 0 ? `${baseProgress} · ${blocked}` : baseProgress;
  return (
    <div
      className={`plan-card${compact ? " plan-card-compact" : ""}${live ? " plan-card-live" : ""}`}
    >
      <div className="plan-card-head">
        <ListChecks size={13} aria-hidden="true" />
        <span className="plan-card-title">{t("chat.planTitle")}</span>
        <span className="plan-card-progress" aria-label={progress}>
          {progress}
        </span>
        {live && (
          <Loader2 size={12} className="thoughts-spin" aria-hidden="true" />
        )}
      </div>
      <ol className="plan-card-steps">
        {steps.map((s, i) => (
          <li key={`${i}-${s.text}`} className={`plan-step plan-step-${s.status}`}>
            <span className="plan-step-icon" aria-hidden="true">
              {stepIcon(s.status)}
            </span>
            <span className="plan-step-text">{s.text}</span>
          </li>
        ))}
      </ol>
    </div>
  );
}
