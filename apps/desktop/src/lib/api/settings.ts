import { API_BASE, apiAuthHeaders, isRecord, optNonEmptyString, optFiniteNumber, getJson, sendJson } from "./http";

/* ------------------------------------------------------------------ */
/* Providers — single source for model / effort switching.             */
/* Used by ComposerMenu, HeaderModelPill and the command palette's     */
/* nested model/effort pages so every surface issues identical calls.  */
/* ------------------------------------------------------------------ */

/** One provider row from `GET /api/providers`. */
export interface ProviderInfo {
  id: string;
  name: string;
  models: string[];
  has_key: boolean;
  effort?: string | null;
  /** Model saved in the provider config, when the backend reports it. */
  saved_model?: string | null;
}

export interface ProvidersState {
  providers: ProviderInfo[];
  active: string | null;
}

/** GET `{API_BASE}/api/providers` → `{ providers, active }`. */
export async function getProvidersState(): Promise<ProvidersState> {
  const res = await fetch(`${API_BASE}/api/providers`, {
    headers: { ...(await apiAuthHeaders()) },
  });
  if (!res.ok) throw new Error(`GET /api/providers failed: HTTP ${res.status}`);
  const body = (await res.json()) as {
    providers?: ProviderInfo[];
    active?: string | null;
  };
  return { providers: body.providers ?? [], active: body.active ?? null };
}

/**
 * POST /api/providers/config `{ provider_id, api_key: "", model }`.
 * The empty api_key keeps the saved key (same call ComposerMenu and
 * Settings have always made). Resolves to the response's `ok`.
 */
export async function setProviderModel(
  providerId: string,
  model: string,
): Promise<boolean> {
  const res = await fetch(`${API_BASE}/api/providers/config`, {
    method: "POST",
    headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
    body: JSON.stringify({ provider_id: providerId, api_key: "", model }),
  });
  return res.ok;
}

/**
 * POST /api/providers/config `{ provider_id, effort }`.
 * Effort is stored per provider; the route keeps the saved key/model
 * when only the effort is sent.
 */
export async function setProviderEffort(
  providerId: string,
  effort: string,
): Promise<boolean> {
  const res = await fetch(`${API_BASE}/api/providers/config`, {
    method: "POST",
    headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
    body: JSON.stringify({ provider_id: providerId, effort }),
  });
  return res.ok;
}

export async function getSidebarOrder(): Promise<string[]> {
  const res = await fetch(`${API_BASE}/api/sidebar/order`, {
    headers: { ...(await apiAuthHeaders()) },
  });
  if (!res.ok) return [];
  const body = (await res.json()) as { order?: string[] };
  return Array.isArray(body.order) ? body.order : [];
}

export async function setSidebarOrder(order: string[]): Promise<void> {
  await fetch(`${API_BASE}/api/sidebar/order`, {
    method: "PUT",
    headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
    body: JSON.stringify({ order }),
  });
}

export async function getSidebarPins(): Promise<string[]> {
  const res = await fetch(`${API_BASE}/api/sidebar/pins`, {
    headers: { ...(await apiAuthHeaders()) },
  });
  if (!res.ok) return [];
  const body = (await res.json()) as { pins?: string[] };
  return Array.isArray(body.pins) ? body.pins : [];
}

export async function setSidebarPins(pins: string[]): Promise<void> {
  await fetch(`${API_BASE}/api/sidebar/pins`, {
    method: "PUT",
    headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
    body: JSON.stringify({ pins }),
  });
}

/**
 * Save a connector credential via POST /api/connectors/{id}/token.
 * `access_token` is the manual-entry path (API-key connectors store
 * it directly); `code` runs the connector's verifying exchange step.
 * Throws an Error carrying the server's message on failure. The
 * credential itself is never logged or included in errors.
 */
export async function saveConnectorToken(
  id: string,
  payload: { access_token?: string; code?: string },
): Promise<void> {
  const res = await fetch(`${API_BASE}/api/connectors/${encodeURIComponent(id)}/token`, {
    method: "POST",
    headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
    body: JSON.stringify(payload),
  });
  if (!res.ok) {
    let message = `HTTP ${res.status}`;
    try {
      const body = (await res.json()) as { error?: string; message?: string };
      if (body.error) message = body.error;
      else if (body.message) message = body.message;
    } catch {
      // Keep the status-based message.
    }
    throw new Error(message);
  }
}

/* ------------------------------------------------------------------ */
/* Automatic user location (core contract:                          */
/* GET|PUT|DELETE /api/settings/user-location-auto)                  */
/* ------------------------------------------------------------------ */
export type AutoLocationSource = 'auto-os' | 'auto-browser' | 'auto-ip';

export interface AutoLocationRecord {
  label: string | null;
  lat: number | null;
  lon: number | null;
  source: AutoLocationSource | string | null;
  accuracy_m: number | null;
  accuracy_label: string | null;
  /** Unix seconds. */
  detected_at: number | null;
}

export interface UserLocationAutoState {
  enabled: boolean;
  auto: AutoLocationRecord | null;
  /** True while the core has at least one active location-triggered
   *  routine watching (geofence). Added by the core with location
   *  routines; older cores omit it, which parses as false. The App
   *  shell only polls the OS location while this is true. */
  location_watch_active: boolean;
}

export function parseUserLocationAuto(v: unknown): UserLocationAutoState {
  if (!isRecord(v)) throw new Error('malformed response: /api/settings/user-location-auto');
  // Absent `enabled` defaults to true: no stored preference = enabled,
  // matching the contract's "absent record = enabled" rule.
  const enabled = typeof v.enabled === 'boolean' ? v.enabled : true;
  // Absent / non-boolean `location_watch_active` defaults to false:
  // an older core without location routines must never make the
  // shell poll the OS location.
  const location_watch_active =
    typeof v.location_watch_active === 'boolean' ? v.location_watch_active : false;
  let auto: AutoLocationRecord | null = null;
  if (isRecord(v.auto)) {
    auto = {
      label: optNonEmptyString(v.auto.label),
      lat: optFiniteNumber(v.auto.lat),
      lon: optFiniteNumber(v.auto.lon),
      source: optNonEmptyString(v.auto.source),
      accuracy_m: optFiniteNumber(v.auto.accuracy_m),
      accuracy_label: optNonEmptyString(v.auto.accuracy_label),
      detected_at: optFiniteNumber(v.auto.detected_at),
    };
  }
  return { enabled, auto, location_watch_active };
}

/** GET /api/settings/user-location-auto — auto-detection toggle + last auto record. */
export function getUserLocationAuto(): Promise<UserLocationAutoState> {
  return getJson('/api/settings/user-location-auto', parseUserLocationAuto);
}

/** PUT /api/settings/user-location-auto — report an OS-detected fix; core reverse-geocodes + stamps it. */
export function reportAutoLocation(report: {
  lat: number;
  lon: number;
  accuracy_m?: number | null;
}): Promise<UserLocationAutoState> {
  return sendJson('PUT', '/api/settings/user-location-auto', parseUserLocationAuto, {
    report: {
      source: 'auto-os',
      lat: report.lat,
      lon: report.lon,
      ...(typeof report.accuracy_m === 'number' && Number.isFinite(report.accuracy_m)
        ? { accuracy_m: report.accuracy_m }
        : {}),
    },
  });
}

export interface OsLocation {
  lat: number;
  lon: number;
  accuracy_m: number | null;
}

/**
 * Invoke the Tauri `get_os_location` command (Windows OS geolocation).
 * Follows getApiToken's lazy-import pattern. Returns null outside
 * Tauri, on `ok:false` (denied / unsupported / error), and on any
 * malformed reply — callers treat null as "no OS fix this time".
 */
export async function getOsLocation(): Promise<OsLocation | null> {
  try {
    const { invoke } = await import('@tauri-apps/api/core');
    const raw = await invoke<string>('get_os_location');
    const parsed: unknown = typeof raw === 'string' ? JSON.parse(raw) : raw;
    if (!isRecord(parsed) || parsed.ok !== true) return null;
    const lat = optFiniteNumber(parsed.lat);
    const lon = optFiniteNumber(parsed.lon);
    if (lat === null || lon === null) return null;
    return { lat, lon, accuracy_m: optFiniteNumber(parsed.accuracy_m) };
  } catch {
    return null;
  }
}

/**
 * One best-effort automatic-location refresh: read the core state,
 * and when auto-detection is enabled and the OS yields a fix, report
 * it back to core. Fail-soft by design — a 404 (core half not landed
 * yet), a denied OS prompt, or any other error is swallowed and the
 * promise resolves with whatever state could be read (or null).
 * No polling: the caller invokes this on app mount (App.tsx) — this
 * mount-time supply is how the user's location reaches core directly
 * in code, with no manual location surface in the UI.
 */
export async function refreshAutoLocation(): Promise<UserLocationAutoState | null> {
  try {
    const state = await getUserLocationAuto();
    if (!state.enabled) return state;
    const fix = await getOsLocation();
    if (!fix) return state;
    try {
      return await reportAutoLocation(fix);
    } catch {
      return state;
    }
  } catch {
    return null;
  }
}

export interface FacebookPersonalServerInfo {
  /** Absolute path of the bundled bridge binary (may not exist). */
  path: string | null;
  /** True when the bundled bridge binary is present on disk. */
  available: boolean;
  /** True when a saved Facebook login session (appstate.json) exists. */
  session_present: boolean;
}

/**
 * Where the bundled facebook-personal bridge lives + whether a login
 * session is saved. `available: false` means this build does not bundle
 * the bridge — callers must say so instead of writing an MCP config
 * that can never spawn.
 */
export async function getFacebookPersonalServer(): Promise<FacebookPersonalServerInfo> {
  const res = await fetch(`${API_BASE}/api/mcp/facebook-personal-server`, {
    headers: { ...(await apiAuthHeaders()) },
  });
  if (!res.ok) return { path: null, available: false, session_present: false };
  return (await res.json()) as FacebookPersonalServerInfo;
}
