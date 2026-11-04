/**
 * Unit tests for the plan-reason mapping (lib/planReason.ts):
 * raw tool errors become localized outcome lines keyed by their
 * signature; blocked steps keep model prose; the settle constant
 * localizes. The translator here returns the key itself, so the
 * assertions pin the mapping, not any one locale's wording (the
 * wording itself is parity-guarded across all 8 locales).
 */
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { failureReasonKey, planReasonText, SETTLE_ERROR_TEXT } from "./planReason";

const t = (key: string) => key;

const PLAN_REASON_KEYS = [
  "planFailTimeout",
  "planFailNetwork",
  "planFailNotAllowed",
  "planFailNotFound",
  "planFailRateLimited",
  "planFailMissingSetup",
  "planFailGeneric",
  "planBlockedTurnEnded",
] as const;

describe("plan reason locale guard", () => {
  it("all 8 locales carry every plan-reason key, non-empty", () => {
    for (const loc of ["en", "vi", "de", "es", "fr", "ja", "ko", "zh"]) {
      const url = new URL(`../../public/locales/${loc}.json`, import.meta.url);
      const chat = (JSON.parse(readFileSync(url, "utf-8")) as { chat: Record<string, unknown> }).chat;
      for (const key of PLAN_REASON_KEYS) {
        expect(typeof chat[key], `${loc} chat.${key}`).toBe("string");
        expect((chat[key] as string).trim().length, `${loc} chat.${key}`).toBeGreaterThan(0);
      }
    }
  });
});

describe("failureReasonKey", () => {
  it("maps the audit's verbatim example to the timeout line, not network", () => {
    expect(
      failureReasonKey(
        "web_search: Error: Tool 'web_search' failed — network timeout after 30s",
      ),
    ).toBe("chat.planFailTimeout");
  });

  it("maps HTTP signatures to their outcome lines", () => {
    expect(failureReasonKey("web_fetch: HTTP 403 from tmall.com")).toBe(
      "chat.planFailNotAllowed",
    );
    expect(failureReasonKey("web_fetch: HTTP 404")).toBe("chat.planFailNotFound");
    expect(failureReasonKey("HTTP 429 too many requests")).toBe(
      "chat.planFailRateLimited",
    );
    expect(failureReasonKey("Error: 401 Unauthorized")).toBe(
      "chat.planFailNotAllowed",
    );
  });

  it("maps network and setup signatures", () => {
    expect(failureReasonKey("fetch failed: connection reset by peer")).toBe(
      "chat.planFailNetwork",
    );
    expect(failureReasonKey("missing API key for provider")).toBe(
      "chat.planFailMissingSetup",
    );
  });

  it("falls back to the generic line for unrecognized errors", () => {
    expect(failureReasonKey("segmentation fault in worker")).toBe(
      "chat.planFailGeneric",
    );
    expect(failureReasonKey("tool call failed")).toBe("chat.planFailGeneric");
  });
});

describe("planReasonText", () => {
  it("renders the mapped line for failed and in-progress steps", () => {
    expect(
      planReasonText({ status: "failed", error: "web_search: timeout" }, t),
    ).toBe("chat.planFailTimeout");
    expect(
      planReasonText({ status: "in_progress", error: "web_search: timeout" }, t),
    ).toBe("chat.planFailTimeout");
  });

  it("keeps model prose verbatim on blocked steps", () => {
    const prose = "Thiếu khóa API của sàn quốc tế để lấy giá theo thời gian thực";
    expect(planReasonText({ status: "blocked", error: prose }, t)).toBe(prose);
  });

  it("localizes the settle constant on blocked steps", () => {
    expect(
      planReasonText({ status: "blocked", error: SETTLE_ERROR_TEXT }, t),
    ).toBe("chat.planBlockedTurnEnded");
  });

  it("returns null for missing or blank reasons", () => {
    expect(planReasonText({ status: "failed", error: undefined }, t)).toBeNull();
    expect(planReasonText({ status: "failed", error: "   " }, t)).toBeNull();
  });
});
