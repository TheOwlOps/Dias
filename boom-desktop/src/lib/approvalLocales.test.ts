/**
 * Locale guard for the broker/consent cards (Phase 2): every new
 * `approvals.*` key the ApprovalCard renders must exist, non-empty,
 * in all 8 locales, and the FLATTENED key sets of the whole locale
 * files must stay identical across locales (the files themselves
 * stay nested — flattening is a comparison device only, following
 * the browserViewLocales / phaseLocales pattern).
 */
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const LOCALES = ["en", "vi", "de", "es", "fr", "ja", "ko", "zh"] as const;

/** Keys ApprovalCard.tsx renders (new in Phase 2 plus the reused orphans). */
const APPROVAL_KEYS = [
  "title",
  "brokerTitle",
  "actionShell",
  "actionFileWrite",
  "actionFileOutside",
  "actionOutboundSend",
  "actionSkillInstall",
  "actionCredentialFill",
  "actionBrowserAction",
  "consentTitle",
  "consentBody",
  "consentBodyNoHost",
  "consentTypedTitle",
  "consentTypedBody",
  "consentTypedBodyNoHost",
  "promptHint",
  "botLabel",
  "expiresIn",
  "expired",
  "allowOnce",
  "allowRemember",
  "deny",
  "waitingNotification",
  "savedTitle",
  "revoke",
  "grantSavedOn",
  "decideFailed",
  "revokeFailed",
  "reviewLabel",
  "reviewAllow",
  "reviewAsk",
  "reviewDeny",
  "reviewUnavailable",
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
  it("all 8 locales carry every approvals key the card renders, non-empty", () => {
    for (const loc of LOCALES) {
      const approvals = load(loc).approvals as Record<string, unknown>;
      for (const key of APPROVAL_KEYS) {
        expect(typeof approvals[key], `${loc} approvals.${key}`).toBe("string");
        expect((approvals[key] as string).trim().length, `${loc} approvals.${key}`).toBeGreaterThan(0);
      }
    }
  });

  it("consentBody in every locale interpolates exactly one variable: {host}", () => {
    for (const loc of LOCALES) {
      const approvals = load(loc).approvals as Record<string, unknown>;
      const body = approvals.consentBody as string;
      const vars = [...body.matchAll(/\{([A-Za-z0-9_]+)\}/g)].map((m) => m[1]);
      expect(vars, `${loc} approvals.consentBody vars`).toEqual(["host"]);
    }
  });

  it("consentBodyNoHost in every locale interpolates no variables at all", () => {
    for (const loc of LOCALES) {
      const approvals = load(loc).approvals as Record<string, unknown>;
      const body = approvals.consentBodyNoHost as string;
      const vars = [...body.matchAll(/\{([A-Za-z0-9_]+)\}/g)].map((m) => m[1]);
      expect(vars, `${loc} approvals.consentBodyNoHost vars`).toEqual([]);
    }
  });

  it("consentTypedBody in every locale interpolates exactly one variable: {host}", () => {
    for (const loc of LOCALES) {
      const approvals = load(loc).approvals as Record<string, unknown>;
      const body = approvals.consentTypedBody as string;
      const vars = [...body.matchAll(/\{([A-Za-z0-9_]+)\}/g)].map((m) => m[1]);
      expect(vars, `${loc} approvals.consentTypedBody vars`).toEqual(["host"]);
    }
  });

  it("consentTypedBodyNoHost in every locale interpolates no variables at all", () => {
    for (const loc of LOCALES) {
      const approvals = load(loc).approvals as Record<string, unknown>;
      const body = approvals.consentTypedBodyNoHost as string;
      const vars = [...body.matchAll(/\{([A-Za-z0-9_]+)\}/g)].map((m) => m[1]);
      expect(vars, `${loc} approvals.consentTypedBodyNoHost vars`).toEqual([]);
    }
  });

  it("flattened key sets are identical across all 8 locale files", () => {
    const sets = LOCALES.map((loc) => flatten(load(loc)));
    for (let i = 1; i < LOCALES.length; i++) {
      expect(sets[i], `${LOCALES[i]} vs ${LOCALES[0]}`).toEqual(sets[0]);
    }
  });
});
