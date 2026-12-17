/**
 * catalogMatch — link/domain matching for catalog search boxes.
 *
 * Catalog entries (bot listings, MCP servers) may declare
 * `domains`: the hosts that suggest the entry when a user pastes
 * a link. These helpers are the one implementation of that rule
 * for every search surface:
 *
 *   - `hostFromLinkLikeQuery` pulls a hostname out of a search
 *     string when the string looks like a link (a URL, or a bare
 *     host with an optional path). Plain words return null — a
 *     normal text search must not be reinterpreted as a link.
 *   - `domainCoversHost` decides whether one declared domain
 *     covers a pasted host: equal, or either is a subdomain of
 *     the other (a listing for `example.com` covers a paste of
 *     `app.example.com`, and a listing for `app.example.com`
 *     covers a paste of the bare `example.com` link a user is
 *     more likely to have copied).
 */

const BARE_HOST_RE =
  /^(?:[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.)+[a-z]{2,}(?::\d+)?(?:[/?#]\S*)?$/i;

export function hostFromLinkLikeQuery(query: string): string | null {
  const q = query.trim().toLowerCase();
  if (!q || /\s/.test(q)) return null;
  let host: string | null = null;
  if (q.includes("://")) {
    try {
      host = new URL(q).hostname;
    } catch {
      return null;
    }
  } else if (BARE_HOST_RE.test(q)) {
    host = q.split(/[/?#:]/)[0];
  }
  if (!host) return null;
  return host.startsWith("www.") ? host.slice(4) : host;
}

export function domainCoversHost(domain: string, host: string): boolean {
  const d = domain.trim().toLowerCase();
  if (!d || !host) return false;
  return host === d || host.endsWith(`.${d}`) || d.endsWith(`.${host}`);
}

/** True when any of the entry's declared domains covers `host`. */
export function domainsSuggest(domains: readonly string[] | undefined, host: string | null): boolean {
  if (!host || !domains) return false;
  return domains.some((d) => domainCoversHost(d, host));
}
