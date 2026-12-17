import { useCallback, useEffect, useRef, useState } from "react";
import { ChevronDown, Loader2, QrCode, RefreshCw, Smartphone, Unplug } from "lucide-react";
import {
  checkBridgeRunning,
  getZaloPersonalQR,
  getZaloPersonalStatus,
  isZaloQrUnavailable,
  type ZaloPersonalBridgeStatus,
} from "../lib/zaloPersonal";
import { useLanguage } from "../lib/language";
import { isTauriEnvironment } from "../lib/appVersion";

const btnCls =
  "inline-flex flex-1 items-center justify-center gap-1 whitespace-nowrap rounded-md border border-[var(--border)] bg-[var(--surface-2)] px-2 py-1.5 text-xs font-medium text-[var(--text)] hover:bg-[color-mix(in_srgb,var(--surface-2)_70%,var(--text))] disabled:opacity-50";

/** Auto-refresh the QR every 10s (the bridge rotates codes as they
 *  expire — its login flow mints a replacement within seconds). */
const QR_REFRESH_MS = 10_000;
/** In-place retries for a /qr 404: the bridge is between codes for
 *  ~1-3s during a rotation, so a short retry lands the fresh code
 *  instead of parking the panel on a dead "expired" state until the
 *  next refresh tick. */
const QR_ROTATION_RETRY_DELAYS_MS = [800, 1600];
/** Poll bridge status every 3s to catch a successful QR scan. */
const STATUS_POLL_MS = 3_000;

/**
 * Zalo Personal connect via QR login.
 *
 * Talks directly to the separate Zalo bridge process over HTTP — not through
 * the Rust backend. The Rust backend can auto-start / stop that process
 * (`start_zalo_bridge` command): on first use it lazy-downloads the
 * standalone `zalo-node-bridge` binary (one time, no Node needed) from
 * the `zalo-node-bridge-v1` GitHub release into `$DIAS_HOME/bin/`,
 * verifies its SHA256, and reuses it afterwards. The bridge restores
 * its saved session so a relaunch skips the QR scan.
 */
export default function ZaloPersonalConnect({
  onConnected,
}: {
  onConnected(): void;
}) {
  const { t } = useLanguage();
  const [phase, setPhase] = useState<
    "checking" | "offline" | "downloading" | "ready"
  >("checking");
  const [downloadPct, setDownloadPct] = useState<number | null>(null);
  const [status, setStatus] = useState<ZaloPersonalBridgeStatus>("qr_pending");
  const [statusError, setStatusError] = useState<string | null>(null);
  const [qrUrl, setQrUrl] = useState<string | null>(null);
  const [qrLoading, setQrLoading] = useState(false);
  const [qrError, setQrError] = useState("");
  const [starting, setStarting] = useState(false);
  const [startMsg, setStartMsg] = useState("");
  const [showAdvanced, setShowAdvanced] = useState(false);
  const qrUrlRef = useRef<string | null>(null);
  const timersRef = useRef<number[]>([]);
  const notifiedRef = useRef(false);
  const downloadFailedRef = useRef(false);

  function clearTimers() {
    for (const t of timersRef.current) window.clearInterval(t);
    timersRef.current = [];
  }

  const revokeQr = useCallback(() => {
    if (qrUrlRef.current) {
      URL.revokeObjectURL(qrUrlRef.current);
      qrUrlRef.current = null;
    }
  }, []);

  const loadQr = useCallback(async () => {
    setQrLoading(true);
    try {
      for (let attempt = 0; ; attempt++) {
        try {
          const url = await getZaloPersonalQR();
          revokeQr();
          qrUrlRef.current = url;
          setQrUrl(url);
          setQrError("");
          return;
        } catch (e) {
          if (
            isZaloQrUnavailable(e) &&
            attempt < QR_ROTATION_RETRY_DELAYS_MS.length
          ) {
            await new Promise((r) =>
              setTimeout(r, QR_ROTATION_RETRY_DELAYS_MS[attempt]),
            );
            continue;
          }
          throw e;
        }
      }
    } catch (e) {
      if (isZaloQrUnavailable(e)) {
        // No live code this instant. Whatever is on screen can only
        // be a dead code — drop it and wait quietly; the refresh
        // interval picks the fresh code up. A 404 here is a routine
        // rotation state, not an error: the previous build surfaced
        // it as a permanent "QR code expired" line even though no
        // user action could ever produce a new code (owner report
        // 2026-11-07).
        revokeQr();
        setQrUrl(null);
        setQrError("");
      } else {
        setQrError(e instanceof Error ? e.message : t("zalo.qrLoadFailed"));
      }
    } finally {
      setQrLoading(false);
    }
  }, [revokeQr, t]);

  const refreshStatus = useCallback(async () => {
    try {
      const s = await getZaloPersonalStatus();
      setStatus(s.status);
      setStatusError(s.error);
      if (s.status === "connected" && !notifiedRef.current) {
        notifiedRef.current = true;
        clearTimers();
        onConnected();
      }
    } catch {
      // Bridge went away mid-session — flip back to offline.
      setPhase("offline");
      clearTimers();
    }
  }, [onConnected]);

  const start = useCallback(async () => {
    clearTimers();
    revokeQr();
    setQrUrl(null);
    notifiedRef.current = false;
    setPhase("checking");
    const running = await checkBridgeRunning();
    if (!running) {
      setPhase("offline");
      return;
    }
    setPhase("ready");
    await refreshStatus();
    await loadQr();
    timersRef.current.push(window.setInterval(() => void loadQr(), QR_REFRESH_MS));
    timersRef.current.push(window.setInterval(() => void refreshStatus(), STATUS_POLL_MS));
  }, [loadQr, refreshStatus, revokeQr]);

  useEffect(() => {
    void start();
    return () => {
      clearTimers();
      revokeQr();
    };
  }, [start, revokeQr]);

  /** Start the bridge via the Tauri backend (lazy-downloads the standalone
   *  binary on first use, with progress events). */
  const startBridge = useCallback(async () => {
    // Outside the Tauri shell there is no native bridge to invoke —
    // show the friendly guidance instead of leaking the internal
    // `@tauri-apps/api` error ("transformCallback" / missing
    // __TAURI_INTERNALS__). Real Tauri errors still surface verbatim.
    if (!isTauriEnvironment()) {
      setPhase("offline");
      setStartMsg(t("zalo.startUnavailableInBrowser"));
      return;
    }
    setStarting(true);
    setStartMsg("");
    setDownloadPct(null);
    downloadFailedRef.current = false;
    let unlisten: (() => void) | null = null;
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      const { listen } = await import("@tauri-apps/api/event");
      unlisten = await listen<{
        phase: "downloading" | "done" | "error";
        downloaded?: number;
        total?: number | null;
        error?: string;
      }>("zalo-bridge-download", (ev) => {
        const p = ev.payload;
        if (p.phase === "downloading") {
          setPhase("downloading");
          setDownloadPct(
            p.total ? Math.round(((p.downloaded ?? 0) / p.total) * 100) : null
          );
        } else if (p.phase === "done") {
          setDownloadPct(null);
        } else if (p.phase === "error") {
          setDownloadPct(null);
          downloadFailedRef.current = true;
          setStartMsg(`${t("zalo.startFailed")}: ${p.error ?? t("zalo.unknownError")}`);
          setPhase("offline");
        }
      });
      const msg = await invoke<string>("start_zalo_bridge");
      // The command's return string is a diagnostic for the app log —
      // it is NOT user copy (it can name host:ports, env vars and file
      // paths, e.g. the adopted-listener line) and must never render
      // verbatim. The only user-actionable outcome is the port being
      // held by a non-bridge process: fail fast with the localized
      // conflict message instead of polling a bridge that can never
      // answer. Every other outcome (started / starting / adopted)
      // just means "wait for the bridge to answer" below.
      if (msg.includes("already in use by another process")) {
        setPhase("offline");
        setStartMsg(t("zalo.portConflict"));
        return;
      }
      setStartMsg("");
      // The bridge may need to download ~30MB on first use — poll until it
      // answers (up to ~5 minutes), the progress event keeps the UI alive.
      let cameUp = false;
      for (let i = 0; i < 150; i++) {
        await new Promise((r) => setTimeout(r, 2000));
        if (downloadFailedRef.current) break;
        if (await checkBridgeRunning()) {
          cameUp = true;
          break;
        }
      }
      if (downloadFailedRef.current) {
        // The download listener already set the offline phase and the
        // concrete error message — don't overwrite either.
        return;
      }
      if (!cameUp) {
        // Poll budget exhausted with the bridge still silent: land on
        // the offline phase with a clear final error instead of leaving
        // the start message hanging as if it were still starting.
        setPhase("offline");
        setStartMsg(`${t("zalo.startFailed")}: ${t("zalo.startTimeout")}`);
        return;
      }
      await start();
    } catch (e) {
      setPhase("offline");
      const raw = e instanceof Error ? e.message : String(e ?? "");
      const tauriUnavailable =
        !isTauriEnvironment() ||
        raw.includes("transformCallback") ||
        raw.includes("__TAURI");
      if (tauriUnavailable) {
        setStartMsg(t("zalo.startUnavailableInBrowser"));
      } else {
        setStartMsg(
          e instanceof Error
            ? `${t("zalo.startFailed")}: ${e.message}`
            : t("zalo.startBridgeFailed")
        );
      }
    } finally {
      unlisten?.();
      setStarting(false);
    }
  }, [start, t]);

  // --- Bridge offline -----------------------------------------------------
  if (phase === "checking") {
    return (
      <p className="flex items-center gap-1.5 text-xs text-[var(--muted)]">
        <Loader2 className="h-3.5 w-3.5 animate-spin" /> {t("zalo.checkingBridge")}
      </p>
    );
  }

  if (phase === "downloading") {
    return (
      <div className="space-y-2">
        <p className="flex items-center gap-1.5 text-xs text-[var(--text)]">
          <Loader2 className="h-3.5 w-3.5 animate-spin" />
          {t("zalo.downloadingBridge")}
          {downloadPct !== null ? ` ${downloadPct}%` : ""}
        </p>
        <div
          className="h-1.5 overflow-hidden rounded-full bg-[var(--surface-2)]"
          role="progressbar"
          aria-valuenow={downloadPct ?? undefined}
          aria-valuemin={0}
          aria-valuemax={100}
        >
          <div
            className="h-full rounded-full bg-[var(--text)] transition-[width]"
            style={{ width: `${downloadPct ?? 8}%` }}
          />
        </div>
        <p className="text-[11px] text-[var(--muted)]">
          {t("zalo.downloadNote")}
        </p>
      </div>
    );
  }

  if (phase === "offline") {
    return (
      <div className="space-y-2">
        <p className="text-xs text-[var(--muted)]">
          {t("zalo.offlineDesc")}
        </p>
        <div className="flex gap-1.5 pt-0.5">
          <button
            type="button"
            onClick={() => void startBridge()}
            disabled={starting}
            className={btnCls}
          >
            {starting ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
            ) : (
              <Smartphone className="h-3.5 w-3.5" />
            )}
            {starting ? t("zalo.startingBridge") : t("zalo.startBridge")}
          </button>
          <button type="button" onClick={() => void start()} className={btnCls}>
            <RefreshCw className="h-3.5 w-3.5" />
            {t("common.retry")}
          </button>
        </div>
        {startMsg && (
          <p className="text-[11px] text-[var(--muted)]">{startMsg}</p>
        )}
        <div>
          <button
            type="button"
            onClick={() => setShowAdvanced((v) => !v)}
            aria-expanded={showAdvanced}
            className="inline-flex items-center gap-1 text-[11px] font-medium text-[var(--muted)] hover:text-[var(--text)]"
          >
            <ChevronDown
              className={`h-3 w-3 transition-transform ${showAdvanced ? "rotate-180" : ""}`}
            />
            {t("zalo.advanced")}
          </button>
          {showAdvanced && (
            <p className="pt-1 text-[11px] text-[var(--muted)]">
              {t("zalo.manualRunAdvanced")}
            </p>
          )}
        </div>
        <p className="text-[11px] text-[var(--muted)]">
          {t("zalo.unofficialWarning")}
        </p>
      </div>
    );
  }

  // --- Connected ----------------------------------------------------------
  if (status === "connected") {
    return (
      <div className="space-y-2">
        <p className="flex items-center gap-1.5 text-xs text-[var(--text)]">
          <span aria-hidden className="h-1.5 w-1.5 rounded-full bg-emerald-500" />
          {t("zalo.connected")}
        </p>
        <p className="text-[11px] text-[var(--muted)]">
          {t("zalo.bridgeRunningNote")}
        </p>
        <div className="flex gap-1.5 pt-0.5">
          <button type="button" onClick={() => void refreshStatus()} className={btnCls}>
            <Unplug className="h-3.5 w-3.5" />
            {t("zalo.recheck")}
          </button>
        </div>
      </div>
    );
  }

  // --- QR login -----------------------------------------------------------
  return (
    <div className="space-y-2">
      <p className="flex items-center gap-1.5 text-xs text-[var(--muted)]">
        <Smartphone className="h-3.5 w-3.5" />
        {t("zalo.scanQr")}
      </p>
      <div className="flex items-center justify-center rounded-lg border border-[var(--border)] bg-white p-3">
        {qrLoading && !qrUrl ? (
          <Loader2 className="h-8 w-8 animate-spin text-neutral-400" />
        ) : qrUrl ? (
          <img
            src={qrUrl}
            alt={t("zalo.qrAlt")}
            className="h-40 w-40"
            draggable={false}
          />
        ) : (
          <QrCode className="h-10 w-10 text-neutral-300" />
        )}
      </div>
      {statusError && (
        <p className="text-xs text-[var(--muted)]" role="alert">{statusError}</p>
      )}
      {qrError && (
        <p className="text-xs text-[var(--muted)]" role="alert">{qrError}</p>
      )}
      <div className="flex gap-1.5 pt-0.5">
        <button type="button" onClick={() => void loadQr()} disabled={qrLoading} className={btnCls}>
          {qrLoading ? (
            <Loader2 className="h-3.5 w-3.5 animate-spin" />
          ) : (
            <RefreshCw className="h-3.5 w-3.5" />
          )}
          {t("zalo.changeQr")}
        </button>
      </div>
      <p className="text-[11px] text-[var(--muted)]">
        {t("zalo.qrNote")}
      </p>
    </div>
  );
}
