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

import {
  parseBot,
  type BrowserBotStatus,
  type SessionMessage,
  type TicketSummary,
} from "../lib/api";
import {
  clampPanelWidth,
  groupResults,
  loadPanelWidth,
  mergeLibraryResults,
  savePanelWidth,
  PANEL_WIDTH_DEFAULT,
  PANEL_WIDTH_KEY,
  PANEL_WIDTH_MAX,
  PANEL_WIDTH_MIN,
  type LibraryResult,
} from "../lib/botLibrary";
import type { Bot } from "../lib/types";
import {
  botScreenState,
  buildBotEditDraft,
  deferredTicketReasonKey,
  dmStatusKey,
  filterRoutineTranscript,
  isDeferredRoutineTicket,
  parkKindKey,
  routineTranscriptWindow,
  type BotEditFields,
  type RoutineHistoryEntry,
} from "./BotPanel";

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
    avatarVariant: bot.avatar_variant ?? null,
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

  it("BP-05: picking a Rogue character saves its id and clears a custom emoji", () => {
    const bot = parseBot({ ...BACKEND_BOT_PINNED, avatar_emoji: "🚀" });
    const fields = seedFields(bot);
    fields.avatarVariant = "be-cut";
    const draft = buildBotEditDraft(bot, fields);
    expect(draft.avatar_variant).toBe("be-cut");
    expect(draft.avatar_emoji).toBe("");
  });

  it("BP-06: an untouched character round-trips the stored variant and emoji", () => {
    const bot = parseBot({ ...BACKEND_BOT_PINNED, avatar_emoji: "🚀" });
    const draft = buildBotEditDraft(bot, seedFields(bot));
    expect(draft.avatar_variant).toBe("blob");
    expect(draft.avatar_emoji).toBe("🚀");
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

/* ------------------------------------------------------------------ */
/* Wave 3 — Library results store: merge + grouping math              */
/* ------------------------------------------------------------------ */

const item = (over: Partial<LibraryResult>): LibraryResult => ({
  kind: "page",
  id: "x",
  title: "X",
  timestamp: 0,
  ...over,
});

describe("mergeLibraryResults", () => {
  it("BL-01: merges the three endpoint shapes and sorts newest first", () => {
    const merged = mergeLibraryResults(
      [{ title: "Report", slug: "report", created_at: 100, bytes: 10 }],
      [{ id: 7, title: "Notes", source: "/docs/notes.md", chunks: 3, added_at: 300 }],
      [{ id: "m1", text: "Likes tea", created_at: 200 }],
    );
    expect(merged.map((r) => r.kind)).toEqual(["knowledge", "memory", "page"]);
    expect(merged[0]).toMatchObject({ id: "7", title: "Notes", excerpt: "/docs/notes.md" });
    expect(merged[1]).toMatchObject({ id: "m1", title: "Likes tea" });
    expect(merged[2]).toMatchObject({ id: "report", title: "Report" });
  });

  it("BL-02: knowledge falls back to its source as the title; junk rows are dropped", () => {
    const merged = mergeLibraryResults(
      [{ title: "", slug: "", created_at: 5 }],
      [
        { id: 1, title: "", source: "/a.md", added_at: 5 },
        { id: 2, title: "", source: "", added_at: 5 },
      ],
      [{ id: "", text: "orphan", created_at: 5 }],
    );
    expect(merged).toHaveLength(1);
    expect(merged[0]).toMatchObject({ kind: "knowledge", title: "/a.md" });
    expect(merged[0].excerpt).toBeUndefined();
  });
});

describe("groupResults (local-calendar Today / This week / Older)", () => {
  // Wednesday 2026-11-04, local noon.
  const now = new Date(2026, 10, 4, 12, 0, 0).getTime();
  const secs = (d: Date) => Math.floor(d.getTime() / 1000);
  const at = (dayOffset: number, h = 9, m = 0) => {
    const d = new Date(2026, 10, 4 + dayOffset, h, m, 0);
    return secs(d);
  };

  it("BL-03: today / week / older split by local calendar day", () => {
    const groups = groupResults(
      [
        item({ id: "older", timestamp: at(-30) }),
        item({ id: "today", timestamp: at(0) }),
        item({ id: "week", timestamp: at(-3) }),
      ],
      now,
    );
    expect(groups.map((g) => g.id)).toEqual(["today", "week", "older"]);
    expect(groups[0].items.map((i) => i.id)).toEqual(["today"]);
    expect(groups[1].items.map((i) => i.id)).toEqual(["week"]);
    expect(groups[2].items.map((i) => i.id)).toEqual(["older"]);
  });

  it("BL-04: boundaries — start of today is Today, 6 days back is Week, 7 days back is Older", () => {
    const startToday = secs(new Date(2026, 10, 4, 0, 0, 0));
    const groups = groupResults(
      [
        item({ id: "t0", timestamp: startToday }),
        item({ id: "just-before", timestamp: startToday - 1 }),
        item({ id: "d-6", timestamp: at(-6, 0, 0) }),
        item({ id: "d-7", timestamp: at(-7, 23, 59) }),
        item({ id: "undated", timestamp: 0 }),
        item({ id: "future", timestamp: at(1) }),
      ],
      now,
    );
    const byId = Object.fromEntries(groups.map((g) => [g.id, g.items.map((i) => i.id)]));
    expect(byId.today).toEqual(["t0", "future"]);
    expect(byId.week).toEqual(["just-before", "d-6"]);
    expect(byId.older).toEqual(["d-7", "undated"]);
  });

  it("BL-05: empty input yields no groups", () => {
    expect(groupResults([], now)).toEqual([]);
  });
});

/* ------------------------------------------------------------------ */
/* Wave 3 — panel width clamp + persistence                           */
/* ------------------------------------------------------------------ */

describe("panel width helpers", () => {
  it("BW-01: clamp keeps the width inside 260–520 with a sane default", () => {
    expect(clampPanelWidth(100)).toBe(PANEL_WIDTH_MIN);
    expect(clampPanelWidth(9999)).toBe(PANEL_WIDTH_MAX);
    expect(clampPanelWidth(420)).toBe(420);
    expect(clampPanelWidth(NaN)).toBe(PANEL_WIDTH_DEFAULT);
  });

  it("BW-02: save/load round-trips through storage, clamped", () => {
    const store = new Map<string, string>();
    const storage = {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => void store.set(k, v),
    };
    savePanelWidth(420, storage);
    expect(store.get(PANEL_WIDTH_KEY)).toBe("420");
    expect(loadPanelWidth(storage)).toBe(420);
    savePanelWidth(9999, storage);
    expect(loadPanelWidth(storage)).toBe(PANEL_WIDTH_MAX);
  });

  it("BW-03: missing / garbage / throwing storage falls back to the default", () => {
    const empty = { getItem: () => null, setItem: () => {} };
    expect(loadPanelWidth(empty)).toBe(PANEL_WIDTH_DEFAULT);
    const garbage = { getItem: () => "wide!", setItem: () => {} };
    expect(loadPanelWidth(garbage)).toBe(PANEL_WIDTH_DEFAULT);
    const throwing = {
      getItem: () => {
        throw new Error("denied");
      },
      setItem: () => {
        throw new Error("denied");
      },
    };
    expect(loadPanelWidth(throwing)).toBe(PANEL_WIDTH_DEFAULT);
    expect(() => savePanelWidth(300, throwing)).not.toThrow();
  });
});

describe("Q3 UI helpers — routine transcript window", () => {
  const entry: RoutineHistoryEntry = {
    at: 1_800_000_000, // epoch seconds (core convention)
    status: "ok",
    duration_ms: 120_000,
  };

  it("window = finish − duration − slack … finish + slack", () => {
    const w = routineTranscriptWindow(entry);
    expect(w.endMs).toBe(1_800_000_000_000 + 15_000);
    expect(w.startMs).toBe(1_800_000_000_000 - 120_000 - 15_000);
  });

  it("missing duration falls back to a 30-minute window", () => {
    const w = routineTranscriptWindow({ at: 1_800_000_000, status: "ok" });
    expect(w.endMs - w.startMs).toBe(30 * 60_000 + 30_000);
  });

  it("filter keeps only the run's own messages from the shared job session", () => {
    const msg = (id: number, created_at: number, content: string): SessionMessage => ({
      id,
      role: id % 2 === 0 ? "assistant" : "user",
      content,
      created_at,
    });
    const all = [
      msg(1, 1_799_999_000, "previous run prompt"), // 1000s before finish: outside
      msg(2, 1_799_999_900, "this run prompt"), // inside the 120s window
      msg(3, 1_799_999_990, "this run reply"), // inside
      msg(4, 1_800_000_100, "next run prompt"), // after finish + slack: outside
    ];
    expect(filterRoutineTranscript(all, entry).map((m) => m.content)).toEqual([
      "this run prompt",
      "this run reply",
    ]);
  });
});

describe("Q3 UI helpers — deferred routine tickets", () => {
  const ticket = (over: Partial<TicketSummary>): TicketSummary => ({
    id: "tkt_1",
    kind: "routine_webhook",
    state: "failed",
    bot_id: "bot-1",
    reason: null,
    last_error: null,
    channel: null,
    attempts: 1,
    created_at: 1_800_000_000,
    updated_at: 1_800_000_000,
    job_id: "job-1",
    next_attempt_at: 1_800_000_300,
    last_note: null,
    last_note_error: null,
    ...over,
  });

  it("isDeferredRoutineTicket needs both a job and a next attempt", () => {
    expect(isDeferredRoutineTicket(ticket({}))).toBe(true);
    expect(isDeferredRoutineTicket(ticket({ job_id: null }))).toBe(false);
    expect(isDeferredRoutineTicket(ticket({ next_attempt_at: null }))).toBe(false);
  });

  it("reason keys map the pump's defer notes; anything else is a retry", () => {
    expect(deferredTicketReasonKey(ticket({ last_note: "deferred_accept_mode_off" }))).toBe(
      "botPanel.routine.deferredReasonAcceptOff",
    );
    expect(deferredTicketReasonKey(ticket({ last_note: "deferred_routine_inactive" }))).toBe(
      "botPanel.routine.deferredReasonInactive",
    );
    expect(deferredTicketReasonKey(ticket({ last_note: "attempt_failed" }))).toBe(
      "botPanel.routine.deferredReasonRetry",
    );
    expect(deferredTicketReasonKey(ticket({}))).toBe("botPanel.routine.deferredReasonRetry");
  });
});

describe("Q3 UI helpers — park kinds and DM statuses", () => {
  it("parkKindKey covers the four core kinds; unknown degrades to question", () => {
    expect(parkKindKey("payment")).toBe("botPanel.parks.kindPayment");
    expect(parkKindKey("challenge")).toBe("botPanel.parks.kindChallenge");
    expect(parkKindKey("plan")).toBe("botPanel.parks.kindPlan");
    expect(parkKindKey("question")).toBe("botPanel.parks.kindQuestion");
    expect(parkKindKey("something_new")).toBe("botPanel.parks.kindQuestion");
  });

  it("dmStatusKey covers the DmStatus set; unknown returns null", () => {
    expect(dmStatusKey("pending")).toBe("botPanel.coldDms.statusPending");
    expect(dmStatusKey("replied")).toBe("botPanel.coldDms.statusReplied");
    expect(dmStatusKey("timeout")).toBe("botPanel.coldDms.statusTimeout");
    expect(dmStatusKey("failed")).toBe("botPanel.coldDms.statusFailed");
    expect(dmStatusKey("blocked")).toBe("botPanel.coldDms.statusBlocked");
    expect(dmStatusKey("archived")).toBeNull();
  });
});
