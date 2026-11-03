/**
 * UserProfilePopover — the app's user-profile surface, living at the
 * sidebar's bottom affordance (next to Marketplace / Settings).
 *
 * Owner direction (2026-11-03): location does NOT belong in Settings
 * ("đừng nhét hết vào setting") — this popover is its one home. It
 * contains ONLY the location block:
 *  - the manual location field (GET|PUT /api/settings/user-location,
 *    the same behaviour the old Settings → Profile card had),
 *  - the automatic-location toggle (core-owned state via
 *    GET|PUT /api/settings/user-location-auto, never localStorage),
 *  - the read-only auto-detected line (label/coords + source + age).
 *
 * No user menu / avatar surface existed in the shell before this
 * (every avatar in the app is a bot's), so this follows the app's
 * established popover pattern — ProviderSwitcher / the Sidebar create
 * menu: a relative wrapper, a footer button, an absolutely positioned
 * panel, outside-mousedown + Escape to close, CSS-var styling.
 *
 * Fail-soft throughout: if the auto endpoints error (e.g. the core
 * route has not landed yet), the manual field still works and the
 * toggle keeps its default (enabled) state.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import {
  AlertTriangle,
  CheckCircle2,
  Loader2,
  MapPin,
} from "lucide-react";
import {
  clearAutoLocation,
  getUserLocation,
  refreshAutoLocation,
  setAutoLocationEnabled,
  setUserLocation,
  type AutoLocationRecord,
} from "../lib/api";
import { formatSmartTime } from "../lib/formatTime";
import { useLanguage } from "../lib/language";

/** Accessible toggle switch — same markup/styling as SettingsPage's. */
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

export default function UserProfilePopover({
  collapsed = false,
}: {
  collapsed?: boolean;
}) {
  const { t } = useLanguage();
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);

  /* Manual location (same behaviour as the old Settings card). */
  const [text, setText] = useState("");
  const [loaded, setLoaded] = useState(false);
  const [busy, setBusy] = useState(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState(false);

  /* Automatic location: core-owned; absent record = enabled. */
  const [autoEnabled, setAutoEnabled] = useState(true);
  const [autoRecord, setAutoRecord] = useState<AutoLocationRecord | null>(null);
  const [autoBusy, setAutoBusy] = useState(false);

  // Outside click + Escape close (ProviderSwitcher pattern).
  useEffect(() => {
    if (!open) return;
    const onClick = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    document.addEventListener("mousedown", onClick);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onClick);
      document.removeEventListener("keydown", onKey);
    };
  }, [open ]);

  // On open: load the manual value and run one supply refresh, so the
  // popover shows fresh auto data (the refreshAutoLocation triggers
  // are app mount + this surface opening — no polling).
  useEffect(() => {
    if (!open) return;
    let live = true;
    setLoaded(false);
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
    void refreshAutoLocation().then((state) => {
      if (!live || !state) return;
      setAutoEnabled(state.enabled);
      setAutoRecord(state.auto);
    });
    return () => {
      live = false;
    };
  }, [open ]);

  const save = useCallback(async (value: string) => {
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
  }, []);

  const handleAutoToggle = useCallback(async (next: boolean) => {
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
      // session; core state will be re-read on next open.
    } finally {
      setAutoBusy(false);
    }
  }, []);

  const handleClearAuto = useCallback(async () => {
    setAutoBusy(true);
    try {
      const state = await clearAutoLocation();
      setAutoEnabled(state.enabled);
      setAutoRecord(state.auto);
    } catch {
      // Fail-soft: keep showing the record; core state will be
      // re-read on next open.
    } finally {
      setAutoBusy(false);
    }
  }, []);

  const autoLine = autoRecord ? (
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
      {typeof autoRecord.accuracy_m === "number" && Math.round(autoRecord.accuracy_m) >= 1
        ? ` · ±${Math.round(autoRecord.accuracy_m)} m`
        : autoRecord.accuracy_label
          ? ` · ${autoRecord.accuracy_label}`
          : ""}
      {autoRecord.detected_at
        ? ` · ${formatSmartTime(autoRecord.detected_at * 1000)}`
        : ""}
    </p>
  ) : null;

  return (
    <div ref={ref} className="relative">
      {collapsed ? (
        <button
          type="button"
          className="icon-btn"
          onClick={() => setOpen((o) => !o)}
          title={t("profile.title")}
          aria-label={t("profile.title")}
          aria-haspopup="dialog"
          aria-expanded={open}
        >
          <MapPin size={18} />
        </button>
      ) : (
        <button
          type="button"
          className="settings-btn"
          onClick={() => setOpen((o) => !o)}
          aria-label={t("profile.title")}
          aria-haspopup="dialog"
          aria-expanded={open}
        >
          <MapPin size={18} aria-hidden="true" />
          <span>{t("profile.title")}</span>
        </button>
      )}

      {open && (
        <div
          role="dialog"
          aria-label={t("profile.title")}
          className={
            collapsed
              ? "menu-pop-in fixed bottom-4 left-[76px] z-50 w-72 rounded-xl border border-[var(--border)] bg-[var(--surface)] p-4 shadow-xl"
              : "menu-pop-in absolute bottom-full left-0 z-50 mb-2 w-72 rounded-xl border border-[var(--border)] bg-[var(--surface)] p-4 shadow-xl"
          }
        >
          <h3 className="text-sm font-semibold text-[var(--text)]">
            {t("profile.title")}
          </h3>
          <p className="mt-1 text-xs text-[var(--muted)]">{t("profile.desc")}</p>

          <div className="mt-4">
            <label
              htmlFor="user-profile-location"
              className="block text-sm font-medium text-[var(--text)]"
            >
              {t("profile.location")}
            </label>
            <p className="mt-0.5 text-xs text-[var(--muted)]">
              {t("profile.locationDesc")}
            </p>
            <input
              id="user-profile-location"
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

          <div className="mt-4 border-t border-[var(--border)] pt-4">
            <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
              <span className="min-w-0">
                <span className="block text-sm font-medium text-[var(--text)]">
                  {t("profile.auto")}
                </span>
                <span className="block text-xs text-[var(--muted)]">
                  {t("profile.autoDesc")}
                </span>
              </span>
              <span className={autoBusy ? "pointer-events-none opacity-50" : undefined}>
                <ToggleSwitch
                  checked={autoEnabled}
                  onChange={(next) => void handleAutoToggle(next)}
                  label={t("profile.auto")}
                />
              </span>
            </div>
            {autoEnabled ? (
              autoLine
            ) : (
              <p className="mt-2 text-xs text-[var(--muted)] opacity-60">
                {t("profile.autoOff")}
              </p>
            )}
            {autoRecord && (
              <button
                type="button"
                disabled={autoBusy}
                onClick={() => void handleClearAuto()}
                className="mt-1.5 text-xs font-medium text-[var(--muted)] underline decoration-dotted underline-offset-2 hover:text-[var(--text)] disabled:cursor-not-allowed disabled:opacity-50"
              >
                {t("profile.autoClear")}
              </button>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
