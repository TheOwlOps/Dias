import { useCallback, useEffect, useRef, useState } from "react";
import { AlertTriangle, ChevronLeft, Loader2, Search, Settings2 } from "lucide-react";
import { API_BASE, apiAuthHeaders, getOllamaStatus } from "../lib/api";
import {
  healthState,
  humanizeProviderError,
  useProviderHealth,
  type ProviderHealthEntry,
} from "../lib/providerHealth";
import { useLanguage } from "../lib/language";
import ProviderLogo from "./ProviderLogo";
import {
  MethodActionBar,
  MethodSections,
  useMethodActions,
} from "./ProviderMethodForm";
import {
  buildVendors,
  defaultMethodId,
  initialRow,
  isDirty,
  isOAuthId,
  methodBadgeKind,
  methodSegmentLabelKey,
  vendorBadgeKind,
  vendorCaption,
  vendorConfigured,
  vendorIsActive,
  VENDOR_OF_METHOD,
  type BadgeKind,
  type ProviderMeta,
  type ProvidersResponse,
  type RowState,
  type VendorGroup,
} from "./providerSettingsModel";

/* ------------------------------------------------------------------ */
/* Container width (container-driven breakpoints, DESIGN §2)           */
/* ------------------------------------------------------------------ */

type LayoutMode = "wide" | "compact" | "drill";

function useContainerWidth(ref: React.RefObject<HTMLDivElement | null>) {
  const [width, setWidth] = useState(1024);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const update = () => setWidth(el.clientWidth || 1024);
    update();
    if (typeof ResizeObserver !== "undefined") {
      const ro = new ResizeObserver(update);
      ro.observe(el);
      return () => ro.disconnect();
    }
    window.addEventListener("resize", update);
    return () => window.removeEventListener("resize", update);
  }, [ref]);
  return width;
}

function layoutMode(width: number): LayoutMode {
  if (width >= 900) return "wide";
  if (width >= 560) return "compact";
  return "drill";
}

/* ------------------------------------------------------------------ */
/* Status badge — one vocabulary everywhere (DESIGN §5)                */
/* ------------------------------------------------------------------ */

const BADGE_DOT: Record<BadgeKind, string> = {
  connected: "bg-[var(--success)]",
  keySaved: "bg-[var(--success)]",
  configured: "bg-[var(--warning)]",
  notConfigured: "bg-[var(--border)]",
};

function StatusBadge({ kind, compact = false }: { kind: BadgeKind; compact?: boolean }) {
  const { t } = useLanguage();
  const label =
    kind === "connected"
      ? t("providers.connected")
      : kind === "keySaved"
        ? t("providers.keySaved")
        : kind === "configured"
          ? t("providers.configured")
          : t("providers.notConfigured");
  return (
    <span className="inline-flex shrink-0 items-center gap-1.5 text-xs text-[var(--muted)]">
      <span aria-hidden="true" className={`h-2 w-2 shrink-0 rounded-full ${BADGE_DOT[kind]}`} />
      {/* Compact rows: the badge text (~95px) squeezed the vendor name
          to "An…"/"Cu…" next to the 32px logo, so only the status dot
          is visible; the label stays in the accessibility tree via
          sr-only with identical wording and dot color semantics. */}
      {compact ? <span className="sr-only">{label}</span> : label}
    </span>
  );
}

function ActiveBadge() {
  const { t } = useLanguage();
  return (
    <span className="shrink-0 rounded-full border border-[var(--border)] bg-[var(--surface-2)] px-1.5 py-px text-[10px] font-medium text-[var(--text)]">
      {t("providers.active")}
    </span>
  );
}

/* ------------------------------------------------------------------ */
/* Detail pane for one vendor (header + segments + sections + bar)     */
/* ------------------------------------------------------------------ */

function VendorDetail({
  vendor,
  methodMeta,
  row,
  activeId,
  dirty,
  methodDirty,
  onSelectMethod,
  onChange,
  onSaved,
  ollamaRunning,
  oauthConnected,
  oauthExpiresAt,
  healthEntry,
  showBack,
  onBack,
}: {
  vendor: VendorGroup;
  methodMeta: ProviderMeta;
  row: RowState;
  activeId: string | null;
  dirty: boolean;
  methodDirty: (meta: ProviderMeta) => boolean;
  onSelectMethod: (id: string) => void;
  onChange: (id: string, patch: Partial<RowState>) => void;
  onSaved: (id: string, snapshot: RowState) => void;
  ollamaRunning: boolean | null;
  oauthConnected: boolean;
  oauthExpiresAt: number | undefined;
  healthEntry: ProviderHealthEntry | undefined;
  showBack: boolean;
  onBack: () => void;
}) {
  const { t } = useLanguage();
  const actions = useMethodActions({
    meta: methodMeta,
    row,
    onChange: (patch) => onChange(methodMeta.id, patch),
    onSaved,
  });
  const badge = methodBadgeKind(methodMeta);
  const isActive = vendorIsActive(vendor, activeId);

  return (
    <div className="flex h-full min-h-0 flex-col">
      {showBack && (
        <button
          type="button"
          onClick={onBack}
          className="flex shrink-0 items-center gap-1 border-b border-[var(--border)] px-4 py-2.5 text-left text-[13px] font-medium text-[var(--muted)] transition-colors hover:text-[var(--text)]"
        >
          <ChevronLeft className="h-4 w-4" aria-hidden="true" />
          {t("providers.backToList")}
        </button>
      )}
      <div className="flex shrink-0 items-center gap-3 border-b border-[var(--border)] px-5 py-3.5">
        <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-lg border border-[var(--border)] bg-[var(--surface)]">
          <ProviderLogo providerId={vendor.primary.id} size={19} colored />
        </span>
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2">
            <h4 className="truncate text-sm font-semibold text-[var(--text)]">
              {vendor.name}
            </h4>
            {isActive && <ActiveBadge />}
          </div>
          <p className="truncate font-mono text-[11px] text-[var(--muted)]">
            {methodMeta.id}
          </p>
        </div>
        <span className="flex shrink-0 items-center gap-2">
          <StatusBadge kind={badge} />
          {dirty && (
            <span className="inline-flex items-center gap-1 text-xs text-[var(--warning)]">
              <span aria-hidden="true" className="h-1.5 w-1.5 rounded-full bg-[var(--warning)]" />
              {t("providers.unsavedChanges")}
            </span>
          )}
        </span>
      </div>

      {/* Realtime health (desktop-polish): the core's proxy stats say
          this provider's most recent call failed. One actionable
          sentence; the raw recorded error rides the tooltip only. */}
      {healthEntry && healthState(healthEntry) === "failing" && (
        <p
          role="alert"
          title={healthEntry.lastError ?? undefined}
          className="flex shrink-0 items-start gap-2 border-b border-[var(--border)] bg-[color-mix(in_srgb,var(--danger)_8%,transparent)] px-5 py-2.5 text-[13px] leading-snug text-[var(--danger)]"
        >
          <AlertTriangle className="mt-0.5 h-4 w-4 flex-none" aria-hidden="true" />
          <span>
            {humanizeProviderError(healthEntry.lastError, t)}
            {" · "}
            {t("providers.health.errorsCount", { count: healthEntry.errors })}
          </span>
        </p>
      )}

      {vendor.methods.length > 1 && (
        <div className="shrink-0 border-b border-[var(--border)] px-5 py-3">
          <span className="mb-2 block text-[11px] font-semibold uppercase tracking-wider text-[var(--muted)]">
            {t("providers.accessMethod")}
          </span>
          <div
            role="radiogroup"
            aria-label={t("providers.accessMethod")}
            className="inline-flex max-w-full flex-wrap rounded-lg border border-[var(--border)] bg-[var(--surface)] p-0.5"
          >
            {vendor.methods.map((m) => {
              const selected = m.id === methodMeta.id;
              const labelKey = methodSegmentLabelKey(m);
              const label =
                m.id === "antigravity"
                  ? "Antigravity"
                  : labelKey
                    ? t(labelKey)
                    : m.name;
              const kind = methodBadgeKind(m);
              return (
                <button
                  key={m.id}
                  type="button"
                  role="radio"
                  aria-checked={selected}
                  onClick={() => onSelectMethod(m.id)}
                  className={`inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 text-xs font-medium transition-colors ${
                    selected
                      ? "bg-[var(--surface-2)] text-[var(--text)]"
                      : "text-[var(--muted)] hover:text-[var(--text)]"
                  }`}
                >
                  <span
                    aria-hidden="true"
                    className={`h-1.5 w-1.5 shrink-0 rounded-full ${BADGE_DOT[kind]}`}
                  />
                  {label}
                  {methodDirty(m) && (
                    <span
                      aria-hidden="true"
                      className="h-1.5 w-1.5 shrink-0 rounded-full bg-[var(--warning)]"
                    />
                  )}
                </button>
              );
            })}
          </div>
        </div>
      )}

      <div className="min-h-0 flex-1 overflow-y-auto px-5 py-5">
        <MethodSections
          meta={methodMeta}
          row={row}
          set={actions.set}
          ollamaRunning={ollamaRunning}
          oauthConnected={oauthConnected}
          oauthExpiresAt={oauthExpiresAt}
        />
      </div>
      <MethodActionBar row={row} dirty={dirty} actions={actions} />
    </div>
  );
}

/* ------------------------------------------------------------------ */
/* ProviderSettings — list–detail console                              */
/* ------------------------------------------------------------------ */

type FilterKind = "all" | "configured" | "notConfigured";

export function ProviderSettings() {
  const { t } = useLanguage();
  const rootRef = useRef<HTMLDivElement>(null);
  const width = useContainerWidth(rootRef);
  const mode = layoutMode(width);

  const [metas, setMetas] = useState<ProviderMeta[] | null>(null);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [rows, setRows] = useState<Record<string, RowState>>({});
  const [selectedVendorId, setSelectedVendorId] = useState<string | null>(null);
  const [methodByVendor, setMethodByVendor] = useState<Record<string, string>>({});
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<FilterKind>("all");
  const [drillOpen, setDrillOpen] = useState(false);
  // Live model lists discovered from the provider (plan-scoped). The
  // static def list can't know what an API key vs a Plus/Max plan can
  // use — only the provider can. Fetched when a vendor is selected.
  const [liveModels, setLiveModels] = useState<Record<string, string[]>>({});
  const liveTriedRef = useRef<Set<string>>(new Set());
  // Last loaded/saved snapshot per provider — the dirty baseline.
  const initialRef = useRef<Record<string, RowState>>({});
  const [loadError, setLoadError] = useState<string | null>(null);
  const mounted = useRef(true);
  // Display-only extras (DESIGN §4.1): Ollama daemon state + OAuth
  // sign-in expiry, probed when the relevant method is selected.
  // Realtime per-provider health from the core's proxy stats,
  // polled while this console is mounted (desktop-polish).
  const health = useProviderHealth();
  const [ollamaRunning, setOllamaRunning] = useState<boolean | null>(null);
  const [oauthProbe, setOauthProbe] = useState<{
    id: string;
    connected: boolean;
    expiresAt: number | undefined;
  } | null>(null);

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
      const res = await fetch(`${API_BASE}/api/providers`, {
        headers: { ...(await apiAuthHeaders()) },
      });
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
        setLoadError(null);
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
        setSelectedVendorId((cur) => {
          if (cur) return cur;
          const vendors = buildVendors(parsed.providers);
          const activeVendor = parsed.active
            ? (VENDOR_OF_METHOD[parsed.active] ?? parsed.active)
            : null;
          if (activeVendor && vendors.some((v) => v.id === activeVendor)) {
            return activeVendor;
          }
          const keyed = parsed.providers.find((p) => p.has_key)?.id;
          const keyedVendor = keyed ? (VENDOR_OF_METHOD[keyed] ?? keyed) : null;
          if (keyedVendor && vendors.some((v) => v.id === keyedVendor)) {
            return keyedVendor;
          }
          return vendors[0]?.id ?? null;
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

  const vendors = metas ? buildVendors(metas) : [];
  const selectedVendor =
    vendors.find((v) => v.id === selectedVendorId) ?? null;
  const selectedMethodId = selectedVendor
    ? (() => {
        const chosen = methodByVendor[selectedVendor.id];
        return chosen && selectedVendor.methods.some((m) => m.id === chosen)
          ? chosen
          : defaultMethodId(selectedVendor, activeId);
      })()
    : null;
  const selectedMethodMeta = selectedVendor
    ? (selectedVendor.methods.find((m) => m.id === selectedMethodId) ??
      selectedVendor.primary)
    : null;

  // Discover live models for the selected vendor (all its methods)
  // once per session per provider. Only for configured providers —
  // discovery needs the saved credential.
  useEffect(() => {
    if (!selectedVendor || !metas) return;
    for (const meta of selectedVendor.methods) {
      if (!meta.has_key || liveTriedRef.current.has(meta.id)) continue;
      const id = meta.id;
      liveTriedRef.current.add(id);
      void (async () => {
        try {
          const res = await fetch(`${API_BASE}/api/providers/${id}/models`, {
            headers: { ...(await apiAuthHeaders()) },
          });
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
  }, [selectedVendor, metas]);

  // Ollama daemon probe (display-only) when the Ollama method is shown.
  useEffect(() => {
    if (selectedMethodMeta?.id !== "ollama") return;
    let cancelled = false;
    setOllamaRunning(null);
    void getOllamaStatus()
      .then((s) => {
        if (!cancelled) setOllamaRunning(s.running);
      })
      .catch(() => {
        if (!cancelled) setOllamaRunning(null);
      });
    return () => {
      cancelled = true;
    };
  }, [selectedMethodMeta?.id]);

  // OAuth expiry probe (display-only) when an OAuth method is shown.
  // OAuthConnect keeps its own probe for its state machine; this one
  // only feeds the "Sign-in expires {date}" line (DESIGN §4.1).
  useEffect(() => {
    const id = selectedMethodMeta?.id;
    if (!id || !isOAuthId(id)) {
      setOauthProbe(null);
      return;
    }
    let cancelled = false;
    void (async () => {
      try {
        const res = await fetch(`${API_BASE}/api/oauth/${id}/status`, {
          headers: { ...(await apiAuthHeaders()) },
        });
        if (!res.ok || cancelled) return;
        const body: unknown = await res.json();
        if (cancelled || typeof body !== "object" || body === null) return;
        const b = body as { connected?: unknown; expires_at?: unknown };
        setOauthProbe({
          id,
          connected: Boolean(b.connected),
          expiresAt: typeof b.expires_at === "number" ? b.expires_at : undefined,
        });
      } catch {
        // Display-only: a failed probe just hides the expiry line.
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [selectedMethodMeta?.id]);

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

  const rowDirty = useCallback(
    (meta: ProviderMeta): boolean => {
      const row = rows[meta.id];
      const initial = initialRef.current[meta.id];
      if (!row || !initial) return false;
      return isDirty(row, initial);
    },
    [rows],
  );

  if (loadError) {
    return (
      <div
        ref={rootRef}
        className="rounded-xl border border-[var(--border)] bg-[var(--bg)] p-4 text-sm text-[var(--text)]"
      >
        <p>
          {t("providers.loadFailed")}: {loadError}
        </p>
        <button
          type="button"
          onClick={() => {
            setLoadError(null);
            void loadProviders();
          }}
          className="mt-3 inline-flex h-9 items-center justify-center rounded-lg border border-[var(--border)] bg-[var(--surface)] px-3.5 text-[13px] font-medium text-[var(--text)] transition-colors hover:bg-[var(--surface-2)]"
        >
          {t("common.retry")}
        </button>
      </div>
    );
  }
  if (metas === null) {
    return (
      <div
        ref={rootRef}
        className="flex items-center gap-2 rounded-xl border border-[var(--border)] bg-[var(--surface)] p-4 text-sm text-[var(--muted)]"
      >
        <Loader2 className="h-4 w-4 animate-spin" />
        {t("providers.loading")}
      </div>
    );
  }

  const configuredCount = vendors.filter(vendorConfigured).length;
  const activeMeta = activeId ? metas.find((m) => m.id === activeId) : undefined;

  const q = query.trim().toLowerCase();
  const matchesQuery = (v: VendorGroup): boolean => {
    if (!q) return true;
    if (v.name.toLowerCase().includes(q)) return true;
    return v.methods.some(
      (m) =>
        m.id.toLowerCase().includes(q) ||
        m.models.some((model) => model.toLowerCase().includes(q)) ||
        (liveModels[m.id] ?? []).some((model) =>
          model.toLowerCase().includes(q),
        ),
    );
  };
  const visibleVendors = vendors.filter(
    (v) =>
      matchesQuery(v) &&
      (filter === "all" ||
        (filter === "configured" ? vendorConfigured(v) : !vendorConfigured(v))),
  );

  const withLive = (meta: ProviderMeta): ProviderMeta =>
    liveModels[meta.id]
      ? { ...meta, models: liveModels[meta.id], models_source: "live" }
      : meta;

  const showDetail = mode !== "drill" || drillOpen;

  const listPane = (
    <div
      className={`flex min-h-0 flex-col border-[var(--border)] bg-[var(--surface)] ${
        mode === "drill"
          ? "w-full"
          : mode === "compact"
            ? "w-52 shrink-0 border-r"
            : "w-60 shrink-0 border-r"
      }`}
    >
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
        <div className="mt-2 flex flex-wrap gap-1" role="group" aria-label={t("providers.filterGroup")}>
          {(
            [
              { id: "all", label: t("providers.filterAll") },
              { id: "configured", label: t("providers.configured") },
              { id: "notConfigured", label: t("providers.notConfigured") },
            ] as Array<{ id: FilterKind; label: string }>
          ).map((chip) => (
            <button
              key={chip.id}
              type="button"
              aria-pressed={filter === chip.id}
              onClick={() => setFilter(chip.id)}
              className={`rounded-full border px-2 py-0.5 text-[11px] font-medium transition-colors ${
                filter === chip.id
                  ? "border-[var(--border)] bg-[var(--surface-2)] text-[var(--text)]"
                  : "border-[var(--border)] text-[var(--muted)] hover:text-[var(--text)]"
              }`}
            >
              {chip.label}
            </button>
          ))}
        </div>
      </div>
      <ul className="min-h-0 flex-1 divide-y divide-[var(--border)] overflow-y-auto">
        {visibleVendors.map((vendor) => {
          const selected = vendor.id === selectedVendorId;
          const caption = vendorCaption(vendor);
          const dirty = vendor.methods.some(rowDirty);
          const failing = vendor.methods.some(
            (m) => healthState(health[m.id]) === "failing",
          );
          return (
            <li key={vendor.id}>
              <button
                type="button"
                onClick={() => {
                  setSelectedVendorId(vendor.id);
                  if (mode === "drill") setDrillOpen(true);
                }}
                aria-current={selected ? "true" : undefined}
                aria-label={`${vendor.name} ${t("providers.settingsAria")}`}
                className={`flex w-full items-center gap-2.5 px-3 py-2.5 text-left transition-colors ${
                  selected ? "bg-[var(--surface-2)]" : "hover:bg-[var(--surface-2)]"
                }`}
              >
                <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border border-[var(--border)] bg-[var(--bg)]">
                  <ProviderLogo providerId={vendor.primary.id} size={17} colored />
                </span>
                <span className="min-w-0 flex-1">
                  <span className="flex items-center gap-1.5">
                    <span className="truncate text-[13px] font-medium text-[var(--text)]">
                      {vendor.name}
                    </span>
                    {dirty && (
                      <span
                        aria-hidden="true"
                        className="h-1.5 w-1.5 shrink-0 rounded-full bg-[var(--warning)]"
                      />
                    )}
                  </span>
                  {mode === "wide" && (
                    <span className="block truncate text-[11px] text-[var(--muted)]">
                      {caption || vendor.id}
                    </span>
                  )}
                </span>
                {/* Compact rows drop the Active pill (DESIGN §2:
                    logo + name + badge only) so the vendor name is
                    not squeezed out by pill + badge together. */}
                {mode !== "compact" && vendorIsActive(vendor, activeId) && (
                  <ActiveBadge />
                )}
                {failing && (
                  <span className="inline-flex shrink-0 items-center gap-1.5 text-xs text-[var(--danger)]">
                    <span aria-hidden="true" className="h-2 w-2 shrink-0 rounded-full bg-[var(--danger)]" />
                    {mode !== "compact" && t("providers.health.failing")}
                  </span>
                )}
                <StatusBadge kind={vendorBadgeKind(vendor)} compact={mode === "compact"} />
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
  );

  return (
    <div ref={rootRef} className="flex h-full min-h-0 flex-col">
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

      {/* Master–detail console: height fills the host, panes scroll
          internally (no fixed 500px). */}
      <div className="flex min-h-[440px] flex-1 overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--bg)]">
        {vendors.length === 0 ? (
          <div className="flex w-full flex-col items-center justify-center px-6 py-16 text-center">
            <Settings2 className="h-8 w-8 text-[var(--muted)]" aria-hidden="true" />
            <p className="mt-3 text-sm font-medium text-[var(--text)]">
              {t("providers.emptyTitle")}
            </p>
            <p className="mt-1 max-w-xs text-xs leading-relaxed text-[var(--muted)]">
              {t("providers.emptyHint")}
            </p>
          </div>
        ) : (
          <>
            {/* Drill-in (<560px): exactly one step renders at a time —
                the list is the landing step, a tap opens the detail. */}
            {mode !== "drill" || !showDetail ? listPane : null}
            {mode !== "drill" || showDetail ? (
            <div className="min-w-0 flex-1">
              {selectedVendor && selectedMethodMeta ? (
                <VendorDetail
                  key={selectedMethodMeta.id}
                  vendor={selectedVendor}
                  methodMeta={withLive(selectedMethodMeta)}
                  row={
                    rows[selectedMethodMeta.id] ??
                    initialRow(selectedMethodMeta)
                  }
                  activeId={activeId}
                  dirty={rowDirty(selectedMethodMeta)}
                  methodDirty={rowDirty}
                  onSelectMethod={(id) =>
                    setMethodByVendor((prev) => ({
                      ...prev,
                      [selectedVendor.id]: id,
                    }))
                  }
                  onChange={updateRow}
                  onSaved={handleSaved}
                  ollamaRunning={
                    selectedMethodMeta.id === "ollama" ? ollamaRunning : null
                  }
                  oauthConnected={
                    oauthProbe?.id === selectedMethodMeta.id
                      ? oauthProbe.connected
                      : false
                  }
                  oauthExpiresAt={
                    oauthProbe?.id === selectedMethodMeta.id
                      ? oauthProbe.expiresAt
                      : undefined
                  }
                  healthEntry={health[selectedMethodMeta.id]}
                  showBack={mode === "drill"}
                  onBack={() => setDrillOpen(false)}
                />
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
            ) : null}
          </>
        )}
      </div>
    </div>
  );
}
