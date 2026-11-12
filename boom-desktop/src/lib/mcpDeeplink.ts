/**
 * boom://mcp/install deeplinks (Cursor-style):
 *
 *   boom://mcp/install?name=<name>&config=<base64url-encoded JSON>
 *
 * The decoded JSON is either a single McpServerConfig object or a
 * `{ mcpServers: { <name>: <config>, … } }` map. This module only
 * RECOGNIZES and DECODES the link — installing always goes through the
 * backend import preview + the mandatory review modal, never directly
 * from a link.
 */

export interface McpInstallDeeplink {
  /** The `name` query param, when present and non-empty. */
  name?: string;
  /** The decoded config payload, verbatim JSON text. */
  rawPayload: string;
}

/** Decode base64url (RFC 4648 §5, padding optional) to UTF-8 text. */
function base64UrlDecode(input: string): string | null {
  if (!/^[A-Za-z0-9_-]+={0,2}$/.test(input)) return null;
  const b64 = input.replace(/-/g, '+').replace(/_/g, '/');
  const padded = b64 + '='.repeat((4 - (b64.length % 4)) % 4);
  let binary: string;
  try {
    binary = atob(padded);
  } catch {
    return null;
  }
  const bytes = Uint8Array.from(binary, (c) => c.charCodeAt(0));
  try {
    return new TextDecoder('utf-8', { fatal: true }).decode(bytes);
  } catch {
    return null;
  }
}

/**
 * Parse a candidate deeplink URL. Returns null for anything that is not
 * a well-formed boom://mcp/install link with a decodable JSON config
 * payload — wrong scheme, wrong host/path, missing or garbage payload.
 */
export function parseMcpInstallDeeplink(url: string): McpInstallDeeplink | null {
  let parsed: URL;
  try {
    parsed = new URL(url.trim());
  } catch {
    return null;
  }
  if (parsed.protocol !== 'boom:') return null;
  // Tolerate ONE trailing slash ('/install/'): the backend importer
  // accepts the same link, so dropping it here silently ignored a
  // valid deeplink (C11). Genuinely different paths still reject.
  if (parsed.hostname !== 'mcp' || !/^\/install\/?$/.test(parsed.pathname)) return null;
  const configParam = parsed.searchParams.get('config');
  if (!configParam) return null;
  const rawPayload = base64UrlDecode(configParam);
  if (rawPayload === null) return null;
  try {
    const payload: unknown = JSON.parse(rawPayload);
    if (typeof payload !== 'object' || payload === null) return null;
  } catch {
    return null;
  }
  const name = parsed.searchParams.get('name')?.trim();
  return { ...(name ? { name } : {}), rawPayload };
}
