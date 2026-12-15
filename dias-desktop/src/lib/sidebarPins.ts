/**
 * Sidebar pin logic — pure helpers, unit-tested in sidebarPins.test.ts.
 *
 * The sidebar stays ONE list (no section headers): pinned bots simply
 * float to the top, in pin order, marked with a small pin glyph. Pins
 * are `"bot:<id>"` keys persisted server-side (kv `ui.sidebar_pins`)
 * via GET/PUT /api/sidebar/pins; the plain sidebar order keeps its
 * own key and semantics.
 */

export function pinKeyForBot(botId: string): string {
  return `bot:${botId}`;
}

export function isPinned(pins: readonly string[], key: string): boolean {
  return pins.includes(key);
}

/** Pin (appended to the pin zone) or unpin a key. Returns a new list. */
export function togglePin(pins: readonly string[], key: string): string[] {
  return pins.includes(key) ? pins.filter((p) => p !== key) : [...pins, key];
}

/**
 * Order entries for display: pinned entries first (in pin order),
 * then everything else in its incoming order. Entries whose key is
 * not in `pins` keep their relative order; pins naming entries that
 * no longer exist are ignored.
 */
export function partitionPinned<T extends { key: string }>(
  entries: readonly T[],
  pins: readonly string[],
): T[] {
  if (pins.length === 0) return [...entries];
  const byKey = new Map(entries.map((e) => [e.key, e]));
  const pinned: T[] = [];
  for (const key of pins) {
    const entry = byKey.get(key);
    if (entry) pinned.push(entry);
  }
  const pinnedKeys = new Set(pinned.map((e) => e.key));
  const rest = entries.filter((e) => !pinnedKeys.has(e.key));
  return [...pinned, ...rest];
}

/**
 * Derive the new pin list after a drag ends.
 *
 * `displayAfter` is the full visible order once the drop lands (the
 * same list that gets persisted as the sidebar order). The pin zone
 * is the first P entries of the pre-drag display, where P is the
 * number of pinned entries actually present. Rules:
 *  - dragging a group never changes pins;
 *  - an unpinned bot dropped inside the pin zone (final index < P)
 *    becomes pinned — and dropping at the very top (index 0) pins
 *    even when the zone is still empty;
 *  - a pinned bot dropped at or below the zone's end (index >= P)
 *    is unpinned;
 *  - otherwise the pin set is unchanged; the pin ORDER always
 *    follows the final display order.
 */
export function derivePinsAfterDrop(
  displayAfter: readonly string[],
  pinsBefore: readonly string[],
  draggedKey: string,
): string[] {
  const present = new Set(displayAfter);
  const pinSet = new Set(pinsBefore.filter((k) => present.has(k)));
  const zoneSize = pinSet.size;
  const idx = displayAfter.indexOf(draggedKey);
  if (idx >= 0 && draggedKey.startsWith("bot:")) {
    if (!pinSet.has(draggedKey) && (idx < zoneSize || idx === 0)) {
      pinSet.add(draggedKey);
    } else if (pinSet.has(draggedKey) && idx >= zoneSize) {
      pinSet.delete(draggedKey);
    }
  }
  return displayAfter.filter((k) => pinSet.has(k));
}
