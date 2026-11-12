/**
 * Status whisper — the ONE working indicator for a bot turn (Wave 1,
 * GrokBot chat feel). While a turn runs, the transcript shows a single
 * plain-language, present-tense sentence derived from the bot's REAL
 * current activity. It must never claim an activity the bot is not
 * doing, so the derivation is a strict priority chain over facts the
 * turn has actually reported:
 *
 *   1. The current plan step's own label — the `update_plan` step
 *      marked `in_progress`, verbatim (plan text is already written
 *      for the user, in the user's language; never re-localized).
 *   2. The current tool's human label, from the SAME tool→human
 *      taxonomy Wave 0 built for approval titles: the structured
 *      narration label when the step carries a sanitized host
 *      ("Searching example.com…", `narrationObjectLabel`), else the
 *      broker-class phrase for the tool name (`brokerActionKey` —
 *      core's `BrokerClass` phrasing, no parallel taxonomy). A search
 *      phase without a host still honestly reads "Searching…".
 *   3. A generic localized phrase ("Working on it…") — used for pure
 *      reasoning and for tools with no honest human label. Generic
 *      whispers are DELAYED by `WHISPER_GENERIC_DELAY_MS` before they
 *      show (GrokBot: specific statuses appear immediately, generic
 *      ones — "Working on it", "Thinking" — wait a beat; a 1:1 turn
 *      with nothing concrete to report shows just the avatar).
 *      The delay lives in the render layer (`useWhisperVisible`);
 *      this module only flags `specific: false`.
 *
 * Only the LATEST activity step may speak: an earlier tool call whose
 * result already landed is finished work, and claiming it is still
 * running would be a lie. A `writing` phase is real activity too —
 * the model is producing the answer (which lands as one block at
 * settle, so "Writing…" is all the user sees of it mid-turn).
 */
import type { ApprovalPending } from "../lib/api";
import type { ThoughtStep } from "../lib/types";
import { brokerActionKey } from "./ApprovalCard";
import { narrationObjectLabel } from "./Thoughts";

type Translate = (
  key: string,
  params?: Record<string, string | number>,
) => string;

/** How long a generic whisper waits before appearing (ms). Specific
 * statuses render immediately; 1s matches GrokBot's "delayed briefly"
 * for generic "Working on it" / "Thinking" phrases. */
export const WHISPER_GENERIC_DELAY_MS = 1000;

export interface Whisper {
  /** The sentence to show (plan text verbatim at tier 1). */
  text: string;
  /** True when the text names the bot's concrete current activity —
   * render immediately. False for the generic phrase — render only
   * after `WHISPER_GENERIC_DELAY_MS`. */
  specific: boolean;
}

export interface WhisperActivity {
  /** The turn's plan steps, when the bot published a plan. Status is
   * a plain string here: DM carries the narrowed `PlanStep` union,
   * the group stream carries raw wire statuses — the derivation only
   * ever compares against "in_progress". */
  plan?: readonly { text: string; status: string }[] | null;
  /** Phase steps observed this turn, chronological (last = newest). */
  steps?: readonly ThoughtStep[];
  /** The turn's current backend phase, when tracked separately. */
  phase?: string | null;
}

/**
 * The tool name at the head of a tool phase's `detail` — mirrors
 * core's `phase_tool_name` (`"{tool} · {arg summary}"`, `"{tool}"`,
 * or `"{tool}:error"`). The argument summary is NEVER used: it can
 * carry paths and URLs the whisper must not leak.
 */
export function toolNameFromDetail(detail?: string): string | null {
  if (!detail) return null;
  const head = detail.split(" · ")[0] ?? "";
  const name = (head.split(":")[0] ?? "").trim();
  return name.length > 0 ? name : null;
}

function generic(t: Translate): Whisper {
  return { text: t("chat.whisperWorking"), specific: false };
}

/** Derive the whisper for a turn from its real current activity. */
export function deriveWhisper(a: WhisperActivity, t: Translate): Whisper {
  // Tier 1 — the in-progress plan step, verbatim.
  const current = a.plan?.find((s) => s.status === "in_progress");
  if (current && current.text.trim().length > 0) {
    return { text: current.text, specific: true };
  }

  const steps = a.steps ?? [];
  const last = steps.length > 0 ? steps[steps.length - 1] : undefined;
  const phase = a.phase ?? last?.phase ?? null;

  // Tier 2 — the current tool, only while it is the latest activity.
  if (last && (last.phase === "tool_call" || last.phase === "searching")) {
    const objectLabel = narrationObjectLabel(last, t);
    if (objectLabel) return { text: objectLabel, specific: true };
    const tool = toolNameFromDetail(last.detail);
    if (tool) {
      // Reuse the approval taxonomy: a minimal pending carrying only
      // the fields `brokerActionKey` reads (class + tool). A null
      // class makes it mirror core's name-only classification.
      const key = brokerActionKey({ class: null, tool } as ApprovalPending);
      if (key !== "approvals.brokerTitle") {
        return { text: `${t(key)}…`, specific: true };
      }
    }
    if (last.phase === "searching") {
      // A search tool IS running (core emits `searching` only for
      // search-shaped tools); without a host the phase label is the
      // honest specific label.
      return { text: `${t("chat.phase_searching")}…`, specific: true };
    }
    // A tool with no honest human label is running: generic.
    return generic(t);
  }

  // A subagent delegation is the latest activity. Core's detail
  // for these two phases is harness-built (the task digest, resp.
  // the finished contract's status + summary line) — bounded and
  // safe to show verbatim, unlike tool argument summaries, which
  // this module never touches.
  if (last?.phase === "subagent" && last.detail) {
    return { text: t("chat.whisperSubagent", { task: last.detail }), specific: true };
  }
  if (last?.phase === "subagent_done" && last.detail) {
    return {
      text: t("chat.whisperSubagentDone", { outcome: last.detail }),
      specific: true,
    };
  }

  // The model is writing the final answer — real, current activity.
  if (phase === "writing") {
    return { text: `${t("chat.phase_writing")}…`, specific: true };
  }
  if (phase === "searching") {
    return { text: `${t("chat.phase_searching")}…`, specific: true };
  }

  // Tier 3 — pure reasoning / between activities: generic, delayed.
  return generic(t);
}
