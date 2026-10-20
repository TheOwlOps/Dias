/**
 * PlanCard — the agent's step plan (update_plan tool) as a checklist:
 * what the bot intends to do, which step it is on, what is done.
 * Rendered pinned above the composer while a session has a live
 * plan, and attached to the reply that produced it.
 */
import { CheckCircle2, Circle, ListChecks, Loader2 } from "lucide-react";
import type { PlanStep } from "../lib/types";
import { useLanguage } from "../lib/language";

export function PlanCard({ steps, compact = false }: { steps: PlanStep[]; compact?: boolean }) {
  const { t } = useLanguage();
  if (steps.length === 0) return null;
  const done = steps.filter((s) => s.status === "done").length;
  return (
    <div className={`plan-card${compact ? " plan-card-compact" : ""}`}>
      <div className="plan-card-head">
        <ListChecks size={13} aria-hidden="true" />
        <span className="plan-card-title">{t("chat.planTitle")}</span>
        <span className="plan-card-progress">
          {t("chat.planProgress")
            .replace("{done}", String(done))
            .replace("{total}", String(steps.length))}
        </span>
      </div>
      <ol className="plan-card-steps">
        {steps.map((s, i) => (
          <li key={i} className={`plan-step plan-step-${s.status}`}>
            <span className="plan-step-icon" aria-hidden="true">
              {s.status === "done" ? (
                <CheckCircle2 size={13} />
              ) : s.status === "in_progress" ? (
                <Loader2 size={13} className="thoughts-spin" />
              ) : (
                <Circle size={13} />
              )}
            </span>
            <span className="plan-step-text">{s.text}</span>
          </li>
        ))}
      </ol>
    </div>
  );
}
