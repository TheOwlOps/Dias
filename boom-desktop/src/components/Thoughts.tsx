/**
 * Thoughts — the bot's reasoning, presented the way Grok does: one
 * quiet line while it works, the model's own words if you open it.
 *
 * Deliberately NOT an execution log (Son's call, 2026-10-23): tool
 * calls, their arguments and per-step timestamps are never rendered.
 * While a turn runs, the header shows the current phase as a
 * shimmering label with dancing dots; afterwards it collapses to a
 * one-line summary ("Thought for 12s") that expands to the narration
 * and reasoning prose — and to a plain error line when a step failed.
 * Turns with no prose render nothing at all.
 *
 * Monochrome, respects prefers-reduced-motion.
 */
import { useState } from "react";
import { Brain, ChevronDown } from "lucide-react";
import type { ThoughtStep } from "../lib/types";
import { useLanguage } from "../lib/language";

interface ThoughtsProps {
  /** Phase steps collected during the turn (chronological). */
  steps: ThoughtStep[];
  /** Wall-clock ms the turn took (shown in the collapsed summary). */
  turnMs?: number;
  /** True while the turn is still running — shows the live header. */
  live?: boolean;
  /** Currently active phase label (for the live header). */
  liveLabel?: string | null;
  /** The model's reasoning text, streaming in while `live`. */
  thoughtText?: string;
  /**
   * Narration prose streamed live during the turn (e.g. the words the
   * bot says before calling a tool). Only shown while `live`; omitted
   * entirely when not passed.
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

type Translate = (key: string, params?: Record<string, string | number>) => string;

/** Kinds that may carry a structured narration object (a sanitized host). */
const NARRATION_OBJECT_KINDS = new Set(["search", "fetch", "browse"]);

/**
 * The object-slot label for a step, or null when the step carries no
 * usable structured object (kind not in search/fetch/browse, object
 * missing/empty, or the template is untranslated). The object comes
 * ONLY from `step.object`; `detail` is never parsed for one, so
 * compute/other steps can never leak a URL (or path) out of their
 * detail string.
 */
export function narrationObjectLabel(step: ThoughtStep, t: Translate): string | null {
  if (
    step.kind &&
    NARRATION_OBJECT_KINDS.has(step.kind) &&
    typeof step.object === "string" &&
    step.object !== ""
  ) {
    const key = `chat.narration_${step.kind}`;
    const labeled = t(key, { object: step.object });
    if (labeled !== key) return labeled;
  }
  return null;
}

/**
 * Live narration label for one step: the object-slot label when the
 * backend's structured kind/object are present ("Searching
 * example.com…"), otherwise the plain phase label.
 */
export function narrationLabel(step: ThoughtStep, t: Translate): string {
  return narrationObjectLabel(step, t) ?? phaseLabel(step.phase, t);
}

/**
 * True when a step represents a failure: a dedicated `error` phase, or a
 * `tool_result` whose detail carries the backend's error marker — the
 * harness emits failed tool results as detail `"<tool>:error"` (see
 * `failed_tool_result_marks_error_in_detail` in the core harness tests).
 */
function isErrorStep(s: ThoughtStep): boolean {
  if (s.phase === "error") return true;
  return s.phase === "tool_result" && !!s.detail && s.detail.endsWith(":error");
}

/** The model's own words only — tool steps are an execution log. */
function isProseStep(s: ThoughtStep): boolean {
  return s.phase === "narration" || s.phase === "thought";
}

export function Thoughts({ steps, turnMs, live = false, liveLabel = null, thoughtText, narration }: ThoughtsProps) {
  const { t } = useLanguage();
  const [userOpen, setOpen] = useState(false);
  // While the turn runs, the panel stays expanded — watching the bot
  // think is the point. It collapses to the summary when done.
  const open = live || userOpen;

  const proseSteps = steps.filter(isProseStep);
  const failed = steps.some(isErrorStep);
  const hasBody =
    proseSteps.length > 0 || failed || (live && !!thoughtText) || (live && !!narration);

  // Nothing of the model's own to show (e.g. a pure tool turn): render
  // nothing rather than a log of what ran.
  if (!live && !hasBody) return null;

  const lastStep = steps.length > 0 ? steps[steps.length - 1] : undefined;
  const summary = live
    ? (liveLabel ?? (lastStep ? narrationLabel(lastStep, t) : t("chat.thinking")))
    : turnMs != null
      ? t("chat.thoughtsDoneIn").replace("{d}", formatDuration(turnMs, t))
      : t("chat.thoughts");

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
          <span className="gc-dots" aria-hidden="true">
            <span />
            <span />
            <span />
          </span>
        ) : (
          <Brain size={13} aria-hidden="true" />
        )}
        <span className={`thoughts-summary${live ? " is-live" : ""}`}>{summary}</span>
        {!live && (
          <ChevronDown
            size={13}
            aria-hidden="true"
            className={`thoughts-chevron${open ? " is-open" : ""}`}
          />
        )}
      </button>
      {open && hasBody && (
        <div className="thoughts-body">
          {proseSteps.map((s, i) => (
            <div key={`${s.phase}-${s.atMs}-${i}`} className="thoughts-step">
              <span className="thoughts-step-num" aria-hidden="true">
                {i + 1}
              </span>
              <p className="thoughts-prose">{s.detail}</p>
            </div>
          ))}
          {live && narration && (
            <div className="thoughts-step">
              <span className="thoughts-step-num is-live" aria-hidden="true">
                {proseSteps.length + 1}
              </span>
              <p className="thoughts-prose" aria-live="polite">
                {narration}
              </p>
            </div>
          )}
          {live && thoughtText && <div className="thoughts-live-thought">{thoughtText}</div>}
          {failed && !live && (
            <p className="thoughts-error-line">{phaseLabel("error", t)}</p>
          )}
        </div>
      )}
    </div>
  );
}
