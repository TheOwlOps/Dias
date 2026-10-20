import { useCallback, useEffect, useRef, useState } from "react";
import {
  CheckCircle2,
  ChevronDown,
  Eye,
  EyeOff,
  KeyRound,
  Loader2,
  Plug,
  Save,
  XCircle,
} from "lucide-react";
import { API_BASE } from "../lib/api";
import { useLanguage } from "../lib/language";
import ProviderLogo from "./ProviderLogo";

// Backend contract (crates/boom-core (Rust), extends webui API_CONTRACT.md):
//   GET  /api/providers        -> { providers: ProviderMeta[], active: string | null }
//   POST /api/providers/config -> { provider_id, api_key, model, base_url? } -> { ok: true }
//   POST /api/providers/test   -> { provider_id } -> { ok: boolean, message: string }

interface ProviderMeta {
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

interface ProvidersResponse {
  providers: ProviderMeta[];
  active: string | null;
}

// NOTE (security): provider settings are intentionally NOT persisted in
// localStorage. An API key in localStorage is readable by any JavaScript
// running in the webview (XSS, a compromised dependency, devtools). Form
// drafts live only in React state (this page's memory); the backend is the
// sole persistence layer (~/.boom/providers.json, mode 0600) and the API
// only ever reports `has_key`, never the key itself.

type ConnState = "idle" | "testing" | "ok" | "fail";

interface RowState {
  apiKey: string;
  model: string;
  baseUrl: string;
  /** "default" | "low" | "medium" | "high" */
  effort: string;
  showKey: boolean;
  conn: ConnState;
  connMessage: string | null;
  saving: boolean;
  error: string | null;
}

function initialRow(meta: ProviderMeta): RowState {
  return {
    // The key field always starts empty: the backend never returns the
    // stored key (only `has_key`), and sending "" keeps the stored key
    // (backend sentinel "keep existing").
    apiKey: "",
    // Show the saved model/base_url so the form doesn't look empty after
    // an update. Empty string = "keep existing" sentinel on save.
    model: meta.saved_model ?? meta.models[0] ?? "",
    baseUrl: meta.saved_base_url ?? meta.default_base_url,
    effort: meta.effort ?? "default",
    showKey: false,
    conn: "idle",
    connMessage: null,
    saving: false,
    error: null,
  };
}

function StatusPill({ state, message }: { state: ConnState; message: string | null }) {
  const { t } = useLanguage();
  if (state === "idle") return null;
  if (state === "testing") {
    return (
      <span className="inline-flex items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--surface-2)] px-2.5 py-1 text-xs text-[var(--text)]">
        <Loader2 className="h-3.5 w-3.5 animate-spin" />
        {t("providers.testing")}
      </span>
    );
  }
  const ok = state === "ok";
  return (
    <span
      title={message ?? undefined}
      className="inline-flex items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--bg)] px-2.5 py-1 text-xs text-[var(--text)]"
    >
      {ok ? <CheckCircle2 className="h-3.5 w-3.5" /> : <XCircle className="h-3.5 w-3.5" />}
      {ok ? t("providers.connected") : t("providers.failed")}
    </span>
  );
}

function ProviderRow({
  meta,
  active,
  row,
  expanded,
  onToggle,
  onChange,
  onSaved,
  embedded,
  statusOverride,
  children,
}: {
  meta: ProviderMeta;
  active: boolean;
  row: RowState;
  expanded: boolean;
  onToggle: () => void;
  onChange: (patch: Partial<RowState>) => void;
  onSaved: () => void;
  /** Render as a sub-section inside a parent row (no own <li>/header
   *  button) — used to fold a vendor's OAuth variant into its main row
   *  so each vendor appears ONCE in the list. */
  embedded?: boolean;
  /** Header status computed from several methods (API key + OAuth). */
  statusOverride?: { connected: boolean; keySaved: boolean };
  /** Extra content rendered inside the <li> after the detail form
   *  (the embedded OAuth sub-section). */
  children?: React.ReactNode;
}) {
  const set = onChange;
  const { t } = useLanguage();

  /** Persist the current form values; returns true when the save succeeded. */
  async function saveConfig(): Promise<boolean> {
    set({ saving: true, error: null });
    try {
      // The backend is the only persistence layer (writes
      // ~/.boom/providers.json 0600). Nothing is cached in localStorage —
      // an API key there would be readable by any JS in the webview.
      // An untouched key input sends "" — the backend keeps the stored key
      // (sentinel "keep existing").
      const res = await fetch(`${API_BASE}/api/providers/config`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          provider_id: meta.id,
          api_key: row.apiKey,
          model: row.model,
          base_url: meta.show_base_url ? row.baseUrl : undefined,
          effort: row.effort,
        }),
      });
      if (!res.ok) {
        const body: unknown = await res.json().catch(() => null);
        const msg =
          typeof body === "object" && body !== null && "error" in body
            ? String((body as { error: unknown }).error)
            : `HTTP ${res.status}`;
        throw new Error(msg);
      }
      return true;
    } catch (e) {
      set({ error: e instanceof Error ? e.message : t("providers.saveFailed") });
      return false;
    } finally {
      set({ saving: false });
    }
  }

  async function handleSave(): Promise<void> {
    const ok = await saveConfig();
    // Show a toast-like feedback via the row state
    if (ok) {
      set({ conn: "ok", connMessage: t("providers.savedSuccess") });
      // Refresh the row metadata (has_key / effort / active model) so the
      // UI reflects what was just saved instead of the pre-save state.
      onSaved();
      // Clear the success message after 3 seconds
      setTimeout(() => {
        set({ conn: "idle", connMessage: null });
      }, 3000);
    }
  }

  async function handleTest(): Promise<void> {
    // The probe must run against the values currently in the form, not the
    // previously saved config — save first, then test.
    const saved = await saveConfig();
    if (!saved) return;
    set({ conn: "testing", connMessage: null, error: null });
    try {
      const res = await fetch(`${API_BASE}/api/providers/test`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ provider_id: meta.id }),
      });
      const body: unknown = await res.json().catch(() => null);
      if (!res.ok) {
        const msg =
          typeof body === "object" && body !== null && "error" in body
            ? String((body as { error: unknown }).error)
            : `HTTP ${res.status}`;
        throw new Error(msg);
      }
      const ok =
        typeof body === "object" && body !== null && "ok" in body
          ? Boolean((body as { ok: unknown }).ok)
          : false;
      const message =
        typeof body === "object" && body !== null && "message" in body
          ? String((body as { message: unknown }).message)
          : null;
      set({ conn: ok ? "ok" : "fail", connMessage: message });
    } catch (e) {
      set({
        conn: "fail",
        connMessage: null,
        error: e instanceof Error ? e.message : t("providers.testFailed"),
      });
    }
  }

  // "Connected" only after a real test passes (row.conn === "ok").
  // has_key alone just means a key is saved — show "Key saved" instead.
  // A merged vendor row reports the best status across its methods.
  const connected = statusOverride?.connected ?? row.conn === "ok";
  const keySaved = statusOverride?.keySaved ?? meta.has_key;

  const inputCls =
    "w-full rounded-lg border border-[var(--border)] bg-[var(--surface)] px-3 py-2 text-sm text-[var(--text)] placeholder:text-[var(--muted)] focus:border-[var(--muted)] focus:outline-none";
  const labelCls =
    "mb-1 block text-xs font-medium uppercase tracking-wide text-[var(--muted)]";

  // The detail form, shared by the normal row and the embedded
  // (OAuth sub-section) rendering.
  const detail = expanded ? (
    <div className="space-y-2.5 border-t border-[var(--border)] bg-[var(--bg)] px-3 py-3">
          {(meta.id === "antigravity" ||
            meta.id === "claude-oauth" ||
            meta.id === "codex-oauth" ||
            meta.id === "gemini-oauth") && (
            <OAuthConnect
              providerId={meta.id}
              labelCls={labelCls}
              inputCls={inputCls}
            />
          )}

          {meta.needs_key && (
            <div>
              <label className={labelCls} htmlFor={`${meta.id}-key`}>
                {t("providers.apiKey")}
                {meta.key_hint && (
                  <span className="ml-2 font-mono text-xs text-emerald-400">
                    {meta.key_hint}
                  </span>
                )}
              </label>
              <div className="relative">
                <KeyRound className="pointer-events-none absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-[var(--muted)]" />
                <input
                  id={`${meta.id}-key`}
                  type={row.showKey ? "text" : "password"}
                  value={row.apiKey}
                  onChange={(e) => set({ apiKey: e.target.value, conn: "idle" })}
                  placeholder={meta.has_key ? t("providers.savedKey") : t("providers.enterKey")}
                  autoComplete="off"
                  spellCheck={false}
                  className={`${inputCls} pl-9 pr-10`}
                />
                <button
                  type="button"
                  onClick={() => set({ showKey: !row.showKey })}
                  className="absolute right-2 top-1/2 -translate-y-1/2 rounded p-1 text-[var(--muted)] hover:text-[var(--text)]"
                  aria-label={row.showKey ? t("providers.hideKey") : t("providers.showKey")}
                >
                  {row.showKey ? <EyeOff className="h-4 w-4" /> : <Eye className="h-4 w-4" />}
                </button>
              </div>
            </div>
          )}

          <div>
            <label className={labelCls} htmlFor={`${meta.id}-model`}>
              {t("providers.model")}
              {meta.models_source === "live" && (
                <span className="ml-2 font-medium normal-case tracking-normal text-emerald-400">
                  ● {t("providers.liveList")}
                </span>
              )}
            </label>
            {meta.models.length > 0 && !meta.allow_custom_model ? (
              <select
                id={`${meta.id}-model`}
                value={row.model}
                onChange={(e) => set({ model: e.target.value, conn: "idle" })}
                className={inputCls}
              >
                {meta.models.map((m) => (
                  <option key={m} value={m}>
                    {m}
                  </option>
                ))}
              </select>
            ) : meta.models.length > 0 ? (
              <select
                id={`${meta.id}-model`}
                value={meta.models.includes(row.model) ? row.model : "__custom"}
                onChange={(e) =>
                  set({
                    model: e.target.value === "__custom" ? "" : e.target.value,
                    conn: "idle",
                  })
                }
                className={inputCls}
              >
                {meta.models.map((m) => (
                  <option key={m} value={m}>
                    {m}
                  </option>
                ))}
                <option value="__custom">{t("providers.customOption")}</option>
              </select>
            ) : null}
            {(meta.allow_custom_model &&
              (meta.models.length === 0 || !meta.models.includes(row.model))) && (
              <input
                id={meta.models.length > 0 ? undefined : `${meta.id}-model`}
                type="text"
                value={row.model}
                onChange={(e) => set({ model: e.target.value, conn: "idle" })}
                placeholder={t("providers.modelPlaceholder")}
                autoComplete="off"
                spellCheck={false}
                className={`${inputCls} ${meta.models.length > 0 ? "mt-2" : ""}`}
              />
            )}
          </div>

          <div>
            <label className={labelCls} htmlFor={`${meta.id}-effort`}>
              {t("providers.effort")}
            </label>
            <select
              id={`${meta.id}-effort`}
              value={row.effort}
              onChange={(e) => set({ effort: e.target.value, conn: "idle" })}
              className={inputCls}
            >
              <option value="default">{t("providers.effortDefault")}</option>
              <option value="low">{t("providers.effortLow")}</option>
              <option value="medium">{t("providers.effortMedium")}</option>
              <option value="high">{t("providers.effortHigh")}</option>
            </select>
            <p className="mt-1 text-[11px] text-[var(--muted)]">
              {t("providers.effortHint")}
            </p>
          </div>

          {meta.show_base_url && (
            <div>
              <label className={labelCls} htmlFor={`${meta.id}-url`}>
                {t("providers.baseUrl")}
              </label>
              <input
                id={`${meta.id}-url`}
                type="text"
                value={row.baseUrl}
                onChange={(e) => set({ baseUrl: e.target.value, conn: "idle" })}
                placeholder={meta.default_base_url || t("providers.baseUrlPlaceholder")}
                autoComplete="off"
                spellCheck={false}
                className={inputCls}
              />
            </div>
          )}

          <StatusPill state={row.conn} message={row.connMessage} />
          {row.connMessage && row.conn !== "idle" && (
            <p className="text-xs text-[var(--muted)]">{row.connMessage}</p>
          )}
          {row.error && (
            <p className="rounded-lg border border-[var(--border)] bg-[var(--surface)] px-3 py-2 text-xs text-[var(--text)]">
              {row.error}
            </p>
          )}

          <div className="flex gap-1.5 pt-0.5">
            <button
              type="button"
              onClick={handleSave}
              disabled={row.saving}
              className="inline-flex flex-1 items-center justify-center gap-1 whitespace-nowrap rounded-md border border-[var(--border)] bg-[var(--surface-2)] px-2 py-1.5 text-xs font-medium text-[var(--text)] hover:bg-[color-mix(in_srgb,var(--surface-2)_70%,var(--text))] disabled:opacity-50"
            >
              {row.saving ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <Save className="h-3.5 w-3.5" />
              )}
              {t("providers.save")}
            </button>
            <button
              type="button"
              onClick={handleTest}
              disabled={row.conn === "testing" || row.saving}
              title={t("providers.testButtonHint")}
              className="inline-flex flex-1 items-center justify-center gap-1 whitespace-nowrap rounded-md border border-[var(--border)] bg-[var(--surface-2)] px-2 py-1.5 text-xs font-medium text-[var(--text)] hover:bg-[color-mix(in_srgb,var(--surface-2)_70%,var(--text))] disabled:opacity-50"
            >
              {row.conn === "testing" || row.saving ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <Plug className="h-3.5 w-3.5" />
              )}
              {t("providers.test")}
            </button>
          </div>
    </div>
  ) : null;

  if (embedded) {
    return (
      <div className="border-t border-[var(--border)]">
        <div className="flex items-center gap-2.5 px-3 pt-3">
          <ProviderLogo
            providerId={meta.id}
            size={16}
            colored
            className="shrink-0"
          />
          <span className="min-w-0 flex-1 truncate text-[13px] font-medium text-[var(--text)]">
            {meta.name}
          </span>
          {active && (
            <span className="shrink-0 rounded-full border border-[var(--border)] bg-[var(--bg)] px-1.5 py-px text-[10px] font-medium text-[var(--text)]">
              {t("providers.active")}
            </span>
          )}
          <span className="flex shrink-0 items-center gap-1">
            <span
              aria-hidden="true"
              className={`h-1.5 w-1.5 rounded-full ${
                connected
                  ? "bg-emerald-500"
                  : keySaved
                    ? "bg-amber-500"
                    : "bg-[var(--border)]"
              }`}
            />
            <span className="whitespace-nowrap text-[11px] text-[var(--muted)]">
              {connected
                ? t("providers.connected")
                : keySaved
                  ? t("providers.keySaved")
                  : t("providers.notConfigured")}
            </span>
          </span>
        </div>
        {detail}
      </div>
    );
  }

  return (
    <li>
      {/* Row header — click to expand the detail form (accordion). */}
      <button
        type="button"
        onClick={onToggle}
        aria-expanded={expanded}
        aria-label={`${meta.name} ${t("providers.settingsAria")}`}
        className="flex w-full items-center gap-2.5 px-3 py-2 text-left transition-colors hover:bg-[var(--surface-2)]"
      >
        <ProviderLogo
          providerId={meta.id}
          size={18}
          colored
          className="shrink-0"
        />
        <span className="min-w-0 flex-1 truncate text-[13px] font-medium text-[var(--text)]">
          {meta.name}
        </span>
        {active && (
          <span className="shrink-0 rounded-full border border-[var(--border)] bg-[var(--bg)] px-1.5 py-px text-[10px] font-medium text-[var(--text)]">
            {t("providers.active")}
          </span>
        )}
        <span className="flex shrink-0 items-center gap-1">
          <span
            aria-hidden="true"
            className={`h-1.5 w-1.5 rounded-full ${
              connected
                ? "bg-emerald-500"
                : keySaved
                  ? "bg-amber-500"
                  : "bg-[var(--border)]"
            }`}
          />
          <span className="whitespace-nowrap text-[11px] text-[var(--muted)]">
            {connected
              ? t("providers.connected")
              : keySaved
                ? t("providers.keySaved")
                : t("providers.notConfigured")}
          </span>
        </span>
        <ChevronDown
          aria-hidden="true"
          className={`h-3.5 w-3.5 shrink-0 text-[var(--muted)] transition-transform ${
            expanded ? "rotate-180" : ""
          }`}
        />
      </button>

      {detail}
      {children}
    </li>
  );
}

/**
 * Vendor → its OAuth variant. The OAuth variant is NOT a separate row:
 * it renders as an embedded sub-section inside the vendor's row, so
 * each vendor appears once (Anthropic + Claude OAuth, OpenAI + Codex
 * OAuth, Google + Gemini OAuth). Antigravity stays its own row — it
 * is a distinct product surface, not a duplicate.
 */
const OAUTH_PAIR: Record<string, string> = {
  anthropic: "claude-oauth",
  openai: "codex-oauth",
  google: "gemini-oauth",
};
const PAIRED_OAUTH_IDS = new Set(Object.values(OAUTH_PAIR));
const PRIMARY_OF_OAUTH: Record<string, string> = Object.fromEntries(
  Object.entries(OAUTH_PAIR).map(([k, v]) => [v, k]),
);

export function ProviderSettings() {
  const { t } = useLanguage();
  const [metas, setMetas] = useState<ProviderMeta[] | null>(null);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [rows, setRows] = useState<Record<string, RowState>>({});
  const [expandedId, setExpandedId] = useState<string | null>(null);
  // Live model lists discovered from the provider (plan-scoped). The
  // static def list can't know what an API key vs a Plus/Max plan can
  // use — only the provider can. Fetched when a row is expanded.
  const [liveModels, setLiveModels] = useState<Record<string, string[]>>({});
  const liveTriedRef = useRef<Set<string>>(new Set());
  const [loadError, setLoadError] = useState<string | null>(null);
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  // Load provider metadata from the backend. Extracted so a successful
  // save can refresh the rows (has_key / effort / active model) instead of
  // leaving the pre-save state on screen.
  const loadProviders = useCallback(async (): Promise<void> => {
    try {
      const res = await fetch(`${API_BASE}/api/providers`);
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const body: unknown = await res.json();
      if (
        typeof body !== "object" ||
        body === null ||
        !Array.isArray((body as ProvidersResponse).providers)
      ) {
        throw new Error("malformed /api/providers response");
      }
      const parsed = body as ProvidersResponse;
      const next: Record<string, RowState> = {};
      for (const meta of parsed.providers) {
        next[meta.id] = initialRow(meta);
      }
      if (mounted.current) {
        setMetas(parsed.providers);
        setActiveId(parsed.active);
        // Preserve user edits in open rows: only reset rows that aren't
        // currently being edited. Simpler and safer: keep existing rows for
        // providers the user has touched, reset the rest.
        setRows((prev) => {
          const merged: Record<string, RowState> = { ...next };
          for (const id of Object.keys(prev)) {
            if (prev[id] && next[id]) merged[id] = prev[id];
          }
          return merged;
        });
        // Open the most relevant provider by default: the active one,
        // otherwise the first with a saved key, otherwise the first row.
        setExpandedId((cur) => {
          if (cur) return cur;
          const activeOpen = parsed.active
            ? (PRIMARY_OF_OAUTH[parsed.active] ?? parsed.active)
            : null;
          const keyed = parsed.providers.find((p) => p.has_key)?.id;
          const keyedOpen = keyed ? (PRIMARY_OF_OAUTH[keyed] ?? keyed) : null;
          return (
            activeOpen ??
            keyedOpen ??
            parsed.providers.find((p) => !PAIRED_OAUTH_IDS.has(p.id))?.id ??
            null
          );
        });
      }
    } catch (e) {
      if (mounted.current) {
        setLoadError(e instanceof Error ? e.message : t("providers.loadFailed"));
      }
    }
  }, [t]);

  // Initial load on mount.
  useEffect(() => {
    void loadProviders();
  }, [loadProviders]);

  // Discover live models for the expanded vendor (both its methods)
  // once per session per provider. Only for configured providers —
  // discovery needs the saved credential.
  useEffect(() => {
    if (!expandedId || !metas) return;
    const ids = [expandedId, OAUTH_PAIR[expandedId]].filter(
      (x): x is string => Boolean(x),
    );
    for (const id of ids) {
      const meta = metas.find((m) => m.id === id);
      if (!meta?.has_key || liveTriedRef.current.has(id)) continue;
      liveTriedRef.current.add(id);
      void (async () => {
        try {
          const res = await fetch(`${API_BASE}/api/providers/${id}/models`);
          if (!res.ok) return;
          const body: unknown = await res.json();
          if (
            typeof body === "object" &&
            body !== null &&
            (body as { source?: string }).source === "live" &&
            Array.isArray((body as { models?: unknown }).models)
          ) {
            const models = (body as { models: string[] }).models;
            if (models.length > 0 && mounted.current) {
              setLiveModels((prev) => ({ ...prev, [id]: models }));
            }
          }
        } catch {
          // Discovery failed — the static list stays; that's the
          // designed fallback, not an error worth surfacing here.
        }
      })();
    }
  }, [expandedId, metas]);

  const updateRow = useCallback((id: string, patch: Partial<RowState>) => {
    setRows((prev) => {
      const cur = prev[id];
      if (!cur) return prev;
      return { ...prev, [id]: { ...cur, ...patch } };
    });
  }, []);

  if (loadError) {
    return (
      <div className="rounded-xl border border-[var(--border)] bg-[var(--bg)] p-4 text-sm text-[var(--text)]">
        {t("providers.loadFailed")}: {loadError}
      </div>
    );
  }
  if (metas === null) {
    return (
      <div className="flex items-center gap-2 rounded-xl border border-[var(--border)] bg-[var(--surface)] p-4 text-sm text-[var(--muted)]">
        <Loader2 className="h-4 w-4 animate-spin" />
        {t("providers.loading")}
      </div>
    );
  }
  return (
    <div>
      <div className="mb-3">
        <h3 className="text-sm font-semibold text-[var(--text)]">{t("providers.title")}</h3>
        <p className="mt-1 text-xs text-[var(--muted)]">
          {t("providers.description")}
        </p>
      </div>
      <ul className="divide-y divide-[var(--border)] overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--surface)]">
        {metas
          .filter((meta) => !PAIRED_OAUTH_IDS.has(meta.id))
          .map((meta) => {
            const pairId = OAUTH_PAIR[meta.id];
            const pairMeta = pairId
              ? metas.find((m) => m.id === pairId)
              : undefined;
            const pairRow = pairMeta
              ? (rows[pairMeta.id] ?? initialRow(pairMeta))
              : null;
            const metaShown = liveModels[meta.id]
              ? { ...meta, models: liveModels[meta.id], models_source: "live" }
              : meta;
            const pairMetaShown = pairMeta
              ? liveModels[pairMeta.id]
                ? { ...pairMeta, models: liveModels[pairMeta.id], models_source: "live" }
                : pairMeta
              : undefined;
            const isExpanded = expandedId === meta.id;
            return (
              <ProviderRow
                key={meta.id}
                meta={metaShown}
                active={meta.id === activeId || pairId === activeId}
                row={rows[meta.id] ?? initialRow(meta)}
                expanded={isExpanded}
                onToggle={() =>
                  setExpandedId((cur) => (cur === meta.id ? null : meta.id))
                }
                onChange={(patch) => updateRow(meta.id, patch)}
                onSaved={() => void loadProviders()}
                statusOverride={
                  pairMeta
                    ? {
                        connected:
                          rows[meta.id]?.conn === "ok" ||
                          pairRow?.conn === "ok",
                        keySaved: meta.has_key || pairMeta.has_key,
                      }
                    : undefined
                }
              >
                {pairMeta && pairRow && (
                  <ProviderRow
                    embedded
                    meta={pairMetaShown ?? pairMeta}
                    active={pairMeta.id === activeId}
                    row={pairRow}
                    expanded={isExpanded}
                    onToggle={() => {}}
                    onChange={(patch) => updateRow(pairMeta.id, patch)}
                    onSaved={() => void loadProviders()}
                  />
                )}
              </ProviderRow>
            );
          })}
      </ul>
    </div>
  );
}

/**
 * OAuth connect card for subscription-based providers.
 *
 * These use OAuth (not API keys). Clicking connect opens the provider's
 * OAuth page; the backend callback stores the tokens.
 */
function OAuthConnect({
  providerId,
  labelCls,
  inputCls,
}: {
  providerId: string;
  labelCls: string;
  inputCls: string;
}) {
  // Antigravity has legacy dedicated routes; others use the generic OAuth routes.
  const isLegacy = providerId === "antigravity";
  const base = isLegacy
    ? `${API_BASE}/api/providers/antigravity`
    : `${API_BASE}/api/oauth/${providerId}`;
  const { t } = useLanguage();
  const [status, setStatus] = useState<{
    connected: boolean;
    email: string;
  } | null>(null);
  const [busy, setBusy] = useState(false);
  const cancelRef = useRef(false);

  const loadStatus = useCallback(async () => {
    try {
      const res = await fetch(`${base}/status`);
      if (res.ok) {
        const data = await res.json();
        setStatus({
          connected: Boolean(data.connected),
          email: String(data.email ?? ""),
        });
      }
    } catch {
      /* ignore — shows as disconnected */
    }
  }, []);

  useEffect(() => {
    void loadStatus();
  }, [loadStatus]);

  async function connect() {
    setBusy(true);
    cancelRef.current = false;
    try {
      const res = await fetch(`${base}/auth-url`);
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const data = await res.json();
      const url = String(data.url ?? "");
      if (!url) throw new Error("no auth url");
      // Open in the system browser via Tauri opener (window.open doesn't
      // work reliably inside Tauri's webview).
      try {
        const { openUrl } = await import("@tauri-apps/plugin-opener");
        await openUrl(url);
      } catch {
        window.open(url, "_blank", "noopener");
      }
      // Poll for completion — the callback stores tokens server-side.
      // User can cancel by clicking the button again.
      for (let i = 0; i < 90 && !cancelRef.current; i++) {
        await new Promise((r) => setTimeout(r, 2000));
        if (cancelRef.current) break;
        const s = await fetch(
          `${base}/status`,
        ).then((r) => (r.ok ? r.json() : null));
        if (s?.connected) {
          setStatus({ connected: true, email: String(s.email ?? "") });
          break;
        }
      }
    } catch {
      /* user can retry */
    } finally {
      setBusy(false);
      cancelRef.current = false;
    }
  }

  function cancelConnect() {
    cancelRef.current = true;
    setBusy(false);
  }

  async function disconnect() {
    setBusy(true);
    try {
      await fetch(`${base}/disconnect`, {
        method: "POST",
      });
      setStatus({ connected: false, email: "" });
    } finally {
      setBusy(false);
    }
  }

  return (
    <div>
      <label className={labelCls}>{t("providers.googleAccount")}</label>
      {status?.connected ? (
        <div className="flex items-center gap-2">
          <div className={`${inputCls} flex-1 truncate`}>
            {status.email || t("providers.connected")}
          </div>
          <button
            type="button"
            onClick={() => void disconnect()}
            disabled={busy}
            className="shrink-0 rounded-lg border border-[var(--border)] px-3 py-2 text-sm text-[var(--muted)] transition-colors hover:text-[var(--text)] disabled:opacity-50"
          >
            {t("providers.disconnect")}
          </button>
        </div>
      ) : busy ? (
        <div className="flex items-center gap-2">
          <div className={`${inputCls} flex-1 text-center text-[var(--muted)]`}>
            {t("providers.waitingForBrowser")}
          </div>
          <button
            type="button"
            onClick={cancelConnect}
            className="shrink-0 rounded-lg border border-[var(--border)] px-3 py-2 text-sm text-[var(--muted)] transition-colors hover:text-[var(--text)]"
          >
            {t("providers.cancel")}
          </button>
        </div>
      ) : (
        <button
          type="button"
          onClick={() => void connect()}
          className="flex w-full items-center justify-center gap-2 rounded-lg bg-white px-3 py-2 text-sm font-medium text-gray-900 transition-opacity hover:opacity-90"
        >
          <svg className="h-4 w-4" viewBox="0 0 24 24" aria-hidden="true">
            <path
              fill="#4285F4"
              d="M23.5 12.3c0-.9-.1-1.5-.3-2.3H12v4.3h6.5c-.1 1.1-.8 2.7-2.4 3.8l-.1.1 3.5 2.7.2.1c2.2-2 3.8-5 3.8-8.7z"
            />
            <path
              fill="#34A853"
              d="M12 24c3.2 0 5.9-1.1 7.9-2.9l-3.8-2.9c-1 .7-2.4 1.2-4.1 1.2-3.1 0-5.8-2.1-6.8-5l-.1.1-3.7 2.9v.1C3.4 21.4 7.4 24 12 24z"
            />
            <path
              fill="#FBBC05"
              d="M5.2 14.4c-.2-.7-.4-1.5-.4-2.4s.1-1.7.4-2.4l-.1-.1-3.7-2.9-.1.1C.5 8.3 0 10.1 0 12s.5 3.7 1.4 5.3l3.8-2.9z"
            />
            <path
              fill="#EA4335"
              d="M12 4.7c1.8 0 3 .8 3.7 1.4l3.3-3.2C17.9 1.1 15.2 0 12 0 7.4 0 3.4 2.6 1.4 6.7l3.8 2.9c1-2.9 3.7-4.9 6.8-4.9z"
            />
          </svg>
          {t("providers.connectWithGoogle")}
        </button>
      )}
      <p className="mt-1 text-xs text-[var(--muted)]">
        {t("providers.oauthHint")}
      </p>
    </div>
  );
}
