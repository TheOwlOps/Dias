/**
 * Plan-step reason lines, in plain language (Wave 0 trust sweep).
 *
 * The `error` recorded on a plan step has three provenances, and
 * they must not be rendered the same way:
 *
 * 1. Harness tool-failure notes (`note_step_failure` in
 *    braining/dias-core/src/tools/plan.rs): raw English tool errors
 *    like `web_search: Error: Tool 'web_search' failed — network
 *    timeout after 30s`. These live on `failed` steps and on the
 *    live `in_progress` step. Rendering them verbatim leaks
 *    developer vocabulary into the card, so the renderer maps the
 *    error's signature to a localized outcome line
 *    (`failureReasonKey`); the raw string survives only in the
 *    reason's tooltip, the spot the card already had.
 * 2. Model-supplied reasons (via `update_plan`): prose the model
 *    wrote for the user, normally already in the user's language.
 *    On `blocked` steps these render as-is — mapping them would
 *    destroy information the model deliberately supplied.
 * 3. The end-of-turn settle's fixed reason (core's `SETTLE_ERROR`
 *    constant): a hard-coded Vietnamese sentence, whatever the UI
 *    locale is. It is matched exactly and rendered as the localized
 *    `chat.planBlockedTurnEnded` line instead.
 *
 * The mapping is render-layer only: the stored plan keeps the raw
 * record (audit, gate notes and the model's own next-turn context
 * all read it), while the card — the user-facing surface — never
 * shows a raw tool error as its reason text.
 */
import type { PlanStep } from "./types";

/** Verbatim copy of core's `SETTLE_ERROR` (tools/plan.rs). Kept in
 *  one place so a core wording change is a one-line follow-up. */
export const SETTLE_ERROR_TEXT =
  "Lượt trả lời kết thúc trước khi bước này hoàn thành";

/**
 * Map a raw tool-failure string to its outcome-line locale key.
 * Order matters: the most specific signature wins (a "network
 * timeout" is a timeout first, a network problem second).
 */
export function failureReasonKey(raw: string): string {
  const s = raw.toLowerCase();
  if (/timed?\s?out|timeout|deadline/.test(s)) return "chat.planFailTimeout";
  if (/rate.?limit|too many requests|\b429\b/.test(s))
    return "chat.planFailRateLimited";
  if (
    /\b403\b|\b401\b|forbidden|unauthori[sz]ed|permission|access denied|not allowed/.test(
      s,
    )
  )
    return "chat.planFailNotAllowed";
  if (/\b404\b|not found|no such/.test(s)) return "chat.planFailNotFound";
  if (/api key|missing[^.]*\b(key|credential|token)\b|not configured/.test(s))
    return "chat.planFailMissingSetup";
  if (
    /network|connection|connect|dns|unreachable|econn|socket|fetch failed|offline/.test(
      s,
    )
  )
    return "chat.planFailNetwork";
  return "chat.planFailGeneric";
}

/**
 * The reason line the PlanCard renders for a step, given the
 * translator. Returns null when the step carries no reason (the
 * caller applies the same done-step suppression as before).
 * Blocked steps keep model prose verbatim except for the settle
 * constant; every other status renders the mapped outcome line.
 */
export function planReasonText(
  step: Pick<PlanStep, "status" | "error">,
  t: (key: string) => string,
): string | null {
  const raw = step.error?.trim();
  if (!raw) return null;
  if (step.status === "blocked") {
    return raw === SETTLE_ERROR_TEXT ? t("chat.planBlockedTurnEnded") : raw;
  }
  return t(failureReasonKey(raw));
}
