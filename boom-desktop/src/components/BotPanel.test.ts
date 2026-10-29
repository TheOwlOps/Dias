/**
 * Regression tests for audit finding A2-W1-01: `parseBot` (lib/api)
 * dropped the backend's `provider_id`/`model`, so BotPanel seeded its
 * editor with "" and every edit-save sent "" back — which storage
 * treats as an explicit clear of the bot's per-bot provider/model
 * pinning. The bot silently fell back to the global provider.
 *
 * The round trip pinned here is the real one:
 *   backend payload → parseBot → panel editor state (seeded exactly as
 *   BotPanel seeds it: `bot.provider_id ?? ""`) → buildBotEditDraft
 *   (the panel's save-payload construction) → PUT draft.
 */
import { describe, expect, it } from "vitest";

import { parseBot, type BrowserBotStatus } from "../lib/api";
import type { Bot } from "../lib/types";
import { botScreenState, buildBotEditDraft, type BotEditFields } from "./BotPanel";

/** A GET /api/bots entry for a bot with provider + model pinned. */
const BACKEND_BOT_PINNED = {
  id: "bot_1792489726_6226_478630305",
  name: "Researcher",
  description: "Digs things up",
  system_prompt: "You research topics.",
  avatar_emoji: "",
  avatar_variant: "blob",
  avatar_color: "#06b6d4",
  allowed_tools: [],
  denied_tools: ["shell_run"],
  channel_bindings: [],
  skill_names: ["deep-research"],
  provider_id: "gemini-oauth",
  model: "gemini-3.8-flash-tiered",
  created_at: "2026-10-27T00:00:00Z",
  updated_at: "2026-10-27T00:00:00Z",
  is_active: true,
};

/** Seed the edit form exactly as BotPanel does (initial state + startEdit). */
function seedFields(bot: Bot): BotEditFields {
  return {
    name: bot.name,
    description: bot.description ?? "",
    systemPrompt: bot.system_prompt ?? "",
    providerId: bot.provider_id ?? "",
    model: bot.model ?? "",
  };
}

describe("BotPanel provider/model round-trip (A2-W1-01)", () => {
  it("BP-01: parseBot keeps provider_id and model from the backend payload", () => {
    const bot = parseBot(BACKEND_BOT_PINNED);
    expect(bot.provider_id).toBe("gemini-oauth");
    expect(bot.model).toBe("gemini-3.8-flash-tiered");
  });

  it("BP-02: an unrelated edit-save sends the pinned provider/model back unchanged", () => {
    const bot = parseBot(BACKEND_BOT_PINNED);
    const fields = seedFields(bot);
    fields.name = "Researcher II"; // the only thing the user edited
    const draft = buildBotEditDraft(bot, fields);
    expect(draft.name).toBe("Researcher II");
    expect(draft.provider_id).toBe("gemini-oauth");
    expect(draft.model).toBe("gemini-3.8-flash-tiered");
  });

  it("BP-03: an unpinned bot parses to null and its save still sends empty strings", () => {
    const bot = parseBot({ ...BACKEND_BOT_PINNED, provider_id: null, model: null });
    expect(bot.provider_id).toBeNull();
    expect(bot.model).toBeNull();
    const draft = buildBotEditDraft(bot, seedFields(bot));
    expect(draft.provider_id).toBe("");
    expect(draft.model).toBe("");
  });

  it("BP-04: a payload without the fields parses them as null", () => {
    const legacy: Record<string, unknown> = { ...BACKEND_BOT_PINNED };
    delete legacy.provider_id;
    delete legacy.model;
    const bot = parseBot(legacy);
    expect(bot.provider_id).toBeNull();
    expect(bot.model).toBeNull();
  });
});

describe("BotScreenCard state mapping (botScreenState)", () => {
  const live = (over: Partial<BrowserBotStatus>): BrowserBotStatus => ({
    bot_id: "b1",
    tier: "hot",
    has_page: true,
    ...over,
  });

  it("BS-01: no status entry at all is 'none' (never browsed, nothing saved)", () => {
    expect(botScreenState(null)).toEqual({
      kind: "none",
      title: null,
      url: null,
      lastActiveMs: null,
      helpReason: null,
      controlHeld: false,
    });
  });

  it("BS-02: live with a page carries title, URL and last-active", () => {
    const s = botScreenState(
      live({
        title: "Example Domain",
        last_url: "https://example.com/",
        used_at_ms: 777,
      }),
    );
    expect(s.kind).toBe("live-page");
    expect(s.title).toBe("Example Domain");
    expect(s.url).toBe("https://example.com/");
    expect(s.lastActiveMs).toBe(777);
  });

  it("BS-03: live page without a title falls back to the URL (title null)", () => {
    const s = botScreenState(live({ title: null, last_url: "https://example.com/" }));
    expect(s.kind).toBe("live-page");
    expect(s.title).toBeNull();
    expect(s.url).toBe("https://example.com/");
    // A blank title is no title either.
    expect(botScreenState(live({ title: "  " })).title).toBeNull();
  });

  it("BS-04: live without a page is 'live-nopage'", () => {
    const s = botScreenState(live({ tier: "warm", has_page: false, used_at_ms: 5 }));
    expect(s.kind).toBe("live-nopage");
    expect(s.lastActiveMs).toBe(5);
  });

  it("BS-05: a synthesized cold entry is 'cold' with its saved URL and mtime", () => {
    const s = botScreenState({
      bot_id: "b1",
      tier: "cold",
      has_page: false,
      last_url: "https://news.example/story",
      last_active_ms: 4242,
      help: null,
    });
    expect(s.kind).toBe("cold");
    expect(s.url).toBe("https://news.example/story");
    expect(s.lastActiveMs).toBe(4242);
  });

  it("BS-06: help reason and control-held are surfaced, not dropped", () => {
    const s = botScreenState(
      live({
        control_held: true,
        help: { reason: "Stuck at a 2FA prompt", since_ms: 1000 },
      }),
    );
    expect(s.controlHeld).toBe(true);
    expect(s.helpReason).toBe("Stuck at a 2FA prompt");
    const quiet = botScreenState(live({ control_held: false, help: null }));
    expect(quiet.controlHeld).toBe(false);
    expect(quiet.helpReason).toBeNull();
  });
});
