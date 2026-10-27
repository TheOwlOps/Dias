/**
 * Unit tests for specialty placeholder resolution (P2.13): a bot is
 * linked back to its builtin template by the verbatim system prompt
 * (copied at creation) or, failing that, by name+description.
 */
import { describe, expect, it } from "vitest";
import type { Bot, BotTemplate } from "./types";
import {
  specialtyPlaceholderKey,
  templateKeyForBot,
} from "./specialtyPlaceholder";

const TPL: BotTemplate = {
  key: "shopper",
  name: "Shopper",
  description: "Trợ lý mua sắm",
  system_prompt: "Bạn là Shopper…",
  avatar_variant: "arch",
  avatar_color: "#06b6d4",
  allowed_tools: [],
  skill_names: [],
  author: "Boom Team",
  category: "Personal",
  featured: false,
  instructions: "",
  install_count: 0,
  source: "builtin",
};

function bot(over: Partial<Bot>): Bot {
  return {
    id: "b1",
    name: "Shopper",
    description: "Trợ lý mua sắm",
    system_prompt: "Bạn là Shopper…",
    avatar_emoji: "",
    allowed_tools: [],
    denied_tools: [],
    channel_bindings: [],
    is_active: true,
    ...over,
  } as Bot;
}

describe("templateKeyForBot", () => {
  it("matches by verbatim system prompt", () => {
    expect(templateKeyForBot(bot({}), [TPL])).toBe("shopper");
  });

  it("falls back to name+description when the prompt was edited", () => {
    expect(templateKeyForBot(bot({ system_prompt: "edited" }), [TPL])).toBe(
      "shopper",
    );
  });

  it("returns null for a custom bot that matches nothing", () => {
    expect(
      templateKeyForBot(
        bot({ name: "Mine", description: "custom", system_prompt: "mine" }),
        [TPL],
      ),
    ).toBeNull();
  });

  it("never resolves an unknown template key", () => {
    const weird = { ...TPL, key: "user-custom-999" };
    expect(templateKeyForBot(bot({}), [weird])).toBeNull();
  });
});

describe("specialtyPlaceholderKey", () => {
  it("maps a resolved template to its tplph.* locale key", () => {
    expect(specialtyPlaceholderKey(bot({}), [TPL])).toBe("tplph.shopper");
  });

  it("is null when the bot has no recoverable specialty", () => {
    expect(specialtyPlaceholderKey(bot({ name: "X", description: "Y", system_prompt: "Z" }), [TPL])).toBeNull();
  });
});
