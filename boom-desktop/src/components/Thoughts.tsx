/**
 * Thoughts — Grok-style collapsible reasoning timeline.
 *
 * During a turn it shows the live phase steps ("Đang nghĩ…", "Đang gọi
 * tool…"); after the turn it collapses to a one-line summary ("Suy nghĩ
 * trong 12s") that expands on click. Pure timeline rendering — no
 * decorative content: when there are no steps, it renders nothing.
 *
 * Monochrome, respects prefers-reduced-motion.
 */
import { useState } from "react";
import { Brain, ChevronDown, CheckCircle2, Loader2 } from "lucide-react";
import type { ThoughtStep } from "../lib/types";
import { useLanguage } from "../lib/language";

interface ThoughtsProps {
  /** Phase steps collected during the turn (chronological). */
  steps: ThoughtStep[];
  /** Wall-clock ms the turn took (shown in the collapsed summary). */
  turnMs?: number;
  /** True while the turn is still running — shows a live spinner. */
  live?: boolean;
  /** Currently active phase label (for the live header). */
  liveLabel?: string | null;
  /** The model's reasoning text, streaming in while `live`. */
  thoughtText?: string;
}

function formatDuration(ms: number, t: (k: string) => string): string {
  const s = Math.max(1, Math.round(ms / 1000));
  if (s < 60) return t("chat.thoughtsSeconds").replace("{n}", String(s));
  const m = Math.floor(s / 60);
  return t("chat.thoughtsMinutes").replace("{n}", String(m));
}

/** Human label for a backend phase key. Falls back to the raw phase. */
function phaseLabel(phase: string, t: (k: string) => string): string {
  const key = `chat.phase_${phase}`;
  const labeled = t(key);
  // t() returns the key itself when untranslated — fall back to raw phase.
  return labeled === key ? phase : labeled;
}

export function Thoughts({ steps, turnMs, live = false, liveLabel = null, thoughtText }: ThoughtsProps) {
  const { t } = useLanguage();
  const [userOpen, setOpen] = useState(false);
  // While the turn runs, the panel stays expanded — watching the bot
  // think is the point. It collapses to the summary when done.
  const open = live || userOpen;

  if (steps.length === 0 && !live) return null;

  const summary = live
    ? (liveLabel ?? t("chat.thinking"))
    : turnMs != null
      ? t("chat.thoughtsDoneIn").replace("{d}", formatDuration(turnMs, t))
      : t("chat.thoughts");

  return (
    <div className={`thoughts${open ? " is-open" : ""}${live ? " is-live" : ""}`}>
      <button
        type="button"
        className="thoughts-toggle"
        onClick={() => setOpen((o) => !o)}
        aria-expanded={open}
      >
        {live ? (
          <Loader2 size={13} className="thoughts-spin" aria-hidden="true" />
        ) : (
          <Brain size={13} aria-hidden="true" />
        )}
        <span className="thoughts-summary">{summary}</span>
        <ChevronDown
          size={13}
          aria-hidden="true"
          className={`thoughts-chevron${open ? " is-open" : ""}`}
        />
      </button>
      {open && (
        <>
        <ol className="thoughts-steps" aria-label={t("chat.thoughts")}>
          {steps.map((s, i) => {
            const isLast = i === steps.length - 1;
            const showSpinner = live && isLast;
            return (
              <li key={`${s.phase}-${s.atMs}-${i}`} className="thoughts-step">
                <span className="thoughts-step-icon" aria-hidden="true">
                  {showSpinner ? (
                    <Loader2 size={12} className="thoughts-spin" />
                  ) : (
                    <CheckCircle2 size={12} />
                  )}
                </span>
                {s.phase === "narration" || s.phase === "thought" ? (
                  <span className="thoughts-step-narration">{s.detail}</span>
                ) : (
                  <>
                    <span className="thoughts-step-label">{phaseLabel(s.phase, t)}</span>
                    {s.detail && (
                      <span className="thoughts-step-detail" title={s.detail}>
                        {s.detail}
                      </span>
                    )}
                  </>
                )}
                <span className="thoughts-step-time">
                  +{(s.atMs / 1000).toFixed(1)}s
                </span>
              </li>
            );
          })}
        </ol>
        {live && thoughtText && (
          <div className="thoughts-live-thought">{thoughtText}</div>
        )}
        </>
      )}
    </div>
  );
}
