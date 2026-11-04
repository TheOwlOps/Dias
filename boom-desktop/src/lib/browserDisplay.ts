/**
 * Shared display vocabulary for ONE bot's computer, used by every
 * surface that presents it (BotPanel's BotScreenCard and
 * BrowserViewPanel in side + takeover modes) so the three sizes of
 * the same component never disagree about words or URLs (Wave 6).
 *
 * Tier words are derived ONLY from the sidecar's real pool tier:
 *   cold -> "Asleep"   (nothing live; profile on disk only)
 *   warm -> "Idle"     (context alive, no page)
 *   hot  -> "Ready"    (a page is open)
 * A cold machine must NEVER read "Ready": the mapping is a pure
 * function of the tier string, and unknown tiers fall back to the
 * cold key (the safest honest word — nothing claims readiness).
 */

/** Locale key (browserView subtree) for a pool tier's word. */
export function tierLocaleKey(tier: string | null | undefined): string {
  switch (tier) {
    case "hot":
      return "browserView.tierHot";
    case "warm":
      return "browserView.tierWarm";
    case "cold":
    default:
      // Unknown/absent tier: never claim "Ready" for a machine
      // whose state was not reported as hot.
      return "browserView.tierCold";
  }
}

/**
 * "Waking up…" is shown ONLY on a real, observable transition: the
 * panel opened while the bot's status read cold (nothing live) and
 * no frame has arrived yet. Opening the view issues `view_start`,
 * whose sidecar handler launches a cold bot's Chromium context and
 * page before the first frame (server.mjs `view_start`: cold/warm
 * bots go through `ensureBotPage` + screencast attach, then the
 * restore navigation) — so that pre-first-frame window IS the bot
 * waking. Once a frame lands, or if the bot was never observed
 * cold, the word does not apply.
 */
export function isWakingUp(input: {
  /** Tier reported by the FIRST status poll that produced an entry. */
  firstObservedTier: string | null;
  /** Whether any live frame has arrived yet. */
  hasFrame: boolean;
}): boolean {
  return input.firstObservedTier === "cold" && !input.hasFrame;
}

/**
 * Readable form of a page URL for display (Wave 6, Item 4):
 * host + percent-decoded path, no scheme, query/fragment omitted.
 * A root path ("/" or empty) shows the host only. The host is kept
 * verbatim (including any "www." and port) — display honesty beats
 * prettiness. Inputs that cannot be parsed as an http(s)-style URL
 * with a host — `about:blank`, `data:` URLs, garbage strings —
 * pass through UNCHANGED: this function never throws and never
 * invents a host. Returns null when there is no URL at all, so
 * callers keep their existing "No page open" wording.
 */
export function formatReadableUrl(
  raw: string | null | undefined,
): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (trimmed === "") return null;
  let url: URL;
  try {
    url = new URL(trimmed);
  } catch {
    return trimmed;
  }
  const host = url.host;
  if (!host) return trimmed;
  let path = url.pathname || "";
  try {
    path = decodeURIComponent(path);
  } catch {
    // A malformed escape sequence: show the raw path rather than
    // throwing — the host alone already orients the reader.
  }
  if (path === "" || path === "/") return host;
  return `${host}${path}`;
}
