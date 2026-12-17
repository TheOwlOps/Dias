/**
 * Guard for the Thoughts phase labels (F-4): Thoughts.tsx renders a
 * step's phase via the dynamic key `chat.phase_${phase}`, and a step
 * whose phase is "error" used to fall back to the raw word because no
 * locale carried chat.phase_error. This test pins every phase key
 * Thoughts can emit — thinking / reasoning / tool_call / searching /
 * writing / tool_result / done / error — to a non-empty string in en,
 * and requires the same key to exist in all 8 locales.
 */
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const LOCALES = ["en", "vi", "de", "es", "fr", "ja", "ko", "zh"] as const;

/** Every phase Thoughts.tsx / ChatView can hand to `chat.phase_${phase}`. */
const PHASES = [
  "thinking",
  "reasoning",
  "tool_call",
  "searching",
  "writing",
  "tool_result",
  "done",
  "error",
] as const;

function loadChat(loc: string): Record<string, unknown> {
  const url = new URL(`../../public/locales/${loc}.json`, import.meta.url);
  const root = JSON.parse(readFileSync(url, "utf-8")) as Record<string, unknown>;
  return root.chat as Record<string, unknown>;
}

describe("chat.phase_* locale guard", () => {
  it("en carries a non-empty label for every emittable phase", () => {
    const chat = loadChat("en");
    for (const phase of PHASES) {
      const key = `phase_${phase}`;
      expect(typeof chat[key], `en chat.${key}`).toBe("string");
      expect((chat[key] as string).trim().length, `en chat.${key}`).toBeGreaterThan(0);
    }
  });

  it("all 8 locales carry every phase label, non-empty", () => {
    for (const loc of LOCALES) {
      const chat = loadChat(loc);
      for (const phase of PHASES) {
        const key = `phase_${phase}`;
        expect(typeof chat[key], `${loc} chat.${key}`).toBe("string");
        expect((chat[key] as string).trim().length, `${loc} chat.${key}`).toBeGreaterThan(0);
      }
    }
  });
});
