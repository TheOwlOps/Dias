/**
 * DesktopControlPanel — Live OS Desktop preview, global Emergency Kill-Switch
 * (with Ctrl+Shift+Escape hotkey), and per-action permission switches synced
 * with `$DIAS_HOME/desktop-permissions.json`.
 */
import { useCallback, useEffect, useState } from "react";
import { openExternal } from "../lib/platform";
import { Box, ExternalLink, Monitor, OctagonAlert, Play, RefreshCw, Shield, Square, X } from "lucide-react";
import { useLanguage } from "../lib/language";
import {
  captureDesktopPreview,
  getCuaStatus,
  getDesktopStatus,
  saveCuaConfig,
  setDesktopKillSwitch,
  startCuaSandbox,
  stopCuaSandbox,
  updateDesktopPermissions,
  type CuaStatusInfo,
  type DesktopPreview,
} from "../lib/api";

interface Props {
  onClose: () => void;
}


const PERM_KEYS = [
  "screenshot",
  "windows",
  "ui_tree",
  "click",
  "drag",
  "type",
  "clipboard",
] as const;

export function DesktopControlPanel({ onClose }: Props) {
  const { t } = useLanguage();
  const [paused, setPaused] = useState(false);
  const [permissions, setPermissions] = useState<Record<string, "allow" | "deny">>({});
  const [preview, setPreview] = useState<DesktopPreview | null>(null);
  const [autoPoll, setAutoPoll] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [cua, setCua] = useState<CuaStatusInfo | null>(null);
  const [cuaUrl, setCuaUrl] = useState("http://127.0.0.1:3211");
  const [cuaVncUrl, setCuaVncUrl] = useState<string | null>(null);
  const [cuaBusy, setCuaBusy] = useState(false);

  const loadStatus = useCallback(async () => {
    try {
      const [st, cuaSt] = await Promise.all([
        getDesktopStatus(),
        getCuaStatus().catch(() => null),
      ]);
      setPaused(st.paused);
      setPermissions(st.permissions);
      if (cuaSt) {
        setCua(cuaSt);
        setCuaUrl(cuaSt.config.endpoint);
        setCuaVncUrl(cuaSt.config.vnc_url);
      }
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  const refreshPreview = useCallback(async () => {
    setBusy(true);
    try {
      const p = await captureDesktopPreview();
      setPreview(p);
      setPaused(p.paused);
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }, []);

  useEffect(() => {
    void loadStatus();
    void refreshPreview();
  }, [loadStatus, refreshPreview]);

  useEffect(() => {
    if (!autoPoll) return;
    const id = window.setInterval(() => void refreshPreview(), 3000);
    return () => window.clearInterval(id);
  }, [autoPoll, refreshPreview]);

  const toggleKillSwitch = useCallback(async () => {
    const next = !paused;
    try {
      const res = await setDesktopKillSwitch(next);
      setPaused(res.paused);
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, [paused]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.ctrlKey && e.shiftKey && e.key === "Escape") {
        e.preventDefault();
        void setDesktopKillSwitch(true).then((r) => setPaused(r.paused));
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const togglePerm = async (key: string) => {
    const nextVal = permissions[key] === "deny" ? "allow" : "deny";
    const next = { ...permissions, [key]: nextVal as "allow" | "deny" };
    setPermissions(next);
    try {
      const saved = await updateDesktopPermissions({ [key]: nextVal });
      setPermissions(saved);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  return (
    <aside
      aria-label={t("desktopControl.title")}
      className="flex h-full w-[min(460px,44vw)] shrink-0 flex-col border-l border-[var(--border)] bg-[var(--surface)]"
    >
      <header className="flex items-center gap-2 border-b border-[var(--border)] px-4 py-2.5">
        <Monitor className="h-4 w-4 text-[var(--accent)]" aria-hidden="true" />
        <h2 className="flex-1 text-sm font-semibold text-[var(--text)]">
          {t("desktopControl.title")}
        </h2>
        <button
          type="button"
          onClick={onClose}
          aria-label={t("common.close")}
          className="rounded-lg p-1 text-[var(--muted)] hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
        >
          <X className="h-4 w-4" aria-hidden="true" />
        </button>
      </header>

      <div className="flex flex-col gap-3 overflow-y-auto p-4">
        {/* Global Emergency Kill-Switch Banner */}
        <div
          className={`flex items-center justify-between gap-2 rounded-xl border p-3 ${
            paused
              ? "border-rose-500/50 bg-rose-500/10"
              : "border-[var(--border)] bg-[var(--surface-2)]"
          }`}
        >
          <div className="min-w-0">
            <div className="text-xs font-semibold text-[var(--text)]">
              {paused ? t("desktopControl.pausedState") : t("desktopControl.activeState")}
            </div>
            <div className="text-[11px] text-[var(--muted)]">
              {t("desktopControl.hotkeyHint")}
            </div>
          </div>
          <button
            type="button"
            onClick={() => void toggleKillSwitch()}
            className={`inline-flex shrink-0 items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-semibold text-white ${
              paused ? "bg-emerald-600 hover:bg-emerald-500" : "bg-rose-600 hover:bg-rose-500"
            }`}
          >
            {paused ? (
              <>
                <Play className="h-3.5 w-3.5" aria-hidden="true" /> {t("desktopControl.resume")}
              </>
            ) : (
              <>
                <OctagonAlert className="h-3.5 w-3.5" aria-hidden="true" />{" "}
                {t("desktopControl.killSwitch")}
              </>
            )}
          </button>
        </div>

        {/* Live Screen Capture Preview */}
        <div className="rounded-xl border border-[var(--border)] bg-[var(--surface-2)] p-2.5">
          <div className="mb-2 flex items-center justify-between text-xs">
            <span className="font-medium text-[var(--text)]">
              {t("desktopControl.liveScreen")}
              {preview && preview.width > 0 ? ` (${preview.width}×${preview.height})` : ""}
            </span>
            <div className="flex items-center gap-2">
              <label className="inline-flex cursor-pointer items-center gap-1 text-[11px] text-[var(--muted)]">
                <input
                  type="checkbox"
                  checked={autoPoll}
                  onChange={(e) => setAutoPoll(e.target.checked)}
                />
                {t("desktopControl.autoRefresh")}
              </label>
              <button
                type="button"
                disabled={busy}
                onClick={() => void refreshPreview()}
                className="inline-flex items-center gap-1 rounded-md border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--text)] hover:bg-[var(--surface)] disabled:opacity-50"
              >
                <RefreshCw className={`h-3 w-3 ${busy ? "animate-spin" : ""}`} aria-hidden="true" />
                {t("desktopControl.refresh")}
              </button>
            </div>
          </div>
          {preview?.image_base64 ? (
            <img
              src={`data:${preview.mime};base64,${preview.image_base64}`}
              alt={t("desktopControl.liveScreen")}
              className="w-full rounded-lg border border-[var(--border)] object-contain"
            />
          ) : (
            <div className="flex h-36 items-center justify-center text-xs text-[var(--muted)]">
              {busy ? t("desktopControl.capturing") : t("desktopControl.noPreview")}
            </div>
          )}
        </div>

        {error && (
          <p role="alert" className="text-xs text-rose-400">
            {error}
          </p>
        )}

        {/* Per-action permissions ($DIAS_HOME/desktop-permissions.json) */}
        <div className="rounded-xl border border-[var(--border)] bg-[var(--surface-2)] p-3">
          <div className="mb-2 flex items-center gap-1.5 text-xs font-semibold text-[var(--text)]">
            <Shield className="h-3.5 w-3.5 text-[var(--accent)]" aria-hidden="true" />
            {t("desktopControl.permissionsTitle")}
          </div>
          <div className="grid grid-cols-2 gap-1.5">
            {PERM_KEYS.map((k) => {
              const allowed = permissions[k] !== "deny";
              return (
                <button
                  key={k}
                  type="button"
                  aria-pressed={allowed}
                  onClick={() => void togglePerm(k)}
                  className={`flex items-center justify-between rounded-lg border px-2.5 py-1.5 text-xs transition ${
                    allowed
                      ? "border-emerald-500/40 bg-emerald-500/10 text-[var(--text)]"
                      : "border-rose-500/40 bg-rose-500/10 text-[var(--muted)]"
                  }`}
                >
                  <span className="font-mono">{k}</span>
                  <span className="text-[10px] uppercase">{allowed ? "allow" : "deny"}</span>
                </button>
              );
            })}
          </div>
        </div>

        {/* Cua Isolated Sandbox VM (trycua/cua) */}
        <div className="rounded-xl border border-[var(--border)] bg-[var(--surface-2)] p-3">
          <div className="mb-2 flex items-center justify-between text-xs">
            <span className="inline-flex items-center gap-1.5 font-semibold text-[var(--text)]">
              <Box className="h-3.5 w-3.5 text-[var(--accent)]" aria-hidden="true" />
              {t("desktopControl.cuaTitle")}
            </span>
            <span
              className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${
                cua?.reachable
                  ? "bg-emerald-500/15 text-emerald-400"
                  : "bg-[var(--surface)] text-[var(--muted)]"
              }`}
            >
              {cua?.reachable ? t("desktopControl.cuaConnected") : t("desktopControl.cuaOffline")}
            </span>
          </div>
          <div className="flex items-center gap-1.5">
            <input
              type="text"
              aria-label={t("desktopControl.cuaEndpoint")}
              value={cuaUrl}
              onChange={(e) => setCuaUrl(e.target.value)}
              placeholder="http://127.0.0.1:3211"
              className="min-w-0 flex-1 rounded-lg border border-[var(--border)] bg-[var(--surface)] px-2 py-1 font-mono text-[11px] text-[var(--text)]"
            />
            <button
              type="button"
              disabled={cuaBusy}
              onClick={async () => {
                setCuaBusy(true);
                try {
                  await saveCuaConfig({ endpoint: cuaUrl });
                  await loadStatus();
                } catch (e) {
                  setError(e instanceof Error ? e.message : String(e));
                } finally {
                  setCuaBusy(false);
                }
              }}
              className="rounded-lg border border-[var(--border)] px-2.5 py-1 text-[11px] font-medium text-[var(--text)] hover:bg-[var(--surface)] disabled:opacity-50"
            >
              {t("desktopControl.cuaSave")}
            </button>
          </div>
          <div className="mt-2 flex flex-wrap items-center gap-1.5">
            <button
              type="button"
              disabled={cuaBusy}
              onClick={async () => {
                setCuaBusy(true);
                try {
                  const res = await startCuaSandbox();
                  if (res.vnc_url) setCuaVncUrl(res.vnc_url);
                  await loadStatus();
                } catch (e) {
                  setError(e instanceof Error ? e.message : String(e));
                } finally {
                  setCuaBusy(false);
                }
              }}
              className="inline-flex items-center gap-1 rounded-lg bg-[var(--accent)] px-2.5 py-1 text-[11px] font-medium text-[var(--accent-fg)] disabled:opacity-50"
            >
              <Play className="h-3 w-3" aria-hidden="true" /> {t("desktopControl.cuaStartVm")}
            </button>
            <button
              type="button"
              disabled={cuaBusy}
              onClick={async () => {
                setCuaBusy(true);
                try {
                  await stopCuaSandbox();
                  setCuaVncUrl(null);
                  await loadStatus();
                } catch (e) {
                  setError(e instanceof Error ? e.message : String(e));
                } finally {
                  setCuaBusy(false);
                }
              }}
              className="inline-flex items-center gap-1 rounded-lg border border-[var(--border)] px-2.5 py-1 text-[11px] font-medium text-[var(--muted)] hover:text-[var(--text)] disabled:opacity-50"
            >
              <Square className="h-3 w-3" aria-hidden="true" /> {t("desktopControl.cuaStopVm")}
            </button>
            {cuaVncUrl && /^https?:\/\//i.test(cuaVncUrl) && (
              <a
                href={cuaVncUrl}
                target="_blank"
                rel="noopener noreferrer"
                onClick={(e) => {
                  e.preventDefault();
                  void openExternal(cuaVncUrl);
                }}
                className="inline-flex items-center gap-1 rounded-lg border border-emerald-500/40 bg-emerald-500/10 px-2.5 py-1 text-[11px] font-medium text-emerald-600 hover:bg-emerald-500/20 dark:text-emerald-400"
              >
                <ExternalLink className="h-3 w-3" aria-hidden="true" />{" "}
                {t("desktopControl.cuaOpenVm")}
              </a>
            )}
          </div>
        </div>
      </div>
    </aside>
  );
}
