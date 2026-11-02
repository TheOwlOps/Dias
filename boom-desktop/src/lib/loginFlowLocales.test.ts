/**
 * Locale parity test for the loginFlow subtree (BBP P6): all 8 locale
 * files under public/locales must carry exactly the same loginFlow
 * leaf keys, with non-empty string values. The JSON files are read
 * from disk (nested tree — the subtree is compared as a tree, never
 * flattened in the files themselves).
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

describe("loginFlow locale parity", () => {
  const trees = new Map<string, Map<string, unknown>>();
  for (const loc of LOCALES) {
    const root = loadLocale(loc);
    expect(root.loginFlow, `${loc} must have a loginFlow tree`).toBeDefined();
    trees.set(loc, leafKeys(root.loginFlow, "loginFlow", new Map()));
  }

  it("has the same loginFlow leaf keys in all 8 locales", () => {
    const en = trees.get("en")!;
    expect(en.size).toBe(66);
    for (const loc of LOCALES) {
      const keys = [...trees.get(loc)!.keys()].sort();
      expect(keys, `${loc} loginFlow keys`).toEqual([...en.keys()].sort());
    }
  });

  it("every loginFlow value is a non-empty string in every locale", () => {
    for (const loc of LOCALES) {
      for (const [key, value] of trees.get(loc)!) {
        expect(typeof value, `${loc}:${key}`).toBe("string");
        expect((value as string).trim().length, `${loc}:${key}`).toBeGreaterThan(0);
      }
    }
  });

  it("covers the keys the core manifests and the renderer reference", () => {
    const en = trees.get("en")!;
    for (const key of [
      "loginFlow.qrTitle",
      "loginFlow.pairingTitle",
      "loginFlow.tokenTitle",
      "loginFlow.externalTitle",
      "loginFlow.cookiesTitle",
      "loginFlow.field.tokenLabel",
      "loginFlow.field.botTokenLabel",
      "loginFlow.field.appTokenLabel",
      "loginFlow.field.phoneLabel",
      "loginFlow.instructions.slack.createApp.s1",
      "loginFlow.instructions.slack.createApp.s5",
      "loginFlow.instructions.slack.link1",
      "loginFlow.instructions.discord.messageContentIntent.s1",
      "loginFlow.instructions.discord.messageContentIntent.s3",
      "loginFlow.instructions.discord.link1",
      "loginFlow.feishuTitle",
      "loginFlow.field.appIdLabel",
      "loginFlow.field.appSecretLabel",
      "loginFlow.field.verificationTokenLabel",
      "loginFlow.field.encryptKeyLabel",
      "loginFlow.instructions.feishu.createApp.s1",
      "loginFlow.instructions.feishu.createApp.s6",
      "loginFlow.instructions.feishu.createApp.link1",
      "loginFlow.cookiesHint",
      "loginFlow.cookiesUnavailable",
      "loginFlow.ui.openUnified",
      "loginFlow.ui.connected",
      "loginFlow.ui.waitingQr",
    ]) {
      expect(en.has(key), key).toBe(true);
    }
  });
});
