/**
 * Locale parity test for the profile subtree (user location, manual +
 * automatic): all 8 locale files under public/locales must carry
 * exactly the same profile leaf keys, with non-empty string values.
 * The JSON files are read from disk (nested tree — the subtree is
 * compared as a tree, never flattened in the files themselves).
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

describe("profile locale parity", () => {
  const trees = new Map<string, Map<string, unknown>>();
  for (const loc of LOCALES) {
    const root = loadLocale(loc);
    expect(root.profile, `${loc} must have a profile tree`).toBeDefined();
    trees.set(loc, leafKeys(root.profile, "profile", new Map()));
  }

  it("has the same profile leaf keys in all 8 locales", () => {
    const en = trees.get("en")!;
    // 9 original manual-location leaves + 8 automatic-location leaves.
    expect(en.size).toBe(17);
    for (const loc of LOCALES) {
      const keys = [...trees.get(loc)!.keys()].sort();
      expect(keys, `${loc} profile keys`).toEqual([...en.keys()].sort());
    }
  });

  it("every profile value is a non-empty string in every locale", () => {
    for (const loc of LOCALES) {
      for (const [key, value] of trees.get(loc)!) {
        expect(typeof value, `${loc}:${key}`).toBe("string");
        expect((value as string).trim().length, `${loc}:${key}`).toBeGreaterThan(0);
      }
    }
  });

  it("covers the keys UserProfilePopover references", () => {
    const en = trees.get("en")!;
    for (const key of [
      "profile.title",
      "profile.desc",
      "profile.location",
      "profile.locationDesc",
      "profile.placeholder",
      "profile.save",
      "profile.saved",
      "profile.clear",
      "profile.error",
      "profile.auto",
      "profile.autoDesc",
      "profile.autoDetected",
      "profile.sourceOs",
      "profile.sourceBrowser",
      "profile.sourceIp",
      "profile.autoOff",
      "profile.autoClear",
    ]) {
      expect(en.has(key), key).toBe(true);
    }
  });
});
