/**
 * Slash commands for the composer (`/help`, `/new`, `/clear`, ...).
 *
 * Commands are intercepted in the chat views before the text reaches the
 * LLM. Only commands that work fully client-side (or against existing
 * backend APIs) are listed here — `/compact` and `/resume` need persisted
 * chat history (P1) and are deliberately NOT faked.
 */

export interface SlashCommandDef {
  name: string;
  /** i18n key for the short description shown in /help. */
  descKey: string;
  /** i18n key for usage hint. */
  usageKey: string;
}

export const SLASH_COMMANDS: SlashCommandDef[] = [
  { name: "help", descKey: "slash.helpDesc", usageKey: "slash.helpUsage" },
  { name: "new", descKey: "slash.newDesc", usageKey: "slash.newUsage" },
  { name: "clear", descKey: "slash.clearDesc", usageKey: "slash.clearUsage" },
  { name: "compact", descKey: "slash.compactDesc", usageKey: "slash.compactUsage" },
  { name: "resume", descKey: "slash.resumeDesc", usageKey: "slash.resumeUsage" },
];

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
