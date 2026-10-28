import { useCallback, useEffect, useRef, useState } from "react";
import {
  Check,
  CheckCircle2,
  Eye,
  EyeOff,
  KeyRound,
  Loader2,
  Plug,
  Save,
  Search,
  Settings2,
  XCircle,
} from "lucide-react";
import { API_BASE } from "../lib/api";
import { useLanguage } from "../lib/language";
import { useSavedTick } from "../lib/useSavedTick";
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

/** A row is "dirty" when its editable values differ from the last
 *  loaded/saved snapshot (a freshly typed API key always counts). */
function isDirty(row: RowState, initial: RowState | undefined): boolean {
  if (!initial) return false;
  return (
    row.apiKey !== "" ||
    row.model !== initial.model ||
    row.baseUrl !== initial.baseUrl ||
    row.effort !== initial.effort
  );
}

const OAUTH_IDS = new Set([
  "antigravity",
  "claude-oauth",
  "codex-oauth",
  "gemini-oauth",
]);

const inputCls =
  "h-9 w-full rounded-lg border border-[var(--border)] bg-[var(--surface)] px-3 text-sm text-[var(--text)] placeholder:text-[var(--muted)] focus:border-[var(--accent)] focus:outline-none";
const labelCls = "mb-1.5 block text-xs font-medium text-[var(--text)]";
const hintCls = "mt-1.5 text-[11px] leading-relaxed text-[var(--muted)]";
const sectionTitleCls =
  "text-[11px] font-semibold uppercase tracking-wider text-[var(--muted)]";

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
      className="inline-flex items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1 text-xs text-[var(--text)]"
    >
      {ok ? (
        <CheckCircle2 className="h-3.5 w-3.5 text-emerald-500" />
      ) : (
        <XCircle className="h-3.5 w-3.5 text-red-400" />
      )}
      {ok ? t("providers.connected") : t("providers.failed")}
    </span>
  );
}

function StatusDot({ connected, configured }: { connected: boolean; configured: boolean }) {
  return (
    <span
      aria-hidden="true"
      className={`h-2 w-2 shrink-0 rounded-full ${
        connected
          ? "bg-emerald-500"
          : configured
            ? "bg-amber-500"
            : "bg-[var(--border)]"
      }`}
    />
  );
}

/**
 * The configuration form for ONE access method of a vendor (its API-key
 * method or its OAuth variant). Owns the save/test calls; the parent
 * owns the row state and the saved-snapshot bookkeeping.
 */
function MethodForm({
  meta,
  row,
  showHeader,
  methodLabel,
  onChange,
  onSaved,
}: {
  meta: ProviderMeta;
  row: RowState;
  /** Render the method sub-header (logo + name + method tag). Used
   *  when a vendor has two methods; a single-method vendor's detail
   *  header already says whose form this is. */
  showHeader: boolean;
  methodLabel: string;
  onChange: (patch: Partial<RowState>) => void;
  onSaved: (id: string, snapshot: RowState) => void;
}) {
  const { t } = useLanguage();
  /** In-place saved tick on the Save button (P3.2) — no toast for saves. */
  const { saved, markSaved, resetSaved } = useSavedTick();
  // Every form edit flows through `set`: any edit after a save clears
  // the saved tick (the form is dirty again). handleSave re-arms the
  // tick via markSaved() AFTER its own final set() call below.
  const set = (patch: Partial<RowState>) => {
    resetSaved();
    onChange(patch);
  };
  const isOAuth = OAUTH_IDS.has(meta.id);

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
    if (ok) {
      set({ conn: "ok", connMessage: t("providers.savedSuccess") });
      markSaved();
      // Refresh the metadata (has_key / hint / saved model) and mark
      // this snapshot as the clean baseline for dirty tracking. The
      // typed key is dropped from state — it now lives only in the
      // backend's 0600 store.
      onSaved(meta.id, { ...row, apiKey: "", saving: false });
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
    onSaved(meta.id, { ...row, apiKey: "", saving: false });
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

  return (
    <div>
      {showHeader && (
        <div className="mb-4 flex items-center gap-2.5">
          <ProviderLogo providerId={meta.id} size={18} colored className="shrink-0" />
          <span className="min-w-0 flex-1 truncate text-sm font-medium text-[var(--text)]">
            {meta.name}
          </span>
          <span className="shrink-0 rounded-full border border-[var(--border)] bg-[var(--surface)] px-2 py-0.5 text-[10px] font-medium uppercase tracking-wide text-[var(--muted)]">
            {methodLabel}
          </span>
        </div>
      )}

      <div className="space-y-6">
        {(isOAuth || meta.needs_key) && (
          <section>
            <h5 className={`${sectionTitleCls} mb-3`}>{t("providers.authentication")}</h5>
            {isOAuth && (
              <OAuthConnect
                providerId={meta.id}
                providerName={meta.name}
                labelCls={labelCls}
                inputCls={inputCls}
              />
            )}
            {meta.needs_key && (
              <div className={isOAuth ? "mt-4" : undefined}>
                <label className={labelCls} htmlFor={`${meta.id}-key`}>
                  {t("providers.apiKey")}
                  {meta.key_hint && (
                    <span className="ml-2 rounded bg-[var(--surface-2)] px-1.5 py-0.5 font-mono text-[11px] text-emerald-500">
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
                {meta.has_key && <p className={hintCls}>{t("providers.keyReplaceHint")}</p>}
              </div>
            )}
          </section>
        )}

        <section>
          <h5 className={`${sectionTitleCls} mb-3`}>{t("providers.modelSettings")}</h5>
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-[minmax(0,1fr)_185px]">
            <div>
              <label className={labelCls} htmlFor={`${meta.id}-model`}>
                {t("providers.model")}
                {meta.models_source === "live" && (
                  <span className="ml-2 whitespace-nowrap font-medium text-emerald-500">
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
              {meta.allow_custom_model &&
                (meta.models.length === 0 || !meta.models.includes(row.model)) && (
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
            </div>
          </div>
          <p className={hintCls}>{t("providers.effortHint")}</p>
        </section>

        {meta.show_base_url && (
          <section>
            <h5 className={`${sectionTitleCls} mb-3`}>{t("providers.endpoint")}</h5>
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
              className={`${inputCls} font-mono text-[13px]`}
            />
          </section>
        )}
      </div>

      {/* Action bar: feedback on the left, actions on the right. */}
      <div className="mt-6 flex flex-wrap items-center gap-3 border-t border-[var(--border)] pt-4">
        <div className="flex min-w-0 flex-1 items-center gap-2">
          <StatusPill state={row.conn} message={row.connMessage} />
          {row.connMessage && row.conn !== "idle" && (
            <span className="truncate text-xs text-[var(--muted)]">{row.connMessage}</span>
          )}
        </div>
        <button
          type="button"
          onClick={handleTest}
          disabled={row.conn === "testing" || row.saving}
          title={t("providers.testButtonHint")}
          className="inline-flex h-9 items-center justify-center gap-1.5 whitespace-nowrap rounded-lg border border-[var(--border)] bg-[var(--surface)] px-3.5 text-[13px] font-medium text-[var(--text)] transition-colors hover:bg-[var(--surface-2)] disabled:opacity-50"
        >
          {row.conn === "testing" || row.saving ? (
            <Loader2 className="h-4 w-4 animate-spin" />
          ) : (
            <Plug className="h-4 w-4" />
          )}
          {t("providers.test")}
        </button>
        <button
          type="button"
          onClick={handleSave}
          disabled={row.saving}
          className="inline-flex h-9 items-center justify-center gap-1.5 whitespace-nowrap rounded-lg bg-[var(--text)] px-4 text-[13px] font-medium text-[var(--bg)] transition-opacity hover:opacity-90 disabled:opacity-50"
        >
          {row.saving ? (
            <Loader2 className="h-4 w-4 animate-spin" />
          ) : saved ? (
            <Check className="boom-tick-icon h-4 w-4" />
          ) : (
            <Save className="h-4 w-4" />
          )}
          {saved ? t("settings.saved") : t("providers.save")}
        </button>
      </div>
      {row.error && (
        <p className="mt-3 rounded-lg border border-red-400/30 bg-red-400/10 px-3 py-2 text-xs text-[var(--text)]">
          {row.error}
        </p>
      )}
    </div>
  );
}

/**
 * Vendor → its OAuth variant. The OAuth variant is NOT a separate
 * vendor: it renders as a second method form inside the vendor's
 * detail pane, so each vendor appears ONCE in the list (Anthropic +
 * Claude OAuth, OpenAI + Codex OAuth, Google + Gemini OAuth).
 * Antigravity stays its own vendor — it is a distinct product
 * surface, not a duplicate.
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
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  // Live model lists discovered from the provider (plan-scoped). The
  // static def list can't know what an API key vs a Plus/Max plan can
  // use — only the provider can. Fetched when a vendor is selected.
  const [liveModels, setLiveModels] = useState<Record<string, string[]>>({});
  const liveTriedRef = useRef<Set<string>>(new Set());
  // Last loaded/saved snapshot per provider — the dirty baseline.
  const initialRef = useRef<Record<string, RowState>>({});
  const [loadError, setLoadError] = useState<string | null>(null);
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  // Load provider metadata from the backend. Extracted so a successful
  // save can refresh the rows (has_key / effort / active model) instead
  // of leaving the pre-save state on screen.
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
      initialRef.current = next;
      if (mounted.current) {
        setMetas(parsed.providers);
        setActiveId(parsed.active);
        // Preserve in-progress edits: rows the user has touched keep
        // their state; untouched rows reset to the fresh snapshot.
        setRows((prev) => {
          const merged: Record<string, RowState> = { ...next };
          for (const id of Object.keys(prev)) {
            if (prev[id] && next[id]) merged[id] = prev[id];
          }
          return merged;
        });
        // Select the most relevant vendor by default: the active one,
        // otherwise the first with a saved key, otherwise the first.
        setSelectedId((cur) => {
          if (cur) return cur;
          const activeSel = parsed.active
            ? (PRIMARY_OF_OAUTH[parsed.active] ?? parsed.active)
            : null;
          const keyed = parsed.providers.find((p) => p.has_key)?.id;
          const keyedSel = keyed ? (PRIMARY_OF_OAUTH[keyed] ?? keyed) : null;
          return (
            activeSel ??
            keyedSel ??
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

  // Discover live models for the selected vendor (both its methods)
  // once per session per provider. Only for configured providers —
  // discovery needs the saved credential.
  useEffect(() => {
    if (!selectedId || !metas) return;
    const ids = [selectedId, OAUTH_PAIR[selectedId]].filter(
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
  }, [selectedId, metas]);

  const updateRow = useCallback((id: string, patch: Partial<RowState>) => {
    setRows((prev) => {
      const cur = prev[id];
      if (!cur) return prev;
      return { ...prev, [id]: { ...cur, ...patch } };
    });
  }, []);

  const handleSaved = useCallback(
    (id: string, snapshot: RowState) => {
      initialRef.current = { ...initialRef.current, [id]: snapshot };
      updateRow(id, { apiKey: "" });
      void loadProviders();
    },
    [loadProviders, updateRow],
  );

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

  // Vendor order: the active vendor first, then configured ones,
  // then the rest alphabetically — the list reads as a fleet summary,
  // not a random registry dump.
  const vendors = metas
    .filter((meta) => !PAIRED_OAUTH_IDS.has(meta.id))
    .sort((a, b) => {
      const rank = (m: ProviderMeta) =>
        m.id === activeId || OAUTH_PAIR[m.id] === activeId
          ? 0
          : m.has_key || (OAUTH_PAIR[m.id] ? metas.find((x) => x.id === OAUTH_PAIR[m.id])?.has_key : false)
            ? 1
            : 2;
      const d = rank(a) - rank(b);
      return d !== 0 ? d : a.name.localeCompare(b.name);
    });
  const pairOf = (id: string) => {
    const pairId = OAUTH_PAIR[id];
    return pairId ? metas.find((m) => m.id === pairId) : undefined;
  };
  const isConfigured = (meta: ProviderMeta) =>
    meta.has_key || (pairOf(meta.id)?.has_key ?? false);
  const isConnected = (meta: ProviderMeta) =>
    rows[meta.id]?.conn === "ok" ||
    (pairOf(meta.id) ? rows[pairOf(meta.id)!.id]?.conn === "ok" : false);
  const configuredCount = vendors.filter(isConfigured).length;
  const activeMeta = activeId ? metas.find((m) => m.id === activeId) : undefined;

  const q = query.trim().toLowerCase();
  const visibleVendors = q
    ? vendors.filter(
        (m) => m.name.toLowerCase().includes(q) || m.id.toLowerCase().includes(q),
      )
    : vendors;

  const selectedMeta = selectedId
    ? metas.find((m) => m.id === selectedId)
    : undefined;
  const selectedPair = selectedMeta ? pairOf(selectedMeta.id) : undefined;
  const withLive = (meta: ProviderMeta): ProviderMeta =>
    liveModels[meta.id]
      ? { ...meta, models: liveModels[meta.id], models_source: "live" }
      : meta;
  const selectedDirty =
    (selectedMeta
      ? isDirty(rows[selectedMeta.id] ?? initialRow(selectedMeta), initialRef.current[selectedMeta.id])
      : false) ||
    (selectedPair
      ? isDirty(rows[selectedPair.id] ?? initialRow(selectedPair), initialRef.current[selectedPair.id])
      : false);

  return (
    <div>
      {/* Page header + fleet summary */}
      <div className="mb-4 flex flex-wrap items-end justify-between gap-2">
        <div className="min-w-0">
          <h3 className="text-[15px] font-semibold text-[var(--text)]">
            {t("providers.title")}
          </h3>
          <p className="mt-1 max-w-xl text-xs leading-relaxed text-[var(--muted)]">
            {t("providers.description")}
          </p>
        </div>
        <p className="shrink-0 text-xs text-[var(--muted)]">
          {t("providers.configuredOf", {
            configured: configuredCount,
            total: vendors.length,
          })}
          {activeMeta && (
            <>
              {" · "}
              {t("providers.active")}:{" "}
              <span className="font-medium text-[var(--text)]">{activeMeta.name}</span>
            </>
          )}
        </p>
      </div>

      {/* Master–detail console */}
      <div className="flex h-[500px] overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--bg)]">
        {/* Vendor list */}
        <div className="flex w-60 shrink-0 flex-col border-r border-[var(--border)] bg-[var(--surface)]">
          <div className="border-b border-[var(--border)] p-2.5">
            <div className="relative">
              <Search
                className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-[var(--muted)]"
                aria-hidden="true"
              />
              <input
                type="search"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder={t("providers.searchPlaceholder")}
                aria-label={t("providers.searchPlaceholder")}
                className="h-8 w-full rounded-lg border border-[var(--border)] bg-[var(--bg)] pl-8 pr-2 text-[13px] text-[var(--text)] placeholder:text-[var(--muted)] focus:border-[var(--accent)] focus:outline-none"
              />
            </div>
          </div>
          <ul className="min-h-0 flex-1 divide-y divide-[var(--border)] overflow-y-auto">
            {visibleVendors.map((meta) => {
              const selected = meta.id === selectedId;
              const caption =
                meta.saved_model ?? meta.models[0] ?? pairOf(meta.id)?.saved_model ?? "";
              const dirty =
                isDirty(rows[meta.id] ?? initialRow(meta), initialRef.current[meta.id]) ||
                (pairOf(meta.id)
                  ? isDirty(
                      rows[pairOf(meta.id)!.id] ?? initialRow(pairOf(meta.id)!),
                      initialRef.current[pairOf(meta.id)!.id],
                    )
                  : false);
              return (
                <li key={meta.id}>
                  <button
                    type="button"
                    onClick={() => setSelectedId(meta.id)}
                    aria-current={selected ? "true" : undefined}
                    aria-label={`${meta.name} ${t("providers.settingsAria")}`}
                    className={`flex w-full items-center gap-2.5 px-3 py-2.5 text-left transition-colors ${
                      selected
                        ? "bg-[var(--surface-2)]"
                        : "hover:bg-[var(--surface-2)]"
                    }`}
                  >
                    <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border border-[var(--border)] bg-[var(--bg)]">
                      <ProviderLogo providerId={meta.id} size={17} colored />
                    </span>
                    <span className="min-w-0 flex-1">
                      <span className="flex items-center gap-1.5">
                        <span className="truncate text-[13px] font-medium text-[var(--text)]">
                          {meta.name}
                        </span>
                        {dirty && (
                          <span
                            aria-hidden="true"
                            className="h-1.5 w-1.5 shrink-0 rounded-full bg-amber-500"
                          />
                        )}
                      </span>
                      <span className="block truncate text-[11px] text-[var(--muted)]">
                        {caption || meta.id}
                      </span>
                    </span>
                    {(meta.id === activeId || pairOf(meta.id)?.id === activeId) && (
                      <span className="shrink-0 rounded-full border border-[var(--border)] bg-[var(--bg)] px-1.5 py-px text-[10px] font-medium text-[var(--text)]">
                        {t("providers.active")}
                      </span>
                    )}
                    <StatusDot
                      connected={isConnected(meta)}
                      configured={isConfigured(meta)}
                    />
                  </button>
                </li>
              );
            })}
            {visibleVendors.length === 0 && (
              <li className="px-3 py-6 text-center text-xs text-[var(--muted)]">
                {t("providers.noMatches")}
              </li>
            )}
          </ul>
        </div>

        {/* Detail pane */}
        <div className="min-w-0 flex-1">
          {selectedMeta ? (
            <div className="flex h-full flex-col">
              <div className="flex items-center gap-3 border-b border-[var(--border)] px-5 py-3.5">
                <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-lg border border-[var(--border)] bg-[var(--surface)]">
                  <ProviderLogo providerId={selectedMeta.id} size={19} colored />
                </span>
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-2">
                    <h4 className="truncate text-sm font-semibold text-[var(--text)]">
                      {selectedMeta.name}
                    </h4>
                    {(selectedMeta.id === activeId ||
                      selectedPair?.id === activeId) && (
                      <span className="shrink-0 rounded-full border border-[var(--border)] bg-[var(--surface)] px-1.5 py-px text-[10px] font-medium text-[var(--text)]">
                        {t("providers.active")}
                      </span>
                    )}
                  </div>
                  <p className="truncate font-mono text-[11px] text-[var(--muted)]">
                    {selectedMeta.id}
                  </p>
                </div>
                <span className="flex shrink-0 items-center gap-1.5 text-xs text-[var(--muted)]">
                  <StatusDot
                    connected={isConnected(selectedMeta)}
                    configured={isConfigured(selectedMeta)}
                  />
                  {isConnected(selectedMeta)
                    ? t("providers.connected")
                    : isConfigured(selectedMeta)
                      ? (selectedMeta.has_key && !OAUTH_IDS.has(selectedMeta.id)) ||
                          (selectedPair?.has_key && !OAUTH_IDS.has(selectedPair.id))
                        ? t("providers.keySaved")
                        : t("providers.configured")
                      : t("providers.notConfigured")}
                  {selectedDirty && (
                    <span className="ml-1 inline-flex items-center gap-1 text-amber-500">
                      <span aria-hidden="true" className="h-1.5 w-1.5 rounded-full bg-amber-500" />
                      {t("providers.unsavedChanges")}
                    </span>
                  )}
                </span>
              </div>
              <div className="min-h-0 flex-1 overflow-y-auto px-5 py-5">
                <MethodForm
                  meta={withLive(selectedMeta)}
                  row={rows[selectedMeta.id] ?? initialRow(selectedMeta)}
                  showHeader={Boolean(selectedPair)}
                  methodLabel={t("providers.apiKey")}
                  onChange={(patch) => updateRow(selectedMeta.id, patch)}
                  onSaved={handleSaved}
                />
                {selectedPair && (
                  <div className="mt-8 border-t border-[var(--border)] pt-6">
                    <MethodForm
                      meta={withLive(selectedPair)}
                      row={rows[selectedPair.id] ?? initialRow(selectedPair)}
                      showHeader
                      methodLabel="OAuth"
                      onChange={(patch) => updateRow(selectedPair.id, patch)}
                      onSaved={handleSaved}
                    />
                  </div>
                )}
              </div>
            </div>
          ) : (
            <div className="flex h-full flex-col items-center justify-center px-6 py-16 text-center">
              <Settings2 className="h-8 w-8 text-[var(--muted)]" aria-hidden="true" />
              <p className="mt-3 text-sm font-medium text-[var(--text)]">
                {t("providers.selectProvider")}
              </p>
              <p className="mt-1 max-w-xs text-xs leading-relaxed text-[var(--muted)]">
                {t("providers.selectProviderHint")}
              </p>
            </div>
          )}
        </div>
      </div>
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
  providerName,
  labelCls,
  inputCls,
}: {
  providerId: string;
  providerName: string;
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
  }, [base]);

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

  // Only the Google-family providers actually sign in with Google;
  //  Claude/Codex OAuth get their own vendor-neutral sign-in button
  //  and account label (the card used to say "Google account" for
  //  every OAuth provider, which is simply wrong for Anthropic).
  const isGoogleFamily = providerId === "antigravity" || providerId === "gemini-oauth";
  return (
    <div>
      <label className={labelCls}>{t("providers.accountOf", { name: providerName })}</label>
      {status?.connected ? (
        <div className="flex items-center gap-2">
          <div className={`${inputCls} flex items-center truncate`}>
            {status.email || t("providers.connected")}
          </div>
          <button
            type="button"
            onClick={() => void disconnect()}
            disabled={busy}
            className="h-9 shrink-0 rounded-lg border border-[var(--border)] px-3 text-sm text-[var(--muted)] transition-colors hover:text-[var(--text)] disabled:opacity-50"
          >
            {t("providers.disconnect")}
          </button>
        </div>
      ) : busy ? (
        <div className="flex items-center gap-2">
          <div className={`${inputCls} flex items-center justify-center text-[var(--muted)]`}>
            {t("providers.waitingForBrowser")}
          </div>
          <button
            type="button"
            onClick={cancelConnect}
            className="h-9 shrink-0 rounded-lg border border-[var(--border)] px-3 text-sm text-[var(--muted)] transition-colors hover:text-[var(--text)]"
          >
            {t("providers.cancel")}
          </button>
        </div>
      ) : !isGoogleFamily ? (
        <button
          type="button"
          onClick={() => void connect()}
          className="flex h-9 w-full items-center justify-center gap-2 rounded-lg bg-[var(--text)] px-3 text-sm font-medium text-[var(--bg)] transition-opacity hover:opacity-90"
        >
          {t("providers.signIn")}
        </button>
      ) : (
        <button
          type="button"
          onClick={() => void connect()}
          className="flex h-9 w-full items-center justify-center gap-2 rounded-lg bg-white px-3 text-sm font-medium text-gray-900 transition-opacity hover:opacity-90"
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
      <p className="mt-1.5 text-xs text-[var(--muted)]">
        {t("providers.oauthHint")}
      </p>
    </div>
  );
}
