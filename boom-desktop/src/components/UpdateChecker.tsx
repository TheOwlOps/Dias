import { useCallback, useEffect, useRef, useState } from "react";
import {
  check,
  type DownloadEvent,
  type Update,
} from "@tauri-apps/plugin-updater";
import { relaunch } from "@tauri-apps/plugin-process";
import {
  AlertTriangle,
  CheckCircle2,
  Download,
  Loader2,
  RotateCw,
  Sparkles,
  X,
} from "lucide-react";
import { useLanguage } from "../lib/language";

/** Visual phase of the update banner. */
type BannerPhase = "available" | "downloading" | "installed" | "failed";

/**
 * Runs one manual update check against the configured Tauri updater
 * endpoints. Resolves with the pending `Update` when a newer version is
 * announced, or `null` when the app is up to date or the check itself
 * failed. A failed check is intentionally silent: update infrastructure
 * must never crash the app.
 *
 * Ownership note: the returned `Update` holds a resource on the Rust side.
 * Call `update.close()` when you are done with it without installing.
 */
export function useManualUpdateCheck(): {
  checking: boolean;
  checkNow: () => Promise<Update | null>;
} {
  const [checking, setChecking] = useState(false);

  const checkNow = useCallback(async (): Promise<Update | null> => {
    setChecking(true);
    try {
      // `check()` resolves with `null` when no update is available and
      // rejects when the updater is misconfigured or unreachable.
      return await check();
    } catch {
      return null;
    } finally {
      setChecking(false);
    }
  }, []);

  return { checking, checkNow };
}

/**
 * Update banner for the Tauri desktop app.
 *
 * Auto-checks once on mount. When an update is announced it shows a fixed
 * top banner: "Update now" downloads + installs with a live progress bar,
 * then the banner flips to "Update installed" with a "Restart now" button
 * that relaunches the app. Renders nothing when no update is pending;
 * every Tauri call is guarded so a broken updater backend can never crash
 * the app.
 */
export default function UpdateChecker() {
  const { t } = useLanguage();
  const { checkNow } = useManualUpdateCheck();
  const [update, setUpdate] = useState<Update | null>(null);
  const [phase, setPhase] = useState<BannerPhase>("available");
  const [progress, setProgress] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  /** Version the user dismissed — only that version stays hidden. */
  const [dismissedVersion, setDismissedVersion] = useState<string | null>(null);
  const downloadedBytes = useRef(0);
  const totalBytes = useRef<number | null>(null);

  // OS-level toast when a new version is detected (best-effort; respects
  // the user's notification preference; no sound for updates).
  const notifiedFor = useRef<string | null>(null);
  const toastUpdate = useCallback(
    (version: string) => {
      if (notifiedFor.current === version) return;
      notifiedFor.current = version;
      try {
        if (localStorage.getItem("boom.notifications") !== "true") return;
        if (
          typeof Notification !== "undefined" &&
          Notification.permission === "granted"
        ) {
          new Notification(`${t("updater.newVersion")} ${version}`, {
            body: t("updater.updateToastBody"),
          });
        }
      } catch {
        // Notifications are best-effort — never break the banner.
      }
    },
    [t],
  );

  // Auto-check on mount and re-check every 6h, so a release published
  // while the app is running still surfaces a banner + notification.
  // Silent on failure. Skips while a banner is pending; a dismissed version
  // never nags again, but a newer release still notifies.
  useEffect(() => {
    let cancelled = false;
    const runCheck = () => {
      if (update) return;
      void checkNow().then((found) => {
        if (cancelled) {
          // Unmounted before the check resolved: release the backend
          // resource instead of leaking it.
          void found?.close().catch(() => undefined);
          return;
        }
        if (!found) return;
        if (found.version === dismissedVersion) {
          void found.close().catch(() => undefined);
          return;
        }
        setUpdate(found);
        toastUpdate(found.version);
      });
    };
    runCheck();
    const timer = setInterval(runCheck, 6 * 60 * 60 * 1000);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [checkNow, update, dismissedVersion, toastUpdate]);

  /** Best-effort release of the pending update's backend resource. */
  const releaseUpdate = useCallback(async (u: Update | null) => {
    if (!u) return;
    try {
      await u.close();
    } catch {
      /* best effort — nothing to do */
    }
  }, []);

  const handleDismiss = useCallback(() => {
    const pending = update;
    // Dismiss only this version — a newer release will still notify.
    setDismissedVersion(pending?.version ?? null);
    setUpdate(null);
    void releaseUpdate(pending);
  }, [update, releaseUpdate]);

  const handleInstall = useCallback(async () => {
    if (!update || phase === "downloading") return;
    setError(null);
    setPhase("downloading");
    setProgress(0);
    downloadedBytes.current = 0;
    totalBytes.current = null;
    try {
      await update.downloadAndInstall((event: DownloadEvent) => {
        if (event.event === "Started") {
          totalBytes.current = event.data.contentLength ?? null;
        } else if (event.event === "Progress") {
          downloadedBytes.current += event.data.chunkLength;
          const total = totalBytes.current;
          // Cap at 99% until the Finished event so the bar never claims
          // completion early. Unknown size -> indeterminate bar (null).
          setProgress(
            total !== null && total > 0
              ? Math.min(
                  99,
                  Math.round((downloadedBytes.current / total) * 100),
                )
              : null,
          );
        } else {
          setProgress(100);
        }
      });
      setPhase("installed");
      await releaseUpdate(update);
    } catch (err) {
      setPhase("failed");
      setError(
        err instanceof Error
          ? `${t("updater.failed")}: ${err.message}`
          : t("updater.failedUnknownReason"),
      );
      await releaseUpdate(update);
      setUpdate(null);
    }
  }, [update, phase, releaseUpdate, t]);

  const handleRelaunch = useCallback(async () => {
    try {
      await relaunch();
    } catch (err) {
      // `relaunch` requires the `process` plugin on the Rust side; if it is
      // not registered the call rejects — ask the user to restart manually.
      setError(
        err instanceof Error
          ? `${t("updater.restartFailed")} (${err.message}). ${t("updater.restartManually")}`
          : `${t("updater.restartFailed")}. ${t("updater.restartManually")}`,
      );
    }
  }, [t]);

  // With no pending update, render nothing — never an error.
  if (!update) return null;

  const versionLabel =
    phase === "available" ? (
      <>
        <Sparkles className="h-4 w-4 shrink-0 text-[var(--text)]" aria-hidden="true" />
        <span className="font-semibold text-[var(--text)]">
          {t("updater.newVersion")} {update.version}
        </span>
        <span className="hidden text-[var(--muted)] sm:inline">
          {t("updater.currentVersion")} {update.currentVersion}.
        </span>
      </>
    ) : phase === "downloading" ? (
      <>
        <Loader2
          className="h-4 w-4 shrink-0 animate-spin text-[var(--text)]"
          aria-hidden="true"
        />
        <span className="font-medium text-[var(--text)]">
          {progress === null
            ? t("updater.downloading")
            : `${t("updater.downloading")} ${progress}%`}
        </span>
      </>
    ) : phase === "installed" ? (
      <>
        <CheckCircle2
          className="h-4 w-4 shrink-0 text-[var(--text)]"
          aria-hidden="true"
        />
        <span className="font-semibold text-[var(--text)]">
          {t("updater.installed")}
        </span>
      </>
    ) : (
      <>
        <AlertTriangle
          className="h-4 w-4 shrink-0 text-[var(--text)]"
          aria-hidden="true"
        />
        <span className="font-medium text-[var(--text)]">
          {error ?? t("updater.failed")}
        </span>
      </>
    );

  return (
    <div
      role="status"
      aria-live="polite"
      className="fade-in slide-down fixed inset-x-0 top-0 z-40"
    >
      <div className="border-b border-[var(--border)] bg-[var(--surface)] shadow-lg shadow-black/50">
        <div className="mx-auto flex max-w-4xl items-center gap-3 px-4 py-2.5">
          <div className="flex min-w-0 flex-1 items-center gap-2 text-sm">
            {versionLabel}
          </div>

          {phase === "available" && (
            <button
              type="button"
              onClick={() => void handleInstall()}
              className="btn-hover flex shrink-0 items-center gap-1.5 rounded-lg bg-[var(--accent)] px-3 py-1.5 text-[13px] font-semibold text-[var(--bg)] shadow-md shadow-black/50"
            >
              <Download className="h-3.5 w-3.5" aria-hidden="true" />
              {t("updater.updateNow")}
            </button>
          )}
          {phase === "installed" && (
            <button
              type="button"
              onClick={() => void handleRelaunch()}
              className="btn-hover flex shrink-0 items-center gap-1.5 rounded-lg bg-[var(--accent)] px-3 py-1.5 text-[13px] font-semibold text-[var(--bg)] shadow-md shadow-black/50"
            >
              <RotateCw className="h-3.5 w-3.5" aria-hidden="true" />
              {t("updater.restartNow")}
            </button>
          )}
          {phase === "failed" && (
            <button
              type="button"
              onClick={() => void handleInstall()}
              className="btn-hover flex shrink-0 items-center gap-1.5 rounded-lg bg-[var(--accent)] px-3 py-1.5 text-[13px] font-semibold text-[var(--bg)]"
            >
              <RotateCw className="h-3.5 w-3.5" aria-hidden="true" />
              {t("updater.retry")}
            </button>
          )}

          <button
            type="button"
            onClick={handleDismiss}
            disabled={phase === "downloading"}
            title={t("updater.dismiss")}
            aria-label={t("updater.dismiss")}
            className="btn-hover flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-[var(--muted)] hover:bg-[color-mix(in_srgb,var(--accent)_10%,transparent)] hover:text-[var(--text)] disabled:cursor-not-allowed disabled:opacity-40"
          >
            <X className="h-4 w-4" aria-hidden="true" />
          </button>
        </div>

        {/* Download progress bar. Indeterminate (pulsing) when the update
            server did not report a content length. */}
        {phase === "downloading" && (
          <div className="h-1 w-full bg-[color-mix(in_srgb,var(--bg)_80%,transparent)]" aria-hidden="true">
            <div
              className={`h-full bg-[var(--accent)] transition-[width] duration-200 ${
                progress === null ? "w-full animate-pulse" : ""
              }`}
              style={progress === null ? undefined : { width: `${progress}%` }}
            />
          </div>
        )}
      </div>
    </div>
  );
}
