/**
 * Locale parity + coverage test for the `app` subtree, written for
 * the bughunt 2026-11-05 re-verification of the 2026-10-29 suspect
 * "hardcoded English aria-labels in App.tsx" (CONFIRMED: the chat
 * tabpanel, the mobile sessions dialog and its trigger button all
 * carried literal English strings). The fix routes those three
 * labels through t("app.*"); this test pins that the keys exist,
 * non-empty, in all 8 locales, and that the whole locale trees stay
 * in leaf parity.
 */
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const LOCALES = ["en", "vi", "de", "es", "fr", "ja", "ko", "zh"] as const;

function loadLocale(loc: string): Record<string, unknown> {
  const url = new URL(`../../public/locales/${loc}.json`, import.meta.url);
  return JSON.parse(readFileSync(url, "utf-8")) as Record<string, unknown>;
}

function leafKeys(obj: unknown, prefix: string, out: Map<string, unknown>): Map<string, unknown> {
  if (obj !== null && typeof obj === "object" && !Array.isArray(obj)) {
    for (const [k, v] of Object.entries(obj as Record<string, unknown>)) {
      leafKeys(v, prefix ? `${prefix}.${k}` : k, out);
    }
  } else {
    out.set(prefix, obj);
  }
  return out;
}

describe("app locale coverage (App.tsx aria labels)", () => {
  it("all 8 locales carry the App.tsx aria-label keys, non-empty", () => {
    for (const loc of LOCALES) {
      const root = loadLocale(loc);
      const app = root.app as Record<string, unknown>;
      expect(app, `${loc} must have an app tree`).toBeDefined();
      for (const key of ["chatView", "sessions", "openSessions"]) {
        const value = app[key];
        expect(typeof value, `${loc}:app.${key}`).toBe("string");
        expect((value as string).trim().length, `${loc}:app.${key}`).toBeGreaterThan(0);
      }
    }
  });

  it("en values are the original English labels", () => {
    const app = loadLocale("en").app as Record<string, unknown>;
    expect(app.chatView).toBe("Chat view");
    expect(app.sessions).toBe("Sessions");
    expect(app.openSessions).toBe("Open sessions");
  });

  it("whole locale trees are in leaf parity across all 8 locales", () => {
    const en = leafKeys(loadLocale("en"), "", new Map());
    for (const loc of LOCALES) {
      const keys = [...leafKeys(loadLocale(loc), "", new Map()).keys()].sort();
      expect(keys, `${loc} leaf keys`).toEqual([...en.keys()].sort());
    }
  });
});
