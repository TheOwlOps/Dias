/**
 * BotPanel Library — results-store helpers (Wave 3).
 *
 * The Library tab is the bot's results archive: pages it made
 * (GET /api/pages), knowledge documents (GET /api/knowledge) and
 * the bot's own memory facts (GET /api/bots/{id}/memory), merged
 * into one newest-first list grouped by local calendar day into
 * Today / This week / Older. Everything here is pure so the
 * grouping and merge math is unit-testable without a DOM.
 *
 * All three sources timestamp in epoch SECONDS.
 */

export type LibraryResultKind = "page" | "knowledge" | "memory";

export interface LibraryResult {
  kind: LibraryResultKind;
  /** Slug for pages, document id for knowledge, fact id for memory. */
  id: string;
  title: string;
  /** Secondary line: knowledge source path; memory repeats its text
   *  (the title IS the fact, clamped in the UI until expanded). */
  excerpt?: string;
  /** Epoch seconds. */
  timestamp: number;
}

export type LibraryGroupId = "today" | "week" | "older";

export interface LibraryGroup {
  id: LibraryGroupId;
  items: LibraryResult[];
}

/** Raw shapes, exactly as the core endpoints return them. */
export interface PageResultRaw {
  title: string;
  slug: string;
  created_at: number;
  bytes?: number;
}

export interface KnowledgeResultRaw {
  id: number | string;
  title?: string;
  source?: string;
  chunks?: number;
  added_at: number;
}

export interface MemoryResultRaw {
  id: string;
  text: string;
  created_at: number;
}

function asEpochSecs(v: unknown): number {
  return typeof v === "number" && Number.isFinite(v) ? v : 0;
}

/** Merge the three endpoint payloads into one sorted result list. */
export function mergeLibraryResults(
  pages: PageResultRaw[],
  knowledge: KnowledgeResultRaw[],
  memory: MemoryResultRaw[],
): LibraryResult[] {
  const out: LibraryResult[] = [];
  for (const p of pages ?? []) {
    if (!p?.slug) continue;
    out.push({
      kind: "page",
      id: p.slug,
      title: p.title?.trim() || p.slug,
      timestamp: asEpochSecs(p.created_at),
    });
  }
  for (const d of knowledge ?? []) {
    if (d?.id === undefined || d?.id === null) continue;
    const title = d.title?.trim() || d.source?.trim() || "";
    if (!title) continue;
    out.push({
      kind: "knowledge",
      id: String(d.id),
      title,
      excerpt: d.source?.trim() && d.source.trim() !== title ? d.source.trim() : undefined,
      timestamp: asEpochSecs(d.added_at),
    });
  }
  for (const f of memory ?? []) {
    if (!f?.id || !f?.text?.trim()) continue;
    out.push({
      kind: "memory",
      id: f.id,
      title: f.text.trim(),
      timestamp: asEpochSecs(f.created_at),
    });
  }
  out.sort((a, b) => b.timestamp - a.timestamp);
  return out;
}

const DAY_MS = 86_400_000;

/** Local start-of-day (ms) for the day containing `ms`. */
function startOfDay(ms: number): number {
  const d = new Date(ms);
  d.setHours(0, 0, 0, 0);
  return d.getTime();
}

/**
 * Group results by local calendar: Today (same local day as now),
 * This week (the six local days before today), Older (everything
 * else, including undated items). Input order is preserved within
 * each group; empty groups are omitted.
 */
export function groupResults(
  items: LibraryResult[],
  nowMs: number = Date.now(),
): LibraryGroup[] {
  const todayStart = startOfDay(nowMs);
  const weekStart = todayStart - 6 * DAY_MS;
  const groups: Record<LibraryGroupId, LibraryResult[]> = {
    today: [],
    week: [],
    older: [],
  };
  for (const item of items) {
    const tsMs = asEpochSecs(item.timestamp) * 1000;
    if (tsMs >= todayStart) groups.today.push(item);
    else if (tsMs >= weekStart) groups.week.push(item);
    else groups.older.push(item);
  }
  return (["today", "week", "older"] as const)
    .filter((id) => groups[id].length > 0)
    .map((id) => ({ id, items: groups[id] }));
}

/* ------------------------------------------------------------------ */
/* BotPanel width — resizable 260–520px, persisted per user.          */
/* ------------------------------------------------------------------ */

export const PANEL_WIDTH_KEY = "boom.botPanelWidth";
export const PANEL_WIDTH_MIN = 260;
export const PANEL_WIDTH_MAX = 520;
export const PANEL_WIDTH_DEFAULT = 320;

export function clampPanelWidth(w: number): number {
  if (!Number.isFinite(w)) return PANEL_WIDTH_DEFAULT;
  return Math.min(PANEL_WIDTH_MAX, Math.max(PANEL_WIDTH_MIN, Math.round(w)));
}

interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

function defaultStorage(): StorageLike | null {
  try {
    return globalThis.localStorage ?? null;
  } catch {
    return null;
  }
}

export function loadPanelWidth(storage: StorageLike | null = defaultStorage()): number {
  try {
    const raw = storage?.getItem(PANEL_WIDTH_KEY);
    const n = raw === null || raw === undefined ? NaN : Number(raw);
    return Number.isFinite(n) && n > 0 ? clampPanelWidth(n) : PANEL_WIDTH_DEFAULT;
  } catch {
    return PANEL_WIDTH_DEFAULT;
  }
}

export function savePanelWidth(
  w: number,
  storage: StorageLike | null = defaultStorage(),
): void {
  try {
    storage?.setItem(PANEL_WIDTH_KEY, String(clampPanelWidth(w)));
  } catch {
    // Storage unavailable (private mode) — the width just won't persist.
  }
}
