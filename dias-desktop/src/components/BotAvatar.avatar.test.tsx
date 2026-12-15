/** @vitest-environment jsdom */
/**
 * Rogue character identity — mechanism pins:
 *
 * - a stored character id ("daruma-do") is worn verbatim;
 * - a legacy stored variant ("<shape>.<face>[.<accessory>]") seeds
 *   one fixed character, identical on every surface;
 * - no variant: the bot id hash draws, deterministically, and the
 *   whole 30-character cast is reachable;
 * - BotAvatar actually renders the character (the single
 *   component the sidebar, chat header, bot panel and group views
 *   all mount), frozen tiles included.
 */
import { act, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  BOT_CHARACTERS,
  botCharacter,
  isAvatarVariant,
  parseAvatarVariant,
} from "./BotAvatar";
import { BotAvatar } from "./BotAvatar";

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

describe("character identity", () => {
  it("ships the 30-character cast", () => {
    expect(BOT_CHARACTERS).toHaveLength(30);
    expect(new Set(BOT_CHARACTERS.map((c) => c.id)).size).toBe(30);
  });

  it("a stored character id is worn verbatim, whatever the bot id", () => {
    expect(botCharacter("bot_a", "daruma-do").id).toBe("daruma-do");
    expect(botCharacter("bot_b", "be-cut").id).toBe("be-cut");
    expect(botCharacter("bot_c", "banh-bao").name).toBe("Bánh Bao");
  });

  it("a legacy variant seeds one fixed character on every surface", () => {
    const a = botCharacter("bot_a", "squircle.attentive");
    const b = botCharacter("bot_b", "squircle.attentive");
    expect(a.id).toBe(b.id);
    expect(botCharacter("bot_a", "blob.neutral.crown").id).toBe(
      botCharacter("bot_z", "blob.neutral.crown").id,
    );
  });

  it("no variant: id hash draws deterministically, whole cast reachable", () => {
    const seen = new Set<string>();
    for (let i = 0; i < 3000; i++) {
      const id = `bot_${i}`;
      const c = botCharacter(id);
      expect(botCharacter(id).id).toBe(c.id);
      seen.add(c.id);
    }
    expect(seen.size).toBe(30);
  });

  it("isAvatarVariant accepts character ids and legacy looks only", () => {
    expect(isAvatarVariant("daruma-do")).toBe(true);
    expect(isAvatarVariant("thach-sao-dao")).toBe(true);
    expect(isAvatarVariant("blob.neutral.crown")).toBe(true);
    expect(isAvatarVariant("daruma")).toBe(false);
    expect(isAvatarVariant("nope")).toBe(false);
    expect(isAvatarVariant(null)).toBe(false);
    // Character ids are not legacy looks.
    expect(parseAvatarVariant("daruma-do")).toBeNull();
  });
});

describe("character rendering", () => {
  it("renders the pinned character through BotAvatar", () => {
    const html = render(
      <BotAvatar
        botId="bot_test_1"
        avatarVariant="daruma-do"
        name="Daruma bot"
        size={48}
        animated={false}
      />,
    );
    expect(html).toContain("<svg");
    expect(html).toContain('aria-label="Daruma Đỏ"');
  });

  it("different pinned characters render different faces", () => {
    const a = render(
      <BotAvatar botId="bot_1" avatarVariant="daruma-do" name="A" size={48} animated={false} />,
    );
    const b = render(
      <BotAvatar botId="bot_1" avatarVariant="be-cut" name="B" size={48} animated={false} />,
    );
    expect(a).not.toBe(b);
    expect(b).toContain('aria-label="Bé Cụt"');
  });

  it("a custom emoji still wins over the character", () => {
    const html = render(
      <BotAvatar botId="bot_1" name="Emoji" emoji="🚀" size={48} animated={false} />,
    );
    expect(html).toContain("🚀");
  });
});
