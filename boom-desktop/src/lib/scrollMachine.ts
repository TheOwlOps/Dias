/**
 * Pure scroll-state logic for the chat views (Phase 2 — P2.1/P2.12).
 *
 * The pinned/detached machine itself lives in `useChatScroll`; every
 * decision that can be made without the DOM is made here so it is
 * testable in isolation (same pattern as lib/planState.ts):
 *
 * - `pinned` is DERIVED from geometry: distance-to-bottom ≤ 120px.
 *   Programmatic scrolls never *force* the state — they move the
 *   viewport, and the state follows the geometry, except for the two
 *   sanctioned transitions (send, jump-to-latest) which pin by intent.
 * - The unread badge counts NEW MESSAGE IDS appended while detached —
 *   never segment growth of the streaming bubble (same id).
 * - Conversation restore (P2.12) is by IDENTITY: the anchor is a
 *   message id plus its pixel offset from the viewport top, never a
 *   list index and never a raw scrollTop.
 */

/** Distance-to-bottom at or below which the view counts as pinned. */
export const PIN_THRESHOLD_PX = 120;

/** The unread badge never shows a number above this — it shows "99+". */
export const BADGE_CAP = 99;

export interface ScrollGeom {
  scrollHeight: number;
  scrollTop: number;
  clientHeight: number;
}

export function distanceFromBottom(g: ScrollGeom): number {
  return g.scrollHeight - g.scrollTop - g.clientHeight;
}

export function isPinnedDistance(distance: number): boolean {
  return distance <= PIN_THRESHOLD_PX;
}

/** Badge text for an unread count: the count itself, capped at "99+". */
export function badgeLabel(count: number): string {
  return count > BADGE_CAP ? `${BADGE_CAP}+` : String(count);
}

/**
 * Ids present in `next` but not in `prev`, order preserved — the
 * messages that ARRIVED between two renders. A streaming bubble whose
 * text grows keeps its id, so it contributes nothing here.
 */
export function addedIds(
  prev: readonly string[],
  next: readonly string[],
): string[] {
  const seen = new Set(prev);
  return next.filter((id) => !seen.has(id));
}

/* ------------------------------------------------------------------ */
/* Restore-by-identity (P2.12)                                         */
/* ------------------------------------------------------------------ */

export interface ScrollSnapshot {
  /** Message id anchoring the viewport; null when pinned at bottom. */
  anchorId: string | null;
  /** The anchor row's top relative to the list viewport's top (px) at
   * capture time. May be negative (row partly above the viewport). */
  offsetPx: number;
  pinned: boolean;
}

/** A message row's viewport-relative geometry at capture time. */
export interface AnchorRow {
  id: string;
  top: number;
  bottom: number;
}

/**
 * Capture the anchor: the first row whose bottom edge is still below
 * the viewport top — i.e. the first at-least-partly visible message.
 * Returns its id and its top offset from the viewport top.
 */
export function captureAnchor(
  rows: readonly AnchorRow[],
): { anchorId: string; offsetPx: number } | null {
  for (const r of rows) {
    if (r.bottom > 0) return { anchorId: r.id, offsetPx: r.top };
  }
  return null;
}

/**
 * The scrollTop delta that puts the anchor row back at its captured
 * offset: measured AFTER the restore render as
 * `anchorDelta(rowTopNow, snapshot.offsetPx)` and applied as
 * `scrollTop += delta`.
 */
export function anchorDelta(currentTop: number, offsetPx: number): number {
  return currentTop - offsetPx;
}
