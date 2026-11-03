import { useCallback, useEffect, useRef, useState } from "react";
import {
  AlertTriangle,
  Bell,
  CheckCircle2,
  Download,
  Info,
  KeyRound,
  Languages,
  Loader2,
  MapPin,
  Moon,
  Palette,
  Plug,
  RotateCw,
  Sun,
  Type,
  Volume2,
  Wand2,
  Zap,
  type LucideIcon,
} from "lucide-react";
import { relaunch } from "@tauri-apps/plugin-process";
import type {
  DownloadEvent,
  Update,
} from "@tauri-apps/plugin-updater";
// Provider list is owned by another worker; this page embeds it in the
// Providers section. The module is expected to export a named
// `ProviderSettings` React component.
import { ProviderSettings } from "./ProviderSettings";
import { BrowserLoginsSettings } from "./BrowserLoginsSettings";
import { useLanguage, LOCALES, type Locale } from "../lib/language";
import { useManualUpdateCheck } from "./UpdateChecker";
import { getAppVersion } from "../lib/appVersion";
import {
  getDataDir,
  getUserLocation,
  refreshAutoLocation,
  setAutoLocationEnabled,
  setUserLocation,
  type AutoLocationRecord,
} from "../lib/api";
import { formatSmartTime } from "../lib/formatTime";
import {
  getReduceMotionSetting,
  setReduceMotionSetting,
  type ReduceMotionSetting,
} from "../lib/usePrefersReducedMotion";
import { SETUP_COMPLETE_KEY } from "../hooks/useSetupWizard";
import packageJson from "../../package.json";

/* ------------------------------------------------------------------ */
/* Storage keys — persisted to localStorage, applied immediately.      */
/* ------------------------------------------------------------------ */

const LS_THEME = "boom.theme";
const LS_FONT_SIZE = "boom.fontSize";
const LS_NOTIFICATIONS = "boom.notifications";
const LS_SOUND = "boom.sound";

type Theme = "dark" | "light";
type FontSize = "small" | "medium" | "large";
type SettingsSection = "providers" | "profile" | "appearance" | "notifications" | "about" | "browserLogins";

const THEME_OPTIONS: ReadonlyArray<{
  value: Theme;
  label: string;
  Icon: LucideIcon;
}> = [
  { value: "dark", label: "Dark", Icon: Moon },
  { value: "light", label: "Light", Icon: Sun },
];

const FONT_SIZE_OPTIONS: ReadonlyArray<{ value: FontSize; label: string }> = [
  { value: "small", label: "Small" },
  { value: "medium", label: "Medium" },
  { value: "large", label: "Large" },
];

/** Pixel sizes applied to the `--boom-font-size` CSS variable. */
const FONT_SIZE_VALUES: Record<FontSize, string> = {
  small: "13px",
  medium: "14px",
  large: "16px",
};

const SECTION_NAV: ReadonlyArray<{
  id: SettingsSection;
  label: string;
  Icon: LucideIcon;
}> = [
  { id: "providers", label: "Providers", Icon: Plug },
  { id: "profile", label: "Profile", Icon: MapPin },
  { id: "appearance", label: "Appearance", Icon: Palette },
  { id: "notifications", label: "Notifications", Icon: Bell },
  { id: "browserLogins", label: "Browser logins", Icon: KeyRound },
  { id: "about", label: "About", Icon: Info },
];

/* ------------------------------------------------------------------ */
/* Hooks and helpers                                                   */
/* ------------------------------------------------------------------ */

/**
 * useState mirrored to localStorage. Invalid or missing stored values fall
 * back to `initial`. Every change is written synchronously so a setting
 * never lives only in React state.
 */
function useStoredSetting<T>(
  key: string,
  initial: T,
  validate: (value: unknown) => value is T,
): [T, (next: T) => void] {
  const [value, setValue] = useState<T>(() => {
    try {
      const raw = window.localStorage.getItem(key);
      if (raw === null) return initial;
      const parsed: unknown = JSON.parse(raw);
      return validate(parsed) ? parsed : initial;
    } catch {
      return initial;
    }
  });

  const set = useCallback(
    (next: T) => {
      setValue(next);
      try {
        window.localStorage.setItem(key, JSON.stringify(next));
      } catch {
        // Private mode / storage unavailable: setting still applies this session.
      }
      // Let other parts of the app react immediately (e.g. a global
      // notification bus reading `boom.notifications`).
      window.dispatchEvent(
        new CustomEvent("boom:settings-changed", {
          detail: { key, value: next },
        }),
      );
    },
    [key],
  );

  return [value, set];
}

function isTheme(value: unknown): value is Theme {
  return value === "dark" || value === "light";
}

function isFontSize(value: unknown): value is FontSize {
  return value === "small" || value === "medium" || value === "large";
}

function isBoolean(value: unknown): value is boolean {
  return typeof value === "boolean";
}

/** Applies the theme to the document root. */
function applyTheme(theme: Theme): void {
  const root = document.documentElement;
  // Spec'd hook for the light theme.
  root.classList.toggle("light", theme === "light");
  // Keep the app's token ramp in sync — light tokens switch on data-theme.
  root.dataset.theme = theme;
}

/** Applies the font size to the document root via CSS variable. */
function applyFontSize(size: FontSize): void {
  document.documentElement.style.setProperty(
    "--boom-font-size",
    FONT_SIZE_VALUES[size],
  );
}

const GITHUB_REPO_URL = "https://github.com/TheOwlOps/Boom";

/* ------------------------------------------------------------------ */
/* Presentational building blocks                                      */
/* ------------------------------------------------------------------ */

function SectionCard({
  title,
  description,
  children,
}: {
  title: string;
  description: string;
  children: React.ReactNode;
}) {
  return (
    <section className="rounded-xl border border-[var(--border)] bg-[var(--surface)] p-5">
      <h3 className="text-sm font-semibold text-[var(--text)]">{title}</h3>
      <p className="mt-1 text-xs text-[var(--muted)]">{description}</p>
      <div className="mt-4 space-y-4">{children}</div>
    </section>
  );
}

function SettingRow({
  icon,
  label,
  description,
  control,
}: {
  icon: React.ReactNode;
  label: string;
  description: string;
  control: React.ReactNode;
}) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
      <div className="flex min-w-[190px] flex-1 items-start gap-3">
        <span className="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-[var(--surface-2)] text-[var(--muted)]">
          {icon}
        </span>
        <span className="min-w-0">
          <span className="block text-sm font-medium text-[var(--text)]">
            {label}
          </span>
          <span className="block text-xs text-[var(--muted)]">{description}</span>
        </span>
      </div>
      <div className="max-w-full shrink-0">{control}</div>
    </div>
  );
}

/** Update check lifecycle state shown in the About section. */
type UpdateCheckState =
  | { kind: "idle" }
  | { kind: "uptodate" }
  | { kind: "available"; version: string }
  | { kind: "downloading"; version: string; progress: number | null }
  | { kind: "installed"; version: string }
  | { kind: "error"; message: string };

/**
 * Manual update check row for the About section (Tauri desktop only).
 *
 * Reuses `useManualUpdateCheck()` from the update banner module so both
 * surfaces run the same check. On "Check for updates": the row shows a
 * spinner, then either "You're on the latest version", or the new version
 * with an "Update now" button that downloads + installs in place and
 * offers a restart. The pending `Update` handle is released when the
 * check is re-run, on unmount, or after install — it holds a backend
 * resource and must not leak.
 */
function UpdateCheckRow() {
  const { t } = useLanguage();
  const { checking, checkNow } = useManualUpdateCheck();
  const [state, setState] = useState<UpdateCheckState>({ kind: "idle" });
  const pendingUpdate = useRef<Update | null>(null);

  const releasePending = useCallback(() => {
    const pending = pendingUpdate.current;
    pendingUpdate.current = null;
    if (pending) {
      // Best effort: the updater backend resource must not leak.
      void pending.close().catch(() => undefined);
    }
  }, []);

  // Release the pending update handle if the row unmounts mid-check.
  useEffect(() => releasePending, [releasePending]);

  const handleCheck = useCallback(async () => {
    if (checking) return;
    releasePending();
    const found = await checkNow();
    if (found) {
      pendingUpdate.current = found;
      setState({ kind: "available", version: found.version });
    } else {
      setState({ kind: "uptodate" });
    }
  }, [checking, checkNow, releasePending]);

  const handleInstall = useCallback(async () => {
    const pending = pendingUpdate.current;
    if (!pending || state.kind !== "available") return;
    let downloadedBytes = 0;
    let totalBytes: number | null = null;
    setState({ kind: "downloading", version: pending.version, progress: 0 });
    try {
      await pending.downloadAndInstall((event: DownloadEvent) => {
        if (event.event === "Started") {
          totalBytes = event.data.contentLength ?? null;
        } else if (event.event === "Progress") {
          downloadedBytes += event.data.chunkLength;
          setState({
            kind: "downloading",
            version: pending.version,
            progress:
              totalBytes !== null && totalBytes > 0
                ? Math.min(
                    99,
                    Math.round((downloadedBytes / totalBytes) * 100),
                  )
                : null,
          });
        }
      });
      setState({ kind: "installed", version: pending.version });
      releasePending();
    } catch (err) {
      setState({
        kind: "error",
        message:
          err instanceof Error
            ? `${t("about.updateFailed")}: ${err.message}`
            : t("about.updateFailedUnknown"),
      });
      releasePending();
    }
  }, [state.kind, releasePending]);

  const handleRelaunch = useCallback(async () => {
    try {
      await relaunch();
    } catch (err) {
      setState({
        kind: "error",
        message:
          err instanceof Error
            ? `${t("about.restartFailed")} (${err.message})`
            : t("about.restartFailed"),
      });
    }
  }, []);

  const description =
    state.kind === "uptodate"
      ? t("about.latestVersion")
      : state.kind === "available"
        ? t("about.updateReady").replace("{version}", state.version)
        : state.kind === "downloading"
          ? state.progress === null
            ? t("about.downloading")
            : `${t("about.downloading")} ${state.progress}%`
          : state.kind === "installed"
            ? t("about.installed").replace("{version}", state.version)
            : state.kind === "error"
              ? state.message
              : t("about.updatesDesc");

  const control =
    state.kind === "uptodate" ? (
      <span className="flex items-center gap-1.5 text-xs font-medium text-[var(--muted)]">
        <CheckCircle2 size={14} aria-hidden="true" />
        {t("about.upToDate")}
      </span>
    ) : state.kind === "available" ? (
      <button
        type="button"
        onClick={() => void handleInstall()}
        className="btn-hover flex items-center gap-1.5 rounded-lg bg-[var(--accent)] px-3 py-1.5 text-xs font-semibold text-[var(--bg)] shadow-md shadow-black/50"
      >
        <Download size={13} aria-hidden="true" />
        {t("about.updateToBtn").replace("{version}", state.version)}
      </button>
    ) : state.kind === "downloading" ? (
      <span className="flex items-center gap-1.5 text-xs font-medium text-[var(--muted)]">
        <Loader2 size={14} className="animate-spin" aria-hidden="true" />
        {t("about.installing")}
      </span>
    ) : state.kind === "installed" ? (
      <button
        type="button"
        onClick={() => void handleRelaunch()}
        className="btn-hover flex items-center gap-1.5 rounded-lg bg-[var(--accent)] px-3 py-1.5 text-xs font-semibold text-[var(--bg)] shadow-md shadow-black/50"
      >
        <RotateCw size={13} aria-hidden="true" />
        {t("about.restartNow")}
      </button>
    ) : (
      <button
        type="button"
        onClick={() => void handleCheck()}
        disabled={checking}
        className="btn-hover flex items-center gap-1.5 rounded-lg border border-[var(--border)] bg-[var(--surface-2)] px-3 py-1.5 text-xs font-medium text-[var(--text)] hover:bg-[var(--surface-3)] disabled:cursor-not-allowed disabled:opacity-50"
      >
        {checking ? (
          <Loader2 size={13} className="animate-spin" aria-hidden="true" />
        ) : state.kind === "error" ? (
          <AlertTriangle size={13} aria-hidden="true" />
        ) : (
          <RotateCw size={13} aria-hidden="true" />
        )}
        {checking
          ? t("about.checking")
          : state.kind === "error"
            ? t("about.retry")
            : t("about.checkUpdates")}
      </button>
    );

  return (
    <SettingRow
      icon={<RotateCw size={16} />}
      label={t("about.updates")}
      description={description}
      control={control}
    />
  );
}

/** Segmented radio-style control for a small set of options. */
function SegmentedControl<T extends string>({
  options,
  value,
  onChange,
  ariaLabel,
}: {
  options: ReadonlyArray<{
    value: T;
    label: string;
    Icon?: LucideIcon;
  }>;
  value: T;
  onChange: (next: T) => void;
  ariaLabel: string;
}) {
  return (
    <div
      role="radiogroup"
      aria-label={ariaLabel}
      className="inline-flex max-w-full flex-wrap rounded-lg border border-[var(--border)] bg-[var(--surface-2)] p-1"
    >
      {options.map(({ value: optionValue, label, Icon }) => (
        <button
          key={optionValue}
          type="button"
          role="radio"
          aria-checked={value === optionValue}
          onClick={() => onChange(optionValue)}
          className={`flex items-center gap-1.5 rounded-md px-3 py-1.5 text-xs font-medium transition-colors ${
            value === optionValue
              ? "bg-[var(--accent)] text-[var(--bg)]"
              : "text-[var(--muted)] hover:text-[var(--text)]"
          }`}
        >
          {Icon && <Icon className="h-3.5 w-3.5" aria-hidden="true" />}
          {label}
        </button>
      ))}
    </div>
  );
}

/** Accessible toggle switch. */
function ToggleSwitch({
  checked,
  onChange,
  label,
}: {
  checked: boolean;
  onChange: (next: boolean) => void;
  label: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      onClick={() => onChange(!checked)}
      className={`relative h-6 w-11 shrink-0 rounded-full border border-[var(--border)] transition-colors ${
        checked ? "bg-[var(--accent)]" : "bg-[var(--surface-2)]"
      }`}
    >
      <span
        aria-hidden="true"
        className={`absolute top-1/2 h-4 w-4 -translate-y-1/2 rounded-full bg-[var(--accent)] transition-all ${
          checked ? "left-[22px]" : "left-[3px]"
        }`}
      />
    </button>
  );
}

/**
 * Profile section: the user's own location — ONE text field backed by
 * `GET|PUT /api/settings/user-location` (kv `settings.user_location`).
 * Every bot uses it as the anchor for "nearest …" searches; saving an
 * empty value clears it. This is the manual counterpart of telling
 * any bot "anh ở …" once in chat.
 */
function ProfileLocationCard() {
  const { t } = useLanguage();
  const [text, setText] = useState("");
  const [loaded, setLoaded] = useState(false);
  const [busy, setBusy] = useState(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState(false);
  // Automatic location: state lives in core (GET|PUT
  // /api/settings/user-location-auto), never localStorage. Absent
  // record = enabled, so the toggle defaults on. Fail-soft: when the
  // auto endpoints error (e.g. core half not landed yet) these keep
  // their defaults and the manual field above still works.
  const [autoEnabled, setAutoEnabled] = useState(true);
  const [autoRecord, setAutoRecord] = useState<AutoLocationRecord | null>(null);
  const [autoBusy, setAutoBusy] = useState(false);

  useEffect(() => {
    let live = true;
    void getUserLocation()
      .then((v) => {
        if (!live) return;
        setText(v ?? "");
        setLoaded(true);
      })
      .catch(() => {
        if (!live) return;
        setError(true);
        setLoaded(true);
      });
    return () => {
      live = false;
    };
  }, []);

  // On mount, run one supply refresh (so Settings shows fresh data)
  // and reflect the resulting core state. refreshAutoLocation never
  // rejects; a null result means "no auto data" — keep defaults.
  useEffect(() => {
    let live = true;
    void refreshAutoLocation().then((state) => {
      if (!live || !state) return;
      setAutoEnabled(state.enabled);
      setAutoRecord(state.auto);
    });
    return () => {
      live = false;
    };
  }, []);

  const handleAutoToggle = useCallback(
    async (next: boolean) => {
      setAutoEnabled(next);
      setAutoBusy(true);
      try {
        const state = await setAutoLocationEnabled(next);
        setAutoEnabled(state.enabled);
        setAutoRecord(state.auto);
        // Turning it back on: try for a fresh fix right away.
        if (state.enabled) {
          const refreshed = await refreshAutoLocation();
          if (refreshed) {
            setAutoEnabled(refreshed.enabled);
            setAutoRecord(refreshed.auto);
          }
        }
      } catch {
        // Fail-soft: keep the user's chosen toggle position this
        // session; core state will be re-read on next mount.
      } finally {
        setAutoBusy(false);
      }
    },
    [],
  );

  const save = useCallback(
    async (value: string) => {
      setBusy(true);
      setError(false);
      setSaved(false);
      try {
        const stored = await setUserLocation(value);
        setText(stored ?? "");
        setSaved(true);
      } catch {
        setError(true);
      } finally {
        setBusy(false);
      }
    },
    [],
  );

  return (
    <SectionCard title={t("profile.title")} description={t("profile.desc")}>
      <div>
        <label
          htmlFor="profile-location"
          className="block text-sm font-medium text-[var(--text)]"
        >
          {t("profile.location")}
        </label>
        <p className="mt-0.5 text-xs text-[var(--muted)]">
          {t("profile.locationDesc")}
        </p>
        <input
          id="profile-location"
          type="text"
          value={text}
          disabled={!loaded || busy}
          placeholder={t("profile.placeholder")}
          onChange={(e) => {
            setText(e.target.value);
            setSaved(false);
          }}
          className="mt-2 w-full rounded-lg border border-[var(--border)] bg-[var(--surface-2)] px-3 py-2 text-sm text-[var(--text)] placeholder:text-[var(--muted)] disabled:opacity-50"
        />
        <div className="mt-3 flex items-center gap-2">
          <button
            type="button"
            disabled={!loaded || busy}
            onClick={() => void save(text)}
            className="btn-hover flex items-center gap-1.5 rounded-lg bg-[var(--accent)] px-3 py-1.5 text-xs font-semibold text-[var(--bg)] shadow-md shadow-black/50 disabled:cursor-not-allowed disabled:opacity-50"
          >
            {busy ? (
              <Loader2 size={13} className="animate-spin" aria-hidden="true" />
            ) : (
              <MapPin size={13} aria-hidden="true" />
            )}
            {t("profile.save")}
          </button>
          <button
            type="button"
            disabled={!loaded || busy || text.trim() === ""}
            onClick={() => void save("")}
            className="btn-hover flex items-center gap-1.5 rounded-lg border border-[var(--border)] bg-[var(--surface-2)] px-3 py-1.5 text-xs font-medium text-[var(--text)] hover:bg-[var(--surface-3)] disabled:cursor-not-allowed disabled:opacity-50"
          >
            {t("profile.clear")}
          </button>
          {saved && !error && (
            <span className="flex items-center gap-1.5 text-xs font-medium text-[var(--muted)]">
              <CheckCircle2 size={14} aria-hidden="true" />
              {t("profile.saved")}
            </span>
          )}
          {error && (
            <span className="flex items-center gap-1.5 text-xs font-medium text-[var(--muted)]">
              <AlertTriangle size={14} aria-hidden="true" />
              {t("profile.error")}
            </span>
          )}
        </div>
      </div>
      <div className="border-t border-[var(--border)] pt-4">
        <SettingRow
          icon={<MapPin size={16} />}
          label={t("profile.auto")}
          description={t("profile.autoDesc")}
          control={
            <span className={autoBusy ? "pointer-events-none opacity-50" : undefined}>
              <ToggleSwitch
                checked={autoEnabled}
                onChange={(next) => void handleAutoToggle(next)}
                label={t("profile.auto")}
              />
            </span>
          }
        />
        {autoEnabled ? (
          autoRecord ? (
            <p className="mt-2 text-xs text-[var(--muted)]">
              {t("profile.autoDetected")}:{" "}
              {autoRecord.label ??
                (autoRecord.lat !== null && autoRecord.lon !== null
                  ? `${autoRecord.lat.toFixed(5)}, ${autoRecord.lon.toFixed(5)}`
                  : "—")}
              {autoRecord.source
                ? ` · ${t(
                    autoRecord.source === "auto-browser"
                      ? "profile.sourceBrowser"
                      : autoRecord.source === "auto-ip"
                        ? "profile.sourceIp"
                        : "profile.sourceOs",
                  )}`
                : ""}
              {typeof autoRecord.accuracy_m === "number"
                ? ` · ±${Math.round(autoRecord.accuracy_m)} m`
                : autoRecord.accuracy_label
                  ? ` · ${autoRecord.accuracy_label}`
                  : ""}
              {autoRecord.detected_at
                ? ` · ${formatSmartTime(autoRecord.detected_at * 1000)}`
                : ""}
            </p>
          ) : null
        ) : (
          <p className="mt-2 text-xs text-[var(--muted)] opacity-60">
            {t("profile.autoOff")}
          </p>
        )}
      </div>
    </SectionCard>
  );
}

/* ------------------------------------------------------------------ */
/* SettingsPage                                                        */
/* ------------------------------------------------------------------ */

/**
 * Full settings page: vertical section nav on the left, the active
 * section's content on the right. Every change is written to
 * localStorage and applied immediately (theme class, CSS variables,
 * and a `boom:settings-changed` event for global listeners).
 */
export default function SettingsPage({ section: controlledSection }: { section?: SettingsSection } = {}) {
  const { t, locale, setLocale } = useLanguage();
  const [internalSection, setInternalSection] = useState<SettingsSection>("providers");
  const section = controlledSection ?? internalSection;
  const isControlled = controlledSection !== undefined;

  const [theme, setTheme] = useStoredSetting(LS_THEME, "light" as Theme, isTheme);
  const [fontSize, setFontSize] = useStoredSetting<FontSize>(
    LS_FONT_SIZE,
    "medium",
    isFontSize,
  );
  const [notifications, setNotifications] = useStoredSetting(
    LS_NOTIFICATIONS,
    true,
    isBoolean,
  );
  const [sound, setSound] = useStoredSetting(LS_SOUND, true, isBoolean);
  // Reduce motion (P2.8): persisted + broadcast by the shared lib so
  // the chat views' JS motion (reveal ticks, programmatic scroll)
  // follows the same signal as the CSS media query.
  const [reduceMotion, setReduceMotionState] =
    useState<ReduceMotionSetting>(getReduceMotionSetting);
  const setReduceMotion = (v: ReduceMotionSetting) => {
    setReduceMotionState(v);
    setReduceMotionSetting(v);
  };

  // Current app version resolved once: Tauri native metadata in the
  // desktop shell, otherwise the build-time / package.json fallback.
  // Starts on the package version so the About row paints immediately.
  const [appVersion, setAppVersion] = useState<string>(packageJson.version);
  useEffect(() => {
    void getAppVersion().then(setAppVersion);
  }, []);

  // Backend data folder (provider keys, bots, channels live here).
  // Shown in About so a "my keys are gone after update" report can be
  // diagnosed from one screenshot.
  const [dataDir, setDataDir] = useState<string | null>(null);
  useEffect(() => {
    void getDataDir()
      .then(setDataDir)
      .catch(() => setDataDir(null));
  }, []);

  // Apply appearance settings immediately — on mount and on every change.
  useEffect(() => {
    applyTheme(theme);
  }, [theme]);

  useEffect(() => {
    applyFontSize(fontSize);
  }, [fontSize]);

  return (
    <div className="flex h-full min-h-0">
      {/* Section nav — only shown when not controlled by parent modal */}
      {!isControlled && (
        <nav
          aria-label={t("settings.title")}
          className="w-52 shrink-0 overflow-y-auto border-r border-[var(--border)] bg-[var(--surface)] p-3"
        >
          <h2 className="px-2 pb-2 text-sm font-semibold text-[var(--text)]">
            {t("settings.title")}
          </h2>
          <ul className="space-y-1">
            {SECTION_NAV.map(({ id, Icon }) => (
              <li key={id}>
                <button
                  type="button"
                  onClick={() => setInternalSection(id)}
                  aria-current={section === id ? "page" : undefined}
                  className={`flex w-full items-center gap-2.5 rounded-lg px-3 py-2 text-sm font-medium transition-colors ${
                    section === id
                      ? "bg-[var(--surface-2)] text-[var(--text)]"
                      : "text-[var(--muted)] hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
                  }`}
                >
                  <Icon className="h-4 w-4 shrink-0" aria-hidden="true" />
                  {t(`settings.sections.${id}`)}
                </button>
              </li>
            ))}
          </ul>
        </nav>
      )}

      {/* Section content — right */}
      <div className="min-w-0 flex-1 overflow-y-auto bg-[var(--bg)]">
        {/* Providers gets the wide exception (same rationale as
            PluginsPage in SettingsModal): the max-w-2xl cap starves
            the master–detail provider console of width. */}
        <div
          className={
            section === "providers"
              ? "mx-auto w-full space-y-4 p-6"
              : "mx-auto max-w-2xl space-y-4 p-6"
          }
        >
          {section === "providers" && <ProviderSettings />}

          {section === "profile" && <ProfileLocationCard />}

          {section === "browserLogins" && <BrowserLoginsSettings />}

          {section === "appearance" && (
            <SectionCard
              title={t("settings.sections.appearance")}
              description={t("appearance.desc")}
            >
              <SettingRow
                icon={<Moon size={16} />}
                label={t("appearance.theme")}
                description={t("appearance.themeDesc")}
                control={
                  <SegmentedControl
                    ariaLabel={t("appearance.theme")}
                    options={THEME_OPTIONS.map((o) => ({
                      ...o,
                      label: t(o.value === "dark" ? "appearance.dark" : "appearance.light"),
                    }))}
                    value={theme}
                    onChange={setTheme}
                  />
                }
              />
              <SettingRow
                icon={<Type size={16} />}
                label={t("appearance.fontSize")}
                description={t("appearance.fontSizeDesc")}
                control={
                  <SegmentedControl
                    ariaLabel={t("appearance.fontSize")}
                    options={FONT_SIZE_OPTIONS.map((o) => ({
                      ...o,
                      label: t(`appearance.${o.value}`),
                    }))}
                    value={fontSize}
                    onChange={setFontSize}
                  />
                }
              />
              <SettingRow
                icon={<Zap size={16} />}
                label={t("appearance.reduceMotion")}
                description={t("appearance.reduceMotionDesc")}
                control={
                  <SegmentedControl
                    ariaLabel={t("appearance.reduceMotion")}
                    options={[
                      { value: "auto", label: t("appearance.auto") },
                      { value: "on", label: t("appearance.on") },
                      { value: "off", label: t("appearance.off") },
                    ]}
                    value={reduceMotion}
                    onChange={(v) =>
                      setReduceMotion(v as ReduceMotionSetting)
                    }
                  />
                }
              />
              <SettingRow
                icon={<Languages size={16} />}
                label={t("settings.language")}
                description={t("settings.languageDesc")}
                control={
                  <SegmentedControl
                    ariaLabel={t("settings.language")}
                    options={LOCALES.map((l) => ({ value: l.id, label: l.native }))}
                    value={locale}
                    onChange={(v) => setLocale(v as Locale)}
                  />
                }
              />
            </SectionCard>
          )}

          {section === "notifications" && (
            <SectionCard
              title={t("notifications.title")}
              description={t("notifications.desc")}
            >
              <SettingRow
                icon={<Bell size={16} />}
                label={t("notifications.taskComplete")}
                description={t("notifications.taskCompleteDesc")}
                control={
                  <ToggleSwitch
                    checked={notifications}
                    onChange={setNotifications}
                    label={t("notifications.taskComplete")}
                  />
                }
              />
              <SettingRow
                icon={<Volume2 size={16} />}
                label={t("notifications.sound")}
                description={t("notifications.soundDesc")}
                control={
                  <ToggleSwitch
                    checked={sound}
                    onChange={setSound}
                    label={t("notifications.sound")}
                  />
                }
              />
            </SectionCard>
          )}

          {section === "about" && (
            <SectionCard
              title={t("about.title")}
              description={t("about.desc")}
            >
              <SettingRow
                icon={<Info size={16} />}
                label={t("about.version")}
                description={t("about.versionDesc")}
                control={
                  <span className="rounded-md bg-[var(--surface-2)] px-2.5 py-1 font-mono text-xs text-[var(--text)]">
                    v{appVersion}
                  </span>
                }
              />
              {/* The frontend always runs inside Tauri; updater is always available. */}
              <UpdateCheckRow />
              <SettingRow
                icon={<Info size={16} />}
                label={t("about.dataFolder")}
                description={t("about.dataFolderDesc")}
                control={
                  <span
                    className="max-w-64 truncate rounded-md bg-[var(--surface-2)] px-2.5 py-1 font-mono text-xs text-[var(--text)]"
                    title={dataDir ?? undefined}
                  >
                    {dataDir ?? "…"}
                  </span>
                }
              />
              <SettingRow
                icon={<Plug size={16} />}
                label={t("about.source")}
                description={t("about.sourceDesc")}
                control={
                  <a
                    href={GITHUB_REPO_URL}
                    target="_blank"
                    rel="noreferrer"
                    className="text-xs font-medium text-[var(--accent)] hover:text-[var(--accent-hover)] hover:underline"
                  >
                    TheOwlOps/Boom
                  </a>
                }
              />
              <SettingRow
                icon={<Plug size={16} />}
                label={t("about.issues")}
                description={t("about.issuesDesc")}
                control={
                  <a
                    href={`${GITHUB_REPO_URL}/issues`}
                    target="_blank"
                    rel="noreferrer"
                    className="text-xs font-medium text-[var(--accent)] hover:text-[var(--accent-hover)] hover:underline"
                  >
                    {t("about.issueTracker")}
                  </a>
                }
              />
              <SettingRow
                icon={<Wand2 size={16} />}
                label={t("about.setupWizard")}
                description={t("about.setupWizardDesc")}
                control={
                  <button
                    type="button"
                    onClick={() => {
                      try {
                        window.localStorage.removeItem(SETUP_COMPLETE_KEY);
                      } catch {
                        // Storage unavailable: reload still resets in-memory state.
                      }
                      window.location.reload();
                    }}
                    className="btn-hover flex items-center gap-1.5 rounded-lg border border-[var(--border)] bg-[var(--surface-2)] px-3 py-1.5 text-xs font-medium text-[var(--text)] hover:bg-[var(--surface-3)]"
                  >
                    <Wand2 size={13} aria-hidden="true" />
                    {t("about.runSetupAgain")}
                  </button>
                }
              />
            </SectionCard>
          )}
        </div>
      </div>
    </div>
  );
}
