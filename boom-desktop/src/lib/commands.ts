/**
 * commands.ts — the ONE command registry for Boom (P3.1).
 *
 * Every action that the command palette, the composer "+" menu (and,
 * going forward, sidebar context menus / Settings buttons) can trigger
 * is defined here as a CommandDef. Components render defs; they never
 * fork their own action definitions.
 *
 * Pure helpers (normalizeSearchText / scoreCommand / rankCommands /
 * frecency) carry no React or DOM state and are unit-tested in
 * commands.test.ts.
 */

import {
  Bell,
  Coins,
  Cpu,
  FileUp,
  FolderUp,
  Gauge,
  Info,
  KeyRound,
  Moon,
  Palette,
  PanelLeft,
  Plug,
  Plus,
  Store,
  Sun,
  Users,
  type LucideIcon,
} from "lucide-react";
import type { SettingsSection } from "../components/SettingsModal";
import type { MarketplaceFocus, MarketplaceTab } from "../components/Marketplace";
import type { ConnectionsFocus } from "../components/ConnectionsDialog";
import type { Bot, Session } from "./types";

export type CommandSection = "actions" | "bots" | "groups" | "chats" | "settings";

export type CommandPage = "models" | "effort";

export interface CommandPanelAction {
  id: string;
  title: string;
  icon?: LucideIcon;
  danger?: boolean;
  run: () => void;
}

/** Avatar payload for bot defs, so the palette can render BotAvatar. */
export interface CommandBotAvatar {
  botId: string;
  name: string;
  emoji?: string;
  avatarVariant?: string | null;
  color?: string | null;
}

export interface CommandDef {
  id: string;
  section: CommandSection;
  title: string;
  aliases?: string[];
  icon?: LucideIcon;
  shortcut?: string;
  meta?: string;
  /** Ranking multiplier (default 1; destructive commands use 0.5). */
  scale?: number;
  destructive?: boolean;
  run: () => void;
  /** Nested palette page this command opens instead of running. */
  page?: CommandPage;
  /** Tier-2 action panel (opened with Ctrl+K on the selected item). */
  panel?: CommandPanelAction[];
  botAvatar?: CommandBotAvatar;
}

export type TranslateFn = (
  key: string,
  params?: Record<string, string | number>,
) => string;

export interface CommandGroupLike {
  id: string;
  name: string;
  bot_ids: string[];
}

export interface CommandContext {
  t: TranslateFn;
  bots: Bot[];
  groups: CommandGroupLike[];
  sessions: Session[];
  onNewChat: () => void;
  onCreateGroup: () => void;
  onToggleSidebar: () => void;
  /** Opens the Marketplace, optionally on a specific tab, with an
   *  optional sub-destination (focus) inside that tab. */
  onOpenMarketplace: (tab?: MarketplaceTab, focus?: MarketplaceFocus | null) => void;
  /** Opens the standalone Connections dialog, optionally on a
   *  specific section (the palette's Connections / MCP paths). */
  onOpenConnections: (focus?: ConnectionsFocus | null) => void;
  onSwitchBot: (botId: string) => void;
  onOpenGroup: (groupId: string) => void;
  onOpenSession: (sessionId: string) => void;
  onOpenSettingsSection: (section: SettingsSection) => void;
  /** Switch to the bot AND open its BotPanel (tier-2 "Bot settings…"). */
  onOpenBotSettings: (botId: string) => void;
  /**
   * Real theme setter, wired the same way SettingsPage does it
   * (localStorage `boom.theme` + root class/dataset). Optional: when
   * absent the theme commands are omitted.
   */
  onSetTheme?: (theme: "dark" | "light") => void;
}

/* ------------------------------------------------------------------ */
/* Search normalization + scoring                                      */
/* ------------------------------------------------------------------ */

/**
 * Lowercase, trim, strip Vietnamese diacritics: NFD, drop combining
 * marks U+0300–U+036F, and map đ/Đ (which do not decompose) to d/D.
 */
export function normalizeSearchText(s: string): string {
  return s
    .normalize("NFD")
    .replace(/[\u0300-\u036f]/g, "")
    .replace(/đ/g, "d")
    .replace(/Đ/g, "D")
    .toLowerCase()
    .trim();
}

function wordsOf(text: string): string[] {
  return text.split(/\s+/).filter(Boolean);
}

/** True when every query token is a prefix of some word in `words`. */
function tokensMatchWords(tokens: string[], words: string[]): boolean {
  return tokens.every((tok) => words.some((w) => w.startsWith(tok)));
}

/**
 * Multi-word token score (C7): a multi-word query matches when EVERY
 * word of the query matches a word of the title or of an alias —
 * order-free, prefix-tolerant — instead of only matching as one
 * whole string. Tiers keep whole-string matches ahead: all words in
 * one alias 0.75 · spread over aliases 0.72 · title/mixed words 0.65 ·
 * every word at least a substring somewhere 0.55. Returns 0 when any
 * word matches nothing.
 */
function multiWordTokenScore(q: string, title: string, aliases: string[]): number {
  const tokens = wordsOf(q);
  if (tokens.length < 2) return 0;
  const titleWords = wordsOf(title);
  const aliasWordLists = aliases.map(wordsOf);
  const aliasWords = aliasWordLists.flat();
  if (aliasWordLists.some((ws) => tokensMatchWords(tokens, ws))) return 0.75;
  if (tokensMatchWords(tokens, aliasWords)) return 0.72;
  if (
    tokensMatchWords(tokens, titleWords) ||
    tokens.every(
      (tok) =>
        aliasWords.some((w) => w.startsWith(tok)) ||
        titleWords.some((w) => w.startsWith(tok)),
    )
  ) {
    return 0.65;
  }
  if (
    tokens.every((tok) => title.includes(tok) || aliases.some((a) => a.includes(tok)))
  ) {
    return 0.55;
  }
  return 0;
}

/** 0 = exact alias, 1 = alias prefix, 2 = title prefix, 3 = other/fuzzy. */
function matchKind(def: CommandDef, q: string): number {
  const title = normalizeSearchText(def.title);
  const aliases = (def.aliases ?? []).map(normalizeSearchText);
  if (aliases.includes(q) || title === q) return 0;
  if (aliases.some((a) => a.startsWith(q))) return 1;
  if (title.startsWith(q)) return 2;
  const tokens = wordsOf(q);
  if (tokens.length > 1) {
    if (aliases.some((a) => tokensMatchWords(tokens, wordsOf(a)))) return 1;
    if (tokensMatchWords(tokens, wordsOf(title))) return 2;
  }
  return 3;
}

function subsequenceScore(query: string, target: string): number {
  let qi = 0;
  let first = -1;
  let last = -1;
  for (let i = 0; i < target.length && qi < query.length; i++) {
    if (target[i] === query[qi]) {
      if (first === -1) first = i;
      last = i;
      qi++;
    }
  }
  if (qi < query.length || first === -1) return 0;
  const span = last - first + 1;
  const density = span > 0 ? query.length / span : 0;
  return 0.35 * density;
}

export interface FrecencyEntry {
  count: number;
  last: number;
}
export type FrecencyMap = Record<string, FrecencyEntry>;

function frecencyBoost(id: string, frecency?: FrecencyMap): number {
  const entry = frecency?.[id];
  if (!entry || entry.count <= 0) return 0;
  return Math.min(0.05, entry.count * 0.01);
}

/**
 * Score one command against a query.
 * exact alias/title 1.0 · alias prefix 0.8 · title prefix 0.7 ·
 * multi-word token match 0.75/0.72/0.65/0.55 (see
 * multiWordTokenScore) · word-prefix 0.6 · substring 0.5 ·
 * subsequence fuzzy ≤0.35 (density scaled). The result is multiplied
 * by `def.scale` (destructive 0.5) and gets a small frecency tiebreak
 * boost (≤ +0.05) when a frecency map is supplied.
 */
export function scoreCommand(
  def: CommandDef,
  query: string,
  frecency?: FrecencyMap,
): number {
  const q = normalizeSearchText(query);
  if (!q) return 1;
  const title = normalizeSearchText(def.title);
  const aliases = (def.aliases ?? []).map(normalizeSearchText);
  const tokenScore = multiWordTokenScore(q, title, aliases);
  let base = 0;
  if (aliases.includes(q) || title === q) {
    base = 1.0;
  } else if (aliases.some((a) => a.startsWith(q))) {
    base = 0.8;
  } else if (title.startsWith(q)) {
    base = 0.7;
  } else if (
    [...title.split(/\s+/), ...aliases.flatMap((a) => a.split(/\s+/))].some(
      (w) => w.startsWith(q),
    )
  ) {
    base = 0.6;
  } else if (tokenScore > 0) {
    base = tokenScore;
  } else if (title.includes(q) || aliases.some((a) => a.includes(q))) {
    base = 0.5;
  } else {
    base = Math.max(
      subsequenceScore(q, title),
      ...aliases.map((a) => subsequenceScore(q, a)),
      0,
    );
  }
  if (base <= 0) return 0;
  return base * (def.scale ?? 1) + frecencyBoost(def.id, frecency);
}

export const SECTION_ORDER: Record<CommandSection, number> = {
  actions: 0,
  bots: 1,
  groups: 2,
  chats: 3,
  settings: 4,
};

/** Sections in display order — the single source for palette rendering. */
export const SECTION_SEQUENCE: CommandSection[] = (
  Object.keys(SECTION_ORDER) as CommandSection[]
).sort((a, b) => SECTION_ORDER[a] - SECTION_ORDER[b]);

/** Hide threshold: commands scoring at or below this are excluded. */
export const SCORE_HIDE_THRESHOLD = 0.0015;

/**
 * Rank commands for a query: score desc; ties broken by
 * exact-alias > alias-prefix > fuzzy, then section order, then
 * frecency. Scores ≤ 0.0015 are hidden.
 */
export function rankCommands(
  defs: CommandDef[],
  query: string,
  frecency?: FrecencyMap,
): CommandDef[] {
  const q = normalizeSearchText(query);
  if (!q) return [...defs];
  return defs
    .map((def, index) => ({
      def,
      index,
      score: scoreCommand(def, query, frecency),
      kind: matchKind(def, q),
      frec: frecency?.[def.id]?.count ?? 0,
    }))
    .filter((r) => r.score > SCORE_HIDE_THRESHOLD)
    .sort(
      (a, b) =>
        b.score - a.score ||
        a.kind - b.kind ||
        SECTION_ORDER[a.def.section] - SECTION_ORDER[b.def.section] ||
        b.frec - a.frec ||
        a.index - b.index,
    )
    .map((r) => r.def);
}

/* ------------------------------------------------------------------ */
/* Frecency (localStorage, injectable storage for tests)               */
/* ------------------------------------------------------------------ */

export const FRECENCY_KEY = "boom.palette.frecency.v1";

export interface FrecencyStorage {
  getItem: (key: string) => string | null;
  setItem: (key: string, value: string) => void;
}

/** Guarded default storage: no-ops outside a browser (node tests). */
export function defaultFrecencyStorage(): FrecencyStorage | null {
  try {
    if (typeof window === "undefined" || !window.localStorage) return null;
    return window.localStorage;
  } catch {
    return null;
  }
}

export function loadFrecency(
  storage: FrecencyStorage | null = defaultFrecencyStorage(),
): FrecencyMap {
  if (!storage) return {};
  try {
    const raw = storage.getItem(FRECENCY_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object") return {};
    const out: FrecencyMap = {};
    for (const [id, v] of Object.entries(parsed as Record<string, unknown>)) {
      if (
        v &&
        typeof v === "object" &&
        typeof (v as FrecencyEntry).count === "number" &&
        typeof (v as FrecencyEntry).last === "number"
      ) {
        out[id] = {
          count: (v as FrecencyEntry).count,
          last: (v as FrecencyEntry).last,
        };
      }
    }
    return out;
  } catch {
    return {};
  }
}

export function recordCommandUse(
  id: string,
  storage: FrecencyStorage | null = defaultFrecencyStorage(),
  now: number = Date.now(),
): FrecencyMap {
  const map = loadFrecency(storage);
  map[id] = { count: (map[id]?.count ?? 0) + 1, last: now };
  if (storage) {
    try {
      storage.setItem(FRECENCY_KEY, JSON.stringify(map));
    } catch {
      // storage full / unavailable — frecency is best-effort
    }
  }
  return map;
}

/** Ids of the most-used commands that still exist, most recent first on ties. */
export function recentCommandIds(
  frecency: FrecencyMap,
  defs: CommandDef[],
  limit = 5,
): string[] {
  const existing = new Set(defs.map((d) => d.id));
  return Object.entries(frecency)
    .filter(([id, e]) => existing.has(id) && e.count > 0)
    .sort((a, b) => b[1].count - a[1].count || b[1].last - a[1].last)
    .slice(0, limit)
    .map(([id]) => id);
}

/* ------------------------------------------------------------------ */
/* The registry                                                        */
/* ------------------------------------------------------------------ */

const SETTINGS_SECTIONS: Array<{ id: SettingsSection; icon: LucideIcon }> = [
  { id: "plugins", icon: Plug },
  { id: "providers", icon: Cpu },
  { id: "appearance", icon: Palette },
  { id: "notifications", icon: Bell },
  { id: "about", icon: Info },
  { id: "usage", icon: Coins },
  { id: "browserLogins", icon: KeyRound },
];

function sessionDateMeta(updatedAt: string | null): string | undefined {
  if (!updatedAt) return undefined;
  const d = new Date(updatedAt);
  if (Number.isNaN(d.getTime())) return updatedAt;
  return d.toLocaleDateString();
}

export function buildCommands(ctx: CommandContext): CommandDef[] {
  const { t } = ctx;
  const defs: CommandDef[] = [
    {
      id: "new-chat",
      section: "actions",
      title: t("command.newChat"),
      aliases: ["new chat", "chat moi", "tao chat", "create session", "conversation"],
      icon: Plus,
      run: ctx.onNewChat,
    },
    {
      id: "create-group",
      section: "actions",
      title: t("command.createGroup"),
      aliases: ["create group", "tao nhom", "new group", "nhom moi"],
      icon: Users,
      run: ctx.onCreateGroup,
    },
    {
      id: "toggle-sidebar",
      section: "actions",
      title: t("command.toggleSidebar"),
      aliases: ["toggle sidebar", "thanh ben", "collapse sidebar", "navigation"],
      icon: PanelLeft,
      run: ctx.onToggleSidebar,
    },
    {
      id: "open-marketplace",
      section: "actions",
      title: t("command.openMarketplace"),
      aliases: ["marketplace", "thi truong", "cho", "templates", "mau bot", "store"],
      icon: Store,
      run: ctx.onOpenMarketplace,
    },
    {
      // Connections live in the standalone ConnectionsDialog (the
      // old Settings → Plugins / Marketplace-tab homes are gone);
      // this command is its palette discovery path.
      id: "open-connections",
      section: "actions",
      title: t("settings.sections.connections"),
      aliases: ["connections", "ket noi", "channels", "kenh", "channel", "telegram", "zalo"],
      icon: Plug,
      run: () => ctx.onOpenConnections(),
    },
    {
      // MCP servers live in the ConnectionsDialog's MCP section
      // (McpSection); this command is their palette path.
      id: "open-connections-mcp",
      section: "actions",
      title: t("mcp.title"),
      aliases: ["mcp", "mcp servers", "plugins", "may chu mcp", "plugin mcp"],
      icon: Plug,
      run: () => ctx.onOpenConnections("mcp"),
    },
    {
      id: "switch-model",
      section: "actions",
      title: t("command.switchModel"),
      aliases: ["switch model", "doi model", "chuyen model", "change model", "model"],
      icon: Cpu,
      page: "models",
      run: () => {},
    },
    {
      id: "set-effort",
      section: "actions",
      title: t("command.setEffort"),
      aliases: ["set effort", "effort", "muc no luc", "reasoning", "thinking"],
      icon: Gauge,
      page: "effort",
      run: () => {},
    },
  ];

  if (ctx.onSetTheme) {
    const setTheme = ctx.onSetTheme;
    defs.push(
      {
        id: "theme-dark",
        section: "actions",
        title: t("command.themeDark"),
        aliases: ["dark theme", "giao dien toi", "theme toi", "dark mode"],
        icon: Moon,
        run: () => setTheme("dark"),
      },
      {
        id: "theme-light",
        section: "actions",
        title: t("command.themeLight"),
        aliases: ["light theme", "giao dien sang", "theme sang", "light mode"],
        icon: Sun,
        run: () => setTheme("light"),
      },
    );
  }

  for (const bot of ctx.bots) {
    const switchRun = () => ctx.onSwitchBot(bot.id);
    defs.push({
      id: `switch-bot-${bot.id}`,
      section: "bots",
      title: t("command.switchToBot", { name: bot.name }),
      aliases: [bot.name, `bot ${bot.name}`],
      meta: bot.model ?? undefined,
      botAvatar: {
        botId: bot.id,
        name: bot.name,
        emoji: bot.avatar_emoji,
        avatarVariant: bot.avatar_variant,
        color: bot.avatar_color,
      },
      run: switchRun,
      panel: [
        { id: "open-chat", title: t("command.openChat"), run: switchRun },
        {
          id: "bot-settings",
          title: t("command.botSettings"),
          run: () => ctx.onOpenBotSettings(bot.id),
        },
      ],
    });
  }

  for (const g of ctx.groups) {
    defs.push({
      id: `open-group-${g.id}`,
      section: "groups",
      title: t("command.openGroup", { name: g.name }),
      aliases: [g.name, `group ${g.name}`, `nhom ${g.name}`],
      icon: Users,
      meta: t("command.memberCount", { count: g.bot_ids.length }),
      run: () => ctx.onOpenGroup(g.id),
    });
  }

  for (const s of ctx.sessions.slice(0, 5)) {
    defs.push({
      id: `open-session-${s.id}`,
      section: "chats",
      title: s.title ?? s.id,
      aliases: s.title ? [s.title] : [],
      meta: sessionDateMeta(s.updated_at),
      run: () => ctx.onOpenSession(s.id),
    });
  }

  for (const { id, icon } of SETTINGS_SECTIONS) {
    defs.push({
      id: `settings-${id}`,
      section: "settings",
      title: t(`settings.sections.${id}`),
      aliases: [`settings ${id}`, `cai dat ${id}`],
      icon,
      run: () => ctx.onOpenSettingsSection(id),
    });
  }

  return defs;
}

/* ------------------------------------------------------------------ */
/* Composer subset — the "+" menu reads its attach / model / effort    */
/* rows from these defs instead of forking its own definitions.        */
/* ------------------------------------------------------------------ */

export interface ComposerCommandContext {
  t: TranslateFn;
  onAttachFile: () => void;
  onAttachFolder: () => void;
}

export function buildComposerCommands(
  ctx: ComposerCommandContext,
): CommandDef[] {
  return [
    {
      id: "attach-file",
      section: "actions",
      title: ctx.t("composer.addFile"),
      aliases: ["add file", "them file", "attach"],
      icon: FileUp,
      run: ctx.onAttachFile,
    },
    {
      id: "attach-folder",
      section: "actions",
      title: ctx.t("composer.addFolder"),
      aliases: ["add folder", "them thu muc", "attach folder"],
      icon: FolderUp,
      run: ctx.onAttachFolder,
    },
    {
      id: "switch-model",
      section: "actions",
      title: ctx.t("providers.model"),
      aliases: ["switch model", "doi model"],
      icon: Cpu,
      page: "models",
      run: () => {},
    },
    {
      id: "set-effort",
      section: "actions",
      title: ctx.t("composer.effortLevel"),
      aliases: ["set effort", "effort"],
      icon: Gauge,
      page: "effort",
      run: () => {},
    },
  ];
}
