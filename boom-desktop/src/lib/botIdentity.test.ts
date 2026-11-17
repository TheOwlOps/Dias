/**
 * Bot identity colour resolver — contract tests.
 *
 * The guarantees are the design's (§5.2): for EVERY colour a bot can
 * own (the original 12 hash swatches, in both themes) the `graphic`
 * derivation measures ≥ 3:1 and the `text` derivation ≥ 4.5:1 against
 * every surface the colour can sit on, computed with real WCAG
 * contrast math on the resolver's actual output — and the derivation
 * moves lightness only, so the hue a bot wears never changes.
 */
import { describe, expect, it } from "vitest";

import { BOT_AVATAR_COLORS, botColor } from "../components/BotAvatar";
import {
  GRAPHIC_MIN_CONTRAST,
  IDENTITY_SURFACES,
  TEXT_MIN_CONTRAST,
  contrastRatio,
  hexToRgb,
  resolveBotIdentity,
  rgbToHsl,
  type AppTheme,
} from "./botIdentity";

/** The 12 colours `botColor` can hand out (the expansion swatches are
 *  picker-only; stored colours still resolve through the same path
 *  and are covered by the override tests below). */
const HASH_PALETTE = BOT_AVATAR_COLORS.slice(0, 12);
const THEMES: AppTheme[] = ["dark", "light"];

function hueDistance(a: number, b: number): number {
  const d = Math.abs(a - b) % 360;
  return d > 180 ? 360 - d : d;
}

describe("resolveBotIdentity — contrast guarantees", () => {
  it("palette sanity: 12 hash colours", () => {
    expect(HASH_PALETTE).toHaveLength(12);
    expect(HASH_PALETTE[0]).toBe("#0a0a0c"); // the near-black edge case
    expect(HASH_PALETTE[11]).toBe("#f1efe9"); // the near-white edge case
  });

  for (const theme of THEMES) {
    for (const colour of HASH_PALETTE) {
      it(`${colour} meets graphic ≥3:1 and text ≥4.5:1 on every ${theme} surface`, () => {
        const id = resolveBotIdentity("bot-under-test", colour, theme);
        expect(id.raw).toBe(colour);
        for (const surface of IDENTITY_SURFACES[theme]) {
          expect(
            contrastRatio(id.graphic, surface),
            `graphic ${id.graphic} on ${surface}`,
          ).toBeGreaterThanOrEqual(GRAPHIC_MIN_CONTRAST);
          expect(
            contrastRatio(id.text, surface),
            `text ${id.text} on ${surface}`,
          ).toBeGreaterThanOrEqual(TEXT_MIN_CONTRAST);
        }
      });

      it(`${colour} derivations preserve hue (${theme})`, () => {
        const rawHsl = rgbToHsl(hexToRgb(colour));
        // Hue is meaningless for (near-)achromatic colours; skip those.
        if (rawHsl.s < 0.08) return;
        const id = resolveBotIdentity("bot-under-test", colour, theme);
        for (const derived of [id.graphic, id.text]) {
          const dHsl = rgbToHsl(hexToRgb(derived));
          expect(
            hueDistance(dHsl.h, rawHsl.h),
            `${colour} -> ${derived}`,
          ).toBeLessThanOrEqual(3);
        }
      });
    }
  }

  it("the design's named surfaces are inside the guaranteed set", () => {
    // §6 prints #000 / #0e0e0e for dark; the resolver guarantees a
    // superset (every surface step), so the printed pair must be in it.
    expect(IDENTITY_SURFACES.dark).toContain("#000000");
    expect(IDENTITY_SURFACES.dark).toContain("#0e0e0e");
    expect(IDENTITY_SURFACES.light).toContain("#ffffff");
  });

  it("a colour that already passes is returned unchanged", () => {
    // Near-white on dark surfaces passes both floors as-is.
    const id = resolveBotIdentity("bot-under-test", "#f1efe9", "dark");
    expect(id.graphic).toBe("#f1efe9");
    expect(id.text).toBe("#f1efe9");
    // A mid blue passes graphics on dark unchanged but needs help as text.
    const blue = resolveBotIdentity("bot-under-test", "#3b93f0", "dark");
    expect(blue.graphic).toBe("#3b93f0");
  });
});

describe("resolveBotIdentity — raw is the avatar's colour", () => {
  it("raw always equals botColor(botId, stored) — the value BotAvatar paints as --gw-ink (FX v5 stages included)", () => {
    for (const botId of ["bot_1", "bot_1793935942_10144", "x", "Coder"]) {
      for (const stored of [null, undefined, "#06b6d4", "#e8483f", "junk", "#12345"]) {
        for (const theme of THEMES) {
          expect(resolveBotIdentity(botId, stored, theme).raw).toBe(
            botColor(botId, stored).toLowerCase(),
          );
        }
      }
    }
  });

  it("stored colour wins over the hash colour; invalid stored values fall back", () => {
    expect(resolveBotIdentity("bot_1", "#06b6d4", "dark").raw).toBe("#06b6d4");
    expect(resolveBotIdentity("bot_1", "not-a-colour", "dark").raw).toBe(
      botColor("bot_1").toLowerCase(),
    );
    expect(resolveBotIdentity("bot_1", null, "dark").raw).toBe(
      botColor("bot_1").toLowerCase(),
    );
  });

  it("is deterministic", () => {
    expect(resolveBotIdentity("bot_9", null, "dark")).toEqual(
      resolveBotIdentity("bot_9", null, "dark"),
    );
    expect(resolveBotIdentity("bot_9", "#8b5e3c", "light")).toEqual(
      resolveBotIdentity("bot_9", "#8b5e3c", "light"),
    );
  });
});
