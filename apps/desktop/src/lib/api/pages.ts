import { isRecord, reqString, getJson, sendJson, API_BASE } from "./http";

/* ------------------------------------------------------------------ */
/* Interactive report pages (bot-created HTML artifacts)               */
/* ------------------------------------------------------------------ */
export interface ReportPage {
  title: string;
  slug: string;
  created_at: number;
  bytes: number;
}

function parseReportPage(v: unknown): ReportPage {
  if (!isRecord(v)) throw new Error('malformed response: page must be an object');
  return {
    title: reqString(v.title, 'page.title'),
    slug: reqString(v.slug, 'page.slug'),
    created_at: typeof v.created_at === 'number' ? v.created_at : 0,
    bytes: typeof v.bytes === 'number' ? v.bytes : 0,
  };
}

function parseReportPages(v: unknown): ReportPage[] {
  if (!isRecord(v)) throw new Error('malformed response: /api/pages');
  if (!Array.isArray(v.pages)) throw new Error('malformed response: /api/pages pages must be an array');
  return v.pages.map(parseReportPage);
}

/** List all bot-created report pages, newest first. */
export function listPages(): Promise<ReportPage[]> {
  return getJson('/api/pages', parseReportPages);
}

/** Delete a report page by slug. */
export function deletePage(slug: string): Promise<void> {
  return sendJson('DELETE', `/api/pages/${encodeURIComponent(slug)}`, () => undefined);
}

/**
 * Direct URL to view a page (also used by the PageViewer iframe).
 * An iframe cannot set headers, so when `token` is given it rides
 * as the scoped `?token=` parameter the core accepts on exactly
 * this GET shape (auth-tighten). Callers resolve the token via
 * getApiToken() first; without one the core honestly answers 401.
 */
export function pageUrl(slug: string, token?: string): string {
  const base = `${API_BASE}/api/pages/${encodeURIComponent(slug)}`;
  return token ? `${base}?token=${encodeURIComponent(token)}` : base;
}

/** Where the backend keeps all user data (provider keys, bots, channels). */
export function getDataDir(): Promise<string> {
  return getJson('/api/version', (v) => {
    if (!isRecord(v)) throw new Error('malformed response: /api/version');
    if (typeof v.data_dir !== 'string') throw new Error('malformed response: /api/version data_dir must be a string');
    return v.data_dir;
  });
}
