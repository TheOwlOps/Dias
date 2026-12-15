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
 *   - Providers: ProviderSettings — its own rail section since
 *     W3/D-4 (it used to hide as a tab inside Plugins, while Dias's
 *     own banners sent users to "Settings → Providers")
 *   - Plugins: ComboSettings (Connections moved to the Marketplace
 *     surface, its own tab there)
 *   - Usage: UsageCost
 *   - Browser logins: BrowserLoginsSettings
 */

import { useCallback, useEffect, useRef, useState } from "react";
import {
  Coins,
  Cpu,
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
import { useViewSwitchIn } from "../lib/motion/react";
import { useLanguage } from "../lib/language";

export type SettingsSection =
  | "plugins"
  | "providers"
  | "appearance"
  | "about"
  | "usage"
  | "browserLogins";

const SECTIONS: Array<{
  id: SettingsSection;
  icon: LucideIcon;
  keywords: string[];
}> = [
  { id: "plugins", icon: Plug, keywords: ["plugin", "plugins", "tool", "function", "mcp", "combo", "fallback", "round robin"] },
  { id: "providers", icon: Cpu, keywords: ["provider", "providers", "api key", "model", "llm", "openai", "anthropic", "oauth", "nha cung cap"] },
  { id: "appearance", icon: Palette, keywords: ["theme", "appearance", "font", "dark", "light", "notification", "sound", "alert"] },
  { id: "about", icon: Info, keywords: ["about", "version", "update"] },
  { id: "usage", icon: Coins, keywords: ["usage", "cost", "price", "tokens", "billing", "chi phi"] },
  { id: "browserLogins", icon: KeyRound, keywords: ["browser", "login", "password", "saved logins", "website", "sign in", "trinh duyet", "dang nhap", "mat khau"] },
];

/** Localized display label for a section (labels live in `settings.sections`). */
function sectionLabel(t: (key: string) => string, id: SettingsSection): string {
  return t(`settings.sections.${id}`);
}

/** localStorage key for the last section the user visited in Settings. */
export const SETTINGS_LAST_SECTION_KEY = "dias.settings.lastSection";

const SECTION_IDS: ReadonlySet<string> = new Set([
  "plugins",
  "providers",
  "appearance",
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
 * door. Since W3/D-4 "providers" is a rail section of its own, not
 * an alias for a Plugins sub-tab. Exported for tests.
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
  /** Bumped by App whenever a bot's turn ends — the Usage section
   *  background-refreshes its ledger figures on the change. */
  usageRefreshNonce?: number;
  /** True while any bot is mid-turn — the Usage section polls
   *  modestly while so. */
  anyBotWorking?: boolean;
}

export function SettingsModal({ open, onClose, initialSection, usageRefreshNonce, anyBotWorking }: SettingsModalProps) {
  const { t } = useLanguage();
  // Section-body switch via the motion engine (P4): the keyed body
  // remounts per section and crossfades + rises through the engine.
  const sectionSwitchRef = useViewSwitchIn<HTMLDivElement>();
  const [section, setSectionState] = useState<SettingsSection>(() =>
    resolveSettingsLanding(initialSection, readStoredSection()),
  );
  const [search, setSearch] = useState("");
  const closeRef = useRef<HTMLButtonElement>(null);
  // Exit motion (house pattern, cf. ConnectionsDialog): closing plays
  // the fade/pop-out pair and only then reports the close upward, so
  // the parent unmount lands after the exit has played.
  const [closing, setClosing] = useState(false);
  const closeTimer = useRef<number | null>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const requestClose = useCallback(() => {
    if (closing) return;
    setClosing(true);
    closeTimer.current = window.setTimeout(() => onCloseRef.current(), 140);
  }, [closing]);
  useEffect(() => {
    if (open) setClosing(false);
    return () => {
      if (closeTimer.current !== null) window.clearTimeout(closeTimer.current);
    };
  }, [open ]);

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
      if (e.key === "Escape") requestClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, requestClose]);

  if (!open) return null;

  const query = search.trim().toLowerCase();
  const filtered = query
    ? SECTIONS.filter(
        (s) =>
          sectionLabel(t, s.id).toLowerCase().includes(query) ||
          s.keywords.some((k) => k.includes(query)),
      )
    : SECTIONS;

  const activeLabel = sectionLabel(t, section);

  return (
    <div
      className={`fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4 backdrop-blur-sm ${closing ? "fade-out" : "fade-in"}`}
      onClick={requestClose}
      role="dialog"
      aria-modal="true"
      aria-label={t("settings.title")}
    >
      <div
        className={`flex h-[85vh] w-full max-w-5xl overflow-hidden rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--bg)] shadow-2xl ${closing ? "dialog-pop-out" : "dialog-pop-in"}`}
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
                className="w-full rounded-[var(--radius-control)] border border-[var(--border)] bg-[var(--bg)] py-1.5 pl-8 pr-2 text-sm text-[var(--text)] placeholder:text-[var(--muted)] focus:border-[var(--accent)] focus:outline-none"
              />
            </div>
          </div>
          <nav aria-label={t("settings.title")} className="flex-1 overflow-y-auto p-2">
            {filtered.map(({ id, icon: Icon }) => {
              const isActive = section === id;
              return (
              <button
                key={id}
                type="button"
                onClick={() => setSection(id)}
                aria-current={isActive ? "page" : undefined}
                className={`flex w-full items-center gap-2.5 rounded-[var(--radius-control)] px-3 py-2 text-sm font-medium transition-colors ${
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
              onClick={requestClose}
              aria-label={t("settings.closeSettings")}
              className="rounded-[var(--radius-control)] p-1.5 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
            >
              <X className="h-5 w-5" aria-hidden="true" />
            </button>
          </header>
          <div className="min-h-0 flex-1 overflow-y-auto p-6">
            <div key={section} ref={sectionSwitchRef}>
              {(section === "appearance" || section === "about") && (
                <SettingsPage section={section} />
              )}
              {section === "providers" && <ProviderSettings />}
              {section === "plugins" && <ComboSettings />}
              {section === "usage" && (
                <UsageCost refreshNonce={usageRefreshNonce} anyBotWorking={anyBotWorking} />
              )}
              {section === "browserLogins" && <BrowserLoginsSettings />}
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}

