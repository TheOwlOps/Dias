/**
 * providerSettingsModel — pure data model for the Provider settings
 * console (vendor grouping, row state, status-badge semantics).
 * Extracted from ProviderSettings.tsx so the grouping/badge rules are
 * unit-testable without rendering.
 *
 * Backend contract (frozen):
 *   GET  /api/providers        -> { providers: ProviderMeta[], active: string | null }
 *   POST /api/providers/config -> { provider_id, api_key, model, base_url? } -> { ok: true }
 *   POST /api/providers/test   -> { provider_id } -> { ok: boolean, message: string }
 */

// NOTE (security): provider settings are intentionally NOT persisted in
// localStorage. An API key in localStorage is readable by any JavaScript
// running in the webview (XSS, a compromised dependency, devtools). Form
// drafts live only in React state (the page's memory); the backend is the
// sole persistence layer (~/.boom/providers.json, mode 0600) and the API
// only ever reports `has_key`, never the key itself.

export interface ProviderMeta {
  id: string;
  name: string;
  models: string[];
  needs_key: boolean;
  default_base_url: string;
  show_base_url: boolean;
  allow_custom_model: boolean;
  has_key: boolean;
  /** Last 4 chars of saved key (e.g. "••••abcd") — proves real key stored. */
  key_hint: string | null;
  /** Stored reasoning effort ("low"/"medium"/"high") or null = provider default. */
  effort: string | null;
  /** Saved model id (not secret) — shown in the form so it doesn't look empty. */
  saved_model: string | null;
  /** Saved base URL (not secret). */
  saved_base_url: string | null;
  /** "live" when `models` came from the provider itself (plan-scoped),
   *  "static" for the built-in fallback list. */
  models_source?: string;
}

export interface ProvidersResponse {
  providers: ProviderMeta[];
  active: string | null;
}

export type ConnState = "idle" | "testing" | "ok" | "fail";

export interface RowState {
  apiKey: string;
  model: string;
  baseUrl: string;
  /** "default" | "low" | "medium" | "high" */
  effort: string;
  showKey: boolean;
  /** Free-text model mode: the select is swapped for the input in place. */
  customModel: boolean;
  conn: ConnState;
  connMessage: string | null;
  saving: boolean;
  error: string | null;
}

export function initialRow(meta: ProviderMeta): RowState {
  const model = meta.saved_model ?? meta.models[0] ?? "";
  return {
    // The key field always starts empty: the backend never returns the
    // stored key (only `has_key`), and sending "" keeps the stored key
    // (backend sentinel "keep existing").
    apiKey: "",
    // Show the saved model/base_url so the form doesn't look empty after
    // an update. Empty string = "keep existing" sentinel on save.
    model,
    customModel:
      meta.models.length > 0 && model !== "" && !meta.models.includes(model),
    baseUrl: meta.saved_base_url ?? meta.default_base_url,
    effort: meta.effort ?? "default",
    showKey: false,
    conn: "idle",
    connMessage: null,
    saving: false,
    error: null,
  };
}

/** A row is "dirty" when its editable values differ from the last
 *  loaded/saved snapshot (a freshly typed API key always counts). */
export function isDirty(row: RowState, initial: RowState | undefined): boolean {
  if (!initial) return false;
  return (
    row.apiKey !== "" ||
    row.model !== initial.model ||
    row.baseUrl !== initial.baseUrl ||
    row.effort !== initial.effort
  );
}

export const OAUTH_IDS = new Set([
  "antigravity",
  "claude-oauth",
  "codex-oauth",
  "gemini-oauth",
]);

export function isOAuthId(id: string): boolean {
  return OAUTH_IDS.has(id);
}

/**
 * Vendor → its access-method provider ids, in segment order. The user
 * thinks in 7 vendors; the backend registry has 11 ids. Grouping is
 * presentational only — ids, token stores, model lists, effort and
 * saves stay per-id. Antigravity is Google's third method (own product
 * surface, own token store — grouped because it signs in with Google).
 */
export const VENDOR_METHODS: ReadonlyArray<{
  vendorId: string;
  methodIds: string[];
}> = [
  { vendorId: "openai", methodIds: ["openai", "codex-oauth"] },
  { vendorId: "anthropic", methodIds: ["anthropic", "claude-oauth"] },
  { vendorId: "google", methodIds: ["google", "gemini-oauth", "antigravity"] },
  { vendorId: "xai", methodIds: ["xai"] },
  { vendorId: "deepseek", methodIds: ["deepseek"] },
  { vendorId: "ollama", methodIds: ["ollama"] },
  { vendorId: "custom", methodIds: ["custom"] },
];

/** Every provider id that is a non-primary method of some vendor. */
export const METHOD_ONLY_IDS = new Set(
  VENDOR_METHODS.flatMap((v) => v.methodIds.slice(1)),
);

/** Reverse map: method id → its vendor's primary id. */
export const VENDOR_OF_METHOD: Record<string, string> = Object.fromEntries(
  VENDOR_METHODS.flatMap((v) => v.methodIds.map((id) => [id, v.vendorId])),
);

export interface VendorGroup {
  /** Primary provider id — also the vendor's identity in the list. */
  id: string;
  /** Display name (the primary method's backend name). */
  name: string;
  /** Method metas in segment order. */
  methods: ProviderMeta[];
  primary: ProviderMeta;
}

/**
 * Build the 7 vendor groups from the 11 provider defs. Ordering is
 * stable alphabetical by vendor name — Active/configured state is
 * carried by badges, never by re-sorting the list under the user.
 * Unknown ids (not in the grouping table) become single-method vendors
 * so nothing in the registry can silently disappear from the UI.
 */
export function buildVendors(metas: ProviderMeta[]): VendorGroup[] {
  const byId = new Map(metas.map((m) => [m.id, m]));
  const grouped = new Set<string>();
  const vendors: VendorGroup[] = [];
  for (const def of VENDOR_METHODS) {
    const methods = def.methodIds
      .map((id) => byId.get(id))
      .filter((m): m is ProviderMeta => Boolean(m));
    if (methods.length === 0) continue;
    methods.forEach((m) => grouped.add(m.id));
    vendors.push({
      id: def.vendorId,
      name: methods[0].name,
      methods,
      primary: methods[0],
    });
  }
  for (const meta of metas) {
    if (grouped.has(meta.id)) continue;
    vendors.push({ id: meta.id, name: meta.name, methods: [meta], primary: meta });
  }
  vendors.sort((a, b) => a.name.localeCompare(b.name));
  return vendors;
}

/**
 * Is one method configured, from STORED state only (never from an
 * ephemeral test result)?
 * - has_key: a stored API key, or (for OAuth ids) a connected token
 *   store — the backend's `has_key` already checks both.
 * - Keyless non-OAuth methods (Ollama): a stored config (saved model
 *   or base URL) counts, since there is no credential to hold.
 */
export function methodConfigured(meta: ProviderMeta): boolean {
  if (meta.has_key) return true;
  if (!meta.needs_key && !OAUTH_IDS.has(meta.id)) {
    return meta.saved_model !== null || meta.saved_base_url !== null;
  }
  return false;
}

export type BadgeKind = "connected" | "keySaved" | "configured" | "notConfigured";

/** The one badge vocabulary (DESIGN §5), per method. */
export function methodBadgeKind(meta: ProviderMeta): BadgeKind {
  if (OAUTH_IDS.has(meta.id)) {
    return meta.has_key ? "connected" : "notConfigured";
  }
  if (meta.needs_key && meta.has_key) return "keySaved";
  if (methodConfigured(meta)) return "configured";
  return "notConfigured";
}

const BADGE_RANK: Record<BadgeKind, number> = {
  connected: 3,
  keySaved: 2,
  configured: 1,
  notConfigured: 0,
};

/** Vendor badge = the strongest badge across its methods. */
export function vendorBadgeKind(vendor: VendorGroup): BadgeKind {
  let best: BadgeKind = "notConfigured";
  for (const m of vendor.methods) {
    const kind = methodBadgeKind(m);
    if (BADGE_RANK[kind] > BADGE_RANK[best]) best = kind;
  }
  return best;
}

export function vendorConfigured(vendor: VendorGroup): boolean {
  return vendor.methods.some(methodConfigured);
}

export function vendorIsActive(
  vendor: VendorGroup,
  activeId: string | null,
): boolean {
  return activeId !== null && vendor.methods.some((m) => m.id === activeId);
}

/**
 * List-row caption precedence (C10, extended over the method set):
 * primary's saved model → primary's first model → another method's
 * saved model → "" (the caller falls back to the vendor id).
 */
export function vendorCaption(vendor: VendorGroup): string {
  return (
    vendor.primary.saved_model ??
    vendor.primary.models[0] ??
    vendor.methods.find((m) => m.saved_model)?.saved_model ??
    ""
  );
}

/** Default method for a vendor: the active one, else the first
 *  configured one, else the primary. */
export function defaultMethodId(
  vendor: VendorGroup,
  activeId: string | null,
): string {
  if (activeId && vendor.methods.some((m) => m.id === activeId)) return activeId;
  const configured = vendor.methods.find(methodConfigured);
  return configured?.id ?? vendor.primary.id;
}

/** Segment label key for a method: Antigravity is named, other OAuth
 *  methods use `providers.methodOAuth`, key methods `providers.apiKey`,
 *  keyless single methods (Ollama) fall back to their own name. */
export function methodSegmentLabelKey(meta: ProviderMeta): string | null {
  if (meta.id === "antigravity") return null; // literal "Antigravity"
  if (OAUTH_IDS.has(meta.id)) return "providers.methodOAuth";
  if (meta.needs_key) return "providers.apiKey";
  return null;
}
