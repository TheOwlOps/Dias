/**
 * Tests for the turn-error humanizer (fix A2, v0.4.0 field incident #2).
 *
 * A chat turn that reaches the provider and dies there used to render
 * the server's fallback string verbatim in the chat error card — a
 * nested technical dump ("chitchat turn failed: LLM call failed: LLM
 * API error (HTTP 403): … {raw provider JSON}") once the server's own
 * friendly mapper missed the shape (it has no 403 branch). The
 * desktop now classifies the common provider failure shapes itself
 * and renders a short localized message + the actionable next step.
 * The raw string must never reach the card.
 *
 * On the pre-fix tree `humanizeTurnError` does not exist, so this
 * suite fails there at import time.
 */
import { describe, expect, it } from "vitest";

import en from "../../public/locales/en.json";
import { humanizeTurnError } from "./turnErrors";

/** Translate straight from the real English dictionary. */
function t(key: string, params?: Record<string, string>): string {
  let v: unknown = en;
  for (const part of key.split(".")) {
    v =
      v !== null && typeof v === "object"
        ? (v as Record<string, unknown>)[part]
        : undefined;
  }
  let s = typeof v === "string" ? v : key;
  if (params) {
    for (const [k, val] of Object.entries(params)) {
      s = s.split(`{${k}}`).join(val);
    }
  }
  return s;
}

/** The owner's incident string, exactly as the server composed it
 * (friendly-mapper fallback + raw detail truncated at 300 chars). */
const INCIDENT_403 =
  "Chat thất bại. Chi tiết: chitchat turn failed: LLM call failed: " +
  "LLM API error (HTTP 403): LLM request failed: HTTP 403 Forbidden " +
  "from antigravity for model 'gemini-3.8-flash-tiered': " +
  '{ "error": { "code": 403, "message": "This service has been disabled ' +
  "in this account for violation of Terms of Service. Please submi";

describe("humanizeTurnError", () => {
  it("classifies the account-disabled 403 (owner incident) and names the provider", () => {
    const out = humanizeTurnError(INCIDENT_403, t);
    expect(out).toBe(
      t("chat.providerError.accountDisabled", { provider: "antigravity" }),
    );
    expect(out).toContain("antigravity");
    expect(out).not.toContain("{");
    expect(out).not.toContain("turn failed");
    expect(out).not.toContain("Chi tiết");
    expect(out).not.toContain("gemini-3.8-flash-tiered':");
  });

  it("classifies a plain 403 without the disabled wording as a refusal", () => {
    const out = humanizeTurnError(
      "LLM API error (HTTP 403): permission denied for this project",
      t,
    );
    expect(out).toBe(t("chat.providerError.forbidden"));
  });

  it("classifies 401 / invalid key, including inside the server's friendly wrapper", () => {
    expect(
      humanizeTurnError("LLM API error (HTTP 401): invalid api key", t),
    ).toBe(t("chat.providerError.authInvalid"));
    const wrapped =
      "LLM API key không đúng hoặc hết hạn. Kiểm tra lại trong Settings → Providers. " +
      "Chi tiết: LLM API error (HTTP 401): invalid api key";
    const out = humanizeTurnError(wrapped, t);
    expect(out).toBe(t("chat.providerError.authInvalid"));
    expect(out).not.toContain("Chi tiết");
  });

  it("classifies 429 / quota as rate limited", () => {
    expect(
      humanizeTurnError("LLM API error (HTTP 429): rate limit exceeded", t),
    ).toBe(t("chat.providerError.rateLimited"));
    expect(
      humanizeTurnError("quota exhausted for this account", t),
    ).toBe(t("chat.providerError.rateLimited"));
  });

  it("classifies a missing model as model unavailable", () => {
    expect(
      humanizeTurnError("LLM API error (HTTP 404): model does not exist", t),
    ).toBe(t("chat.providerError.modelUnavailable"));
  });

  it("classifies timeouts and network failures", () => {
    expect(humanizeTurnError("request timed out after 120s", t)).toBe(
      t("chat.providerError.timeout"),
    );
    expect(
      humanizeTurnError("LLM call failed: connection refused by host", t),
    ).toBe(t("chat.providerError.network"));
  });

  it("classifies the Code Assist license wall", () => {
    const out = humanizeTurnError(
      "LLM API error (HTTP 403): this account does not have a valid license of this product",
      t,
    );
    expect(out).toBe(t("chat.providerError.license"));
  });

  it("never leaks an unclassifiable technical dump — generic human sentence instead", () => {
    const raw =
      'chitchat turn failed: stream failed: some opaque failure {"error":{"code":500}}';
    const out = humanizeTurnError(raw, t);
    expect(out).toBe(t("chat.errorTurnFailed"));
    expect(out).not.toContain("{");
    expect(out).not.toContain("opaque");
  });

  it("passes through an already-human sentence untouched", () => {
    const friendly = "The provider is not available right now.";
    expect(humanizeTurnError(friendly, t)).toBe(friendly);
  });
});
