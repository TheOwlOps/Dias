import { useEffect, useRef, useState } from "react";
import { Check, ChevronDown, Cpu } from "lucide-react";
import { API_BASE, apiAuthHeaders } from "../lib/api";
import { useLanguage } from "../lib/language";

interface ProviderInfo {
  id: string;
  name: string;
  models: string[];
  has_key: boolean;
}

interface ActiveConfig {
  provider_id: string | null;
  model: string | null;
}

/**
 * Provider + model switcher.
 *
 * `compact` mode: a small icon button designed to sit inside the chat
 * composer. Shows a dot for the active provider's status; click opens
 * a dropdown to switch provider and model.
 */
export function ProviderSwitcher({ compact = false }: { compact?: boolean }) {
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [active, setActive] = useState<ActiveConfig>({ provider_id: null, model: null });
  const [open, setOpen] = useState(false);
  const [switching, setSwitching] = useState(false);
  const { t } = useLanguage();
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    void apiAuthHeaders()
      .then((h) => fetch(`${API_BASE}/api/providers`, { headers: { ...h } }))
      .then((r) => (r.ok ? r.json() : Promise.reject()))
      .then((body: { providers?: ProviderInfo[]; active?: string | null }) => {
        setProviders(body.providers ?? []);
        const activeId = body.active ?? null;
        if (activeId) {
          const p = (body.providers ?? []).find((x) => x.id === activeId);
          setActive({ provider_id: activeId, model: p?.models[0] ?? null });
        } else {
          setActive({ provider_id: null, model: null });
        }
      })
      .catch(() => {});
  }, []);

  useEffect(() => {
    if (!open) return;
    const onClick = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", onClick);
    return () => document.removeEventListener("mousedown", onClick);
  }, [open ]);

  const activeProvider = providers.find((p) => p.id === active.provider_id);

  const [customModel, setCustomModel] = useState("");

  const switchTo = async (providerId: string, model: string) => {
    if (switching) return;
    setSwitching(true);
    try {
      const res = await fetch(`${API_BASE}/api/providers/config`, {
        method: "POST",
        headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
        body: JSON.stringify({ provider_id: providerId, api_key: "", model }),
      });
      if (res.ok) {
        setActive({ provider_id: providerId, model });
      }
    } catch {
      // Ignore — the error surfaces in Settings.
    } finally {
      setSwitching(false);
      setOpen(false);
    }
  };

  // Compact mode: icon button for inside the composer.
  if (compact) {
    const hasKey = activeProvider?.has_key ?? false;
    return (
      <div ref={ref} className="relative shrink-0">
        <button
          type="button"
          onClick={() => setOpen((o) => !o)}
          className="flex h-8 w-8 items-center justify-center rounded-full text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
          aria-label={activeProvider ? `AI: ${activeProvider.name}${active.model ? ` (${active.model})` : ""} — ${t("providers.clickToSwitch")}` : t("providers.noProviderAria")}
          aria-expanded={open}
          title={activeProvider ? `${activeProvider.name}${active.model ? ` · ${active.model}` : ""}` : t("providers.noProvider")}
        >
          <span className="relative">
            <Cpu size={16} aria-hidden="true" />
            <span
              className={`absolute -right-0.5 -top-0.5 h-2 w-2 rounded-full border border-[var(--bg)] ${hasKey ? "bg-green-500" : "bg-gray-400"}`}
              aria-hidden="true"
            />
          </span>
        </button>

        {open && (
          <div className="absolute bottom-full left-0 z-50 mb-2 max-h-80 w-64 overflow-y-auto rounded-xl border border-[var(--border)] bg-[var(--surface)] shadow-xl">
            <div className="px-3 py-2 text-[11px] font-semibold uppercase tracking-wide text-[var(--muted)]">
              {t("providers.aiProviderAndModel")}
            </div>
            {providers.map((p) => (
              <div key={p.id}>
                <div className="flex items-center gap-2 px-3 pt-2 pb-1">
                  <span className={`h-2 w-2 shrink-0 rounded-full ${p.has_key ? "bg-green-500" : "bg-gray-400"}`} />
                  <span className="text-xs font-semibold text-[var(--muted)]">{p.name}</span>
                </div>
                {p.models.length === 0 ? (
                  <div className="px-3 py-1.5 pl-7">
                    <div className="flex gap-1.5">
                      <input
                        type="text"
                        value={p.id === active.provider_id ? (customModel || active.model || "") : customModel}
                        onChange={(e) => setCustomModel(e.target.value)}
                        placeholder={t("providers.modelNamePlaceholder")}
                        className="min-w-0 flex-1 rounded-md border border-[var(--border)] bg-[var(--bg)] px-2 py-1 font-mono text-[13px] text-[var(--text)] placeholder:text-[var(--muted)] focus:border-[var(--text)] focus:outline-none"
                        onKeyDown={(e) => {
                          if (e.key === "Enter" && customModel.trim()) {
                            void switchTo(p.id, customModel.trim());
                          }
                        }}
                      />
                      <button
                        type="button"
                        onClick={() => customModel.trim() && void switchTo(p.id, customModel.trim())}
                        disabled={switching || !customModel.trim()}
                        className="shrink-0 rounded-md bg-[var(--text)] px-2 py-1 text-xs font-medium text-[var(--bg)] disabled:opacity-50"
                      >
                        {t("providers.set")}
                      </button>
                    </div>
                    {p.id === active.provider_id && active.model && (
                      <div className="mt-1 flex items-center gap-1 text-xs text-[var(--muted)]">
                        <Check size={12} aria-hidden="true" className="text-green-500" />
                        <span className="truncate font-mono">{active.model}</span>
                      </div>
                    )}
                  </div>
                ) : (
                  p.models.map((m) => {
                    const isActive = p.id === active.provider_id && m === active.model;
                    return (
                      <button
                        key={m}
                        type="button"
                        onClick={() => void switchTo(p.id, m)}
                        disabled={switching}
                        className="flex w-full items-center gap-2 px-3 py-1.5 pl-7 text-left text-sm text-[var(--text)] transition-colors hover:bg-[var(--surface-2)] disabled:opacity-50"
                      >
                        <span className="flex-1 truncate font-mono text-[13px]">{m}</span>
                        {isActive && <Check size={14} aria-hidden="true" className="shrink-0 text-green-500" />}
                      </button>
                    );
                  })
                )}
              </div>
            ))}
            {providers.length === 0 && (
              <div className="px-3 py-2 text-sm text-[var(--muted)]">{t("providers.noneConfigured")}</div>
            )}
          </div>
        )}
      </div>
    );
  }

  // Full pill mode (legacy, above composer).
  const label = activeProvider
    ? `${activeProvider.name}${active.model ? ` · ${active.model}` : ""}`
    : t("providers.noProvider");

  return (
    <div ref={ref} className="relative">
      <button
        type="button"
        onClick={() => setOpen((o) => !o)}
        className="inline-flex items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--surface)] px-3 py-1.5 text-xs text-[var(--muted)] transition-all hover:border-[var(--text)] hover:text-[var(--text)]"
        aria-label={t("chat.switchProvider")}
        aria-expanded={open}
      >
        <Cpu size={13} aria-hidden="true" />
        <span className="max-w-[180px] truncate font-medium">{label}</span>
        <ChevronDown size={13} aria-hidden="true" className={`transition-transform ${open ? "rotate-180" : ""}`} />
      </button>

      {open && (
        <div className="absolute bottom-full left-0 z-50 mb-2 max-h-80 w-64 overflow-y-auto rounded-xl border border-[var(--border)] bg-[var(--surface)] shadow-xl">
          <div className="px-3 py-2 text-[11px] font-semibold uppercase tracking-wide text-[var(--muted)]">
            {t("providers.aiProviderAndModel")}
          </div>
          {providers.map((p) => (
            <div key={p.id}>
              <div className="flex items-center gap-2 px-3 pt-2 pb-1">
                <span className={`h-2 w-2 shrink-0 rounded-full ${p.has_key ? "bg-green-500" : "bg-gray-400"}`} />
                <span className="text-xs font-semibold text-[var(--muted)]">{p.name}</span>
              </div>
              {p.models.length === 0 ? (
                <div className="px-3 py-1.5 pl-7">
                  <div className="flex gap-1.5">
                    <input
                      type="text"
                      value={p.id === active.provider_id ? (customModel || active.model || "") : customModel}
                      onChange={(e) => setCustomModel(e.target.value)}
                      placeholder={t("providers.modelNamePlaceholder")}
                      className="min-w-0 flex-1 rounded-md border border-[var(--border)] bg-[var(--bg)] px-2 py-1 font-mono text-[13px] text-[var(--text)] placeholder:text-[var(--muted)] focus:border-[var(--text)] focus:outline-none"
                      onKeyDown={(e) => {
                        if (e.key === "Enter" && customModel.trim()) {
                          void switchTo(p.id, customModel.trim());
                        }
                      }}
                    />
                    <button
                      type="button"
                      onClick={() => customModel.trim() && void switchTo(p.id, customModel.trim())}
                      disabled={switching || !customModel.trim()}
                      className="shrink-0 rounded-md bg-[var(--text)] px-2 py-1 text-xs font-medium text-[var(--bg)] disabled:opacity-50"
                    >
                      {t("providers.set")}
                    </button>
                  </div>
                  {p.id === active.provider_id && active.model && (
                    <div className="mt-1 flex items-center gap-1 text-xs text-[var(--muted)]">
                      <Check size={12} aria-hidden="true" className="text-green-500" />
                      <span className="truncate font-mono">{active.model}</span>
                    </div>
                  )}
                </div>
              ) : (
                p.models.map((m) => {
                  const isActive = p.id === active.provider_id && m === active.model;
                  return (
                    <button
                      key={m}
                      type="button"
                      onClick={() => void switchTo(p.id, m)}
                      disabled={switching}
                      className="flex w-full items-center gap-2 px-3 py-1.5 pl-7 text-left text-sm text-[var(--text)] transition-colors hover:bg-[var(--surface-2)] disabled:opacity-50"
                    >
                      <span className="flex-1 truncate font-mono text-[13px]">{m}</span>
                      {isActive && <Check size={14} aria-hidden="true" className="shrink-0 text-green-500" />}
                    </button>
                  );
                })
              )}
            </div>
          ))}
          {providers.length === 0 && (
            <div className="px-3 py-2 text-sm text-[var(--muted)]">{t("providers.noneConfigured")}</div>
          )}
        </div>
      )}
    </div>
  );
}
