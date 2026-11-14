/** @vitest-environment jsdom */
/**
 * Accessories (Rogue port, 2026-11-14) — mechanism pins:
 *
 * - the stored variant gains a third segment, "<shape>.<face>.
 *   <accessory>"; every pre-accessory form resolves to accessory
 *   'none', so an existing bot's look is unchanged by construction;
 * - a NEW bot's accessory is assigned deterministically from the
 *   create seed (botAccessory) and covers the whole catalogue;
 * - the accessory actually renders through BotAvatar (the single
 *   component the sidebar, chat header, bot panel and group views
 *   all mount), and glasses obey the rest-face gate at the
 *   BloubView level: present on idle (baseFace), absent — byte-
 *   identical to bare — on an expressive state.
 */
import { act, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  BOT_AVATAR_ACCESSORIES,
  botAccessory,
  parseAvatarVariant,
  resolveAvatarLook,
} from "./BotAvatar";
import { BotAvatar } from "./BotAvatar";
import { BloubView } from "./bloub/BloubView";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  vi.spyOn(console, "error").mockImplementation(() => {});
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

function render(node: ReactNode): string {
  act(() => root.render(node));
  return container.innerHTML;
}

describe("accessory in the stored look", () => {
  it("pre-accessory variants resolve to 'none' — existing bots unchanged", () => {
    expect(parseAvatarVariant("blob")).toEqual({
      shape: "blob",
      face: "neutral",
      accessory: "none",
    });
    expect(parseAvatarVariant("squircle.attentive")).toEqual({
      shape: "squircle",
      face: "attentive",
      accessory: "none",
    });
    // Legacy shape names still map, still bare.
    expect(parseAvatarVariant("cloud.curious")).toEqual({
      shape: "blob",
      face: "curious",
      accessory: "none",
    });
    // Hash-derived looks (no stored variant) are bare too.
    expect(resolveAvatarLook("bot_1793935942_10144_421068000").accessory).toBe(
      "none",
    );
    expect(
      resolveAvatarLook("bot_x", "pebble").accessory,
    ).toBe("none");
  });

  it("parses the third segment, degrading leniently like the face segment", () => {
    expect(parseAvatarVariant("blob.neutral.crown")).toEqual({
      shape: "blob",
      face: "neutral",
      accessory: "crown",
    });
    expect(parseAvatarVariant("goo.dreamy.shades")?.accessory).toBe("shades");
    // An accessory name in the FACE segment is just an unknown
    // face (falls back to neutral, accessory stays 'none'); an
    // unknown accessory degrades to 'none' rather than nuking the
    // whole look. Strict validation lives server-side
    // (normalize_avatar_variant refuses all of these on write).
    expect(parseAvatarVariant("blob.crown")).toEqual({
      shape: "blob",
      face: "neutral",
      accessory: "none",
    });
    expect(parseAvatarVariant("blob.neutral.tophat")?.accessory).toBe("none");
    expect(parseAvatarVariant("blob.neutral.crown.extra")?.accessory).toBe(
      "crown",
    );
  });

  it("botAccessory is deterministic and covers the catalogue", () => {
    const seen = new Set<string>();
    for (let i = 0; i < 2000; i++) {
      const seed = `new-bot-${i}`;
      const a = botAccessory(seed);
      expect(botAccessory(seed)).toBe(a);
      seen.add(a);
    }
    expect([...seen].sort()).toEqual([...BOT_AVATAR_ACCESSORIES].sort());
  });
});

describe("accessory rendering", () => {
  it("a crown in the variant renders through BotAvatar; a bare variant does not", () => {
    const crowned = render(
      <BotAvatar
        botId="bot_test_1"
        avatarVariant="blob.neutral.crown"
        name="Crowned"
        size={48}
        animated={false}
      />,
    );
    // Crown gold from accessories.ts.
    expect(crowned).toContain("#f2b01e");
    const bare = render(
      <BotAvatar
        botId="bot_test_1"
        avatarVariant="blob.neutral"
        name="Bare"
        size={48}
        animated={false}
      />,
    );
    expect(bare).not.toContain("#f2b01e");
  });

  it("glasses render on a rest face and vanish on an expressive state", () => {
    const idle = render(
      <BloubView
        ink="#0a0a0c"
        size={64}
        state="idle"
        accessory="glasses"
        frozenAt={0.4}
      />,
    );
    // The glasses' dark rims (accessories.ts DARK stroke).
    expect(idle).toContain('stroke="#17171c"');
    const expressive = render(
      <BloubView
        ink="#0a0a0c"
        size={64}
        state="galaxy"
        accessory="glasses"
        frozenAt={0.4}
      />,
    );
    expect(expressive).not.toContain('stroke="#17171c"');
    // Gated off, the frame is identical to wearing nothing.
    const bareExpressive = render(
      <BloubView ink="#0a0a0c" size={64} state="galaxy" frozenAt={0.4} />,
    );
    expect(expressive).toBe(bareExpressive);
  });

  it("hat-class accessories ignore the rest-face gate", () => {
    const expressive = render(
      <BloubView
        ink="#0a0a0c"
        size={64}
        state="galaxy"
        accessory="crown"
        frozenAt={0.4}
      />,
    );
    expect(expressive).toContain("#f2b01e");
  });
});
