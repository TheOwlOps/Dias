/**
 * SettingsModal — consolidated settings and management hub.
 *
 * Replaces the old top-bar tab navigation (Groups, Activity, Bots,
 * Tools, Skills, Settings). Opens as a full-screen modal
 * (full-screen overlay) with a left sidebar for section navigation
 * and the main content area rendering the corresponding component.
 *
 * Sections:
 *   - Appearance / Notifications / About: SettingsPage
 *   - Plugins (Providers / Combos) — Connections moved to the
 *     Marketplace surface (its own tab there)
 *   - Usage: UsageCost
 *   - Browser logins: BrowserLoginsSettings
 */

import { useEffect, useRef, useState } from "react";
import {
  Bell,
  Coins,
  Info,
  KeyRound,
  Palette,
  Plug,
  Radio,

  Search,
  ShieldCheck,
  Users,
  Wrench,
  X,
  type LucideIcon,
} from "lucide-react";
import { BrowserLoginsSettings } from "./BrowserLoginsSettings";
import { UsageCost } from "./UsageCost";
import { ShortcutHint } from "./ShortcutHint";
import ComboSettings from "./ComboSettings";
import SettingsPage from "./SettingsPage";
import { ProviderSettings } from "./ProviderSettings";
import { useLanguage } from "../lib/language";

export type SettingsSection =
  | "plugins"
  | "providers"
  | "appearance"
  | "notifications"
  | "about"
  | "usage"
  | "browserLogins";

const SECTIONS: Array<{
  id: SettingsSection;
  icon: LucideIcon;
  keywords: string[];
}> = [
  { id: "plugins", icon: Plug, keywords: ["plugin", "plugins", "provider", "api key", "model", "llm", "openai", "anthropic", "tool", "function", "mcp", "combo", "fallback", "round robin"] },
  { id: "appearance", icon: Palette, keywords: ["theme", "appearance", "font", "dark", "light"] },
  { id: "notifications", icon: Bell, keywords: ["notification", "sound", "alert"] },
  { id: "about", icon: Info, keywords: ["about", "version", "update"] },
  { id: "usage", icon: Coins, keywords: ["usage", "cost", "price", "tokens", "billing", "chi phi"] },
  { id: "browserLogins", icon: KeyRound, keywords: ["browser", "login", "password", "saved logins", "website", "sign in", "trinh duyet", "dang nhap", "mat khau"] },
];

/** Localized display label for a section (labels live in `settings.sections`). */
function sectionLabel(t: (key: string) => string, id: SettingsSection): string {
  return t(`settings.sections.${id}`);
}

/** localStorage key for the last section the user visited in Settings. */
export const SETTINGS_LAST_SECTION_KEY = "boom.settings.lastSection";

const SECTION_IDS: ReadonlySet<string> = new Set([
  "plugins",
  "providers",
  "appearance",
  "notifications",
  "about",
  "usage",
  "browserLogins",
]);

export function isSettingsSection(v: unknown): v is SettingsSection {
  return typeof v === "string" && SECTION_IDS.has(v);
}

/**
 * Where Settings lands on open (Wave 0 item 6): an explicitly
 * requested section (command palette / deep link) always wins; else
 * the last section the user visited, persisted client-side; else
 * Appearance — never Providers (API-key management) as the front
 * door. "providers" is the Plugins sub-tab's alias: both land on the
 * Plugins section. Exported for tests.
 */
export function resolveSettingsLanding(
  explicit: SettingsSection | undefined,
  stored: string | null,
): SettingsSection {
  if (explicit) return explicit;
  if (isSettingsSection(stored)) return stored;
  return "appearance";
}

function readStoredSection(): string | null {
  try {
    return localStorage.getItem(SETTINGS_LAST_SECTION_KEY);
  } catch {
    return null;
  }
}

function persistSection(id: SettingsSection): void {
  try {
    localStorage.setItem(SETTINGS_LAST_SECTION_KEY, id);
  } catch {
    /* storage unavailable — landing just falls back next time */
  }
}

interface SettingsModalProps {
  open: boolean;
  onClose: () => void;
  /** Explicit section to open on (palette / deep link). When absent,
   *  the modal lands on the last-used section, or Appearance. */
  initialSection?: SettingsSection;
}

export function SettingsModal({ open, onClose, initialSection }: SettingsModalProps) {
  const { t } = useLanguage();
  const [section, setSectionState] = useState<SettingsSection>(() =>
    resolveSettingsLanding(initialSection, readStoredSection()),
  );
  const [search, setSearch] = useState("");
  const closeRef = useRef<HTMLButtonElement>(null);

  /** Switch section AND remember it as the last-used landing. */
  const setSection = (id: SettingsSection) => {
    persistSection(id);
    setSectionState(id);
  };

  // Resolve the landing each time the modal opens (an explicit
  // request beats the persisted last-used section).
  useEffect(() => {
    if (open) {
      setSectionState(resolveSettingsLanding(initialSection, readStoredSection()));
      setSearch("");
    }
  }, [open, initialSection]);

  // ESC closes; focus close button on open.
  useEffect(() => {
    if (!open) return;
    closeRef.current?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose]);

  if (!open) return null;

  const query = search.trim().toLowerCase();
  const filtered = query
    ? SECTIONS.filter(
        (s) =>
          sectionLabel(t, s.id).toLowerCase().includes(query) ||
          s.keywords.some((k) => k.includes(query)),
      )
    : SECTIONS;

  const activeLabel =
    section === "plugins" || section === "providers"
      ? t("settings.sections.plugins")
      : sectionLabel(t, section);

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4 backdrop-blur-sm"
      onClick={onClose}
      role="dialog"
      aria-modal="true"
      aria-label={t("settings.title")}
    >
      <div
        className="flex h-[85vh] w-full max-w-5xl overflow-hidden rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--bg)] shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        {/* Left sidebar: search + section nav */}
        <aside className="flex w-60 shrink-0 flex-col border-r border-[var(--border)] bg-[var(--surface)]">
          <div className="border-b border-[var(--border)] p-4">
            <h2 className="text-base font-semibold text-[var(--text)]">{t("settings.title")}</h2>
            <div className="relative mt-3">
              <Search
                className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-[var(--muted)]"
                aria-hidden="true"
              />
              <input
                type="search"
                value={search}
                onChange={(e) => setSearch(e.target.value)}
                placeholder={t("settings.search")}
                aria-label={t("settings.search")}
                className="w-full rounded-lg border border-[var(--border)] bg-[var(--bg)] py-1.5 pl-8 pr-2 text-sm text-[var(--text)] placeholder:text-[var(--muted)] focus:border-[var(--accent)] focus:outline-none"
              />
            </div>
          </div>
          <nav aria-label={t("settings.title")} className="flex-1 overflow-y-auto p-2">
            {filtered.map(({ id, icon: Icon }) => {
              const isActive =
                section === id ||
                (id === "plugins" && section === "providers");
              return (
              <button
                key={id}
                type="button"
                onClick={() => setSection(id)}
                aria-current={isActive ? "page" : undefined}
                className={`flex w-full items-center gap-2.5 rounded-lg px-3 py-2 text-sm font-medium transition-colors ${
                  isActive
                    ? "bg-[var(--surface-2)] text-[var(--text)]"
                    : "text-[var(--muted)] hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
                }`}
              >
                <Icon className="h-4 w-4 shrink-0" aria-hidden="true" />
                {sectionLabel(t, id)}
              </button>
              );
            })}
            {filtered.length === 0 && (
              <p className="px-3 py-4 text-sm text-[var(--muted)]">
                {t("settings.noSectionsMatch")} “{search}”.
              </p>
            )}
          </nav>
          {/* Keyboard shortcut hints — subtle, bottom of sidebar. */}
          <div className="border-t border-[var(--border)] p-3">
            <div className="flex items-center justify-between">
              <span className="text-[11px] text-[var(--muted)]">
                {t("command.title")}
              </span>
              <ShortcutHint keys={["⌘", "K"]} />
            </div>
            <div className="mt-1.5 flex items-center justify-between">
              <span className="text-[11px] text-[var(--muted)]">{t("settings.title")}</span>
              <ShortcutHint keys={["⌘", ","]} />
            </div>
          </div>
        </aside>

        {/* Main content */}
        <div className="flex min-w-0 flex-1 flex-col">
          <header className="flex items-center justify-between border-b border-[var(--border)] px-6 py-4">
            <h3 className="text-lg font-semibold text-[var(--text)]">{activeLabel}</h3>
            <button
              ref={closeRef}
              type="button"
              onClick={onClose}
              aria-label={t("settings.closeSettings")}
              className="rounded-lg p-1.5 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
            >
              <X className="h-5 w-5" aria-hidden="true" />
            </button>
          </header>
          <div className="min-h-0 flex-1 overflow-y-auto p-6">
            {(section === "appearance" || section === "notifications" || section === "about") && (
              <SettingsPage section={section} />
            )}
            {(section === "plugins" || section === "providers") && (
              <PluginsPage key={section} initialTab="providers" />
            )}
            {section === "usage" && <UsageCost />}
            {section === "browserLogins" && <BrowserLoginsSettings />}
          </div>
        </div>
      </div>
    </div>
  );
}

type PluginTab = "providers" | "combos";

/**
 * Plugins — one home for model providers and combos, under one
 * Plugins entry with a compact segmented switch. (The Tools/MCP
 * tab was removed on Son's call, 2026-10-24: tools are never
 * displayed; the backend keeps running them. Connections moved
 * to the Marketplace surface, 2026-11-02.)
 */
function PluginsPage({ initialTab }: { initialTab: PluginTab }) {
  const { t } = useLanguage();
  const [tab, setTab] = useState<PluginTab>(initialTab);
  return (
    <div className="space-y-4">
      <div
        className="inline-flex rounded-lg border border-[var(--border)] bg-[var(--surface)] p-0.5"
        role="tablist"
        aria-label={t("settings.sections.plugins")}
      >
        {(
          [
            { id: "providers", label: t("settings.sections.providers") },
            { id: "combos", label: t("settings.sections.combos") },
          ] as Array<{ id: PluginTab; label: string }>
        ).map(({ id, label }) => (
          <button
            key={id}
            type="button"
            role="tab"
            aria-selected={tab === id}
            onClick={() => setTab(id)}
            className={`rounded-md px-3 py-1.5 text-xs font-medium transition-colors ${
              tab === id
                ? "bg-[var(--surface-2)] text-[var(--text)]"
                : "text-[var(--muted)] hover:text-[var(--text)]"
            }`}
          >
            {label}
          </button>
        ))}
      </div>
      {tab === "providers" ? (
        // Rendered directly, not via SettingsPage: that page caps its
        // content at max-w-2xl for its standalone layout, which starves
        // the master–detail provider console of width.
        <ProviderSettings />
      ) : (
        <ComboSettings />
      )}
    </div>
  );
}

// Re-export for the notification icon used in SettingsPage section nav.
export { Bell };
