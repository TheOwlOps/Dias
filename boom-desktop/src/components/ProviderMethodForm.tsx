/**
 * ProviderMethodForm — the form for ONE access method of a vendor
 * (its API-key method or one of its OAuth variants), split into the
 * scrollable sections (Connection / Models & reasoning / Endpoint)
 * and the sticky action bar (Test / Save + result area) that the
 * detail pane pins to its bottom.
 *
 * Save/test go through `useMethodActions`; the parent owns the row
 * state and the saved-snapshot bookkeeping.
 */
import { useCallback } from "react";
import {
  Check,
  CheckCircle2,
  Eye,
  EyeOff,
  KeyRound,
  List,
  Loader2,
  Plug,
  RotateCcw,
  Save,
  XCircle,
} from "lucide-react";
import { API_BASE, apiAuthHeaders } from "../lib/api";
import { useLanguage } from "../lib/language";
import { useSavedTick } from "../lib/useSavedTick";
import { OAuthConnect } from "./OAuthConnect";
import {
  isOAuthId,
  type ProviderMeta,
  type RowState,
} from "./providerSettingsModel";

export const inputCls =
  "h-9 w-full rounded-lg border border-[var(--border)] bg-[var(--surface)] px-3 text-sm text-[var(--text)] placeholder:text-[var(--muted)] focus:border-[var(--accent)] focus:outline-none";
export const labelCls = "mb-1.5 block text-xs font-medium text-[var(--text)]";
export const hintCls = "mt-1.5 text-[11px] leading-relaxed text-[var(--muted)]";
const sectionTitleCls =
  "text-[11px] font-semibold uppercase tracking-wider text-[var(--muted)]";

export interface MethodActions {
  /** Edit the row; any edit clears the saved tick. */
  set: (patch: Partial<RowState>) => void;
  saved: boolean;
  handleSave: () => Promise<void>;
  handleTest: () => Promise<void>;
}

export function useMethodActions({
  meta,
  row,
  onChange,
  onSaved,
}: {
  meta: ProviderMeta;
  row: RowState;
  onChange: (patch: Partial<RowState>) => void;
  onSaved: (id: string, snapshot: RowState) => void;
}): MethodActions {
  const { t } = useLanguage();
  /** In-place saved tick on the Save button — no toast for saves. */
  const { saved, markSaved, resetSaved } = useSavedTick();
  // Every form edit flows through `set`: any edit after a save clears
  // the saved tick (the form is dirty again). handleSave re-arms the
  // tick via markSaved() AFTER its own final set() call below.
  const set = useCallback(
    (patch: Partial<RowState>) => {
      resetSaved();
      onChange(patch);
    },
    [onChange, resetSaved],
  );

  /** Persist the current form values; returns true when the save succeeded. */
  const saveConfig = useCallback(async (): Promise<boolean> => {
    set({ saving: true, error: null });
    try {
      // The backend is the only persistence layer (writes
      // ~/.boom/providers.json 0600). Nothing is cached in localStorage —
      // an API key there would be readable by any JS in the webview.
      // An untouched key input sends "" — the backend keeps the stored key
      // (sentinel "keep existing").
      const res = await fetch(`${API_BASE}/api/providers/config`, {
        method: "POST",
        headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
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
  }, [meta.id, meta.show_base_url, row.apiKey, row.baseUrl, row.effort, row.model, set, t]);

  const handleSave = useCallback(async (): Promise<void> => {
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
  }, [markSaved, meta.id, onSaved, row, saveConfig, set, t]);

  const handleTest = useCallback(async (): Promise<void> => {
    // Test is a DRY RUN: it probes the values currently in the form
    // through /api/providers/test-config, which never persists
    // anything — the stored config and the active provider stay
    // untouched whether the probe passes or fails. Save (and only
    // Save) stores the form values and switches the chat provider.
    set({ conn: "testing", connMessage: null, error: null });
    try {
      const res = await fetch(`${API_BASE}/api/providers/test-config`, {
        method: "POST",
        headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
        body: JSON.stringify({
          provider_id: meta.id,
          api_key: row.apiKey,
          model: row.model,
          base_url: meta.show_base_url ? row.baseUrl : undefined,
        }),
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
  }, [meta.id, meta.show_base_url, row, set, t]);

  return { set, saved, handleSave, handleTest };
}

/* ------------------------------------------------------------------ */
/* Sections (scrollable part of the detail pane)                       */
/* ------------------------------------------------------------------ */

export function MethodSections({
  meta,
  row,
  set,
  ollamaRunning,
  oauthConnected,
  oauthExpiresAt,
}: {
  meta: ProviderMeta;
  row: RowState;
  set: (patch: Partial<RowState>) => void;
  /** From GET /api/providers/ollama/status; null = not probed / failed. */
  ollamaRunning: boolean | null;
  /** From our own GET /api/oauth/{id}/status probe (display only —
   *  OAuthConnect runs its own identical probe for its state machine). */
  oauthConnected: boolean;
  oauthExpiresAt: number | undefined;
}) {
  const { t } = useLanguage();
  const isOAuth = isOAuthId(meta.id);
  const inList = meta.models.includes(row.model);
  const showCustomInput =
    meta.models.length === 0 ||
    row.customModel ||
    (row.model !== "" && !inList);

  return (
    <div className="space-y-6">
      {(isOAuth || meta.needs_key || meta.id === "ollama") && (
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
          {isOAuth && oauthConnected && oauthExpiresAt !== undefined && (
            <p className={hintCls}>
              {t("providers.oauthExpires", {
                date: new Date(oauthExpiresAt * 1000).toLocaleString(),
              })}
            </p>
          )}
          {meta.id === "antigravity" && (
            <p className={hintCls}>{t("providers.antigravityNote")}</p>
          )}
          {meta.needs_key && (
            <div className={isOAuth ? "mt-4" : undefined}>
              <label className={labelCls} htmlFor={`${meta.id}-key`}>
                {t("providers.apiKey")}
                {meta.key_hint && (
                  <span className="ml-2 rounded bg-[var(--surface-2)] px-1.5 py-0.5 font-mono text-[11px] text-[var(--success)]">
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
          {meta.id === "ollama" && ollamaRunning !== null && (
            <p className="flex items-center gap-1.5 text-xs text-[var(--muted)]">
              <span
                aria-hidden="true"
                className={`h-2 w-2 shrink-0 rounded-full ${
                  ollamaRunning ? "bg-[var(--success)]" : "bg-[var(--danger)]"
                }`}
              />
              {ollamaRunning
                ? t("providers.ollamaRunning")
                : t("providers.ollamaNotRunning")}
            </p>
          )}
        </section>
      )}

      <section>
        <h5 className={`${sectionTitleCls} mb-3`}>{t("providers.modelSettings")}</h5>
        <div className="grid grid-cols-1 gap-4 sm:grid-cols-[minmax(0,1fr)_185px]">
          <div>
            <label className={labelCls} htmlFor={`${meta.id}-model`}>
              {t("providers.model")}
              {meta.models_source === "live" ? (
                <span className="ml-2 whitespace-nowrap font-medium text-[var(--success)]">
                  ● {t("providers.liveList")}
                </span>
              ) : (
                meta.models.length > 0 && (
                  <span className="ml-2 whitespace-nowrap font-medium text-[var(--muted)]">
                    {t("providers.modelsStatic")}
                  </span>
                )
              )}
            </label>
            {meta.models.length > 0 && !showCustomInput ? (
              <select
                id={`${meta.id}-model`}
                value={inList ? row.model : "__custom"}
                onChange={(e) =>
                  e.target.value === "__custom"
                    ? set({ customModel: true, model: "", conn: "idle" })
                    : set({ customModel: false, model: e.target.value, conn: "idle" })
                }
                className={inputCls}
              >
                {meta.models.map((m) => (
                  <option key={m} value={m}>
                    {m}
                  </option>
                ))}
                {meta.allow_custom_model && (
                  <option value="__custom">{t("providers.customOption")}</option>
                )}
              </select>
            ) : (
              <div className="flex items-center gap-2">
                <input
                  id={`${meta.id}-model`}
                  type="text"
                  value={row.model}
                  onChange={(e) => set({ model: e.target.value, conn: "idle" })}
                  placeholder={t("providers.modelPlaceholder")}
                  autoComplete="off"
                  spellCheck={false}
                  className={inputCls}
                />
                {meta.models.length > 0 && (
                  <button
                    type="button"
                    onClick={() =>
                      set({ customModel: false, model: meta.models[0] ?? "", conn: "idle" })
                    }
                    className="inline-flex h-9 shrink-0 items-center gap-1.5 whitespace-nowrap rounded-lg border border-[var(--border)] bg-[var(--surface)] px-2.5 text-xs font-medium text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
                  >
                    <List className="h-3.5 w-3.5" aria-hidden="true" />
                    {t("providers.model")}
                  </button>
                )}
              </div>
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
          <div className="flex items-center gap-2">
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
            {meta.default_base_url && row.baseUrl !== meta.default_base_url && (
              <button
                type="button"
                onClick={() => set({ baseUrl: meta.default_base_url, conn: "idle" })}
                title={meta.default_base_url}
                aria-label={t("providers.resetBaseUrl")}
                className="inline-flex h-9 shrink-0 items-center justify-center rounded-lg border border-[var(--border)] bg-[var(--surface)] px-2.5 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
              >
                <RotateCcw className="h-4 w-4" aria-hidden="true" />
              </button>
            )}
          </div>
        </section>
      )}
    </div>
  );
}

/* ------------------------------------------------------------------ */
/* Sticky action bar + result area                                     */
/* ------------------------------------------------------------------ */

function ResultPill({ row }: { row: RowState }) {
  const { t } = useLanguage();
  if (row.conn === "idle") return null;
  if (row.conn === "testing") {
    return (
      <span className="inline-flex shrink-0 items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--surface-2)] px-2.5 py-1 text-xs text-[var(--text)]">
        <Loader2 className="h-3.5 w-3.5 animate-spin" />
        {t("providers.testing")}
      </span>
    );
  }
  const ok = row.conn === "ok";
  return (
    <span className="inline-flex shrink-0 items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1 text-xs text-[var(--text)]">
      {ok ? (
        <CheckCircle2 className="h-3.5 w-3.5 text-[var(--success)]" />
      ) : (
        <XCircle className="h-3.5 w-3.5 text-[var(--danger)]" />
      )}
      {ok ? t("providers.connected") : t("providers.failed")}
    </span>
  );
}

export function MethodActionBar({
  row,
  dirty,
  actions,
}: {
  row: RowState;
  dirty: boolean;
  actions: MethodActions;
}) {
  const { t } = useLanguage();
  const { saved, handleSave, handleTest } = actions;
  return (
    <div className="shrink-0 border-t border-[var(--border)] bg-[var(--bg)] px-5 py-3">
      <p className="mb-2 text-[11px] leading-relaxed text-[var(--muted)]">
        {t("providers.saveActivatesHint")}
      </p>
      <div className="flex flex-wrap items-start gap-3">
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-2">
          <ResultPill row={row} />
          {/* The backend message renders in full, wrapping — never
              truncated to a tooltip (DESIGN §7). */}
          {row.connMessage && row.conn !== "idle" && (
            <span className="min-w-0 text-xs leading-relaxed text-[var(--muted)]">
              {row.connMessage}
            </span>
          )}
          {dirty && (
            <span className="inline-flex items-center gap-1 text-xs text-[var(--warning)]">
              <span aria-hidden="true" className="h-1.5 w-1.5 rounded-full bg-[var(--warning)]" />
              {t("providers.unsavedChanges")}
            </span>
          )}
        </div>
        <button
          type="button"
          onClick={() => void handleTest()}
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
          onClick={() => void handleSave()}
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
        <p
          role="alert"
          className="mt-3 rounded-lg border border-[var(--danger)] bg-[var(--surface-2)] px-3 py-2 text-xs leading-relaxed text-[var(--text)]"
        >
          {row.error}
        </p>
      )}
    </div>
  );
}
