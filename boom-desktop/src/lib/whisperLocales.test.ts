/**
 * Locale guard for the Wave 1 status whisper: the one new string the
 * whisper renders (`chat.whisperWorking`, the generic phrase) must
 * exist, non-empty, in all 8 locales, and the FLATTENED key sets of
 * the whole locale files must stay identical across locales (the
 * files themselves stay nested — flattening is a comparison device
 * only, following the approvalLocales pattern). The specific tiers
 * reuse keys already guarded elsewhere: plan text is verbatim,
 * `chat.narration_*` / `chat.phase_*` by phaseLocales + Thoughts
 * tests, `approvals.action*` by approvalLocales.
 */
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const LOCALES = ["en", "vi", "de", "es", "fr", "ja", "ko", "zh"] as const;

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

describe("whisper locale guard", () => {
  it("all 8 locales carry chat.whisperWorking, non-empty", () => {
    for (const loc of LOCALES) {
      const chat = load(loc).chat as Record<string, unknown>;
      expect(typeof chat.whisperWorking, `${loc} chat.whisperWorking`).toBe("string");
      expect((chat.whisperWorking as string).trim().length, `${loc} chat.whisperWorking`).toBeGreaterThan(0);
    }
  });

  it("flattened key sets are identical across all 8 locale files (1530 keys)", () => {
    const sets = LOCALES.map((loc) => flatten(load(loc)));
    // 1488 at the Wave 1 mark; +28 in the 2026-11-05 bughunt (3 app.*
    // aria labels, 15 approvals.ticket*, 10 botPanel.admission.reason.*);
    // +12 in the DM session-guard fix (chat.errorSessionMismatch,
    // chat.errorRequestFailed, chat.errorTurnFailed, 9 chat.providerError.*);
    // +2 in the connector-dialog fix (zalo.advanced, zalo.manualRunAdvanced,
    // zalo.portConflict added; zalo.manualRun removed).
    expect(sets[0].length).toBe(1530);
    for (let i = 1; i < LOCALES.length; i++) {
      expect(sets[i], `${LOCALES[i]} vs ${LOCALES[0]}`).toEqual(sets[0]);
    }
  });
});
