/**
 * @-app picker logic for the DM composer — pure helpers, unit-tested
 * in appMention.test.ts.
 *
 * Typing `@` in a chat with a bot offers the CONNECTED apps; picking
 * one sets the turn's app focus (sent as `app_hint`), which the core
 * turns into a steering note for that turn. The visible chip above
 * the composer is the source of truth for the focus.
 */

export interface AppChoice {
  /** Connector id (what `app_hint` carries). */
  id: string;
  /** Display label (localized when the app has one). */
  label: string;
}

/**
 * Filter app choices by the typed query: trimmed, case-insensitive
 * substring on the label or the connector id. An empty query returns
 * the list itself.
 */
export function filterAppChoices(choices: AppChoice[], query: string): AppChoice[] {
  const q = query.trim().toLowerCase();
  if (!q) return choices;
  return choices.filter(
    (c) => c.label.toLowerCase().includes(q) || c.id.toLowerCase().includes(q),
  );
}
