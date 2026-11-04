/**
 * Thoughts — the bot's reasoning as a DRILL-IN under the status
 * whisper (Wave 1). While a turn runs, the header line IS the
 * whisper: one plain-language sentence about the bot's real current
 * activity (derived by `deriveWhisper` in statusWhisper.ts — specific
 * statuses immediately, the generic phrase delayed a beat). The
 * narration/reasoning prose is NOT the default face anymore: the
 * panel starts collapsed during the turn too, and the user opens it
 * on demand. Afterwards it collapses to the familiar one-line
 * summary ("Thought for 12s") with the same drill-in.
 *
 * Deliberately NOT an execution log (Son's call, 2026-10-23): tool
 * calls, their arguments and per-step timestamps are never rendered —
 * the expanded body holds only the model's own words, plus a plain
 * error line when a step failed. Turns with no prose render nothing
 * at all once settled.
 *
 * Monochrome, respects prefers-reduced-motion.
 */
import { useState } from "react";
import { Brain, ChevronDown } from "lucide-react";
import type { ThoughtStep } from "../lib/types";
import { useLanguage } from "../lib/language";
import { useWhisperVisible } from "./StatusWhisper";
import type { Whisper } from "./statusWhisper";

interface ThoughtsProps {
  /** Phase steps collected during the turn (chronological). */
  steps: ThoughtStep[];
  /** Wall-clock ms the turn took (shown in the collapsed summary). */
  turnMs?: number;
  /** True while the turn is still running — shows the live header. */
  live?: boolean;
  /**
   * The status whisper for the live header (see statusWhisper.ts).
   * Specific text shows immediately; generic text is delayed by
   * `WHISPER_GENERIC_DELAY_MS` (the line stays blank — avatar only —
   * until then, per GrokBot's 1:1 rule).
   */
  liveWhisper?: Whisper | null;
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

export function Thoughts({ steps, turnMs, live = false, liveWhisper = null, thoughtText, narration }: ThoughtsProps) {
  const { t } = useLanguage();
  const [userOpen, setOpen] = useState(false);
  // Wave 1: the panel is a drill-in in BOTH states — collapsed while
  // the turn runs (the whisper line is the working face) and collapsed
  // once settled; the user opens it when they want the model's words.
  const open = userOpen;

  const proseSteps = steps.filter(isProseStep);
  const failed = steps.some(isErrorStep);
  const hasBody =
    proseSteps.length > 0 || failed || (live && !!thoughtText) || (live && !!narration);

  // Generic whispers wait a beat before showing (specific ones are
  // immediate). Without a caller-supplied whisper the live header
  // falls back to the generic "Thinking" — also delayed.
  const whisper: Whisper = liveWhisper ?? {
    text: t("chat.thinking"),
    specific: false,
  };
  const whisperVisible = useWhisperVisible(live ? whisper.specific : true);

  // Nothing of the model's own to show (e.g. a pure tool turn): render
  // nothing rather than a log of what ran.
  if (!live && !hasBody) return null;

  const summary = live
    ? whisperVisible
      ? whisper.text
      : ""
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
        <Brain size={13} aria-hidden="true" />
        <span
          className={`thoughts-summary${live ? " is-live" : ""} status-whisper-text`}
        >
          {summary}
        </span>
        {hasBody && (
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
