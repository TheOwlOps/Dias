import { useEffect, useRef, useState } from "react";
import { Check, ChevronDown, FileUp, FolderUp, Mic, Plus } from "lucide-react";
import { API_BASE } from "../lib/api";
import { useLanguage } from "../lib/language";

interface ProviderInfo {
  id: string;
  name: string;
  models: string[];
  has_key: boolean;
  effort?: string | null;
}

type Effort = "low" | "medium" | "high";

/** Locale dict dot-paths for the effort labels (read-only display). */
function effortLabelKey(id: Effort): string {
  return `composer.effort${id[0].toUpperCase()}${id.slice(1)}`;
}

/**
 * Composer "+" button only (pill moved to header).
 * Click to open the menu: add file/folder, switch model.
 * Effort is per-provider (Settings → Providers), never set here.
 */
export function ComposerMenuWithPill() {
  const [open, setOpen] = useState(false);
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [activeProvider, setActiveProvider] = useState<string | null>(null);
  const [activeModel, setActiveModel] = useState<string | null>(null);
  const [providerName, setProviderName] = useState<string | null>(null);
  const { t } = useLanguage();
  const [switching, setSwitching] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const fileRef = useRef<HTMLInputElement>(null);

  const load = () => {
    fetch(`${API_BASE}/api/providers`)
      .then((r) => (r.ok ? r.json() : Promise.reject()))
      .then((body: { providers?: ProviderInfo[]; active?: string | null }) => {
        setProviders(body.providers ?? []);
        const activeId = body.active ?? null;
        setActiveProvider(activeId);
        if (activeId) {
          const p = (body.providers ?? []).find((x) => x.id === activeId);
          setActiveModel(p?.models[0] ?? activeId);
          setProviderName(p?.name ?? null);
        } else {
          setActiveModel(null);
          setProviderName(null);
        }
      })
      .catch(() => {});
  };

  useEffect(() => {
    load();
    const id = setInterval(load, 5000);
    const onOpenModelMenu = () => setOpen(true);
    window.addEventListener("boom:open-model-menu", onOpenModelMenu);
    return () => {
      clearInterval(id);
      window.removeEventListener("boom:open-model-menu", onOpenModelMenu);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    if (!open) return;
    const onClick = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", onClick);
    return () => document.removeEventListener("mousedown", onClick);
  }, [open ]);

  const switchModel = async (providerId: string, model: string) => {
    if (switching) return;
    setSwitching(true);
    try {
      const res = await fetch(`${API_BASE}/api/providers/config`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ provider_id: providerId, api_key: "", model }),
      });
      if (res.ok) {
        setActiveProvider(providerId);
        setActiveModel(model);
        const p = providers.find((x) => x.id === providerId);
        setProviderName(p?.name ?? null);
      }
    } catch {
      // ignore
    } finally {
      setSwitching(false);
    }
  };

  return (
    <div ref={ref} className="relative flex shrink-0 items-center gap-1.5">
      <button
        type="button"
        onClick={() => setOpen((o) => !o)}
        className={`gc-plus-btn flex h-8 w-8 items-center justify-center rounded-full text-[var(--muted)] hover:bg-[var(--surface-2)] hover:text-[var(--text)]${open ? " gc-plus-open" : ""}`}
        aria-label={t("composer.addAttachmentOrChangeModel")}
        aria-expanded={open}
      >
        <Plus size={18} aria-hidden="true" />
      </button>

      <input
        ref={fileRef}
        type="file"
        className="hidden"
        multiple
        accept="image/png,image/jpeg,image/webp,image/gif"
        onChange={(e) => {
          const files = Array.from(e.target.files ?? []);
          e.target.value = "";
          setOpen(false);
          if (files.length > 0) {
            // ChatView owns the attachment state and the send path.
            window.dispatchEvent(
              new CustomEvent("boom:attach-images", { detail: { files } }),
            );
          }
        }}
      />

      {open && (
        <div className="absolute bottom-full left-0 z-50 mb-2 w-72 overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--surface)] shadow-xl">
          <div className="p-1.5">
            <button
              type="button"
              onClick={() => fileRef.current?.click()}
              className="flex w-full items-center gap-2.5 rounded-lg px-2.5 py-2 text-left text-sm text-[var(--text)] transition-colors hover:bg-[var(--surface-2)]"
            >
              <FileUp size={16} aria-hidden="true" className="shrink-0 text-[var(--muted)]" />
              <span>{t("composer.addFile")}</span>
            </button>
            <button
              type="button"
              onClick={() => setOpen(false)}
              className="flex w-full items-center gap-2.5 rounded-lg px-2.5 py-2 text-left text-sm text-[var(--text)] transition-colors hover:bg-[var(--surface-2)]"
            >
              <FolderUp size={16} aria-hidden="true" className="shrink-0 text-[var(--muted)]" />
              <span>{t("composer.addFolder")}</span>
            </button>
          </div>

          <div className="border-t border-[var(--border)]" />

          <div className="px-3 py-2 text-[11px] font-semibold uppercase tracking-wide text-[var(--muted)]">
            {t("providers.model")}
          </div>
          <div className="max-h-48 overflow-y-auto p-1.5 pt-0">
            {providers.map((p) => (
              <div key={p.id}>
                <div className="px-2.5 pb-0.5 pt-1 text-[11px] font-medium text-[var(--muted)]">
                  {p.name}
                </div>
                {p.models.length === 0 ? (
                  <button
                    type="button"
                    onClick={() => setOpen(false)}
                    disabled={switching}
                    className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-sm text-[var(--text)] transition-colors hover:bg-[var(--surface-2)] disabled:opacity-50"
                  >
                    <span className="flex-1 truncate font-mono text-[13px]">
                      {p.id === activeProvider && activeModel ? activeModel : t("composer.notConfigured")}
                    </span>
                    {p.id === activeProvider && <Check size={14} aria-hidden="true" className="shrink-0 text-green-500" />}
                  </button>
                ) : (
                  p.models.map((m) => {
                    const isActive = p.id === activeProvider && m === activeModel;
                    return (
                      <button
                        key={`${p.id}-${m}`}
                        type="button"
                        onClick={() => {
                          void switchModel(p.id, m);
                          setOpen(false);
                        }}
                        disabled={switching}
                        className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-sm text-[var(--text)] transition-colors hover:bg-[var(--surface-2)] disabled:opacity-50"
                      >
                        <span className="flex-1 truncate font-mono text-[13px]">{m}</span>
                        {isActive && <Check size={14} aria-hidden="true" className="shrink-0 text-green-500" />}
                      </button>
                    );
                  })
                )}
              </div>
            ))}
          </div>

        </div>
      )}
    </div>
  );
}

export type ComposerMode = "chat" | "cowork";

/**
 * Mode switch inside the composer (Claude-Code style chips):
 * Chat = fast reply, no tools. Cowork = full agent loop with tools.
 * The mode is sent with every turn and enforced by the backend.
 */
export function ComposerModeChips({
  mode,
  onChange,
}: {
  mode: ComposerMode;
  onChange: (m: ComposerMode) => void;
}) {
  const { t } = useLanguage();
  const chip = (m: ComposerMode, label: string) => (
    <button
      key={m}
      type="button"
      className={`gc-mode-chip${mode === m ? " gc-mode-chip-active" : ""}`}
      onClick={() => onChange(m)}
      aria-pressed={mode === m}
    >
      {label}
    </button>
  );
  return (
    <div className="gc-mode-chips" role="group" aria-label="Mode">
      {chip("chat", t("composer.modeChat"))}
      {chip("cowork", t("composer.modeCowork"))}
    </div>
  );
}

/**
 * Voice button — reserved slot for a future voice model (Son will wire
 * one later). Honest placeholder: clicking explains it's not connected
 * yet instead of pretending to record.
 */
export function ComposerVoiceButton() {
  const [showHint, setShowHint] = useState(false);
  const { t } = useLanguage();
  useEffect(() => {
    if (!showHint) return;
    const id = setTimeout(() => setShowHint(false), 2600);
    return () => clearTimeout(id);
  }, [showHint]);
  return (
    <div className="relative flex shrink-0 items-center">
      <button
        type="button"
        className="gc-voice-btn"
        onClick={() => setShowHint((v) => !v)}
        aria-label={t("composer.voice")}
        title={t("composer.voice")}
      >
        <Mic size={16} aria-hidden="true" />
      </button>
      {showHint && <div className="gc-voice-hint">{t("composer.voiceSoon")}</div>}
    </div>
  );
}

/**
 * Compact provider chip INSIDE the composer's bottom bar (right side):
 * "antigra · Medium ▾" in small muted text, Claude-Code style. Clicking
 * opens the + menu's model list so the user can switch.
 */
export function ComposerProviderChip() {
  const [activeProvider, setActiveProvider] = useState<string | null>(null);
  const [activeModel, setActiveModel] = useState<string | null>(null);
  const [providerName, setProviderName] = useState<string | null>(null);
  const [effort, setEffort] = useState<string | null>(null);
  const { t } = useLanguage();

  useEffect(() => {
    const load = () => {
      fetch(`${API_BASE}/api/providers`)
        .then((r) => (r.ok ? r.json() : Promise.reject()))
        .then((body: { providers?: ProviderInfo[]; active?: string | null }) => {
          const activeId = body.active ?? null;
          setActiveProvider(activeId);
          if (activeId) {
            const p = (body.providers ?? []).find((x) => x.id === activeId);
            setActiveModel(
              (p as { saved_model?: string | null })?.saved_model ??
                p?.models[0] ??
                activeId,
            );
            setProviderName(p?.name ?? null);
            setEffort(p?.effort ?? null);
          } else {
            setActiveModel(null);
            setProviderName(null);
            setEffort(null);
          }
        })
        .catch(() => {});
    };
    load();
    const id = setInterval(load, 5000);
    return () => clearInterval(id);
  }, []);

  if (!activeProvider || !activeModel) return null;
  const shortProvider = (providerName ?? activeProvider).split(" (")[0];
  return (
    <button
      type="button"
      className="gc-provider-chip"
      onClick={() =>
        window.dispatchEvent(new CustomEvent("boom:open-model-menu"))
      }
      title={`${shortProvider} · ${activeModel}`}
    >
      <span className="gc-provider-model">{activeModel}</span>
      {effort && (
        <>
          <span className="gc-provider-dot" aria-hidden="true">·</span>
          <span>{t(effortLabelKey(effort as Effort))}</span>
        </>
      )}
      <ChevronDown size={11} aria-hidden="true" />
    </button>
  );
}

/**
 * Standalone model/effort pill for the chat header (Grok-style).
 * Clicking opens the same menu as the composer + button.
 */
export function HeaderModelPill() {
  const [open, setOpen] = useState(false);
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [activeProvider, setActiveProvider] = useState<string | null>(null);
  const [activeModel, setActiveModel] = useState<string | null>(null);
  const [providerName, setProviderName] = useState<string | null>(null);
  /** Provider-configured effort (Settings → Providers). Read-only here. */
  const [providerEffort, setProviderEffort] = useState<string | null>(null);
  const { t } = useLanguage();
  const [switching, setSwitching] = useState(false);
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const load = () => {
      fetch(`${API_BASE}/api/providers`)
        .then((r) => (r.ok ? r.json() : Promise.reject()))
        .then((body: { providers?: ProviderInfo[]; active?: string | null }) => {
          const activeId = body.active ?? null;
          setActiveProvider(activeId);
          if (activeId) {
            const p = (body.providers ?? []).find((x) => x.id === activeId);
            setProviders(body.providers ?? []);
            setActiveModel((p as { saved_model?: string | null })?.saved_model ?? p?.models[0] ?? activeId);
            setProviderName(p?.name ?? null);
            setProviderEffort(p?.effort ?? null);
          }
        })
        .catch(() => {});
    };
    load();
    const id = setInterval(load, 5000);
    return () => clearInterval(id);
  }, []);

  useEffect(() => {
    if (!open) return;
    const onClick = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", onClick);
    return () => document.removeEventListener("mousedown", onClick);
  }, [open ]);

  const switchModel = async (providerId: string, model: string) => {
    if (switching) return;
    setSwitching(true);
    try {
      const res = await fetch(`${API_BASE}/api/providers/config`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ provider_id: providerId, api_key: "", model }),
      });
      if (res.ok) {
        setActiveProvider(providerId);
        setActiveModel(model);
        const p = providers.find((x) => x.id === providerId);
        setProviderName(p?.name ?? null);
      }
    } catch { /* ignore */ } finally { setSwitching(false); }
  };

  if (!activeModel) return null;

  return (
    <div ref={ref} className="relative">
      <button
        type="button"
        onClick={() => setOpen((o) => !o)}
        className="inline-flex items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1 text-xs text-[var(--text)] transition-colors hover:border-[var(--text)]"
        title={providerEffort ? `${providerName ?? ""} · ${t("composer.effortLevel")}: ${t(effortLabelKey(providerEffort as Effort))}` : (providerName ?? "")}
        aria-expanded={open}
      >
        <span className="max-w-[120px] truncate font-mono font-medium">{activeModel}</span>
        {providerName && providerName.toLowerCase() !== activeModel.toLowerCase() && (
          <span className="rounded bg-[var(--text)] px-1 py-px text-[10px] font-semibold text-[var(--bg)]">
            {providerName.split(" ")[0]}
          </span>
        )}
        {providerEffort && (
          <span className="capitalize text-[var(--muted)]">{t(effortLabelKey(providerEffort as Effort))}</span>
        )}
      </button>

      {open && (
        <div className="absolute left-0 top-full z-50 mt-2 w-72 overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--surface)] shadow-xl">
          <div className="px-3 py-2 text-[11px] font-semibold uppercase tracking-wide text-[var(--muted)]">
            {t("providers.model")}
          </div>
          <div className="max-h-48 overflow-y-auto p-1.5 pt-0">
            {providers.map((p) => (
              <div key={p.id}>
                <div className="px-2.5 pb-0.5 pt-1 text-[11px] font-medium text-[var(--muted)]">{p.name}</div>
                {p.models.length === 0 ? (
                  <div className="px-2.5 py-1.5 text-sm text-[var(--muted)]">
                    {p.id === activeProvider && activeModel ? <span className="font-mono text-[13px] text-[var(--text)]">{activeModel}</span> : t("composer.notConfigured")}
                  </div>
                ) : p.models.map((m) => {
                  const isActive = p.id === activeProvider && m === activeModel;
                  return (
                    <button
                      key={`${p.id}-${m}`}
                      type="button"
                      onClick={() => { void switchModel(p.id, m); setOpen(false); }}
                      disabled={switching}
                      className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-sm text-[var(--text)] transition-colors hover:bg-[var(--surface-2)] disabled:opacity-50"
                    >
                      <span className="flex-1 truncate font-mono text-[13px]">{m}</span>
                      {isActive && <Check size={14} aria-hidden="true" className="shrink-0 text-green-500" />}
                    </button>
                  );
                })}
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  );
}
