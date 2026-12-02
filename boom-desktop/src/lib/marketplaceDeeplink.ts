/**
 * boom://marketplace/<key> share links for Marketplace listings:
 *
 *   boom://marketplace/gh-ryanowlops%2Fscout
 *
 * A listing is identified by its BotTemplate.key, which may contain
 * characters that are not URL-path-safe (community keys carry a
 * "gh-<owner>/<repo>" shape), so the key is percent-encoded into a
 * single path segment. This module only BUILDS and RECOGNIZES the
 * link — opening it just focuses the listing's detail view in the
 * Marketplace; installing still goes through the normal Add /
 * community-review flow from there.
 *
 * The web build has no OS scheme dispatch, so the same focus is also
 * reachable through a location hash:
 *
 *   #/marketplace/<key>
 *
 * (the key segment is percent-encoded exactly as in the boom:// form).
 */

/** Build the share link for a Marketplace listing key. */
export function marketplaceShareLink(key: string): string {
  return `boom://marketplace/${encodeURIComponent(key)}`;
}

/** Decode one path segment into a listing key; null when the segment
 *  is malformed percent-encoding or decodes to an empty key. */
function decodeKeySegment(segment: string): string | null {
  let key: string;
  try {
    key = decodeURIComponent(segment);
  } catch {
    return null;
  }
  return key.length > 0 ? key : null;
}

/**
 * Parse a candidate deeplink URL. Returns the listing key for a
 * well-formed boom://marketplace/<key> link — exactly one path
 * segment, tolerating ONE trailing slash like the MCP parser — and
 * null for anything else (wrong scheme, wrong host, extra or missing
 * segments, undecodable or empty key).
 */
export function parseMarketplaceDeeplink(url: string): { key: string } | null {
  let parsed: URL;
  try {
    parsed = new URL(url.trim());
  } catch {
    return null;
  }
  if (parsed.protocol !== "boom:") return null;
  if (parsed.hostname !== "marketplace") return null;
  const match = /^\/([^/]+)\/?$/.exec(parsed.pathname);
  if (!match) return null;
  const key = decodeKeySegment(match[1]);
  return key === null ? null : { key };
}

/**
 * Parse a location hash of the form `#/marketplace/<key>` (the
 * web-build route to the same focused Marketplace view). Returns the
 * listing key, or null for any other hash.
 */
export function parseMarketplaceHash(hash: string): string | null {
  const match = /^#\/marketplace\/([^/]+)\/?$/.exec(hash.trim());
  if (!match) return null;
  return decodeKeySegment(match[1]);
}
