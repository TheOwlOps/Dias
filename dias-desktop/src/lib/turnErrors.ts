/**
 * Humanize a failed chat turn's error for the chat error card.
 *
 * A turn that reaches the provider and dies there arrives as one
 * flattened string ("chitchat turn failed: LLM call failed: LLM API
 * error (HTTP 403): … {raw provider JSON}"). The server's own
 * friendly mapper covers some shapes but appends the raw detail to
 * every message and has no branch at all for others (a 403 fell
 * through to "Chat thất bại. Chi tiết: <300 chars of raw dump>" in
 * the v0.4.0 field incident — Google had disabled the owner's
 * Antigravity account, and the card showed him a JSON blob).
 *
 * This module classifies the common provider failure shapes from
 * that string — status codes and key phrases, the same signals the
 * server mapper uses — and renders a short localized message plus
 * the actionable next step. The raw string NEVER reaches the card;
 * the caller logs it for debugging instead. A string with no
 * technical markers is assumed to already be human copy (e.g. a
 * server-composed friendly sentence) and passes through untouched.
 *
 * Presentation only: nothing here changes how turns run or retries.
 */

export type TurnTranslate = (
  key: string,
  params?: Record<string, string>,
) => string;

type TurnErrorKind =
  | "license"
  | "accountDisabled"
  | "forbidden"
  | "authInvalid"
  | "rateLimited"
  | "modelUnavailable"
  | "timeout"
  | "network";

interface Classified {
  kind: TurnErrorKind;
  provider?: string;
}

/** "… from antigravity for model 'gemini-…': …" — the provider's own
 * composition names the provider (and model) that refused. */
const PROVIDER_RE = /from\s+(\S+)\s+for\s+model\s+'/i;

/** Markers that a string is a technical dump rather than human copy. */
const TECHNICAL_RE =
  /(turn failed|llm call failed|llm api error|stream failed|\{\s*"error"|http\s*\(?\s*\d{3})/i;

function httpStatus(raw: string): string | null {
  const m = /http\s*\(?\s*(401|403|404|429)\b/i.exec(raw);
  if (m) return m[1];
  const bare = /\b(401|403|404|429)\b/.exec(raw);
  return bare ? bare[1] : null;
}

function classify(raw: string): Classified | null {
  const lower = raw.toLowerCase();
  const status = httpStatus(raw);
  // Google Code Assist licensing wall (not an outage, not a bad key).
  if (lower.includes("valid license") || lower.includes("license of this product")) {
    return { kind: "license" };
  }
  // The provider disabled/banned the account (Google ToS enforcement
  // in the incident). Checked before the generic 403: the remedy is a
  // different account or provider, not a permission tweak.
  if (
    lower.includes("disabled in this account") ||
    lower.includes("violation of terms") ||
    lower.includes("service has been disabled") ||
    lower.includes("account has been disabled") ||
    lower.includes("account disabled") ||
    lower.includes("account suspended") ||
    lower.includes("account banned")
  ) {
    const provider = PROVIDER_RE.exec(raw)?.[1];
    return { kind: "accountDisabled", provider };
  }
  if (status === "403" || lower.includes("forbidden")) {
    return { kind: "forbidden" };
  }
  if (
    status === "401" ||
    lower.includes("invalid api key") ||
    lower.includes("incorrect api key") ||
    lower.includes("unauthorized") ||
    lower.includes("authentication failed")
  ) {
    return { kind: "authInvalid" };
  }
  if (
    status === "429" ||
    lower.includes("rate limit") ||
    lower.includes("too many requests") ||
    lower.includes("quota")
  ) {
    return { kind: "rateLimited" };
  }
  if (
    status === "404" ||
    lower.includes("model_not_found") ||
    lower.includes("model not found") ||
    lower.includes("does not exist")
  ) {
    return { kind: "modelUnavailable" };
  }
  if (
    lower.includes("timed out") ||
    lower.includes("timeout") ||
    lower.includes("deadline exceeded")
  ) {
    return { kind: "timeout" };
  }
  if (
    lower.includes("connection") ||
    lower.includes("network") ||
    lower.includes("dns") ||
    lower.includes("unreachable")
  ) {
    return { kind: "network" };
  }
  return null;
}

/**
 * Render `raw` (a failed turn's flattened error string) as the human
 * message for the chat error card, using translate function `t`.
 */
export function humanizeTurnError(raw: string, t: TurnTranslate): string {
  const c = classify(raw);
  if (c) {
    switch (c.kind) {
      case "accountDisabled":
        return c.provider
          ? t("chat.providerError.accountDisabled", { provider: c.provider })
          : t("chat.providerError.accountDisabledNoProvider");
      case "license":
        return t("chat.providerError.license");
      case "forbidden":
        return t("chat.providerError.forbidden");
      case "authInvalid":
        return t("chat.providerError.authInvalid");
      case "rateLimited":
        return t("chat.providerError.rateLimited");
      case "modelUnavailable":
        return t("chat.providerError.modelUnavailable");
      case "timeout":
        return t("chat.providerError.timeout");
      case "network":
        return t("chat.providerError.network");
    }
  }
  // Unclassifiable: a technical dump collapses to a generic human
  // sentence; a plain sentence is already human copy — pass it on.
  if (TECHNICAL_RE.test(raw)) return t("chat.errorTurnFailed");
  return raw;
}
