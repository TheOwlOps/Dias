/**
 * Locale parity test for the browserView subtree (Computer-tab
 * screen card): all 8 locale files under public/locales must carry
 * exactly the same browserView leaf keys, with non-empty string
 * values. Mirrors oauthLocales.test.ts — the JSON files are nested
 * trees and are compared as trees, never flattened on disk.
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
      leafKeys(v, `${prefix}.${k}`, out);
    }
  } else {
    out.set(prefix, obj);
  }
  return out;
}

describe("browserView locale parity", () => {
  const trees = new Map<string, Map<string, unknown>>();
  for (const loc of LOCALES) {
    const root = loadLocale(loc);
    expect(root.browserView, `${loc} must have a browserView tree`).toBeDefined();
    trees.set(loc, leafKeys(root.browserView, "browserView", new Map()));
  }

  it("has the same browserView leaf keys in all 8 locales", () => {
    const en = trees.get("en")!;
    expect(en.size).toBe(28);
    for (const loc of LOCALES) {
      const keys = [...trees.get(loc)!.keys()].sort();
      expect(keys, `${loc} browserView keys`).toEqual([...en.keys()].sort());
    }
  });

  it("every browserView value is a non-empty string in every locale", () => {
    for (const loc of LOCALES) {
      for (const [key, value] of trees.get(loc)!) {
        expect(typeof value, `${loc}:${key}`).toBe("string");
        expect((value as string).trim().length, `${loc}:${key}`).toBeGreaterThan(0);
      }
    }
  });

  it("covers the keys the BotScreenCard references", () => {
    const en = trees.get("en")!;
    for (const key of [
      "browserView.urlNone",
      "browserView.tierHot",
      "browserView.tierWarm",
      "browserView.tierCold",
      "browserView.waking",
      "browserView.handBackSkip",
      "browserView.handBackDone",
      "browserView.savedProfile",
      "browserView.neverUsed",
      "browserView.lastActive",
      "browserView.controlHeldNote",
      "browserView.helpTitle",
      "browserView.zoomLabel",
      "browserView.zoomFit",
      "browserView.zoomIn",
      "browserView.zoomOut",
      "browserView.zoomReset",
    ]) {
      expect(en.has(key), key).toBe(true);
    }
    // lastActive is interpolated with a {time} param in every locale.
    for (const loc of LOCALES) {
      expect(trees.get(loc)!.get("browserView.lastActive"), `${loc} lastActive`).toContain("{time}");
    }
  });
});
