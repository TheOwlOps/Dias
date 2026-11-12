/**
 * Pure-function tests for Thoughts' narrationLabel / narrationObjectLabel.
 *
 * The `t` stub mirrors the en locale templates (via the real
 * `interpolate` from lib/language), including the phase labels the
 * fallback path resolves to. The hard rule under test: the object slot
 * comes ONLY from the step's structured kind/object — a URL sitting in
 * `detail` (or an object on a compute/other step) is never promoted.
 */
import { describe, expect, it } from "vitest";
import { interpolate, type TranslateParams } from "../lib/language";
import type { ThoughtStep } from "../lib/types";
import { narrationLabel, narrationObjectLabel } from "./Thoughts";
import en from "../../public/locales/en.json";

const DICT: Record<string, string> = {
  "chat.narration_search": "Searching {object}…",
  "chat.narration_fetch": "Reading {object}…",
  "chat.narration_browse": "Opening {object}…",
  "chat.phase_tool_call": "Calling tool",
  "chat.phase_searching": "Searching",
  "chat.phase_thinking": "Thinking",
};

function t(key: string, params?: TranslateParams): string {
  return interpolate(DICT[key] ?? key, params);
}

const step = (over: Partial<ThoughtStep>): ThoughtStep => ({
  phase: "tool_call",
  atMs: 0,
  ...over,
});

describe("Thoughts narrationLabel", () => {
  it("search + object → the search template with the host substituted", () => {
    const s = step({ phase: "searching", kind: "search", object: "example.com" });
    expect(narrationLabel(s, t)).toBe("Searching example.com…");
    expect(narrationObjectLabel(s, t)).toBe("Searching example.com…");
  });

  it("fetch + object → the fetch template with the host substituted", () => {
    const s = step({ kind: "fetch", object: "docs.rust-lang.org" });
    expect(narrationLabel(s, t)).toBe("Reading docs.rust-lang.org…");
  });

  it("browse + object → the browse template with the host substituted", () => {
    const s = step({ kind: "browse", object: "sub.example.org" });
    expect(narrationLabel(s, t)).toBe("Opening sub.example.org…");
  });

  it("compute with a URL-laden detail falls back to the phase label — the object is NOT extracted from detail", () => {
    const s = step({
      kind: "compute",
      detail: "read_file · https://secret.example/private/notes.txt",
    });
    const label = narrationLabel(s, t);
    expect(label).toBe("Calling tool");
    expect(label).not.toContain("secret.example");
    expect(narrationObjectLabel(s, t)).toBeNull();
  });

  it("compute/other never get an object slot, even when an object field is present", () => {
    for (const kind of ["compute", "other"]) {
      const s = step({ kind, object: "example.com", detail: "web_fetch · https://example.com/x" });
      expect(narrationObjectLabel(s, t)).toBeNull();
      expect(narrationLabel(s, t)).toBe("Calling tool");
    }
  });

  it("kind present but object missing → falls back to the phase label", () => {
    const s = step({ phase: "searching", kind: "search" });
    expect(narrationLabel(s, t)).toBe("Searching");
    expect(narrationObjectLabel(s, t)).toBeNull();
  });

  it("kind present but object empty → falls back to the phase label", () => {
    const s = step({ phase: "searching", kind: "search", object: "" });
    expect(narrationLabel(s, t)).toBe("Searching");
  });

  it("no kind at all (persisted/replayed step) → phase label, gracefully", () => {
    const s = step({ phase: "thinking" });
    expect(narrationLabel(s, t)).toBe("Thinking");
  });

  it("the en locale carries all three narration templates with an {object} slot", () => {
    for (const kind of ["search", "fetch", "browse"] as const) {
      const tpl = en.chat[`narration_${kind}`];
      expect(typeof tpl).toBe("string");
      expect(tpl).toContain("{object}");
    }
  });
});
