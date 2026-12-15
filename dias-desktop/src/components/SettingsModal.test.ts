/**
 * Wave 0 item 6 — Settings landing resolution: explicit request wins,
 * then the persisted last-used section, then Appearance (Providers /
 * API-key management is never the accidental front door).
 */
import { describe, expect, it } from "vitest";
import { isSettingsSection, resolveSettingsLanding } from "./SettingsModal";

describe("resolveSettingsLanding", () => {
  it("explicit section always wins over the stored one", () => {
    expect(resolveSettingsLanding("providers", "usage")).toBe("providers");
    expect(resolveSettingsLanding("usage", null)).toBe("usage");
  });

  it("falls back to the last-used section when nothing is explicit", () => {
    expect(resolveSettingsLanding(undefined, "usage")).toBe("usage");
    expect(resolveSettingsLanding(undefined, "browserLogins")).toBe("browserLogins");
  });

  it("lands on Appearance when nothing is stored", () => {
    expect(resolveSettingsLanding(undefined, null)).toBe("appearance");
  });

  it("ignores a stale/foreign stored value", () => {
    expect(resolveSettingsLanding(undefined, "not-a-section")).toBe("appearance");
    expect(resolveSettingsLanding(undefined, "")).toBe("appearance");
  });
});

describe("isSettingsSection", () => {
  it("accepts the real section ids only", () => {
    expect(isSettingsSection("appearance")).toBe(true);
    expect(isSettingsSection("plugins")).toBe(true);
    expect(isSettingsSection(42)).toBe(false);
    expect(isSettingsSection(null)).toBe(false);
  });
});
