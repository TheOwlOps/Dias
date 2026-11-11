import { describe, expect, it } from "vitest";
import {
  buildCommands,
  loadFrecency,
  normalizeSearchText,
  rankCommands,
  recentCommandIds,
  recordCommandUse,
  scoreCommand,
  type CommandDef,
  type CommandContext,
  type FrecencyStorage,
} from "./commands";
import type { Bot } from "./types";

function def(partial: Partial<CommandDef> & { id: string; title: string }): CommandDef {
  return { section: "actions", run: () => {}, ...partial };
}

function memoryStorage(): FrecencyStorage & { data: Map<string, string> } {
  const data = new Map<string, string>();
  return {
    data,
    getItem: (k) => data.get(k) ?? null,
    setItem: (k, v) => void data.set(k, v),
  };
}

describe("normalizeSearchText", () => {
  it("strips Vietnamese diacritics", () => {
    expect(normalizeSearchText("Cài đặt")).toBe("cai dat");
    expect(normalizeSearchText("Nghiên cứu")).toBe("nghien cuu");
    expect(normalizeSearchText("Đổi tên")).toBe("doi ten");
  });
  it("lowercases and trims", () => {
    expect(normalizeSearchText("  New Chat ")).toBe("new chat");
  });
});

describe("scoreCommand / rankCommands", () => {
  const exact = def({ id: "a", title: "Something else", aliases: ["nghien cuu"] });
  const prefix = def({ id: "b", title: "Whatever", aliases: ["nghien cuu sau"] });
  const fuzzy = def({ id: "c", title: "Nghien cuu bot" });

  it("exact alias beats alias prefix beats fuzzy", () => {
    expect(scoreCommand(exact, "nghien cuu")).toBeGreaterThan(scoreCommand(prefix, "nghien cuu"));
    expect(scoreCommand(prefix, "nghien cuu")).toBeGreaterThan(scoreCommand(fuzzy, "nghncu"));
    const ranked = rankCommands([fuzzy, prefix, exact], "nghien cuu");
    expect(ranked.map((d) => d.id)).toEqual(["a", "b", "c"]);
  });

  it("finds a Vietnamese-titled command from its no-diacritic query", () => {
    const research = def({ id: "r", title: "Nghiên cứu", aliases: ["research"] });
    expect(scoreCommand(research, "nghien cuu")).toBe(1);
  });

  it("destructive scale 0.5 loses a vague-query tie", () => {
    const open = def({ id: "open", title: "Open bot" });
    const del = def({ id: "del", title: "Delete bot", aliases: ["open bot"], scale: 0.5, destructive: true });
    // Both substring/prefix-match vaguely; the destructive one is halved.
    expect(scoreCommand(del, "bot")).toBeLessThan(scoreCommand(open, "bot"));
    const ranked = rankCommands([del, open], "bot");
    expect(ranked[0].id).toBe("open");
  });

  it("rankCommands hides scores at or below the threshold", () => {
    const ranked = rankCommands([exact], "zzzzqqqq");
    expect(ranked).toEqual([]);
  });

  it("frecency is only a small tiebreak", () => {
    const frec = { b: { count: 100, last: 1 } };
    // Even maximal frecency (≤ +0.05) cannot lift a prefix above an exact alias.
    expect(scoreCommand(exact, "nghien cuu")).toBeGreaterThan(
      scoreCommand(prefix, "nghien cuu", frec),
    );
  });
});

describe("multi-word token matching (C7)", () => {
  it("matches when every query word matches a title/alias word, in any order", () => {
    const def1 = def({ id: "abg", title: "Alpha beta gamma" });
    expect(scoreCommand(def1, "gamma alpha")).toBeGreaterThan(0.5);
    expect(rankCommands([def1], "beta alpha").map((d) => d.id)).toEqual(["abg"]);
  });

  it("matches query words that are prefixes of alias words", () => {
    const def1 = def({ id: "rs", title: "Whatever", aliases: ["nghien cuu sau"] });
    expect(scoreCommand(def1, "nghien cuu")).toBe(0.8); // whole-query alias prefix still wins
    expect(scoreCommand(def1, "nghie cuu")).toBe(0.75); // token prefixes of one alias
    expect(scoreCommand(def1, "cuu nghien")).toBeGreaterThan(0.5); // reordered tokens
    expect(scoreCommand(def1, "nghie cuu s")).toBeGreaterThan(0.5); // prefix tokens
  });

  it("does not match when any query word matches nothing", () => {
    const def1 = def({ id: "ab", title: "Alpha beta" });
    expect(scoreCommand(def1, "alpha zzz")).toBe(0);
    expect(rankCommands([def1], "alpha zzz")).toEqual([]);
  });

  it("token matching stays below exact and whole-query alias-prefix matches", () => {
    const exact = def({ id: "e", title: "Something else", aliases: ["thi truong"] });
    const tokenOnly = def({ id: "t", title: "Thi xyz truong abc" });
    expect(scoreCommand(exact, "thi truong")).toBe(1);
    expect(scoreCommand(tokenOnly, "thi truong")).toBeLessThan(scoreCommand(exact, "thi truong"));
    const ranked = rankCommands([tokenOnly, exact], "thi truong");
    expect(ranked[0].id).toBe("e");
  });
});

describe("Vietnamese no-diacritic palette search (C7, Hunter C probe)", () => {
  const T: Record<string, string> = {
    "command.newChat": "New chat",
    "command.createGroup": "Create group",
    "command.toggleSidebar": "Toggle sidebar",
    "command.openMarketplace": "Open marketplace",
    "command.switchModel": "Switch model…",
    "command.setEffort": "Set effort…",
    "settings.sections.plugins": "Plugins",
    "settings.sections.providers": "Providers",
    "settings.sections.connections": "Connections",
    "settings.sections.appearance": "Appearance",
    "settings.sections.notifications": "Notifications",
    "settings.sections.about": "About",
    "settings.sections.usage": "Usage",
    "settings.sections.browserLogins": "Browser logins",
  };
  const ctx: CommandContext = {
    t: (k, p) =>
      k === "command.switchToBot" || k === "command.openGroup"
        ? `${k}:${String(p?.name)}`
        : (T[k] ?? k),
    bots: [],
    groups: [],
    sessions: [],
    onNewChat: () => {},
    onCreateGroup: () => {},
    onToggleSidebar: () => {},
    onOpenMarketplace: () => {},
    onOpenConnections: () => {},
    onSwitchBot: () => {},
    onOpenGroup: () => {},
    onOpenSession: () => {},
    onOpenSettingsSection: () => {},
    onOpenBotSettings: () => {},
  };
  const defs = buildCommands(ctx);

  it("'thi truong' surfaces the marketplace command", () => {
    expect(rankCommands(defs, "thi truong").map((d) => d.id)).toContain("open-marketplace");
  });

  it("'truong thi' (reordered words) also surfaces the marketplace command", () => {
    expect(rankCommands(defs, "truong thi").map((d) => d.id)).toContain("open-marketplace");
  });

  it("'cai dat' surfaces settings commands (control)", () => {
    expect(rankCommands(defs, "cai dat").some((d) => d.id.startsWith("settings-"))).toBe(true);
  });

  it("'nhom' surfaces create-group (control)", () => {
    expect(rankCommands(defs, "nhom").map((d) => d.id)).toContain("create-group");
  });
});

describe("frecency", () => {
  it("records use and returns recent ids that still exist", () => {
    const storage = memoryStorage();
    recordCommandUse("a", storage, 1000);
    recordCommandUse("a", storage, 2000);
    recordCommandUse("b", storage, 3000);
    recordCommandUse("ghost", storage, 4000);
    const frec = loadFrecency(storage);
    expect(frec["a"]).toEqual({ count: 2, last: 2000 });
    const defs = [def({ id: "a", title: "A" }), def({ id: "b", title: "B" })];
    expect(recentCommandIds(frec, defs, 5)).toEqual(["a", "b"]);
    expect(recentCommandIds(frec, defs, 1)).toEqual(["a"]);
  });

  it("no-ops safely without storage", () => {
    expect(loadFrecency(null)).toEqual({});
    expect(recordCommandUse("x", null, 1)).toEqual({ x: { count: 1, last: 1 } });
  });
});

describe("buildCommands", () => {
  it("builds dynamic bot/group/session/settings entries from a fixture ctx", () => {
    const calls: string[] = [];
    const bot: Bot = {
      id: "bot-1",
      name: "Nghiên cứu",
      description: "",
      system_prompt: "",
      avatar_emoji: "🦉",
      allowed_tools: [],
      denied_tools: [],
      channel_bindings: [],
      model: "gpt-x",
      is_active: true,
    };
    const ctx: CommandContext = {
      t: (key, params) => {
        if (key === "command.switchToBot") return `Switch to ${String(params?.name)}`;
        if (key === "command.openGroup") return `Open group ${String(params?.name)}`;
        if (key === "command.memberCount") return `${String(params?.count)} members`;
        return key;
      },
      bots: [bot],
      groups: [{ id: "g1", name: "Team", bot_ids: ["bot-1", "bot-2"] }],
      sessions: [
        { id: "s1", title: "Hello", updated_at: "2026-10-27T00:00:00Z", message_count: 2 },
      ],
      onNewChat: () => calls.push("new"),
      onCreateGroup: () => calls.push("group"),
      onToggleSidebar: () => calls.push("sidebar"),
      onOpenMarketplace: () => calls.push("market"),
      onOpenConnections: () => {},
      onSwitchBot: (id) => calls.push(`bot:${id}`),
      onOpenGroup: (id) => calls.push(`group:${id}`),
      onOpenSession: (id) => calls.push(`session:${id}`),
      onOpenSettingsSection: (s) => calls.push(`settings:${s}`),
      onOpenBotSettings: (id) => calls.push(`botsettings:${id}`),
    };
    const defs = buildCommands(ctx);
    const botDef = defs.find((d) => d.id === "switch-bot-bot-1");
    expect(botDef?.title).toBe("Switch to Nghiên cứu");
    expect(botDef?.meta).toBe("gpt-x");
    expect(botDef?.panel?.map((p) => p.id)).toEqual(["open-chat", "bot-settings"]);
    botDef?.panel?.[1].run();
    expect(calls).toContain("botsettings:bot-1");

    const groupDef = defs.find((d) => d.id === "open-group-g1");
    expect(groupDef?.meta).toBe("2 members");
    groupDef?.run();
    expect(calls).toContain("group:g1");

    const sessionDef = defs.find((d) => d.id === "open-session-s1");
    expect(sessionDef?.section).toBe("chats");
    expect(sessionDef?.title).toBe("Hello");
    expect(sessionDef?.meta).toBeTruthy();

    // One settings item per section listed in the spec.
    for (const s of ["plugins", "providers", "appearance", "notifications", "about", "usage", "browserLogins"]) {
      expect(defs.some((d) => d.id === `settings-${s}`)).toBe(true);
    }
    // Page commands carry a page and no real run.
    expect(defs.find((d) => d.id === "switch-model")?.page).toBe("models");
    expect(defs.find((d) => d.id === "set-effort")?.page).toBe("effort");
    // No theme commands without a theme setter in ctx.
    expect(defs.some((d) => d.id.startsWith("theme-"))).toBe(false);
    // Vietnamese no-diacritic search finds the research bot by exact title.
    expect(rankCommands(defs, "nghien cuu")[0]?.id).toBe("switch-bot-bot-1");
  });

  it("adds theme commands when ctx provides a theme setter", () => {
    const base: CommandContext = {
      t: (k) => k,
      bots: [],
      groups: [],
      sessions: [],
      onNewChat: () => {},
      onCreateGroup: () => {},
      onToggleSidebar: () => {},
      onOpenMarketplace: () => {},
    onOpenConnections: () => {},
      onSwitchBot: () => {},
      onOpenGroup: () => {},
      onOpenSession: () => {},
      onOpenSettingsSection: () => {},
      onOpenBotSettings: () => {},
      onSetTheme: () => {},
    };
    const defs = buildCommands(base);
    expect(defs.some((d) => d.id === "theme-dark")).toBe(true);
    expect(defs.some((d) => d.id === "theme-light")).toBe(true);
  });

  it("opens the Connections dialog via the dedicated command", () => {
    const opened: string[] = [];
    const connOpened: Array<unknown> = [];
    const ctx: CommandContext = {
      t: (k) => k,
      bots: [],
      groups: [],
      sessions: [],
      onNewChat: () => {},
      onCreateGroup: () => {},
      onToggleSidebar: () => {},
      onOpenMarketplace: () => {
        opened.push("marketplace");
      },
      onOpenConnections: (focus) => connOpened.push(focus),
      onSwitchBot: () => {},
      onOpenGroup: () => {},
      onOpenSession: () => {},
      onOpenSettingsSection: () => {},
      onOpenBotSettings: () => {},
    };
    const defs = buildCommands(ctx);
    const conn = defs.find((d) => d.id === "open-connections");
    expect(conn).toBeTruthy();
    expect(conn?.title).toBe("settings.sections.connections");
    expect(conn?.section).toBe("actions");
    conn?.run();
    expect(connOpened).toEqual([undefined]);
    // The plain marketplace command still opens the Marketplace and
    // does NOT route through the Connections dialog.
    defs.find((d) => d.id === "open-marketplace")?.run();
    expect(opened).toEqual(["marketplace"]);
    expect(connOpened).toEqual([undefined]);
    // No combos marketplace command exists — Combos stayed in Settings.
    expect(defs.some((d) => d.id.includes("combo"))).toBe(false);
    // Settings defs for the Plugins page are untouched.
    expect(defs.some((d) => d.id === "settings-plugins")).toBe(true);
    expect(defs.some((d) => d.id === "settings-providers")).toBe(true);
  });

  it("opens the Connections dialog MCP section via the dedicated command", () => {
    const opened: Array<unknown> = [];
    const ctx: CommandContext = {
      t: (k) => k,
      bots: [],
      groups: [],
      sessions: [],
      onNewChat: () => {},
      onCreateGroup: () => {},
      onToggleSidebar: () => {},
      onOpenMarketplace: () => {},
      onOpenConnections: (focus) => opened.push(focus),
      onSwitchBot: () => {},
      onOpenGroup: () => {},
      onOpenSession: () => {},
      onOpenSettingsSection: () => {},
      onOpenBotSettings: () => {},
    };
    const defs = buildCommands(ctx);
    const mcp = defs.find((d) => d.id === "open-connections-mcp");
    expect(mcp).toBeTruthy();
    expect(mcp?.title).toBe("mcp.title");
    expect(mcp?.section).toBe("actions");
    mcp?.run();
    expect(opened).toEqual(["mcp"]);
  });
});
