/**
 * Slash commands for the composer (`/help`, `/new`, `/clear`, ...).
 *
 * Commands are intercepted in the chat views before the text reaches the
 * LLM. All five commands listed here are real and implemented: `help`,
 * `new` and `clear` work fully client-side in both the single-bot chat
 * and the group chat, while `compact` and `resume` operate on a persisted
 * single-bot session (via the existing session APIs) and therefore only
 * work in the single-bot chat — the group chat has no such session to
 * compact or resume, so it must not advertise them.
 *
 * `SLASH_COMMANDS` is the full catalogue. Views rendering `/help` or an
 * autocomplete menu for a specific surface should use
 * `commandsForContext(ctx)` instead, so each surface only lists the
 * commands it can actually execute.
 */

/** Composer surface a slash command can run in. */
export type SlashCommandContext = "chat" | "group";

export interface SlashCommandDef {
  name: string;
  /** i18n key for the short description shown in /help. */
  descKey: string;
  /** i18n key for usage hint. */
  usageKey: string;
  /** Surfaces this command can actually be executed in. */
  contexts: Array<SlashCommandContext>;
}

export const SLASH_COMMANDS: SlashCommandDef[] = [
  {
    name: "help",
    descKey: "slash.helpDesc",
    usageKey: "slash.helpUsage",
    contexts: ["chat", "group"],
  },
  {
    name: "new",
    descKey: "slash.newDesc",
    usageKey: "slash.newUsage",
    contexts: ["chat", "group"],
  },
  {
    name: "clear",
    descKey: "slash.clearDesc",
    usageKey: "slash.clearUsage",
    contexts: ["chat", "group"],
  },
  {
    name: "compact",
    descKey: "slash.compactDesc",
    usageKey: "slash.compactUsage",
    contexts: ["chat"],
  },
  {
    name: "resume",
    descKey: "slash.resumeDesc",
    usageKey: "slash.resumeUsage",
    contexts: ["chat"],
  },
];

/**
 * Commands available in one composer surface, in catalogue order.
 * Returns a fresh array on every call; the entries are the shared
 * `SLASH_COMMANDS` definitions.
 */
export function commandsForContext(
  ctx: SlashCommandContext,
): SlashCommandDef[] {
  return SLASH_COMMANDS.filter((cmd) => cmd.contexts.includes(ctx));
}

/** Commands the single-bot chat composer can execute (all five). */
export const CHAT_SLASH_COMMANDS: SlashCommandDef[] =
  commandsForContext("chat");

/** Commands the group composer can execute (`help`, `new`, `clear`). */
export const GROUP_SLASH_COMMANDS: SlashCommandDef[] =
  commandsForContext("group");

/**
 * The slash-command name currently being typed, for autocomplete.
 *
 * Only the text before `caret` is considered. A result is returned only
 * while the user is still typing the command name: the first
 * non-whitespace character before the caret must be `/` and no
 * whitespace may follow it yet (once a space appears the user is typing
 * arguments, not a command name). Returns `null` otherwise — including
 * for empty input, a caret before the `/`, or a `/` that is not at the
 * (trimmed) start of the input.
 *
 * `start` is the index of the `/` in `value`, so a caller can replace
 * `value.slice(start, caret)` when applying a completion. `query` is
 * the text after `/` up to the caret, preserved exactly as typed (not
 * lowercased, not trimmed) — case-insensitive matching is the job of
 * `filterSlashCommands`.
 */
export function getSlashQuery(
  value: string,
  caret: number,
): { query: string; start: number } | null {
  const clampedCaret = Math.max(0, Math.min(caret, value.length));
  const beforeCaret = value.slice(0, clampedCaret);
  const trimmed = beforeCaret.trimStart();
  if (!trimmed.startsWith("/")) return null;
  const query = trimmed.slice(1);
  if (/\s/.test(query)) return null;
  return { query, start: beforeCaret.length - trimmed.length };
}

/**
 * Commands in `ctx` whose name starts with `query`, matched
 * case-insensitively. `query` is the bare command-name fragment as
 * returned by `getSlashQuery` (no leading `/`); an empty query returns
 * every command available in `ctx`.
 */
export function filterSlashCommands(
  query: string,
  ctx: SlashCommandContext,
): SlashCommandDef[] {
  const prefix = query.toLowerCase();
  return commandsForContext(ctx).filter((cmd) =>
    cmd.name.startsWith(prefix),
  );
}

/** Parse `/name args...` — returns null when the input is not a command. */
export function parseSlashCommand(
  input: string,
): { name: string; args: string } | null {
  const trimmed = input.trim();
  if (!trimmed.startsWith("/")) return null;
  const space = trimmed.indexOf(" ");
  if (space === -1) return { name: trimmed.slice(1).toLowerCase(), args: "" };
  return {
    name: trimmed.slice(1, space).toLowerCase(),
    args: trimmed.slice(space + 1).trim(),
  };
}

/** True when the input looks like a slash command (for autocomplete hints). */
export function isSlashInput(input: string): boolean {
  return input.trimStart().startsWith("/");
}
