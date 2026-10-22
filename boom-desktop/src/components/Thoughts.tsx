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
import { Brain, ChevronDown, CheckCircle2, Loader2, XCircle } from "lucide-react";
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
  /**
   * Narration prose streamed live during the turn (e.g. the words the
   * bot says before calling a tool), rendered as a final narration step
   * after `steps` — separate from the `thoughtText` reasoning stream.
   * Only shown while `live`; omitted entirely when not passed.
   */
  narration?: string;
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

/**
 * True when a step represents a failure: a dedicated `error` phase, or a
 * `tool_result` whose detail carries the backend's error marker — the
 * harness emits failed tool results as detail `"<tool>:error"` (see
 * `failed_tool_result_marks_error_in_detail` in the core harness tests).
 * No other inference: success tool results keep the plain tool name.
 */
function isErrorStep(s: ThoughtStep): boolean {
  if (s.phase === "error") return true;
  return s.phase === "tool_result" && !!s.detail && s.detail.endsWith(":error");
}

export function Thoughts({ steps, turnMs, live = false, liveLabel = null, thoughtText, narration }: ThoughtsProps) {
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

  // Live narration renders as one extra step at the end of the list.
  const showNarration = live && !!narration;
  // Never render an empty <ol>: while live with no steps yet (and no
  // narration), the header alone keeps the rhythm.
  const showList = steps.length > 0 || showNarration;

  return (
    <div className={`thoughts${open ? " is-open" : ""}${live ? " is-live" : ""}`}>
      <button
        type="button"
        className="thoughts-toggle"
        // While live the panel is forced open (`open = live || userOpen`),
        // so a toggle click could never do anything — make that explicit
        // instead of leaving a dead affordance: no handler, default
        // cursor, aria-expanded stays true. Non-live keeps the toggle.
        onClick={live ? undefined : () => setOpen((o) => !o)}
        aria-expanded={open}
        aria-disabled={live || undefined}
        style={live ? { cursor: "default" } : undefined}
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
        {showList && (
        <ol className="thoughts-steps" aria-label={t("chat.thoughts")}>
          {steps.map((s, i) => {
            const isLast = i === steps.length - 1;
            const showSpinner = live && isLast;
            return (
              <li key={`${s.phase}-${s.atMs}-${i}`} className="thoughts-step">
                <span className="thoughts-step-icon" aria-hidden="true">
                  {showSpinner ? (
                    <Loader2 size={12} className="thoughts-spin" />
                  ) : isErrorStep(s) ? (
                    <XCircle size={12} />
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
                {/* Sub-100ms offsets render as a meaningless "+0.0s" —
                    hide the suffix; larger values keep the same format. */}
                {s.atMs >= 100 && (
                  <span className="thoughts-step-time">
                    +{(s.atMs / 1000).toFixed(1)}s
                  </span>
                )}
              </li>
            );
          })}
          {showNarration && (
            <li key="live-narration" className="thoughts-step">
              <span className="thoughts-step-icon" aria-hidden="true">
                <CheckCircle2 size={12} />
              </span>
              <span className="thoughts-step-narration">{narration}</span>
            </li>
          )}
        </ol>
        )}
        {live && thoughtText && (
          <div className="thoughts-live-thought">{thoughtText}</div>
        )}
        </>
      )}
    </div>
  );
}
