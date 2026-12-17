/**
 * Locale parity test for the oauth subtree (OAuth sign-in polish):
 * all 8 locale files under public/locales must carry exactly the
 * same oauth leaf keys, with non-empty string values. The JSON files
 * are read from disk (nested tree — the subtree is compared as a
 * tree, never flattened in the files themselves).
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

describe("oauth locale parity", () => {
  const trees = new Map<string, Map<string, unknown>>();
  for (const loc of LOCALES) {
    const root = loadLocale(loc);
    expect(root.oauth, `${loc} must have an oauth tree`).toBeDefined();
    trees.set(loc, leafKeys(root.oauth, "oauth", new Map()));
  }

  it("has the same oauth leaf keys in all 8 locales", () => {
    const en = trees.get("en")!;
    expect(en.size).toBe(11);
    for (const loc of LOCALES) {
      const keys = [...trees.get(loc)!.keys()].sort();
      expect(keys, `${loc} oauth keys`).toEqual([...en.keys()].sort());
    }
  });

  it("every oauth value is a non-empty string in every locale", () => {
    for (const loc of LOCALES) {
      for (const [key, value] of trees.get(loc)!) {
        expect(typeof value, `${loc}:${key}`).toBe("string");
        expect((value as string).trim().length, `${loc}:${key}`).toBeGreaterThan(0);
      }
    }
  });

  it("covers the keys OAuthConnect references", () => {
    const en = trees.get("en")!;
    for (const key of [
      "oauth.signInWithChatGPT",
      "oauth.signInWithClaude",
      "oauth.waitingTitle",
      "oauth.waitingHint",
      "oauth.timedOut",
      "oauth.errorGeneric",
      "oauth.errorHttp",
      "oauth.errorNetwork",
      "oauth.errorNoAuthUrl",
      "oauth.errorStatusCheck",
      "oauth.errorDisconnect",
    ]) {
      expect(en.has(key), key).toBe(true);
    }
  });
});
