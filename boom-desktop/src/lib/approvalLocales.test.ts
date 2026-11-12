/**
 * Locale guard for the approval surfaces after the payments-only
 * policy change (owner directive 2026-11-07): the only APPROVAL
 * card left is the payment card, so the guard pins exactly the
 * `approvals.*` keys the surviving surfaces render (payment card +
 * Auto Review annotation + needs-human tickets + the owner
 * QUESTION card — MRTR, not an approval — + the class taxonomy the
 * status whisper narrates), asserts the removed surfaces' keys are
 * GONE from every locale, and keeps the FLATTENED key sets of the
 * whole locale files identical across locales (the files
 * themselves stay nested — flattening is a comparison device only,
 * following the browserViewLocales / phaseLocales pattern).
 */
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const LOCALES = ["en", "vi", "de", "es", "fr", "ja", "ko", "zh"] as const;

/** Keys the surviving approval surfaces render. */
const APPROVAL_KEYS = [
  "title",
  "brokerTitle",
  "actionPayment",
  "paymentTitle",
  "actionShell",
  "actionFileWrite",
  "actionFileOutside",
  "actionOutboundSend",
  "actionSkillInstall",
  "actionCredentialFill",
  "actionBrowserAction",
  "promptHint",
  "botLabel",
  "expiresIn",
  "expired",
  "allowOnce",
  "deny",
  "waitingNotification",
  "decideFailed",
  // The MRTR owner-question card (ApprovalQuestionCardView): its
  // own labels — a question is not an approval, so no Allow/Deny.
  "questionTitle",
  "questionHint",
  "questionTool",
  "questionNotification",
  "questionPlaceholder",
  "answerSubmit",
  "answerDecline",
  "answerFailed",
  "answerYes",
  "answerNo",
  "reviewLabel",
  "reviewAllow",
  "reviewAsk",
  "reviewDeny",
  "reviewUnavailable",
  "needsHumanTitle",
  "needsHumanHint",
  "needsHumanNotification",
  "ticketKindChannelMessage",
  "ticketKindRoutineSchedule",
  "ticketKindRoutineChannel",
  "ticketKindRoutineWebhook",
  "ticketReason",
  "ticketKindOther",
  "ticketBotUnknown",
  "ticketReasonTurnFailed",
  "ticketReasonBusy",
  "ticketReasonBotMissing",
  "ticketReasonNotConfigured",
  "ticketReasonWatchdogCut",
  "ticketReasonJobMissing",
  "ticketReasonDeliveryFailed",
  "ticketReasonDeliveryUnconfirmed",
  "ticketReasonAwaitingApproval",
  "ticketReasonPayloadMissing",
  "ticketReasonBindingMissing",
  "ticketReasonBindingChanged",
  "ticketReasonUnknown",
  "ticketChannel",
  "ticketAge",
  "ticketRequeue",
  "ticketDiscard",
  "ticketActionFailed",
] as const;

/** Keys removed with the retired surfaces — must stay gone. */
const REMOVED_KEYS = [
  "consentTitle",
  "consentBody",
  "consentBodyNoHost",
  "consentTypedTitle",
  "consentTypedBody",
  "consentTypedBodyNoHost",
  "allowRemember",
  "savedTitle",
  "revoke",
  "grantSavedOn",
  "revokeFailed",
  "autoReviewTitle",
  "autoReviewEnabled",
  "autoReviewProvider",
  "autoReviewModel",
  "autoReviewEffective",
  "autoReviewRuleText",
  "effectAsk",
  "effectAllow",
  "effectDeny",
  "autoApprove",
  "addRule",
  "deleteRule",
  "autoReviewSave",
  "autoReviewSaved",
  "autoReviewSaveFailed",
  "autoReviewNote",
] as const;

function load(loc: string): Record<string, unknown> {
  const url = new URL(`../../public/locales/${loc}.json`, import.meta.url);
  return JSON.parse(readFileSync(url, "utf-8")) as Record<string, unknown>;
}

function flatten(obj: Record<string, unknown>, prefix = ""): string[] {
  const out: string[] = [];
  for (const [k, v] of Object.entries(obj)) {
    const key = prefix ? `${prefix}.${k}` : k;
    if (typeof v === "object" && v !== null) out.push(...flatten(v as Record<string, unknown>, key));
    else out.push(key);
  }
  return out.sort();
}

describe("approvals locale guard", () => {
  it("all 8 locales carry every approvals key the surviving surfaces render, non-empty", () => {
    for (const loc of LOCALES) {
      const approvals = load(loc).approvals as Record<string, unknown>;
      for (const key of APPROVAL_KEYS) {
        expect(typeof approvals[key], `${loc} approvals.${key}`).toBe("string");
        expect((approvals[key] as string).trim().length, `${loc} approvals.${key}`).toBeGreaterThan(0);
      }
    }
  });

  it("the removed surfaces' keys are gone from every locale", () => {
    for (const loc of LOCALES) {
      const approvals = load(loc).approvals as Record<string, unknown>;
      for (const key of REMOVED_KEYS) {
        expect(approvals[key], `${loc} approvals.${key} must be removed`).toBeUndefined();
      }
    }
  });

  it("flattened key sets are identical across all 8 locale files", () => {
    const sets = LOCALES.map((loc) => flatten(load(loc)));
    for (let i = 1; i < LOCALES.length; i++) {
      expect(sets[i], `${LOCALES[i]} vs ${LOCALES[0]}`).toEqual(sets[0]);
    }
  });
});
