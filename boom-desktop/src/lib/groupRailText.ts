/**
 * groupRailText — humanize text shown in the group inspector's LIVE
 * COORDINATION rail (live rows + activity feed).
 *
 * Why this layer: the rail re-renders streamed narration and past
 * message bodies as *status* text. Bots narrate their tool work in
 * developer terms, so raw OS filesystem paths and raw bot ids
 * (`bot_1792651298_17273_362266365`) leaked into a consumer surface
 * (UI audit 2026-11-04 §3, screenshot-proven). The rail is a summary
 * surface, so the honest fix is at the rail's rendering layer:
 *
 *   - an absolute OS path that points at (or through) a bot machine
 *     workspace becomes the caller's localized workspace label
 *     ("the bot's workspace");
 *   - any other absolute OS path (≥3 segments) collapses to its
 *     basename — the informative part — e.g. `report.pdf`;
 *   - a raw `bot_<digits>…` id becomes the bot's display name when
 *     the caller knows it, else the caller's generic bot label.
 *
 * Short virtual paths like the shared `/workspace/<file>` (2
 * segments, a product-level concept from the shared-file tools) are
 * NOT OS paths and pass through untouched. Message bodies themselves
 * are never altered — this only shapes the rail's summary lines; a
 * path a bot wrote inside its actual reply stays the reply's own
 * text (model-generated content, out of this sweep's scope).
 */

export interface RailTextLabels {
  /** Localized stand-in for a bot machine-workspace path. */
  workspace: string;
  /** Localized generic word for a bot whose name is unknown. */
  bot: string;
  /** bot id -> display name, for ids mentioned inside the text. */
  botNames?: ReadonlyMap<string, string>;
}

const BOT_ID_RE = /\bbot_\d[\w-]*/g;
/** Absolute unix path with at least 3 segments. */
const UNIX_PATH_RE = /(?:\/[\p{L}\p{N}._~+@-]+){3,}\/?/gu;
/** Absolute windows path (drive letter + at least 2 segments). */
const WIN_PATH_RE = /[A-Za-z]:\\(?:[^\s\\:*?"<>|]+\\)*[^\s\\:*?"<>|]+/g;
/** Segments that mark a path as a bot machine/workspace location. */
const WORKSPACE_SEGMENTS = new Set(["machine", "workspace", "bots"]);

function humanizeUnixPath(path: string, labels: RailTextLabels): string {
  const segments = path.split("/").filter(Boolean);
  if (segments.some((s) => WORKSPACE_SEGMENTS.has(s))) return labels.workspace;
  const base = segments[segments.length - 1];
  return base || labels.workspace;
}

function humanizeWinPath(path: string, labels: RailTextLabels): string {
  const segments = path.split("\\").filter(Boolean);
  if (segments.some((s) => WORKSPACE_SEGMENTS.has(s.toLowerCase()))) return labels.workspace;
  return segments[segments.length - 1] || labels.workspace;
}

/** Humanize one rail summary line (see the module doc comment). */
export function humanizeRailText(text: string, labels: RailTextLabels): string {
  return text
    .replace(WIN_PATH_RE, (p) => humanizeWinPath(p, labels))
    .replace(UNIX_PATH_RE, (p) => humanizeUnixPath(p, labels))
    .replace(BOT_ID_RE, (id) => labels.botNames?.get(id) ?? labels.bot);
}
