/**
 * BrowserViewPanel — live view of one bot's own browser (Bot Browser v2).
 *
 * Frames arrive as SSE (`GET /api/browser/view?bot_id=…`, `event: frame`,
 * JPEG snapshots). The panel is a spectator until the user takes control:
 * only while THIS panel holds control are pointer/keyboard events forwarded
 * (`POST /api/browser/view/input`) — a viewer that has not taken control
 * must never fight the bot for its own browser. On unmount the panel
 * releases control (best effort) and closes the stream, which stops the
 * screencast server-side once the last viewer disconnects.
 */

import { useCallback, useEffect, useRef, useState } from "react";
import {
  AlertTriangle,
  Hand,
  Loader2,
  Maximize2,
  Minimize2,
  Monitor,
  MousePointerClick,
  X,
} from "lucide-react";
import {
  browserViewUrl,
  getBrowserStatus,
  postBrowserViewInput,
  type BrowserBotStatus,
} from "../lib/api";
import { useLanguage } from "../lib/language";

interface Frame {
  src: string;
  width: number;
  height: number;
}

export type BrowserViewMode = "mini" | "full";

interface BrowserViewPanelProps {
  botId: string;
  botName?: string;
  onClose: () => void;
  /** "mini" = small floating screen (spectator), "full" = the drawer
   *  with takeover controls. Son asked for the Muse-style small
   *  screen that can zoom in and out. */
  mode: BrowserViewMode;
  onModeChange: (mode: BrowserViewMode) => void;
}

/** Status poll cadence while the panel is open. */
const STATUS_POLL_MS = 3_000;
/** Mouse-move forwarding cap (~30/s); down/up/wheel are always sent. */
const MOVE_THROTTLE_MS = 33;

/** Named keys forwarded as `key` (single printable chars go as `text`). */
const NAMED_KEYS = new Set([
  "Enter",
  "Tab",
  "Escape",
  "Backspace",
  "Delete",
  "ArrowUp",
  "ArrowDown",
  "ArrowLeft",
  "ArrowRight",
  "Home",
  "End",
  "PageUp",
  "PageDown",
]);

const MOUSE_BUTTONS = ["left", "middle", "right"] as const;

export function BrowserViewPanel({ botId, botName, onClose, mode, onModeChange }: BrowserViewPanelProps) {
  const { t } = useLanguage();
  const [frame, setFrame] = useState<Frame | null>(null);
  const [streamError, setStreamError] = useState(false);
  const [botStatus, setBotStatus] = useState<BrowserBotStatus | null>(null);
  const [heldByMe, setHeldByMe] = useState(false);
  const [controlBusy, setControlBusy] = useState(false);
  const [controlError, setControlError] = useState<string | null>(null);

  const heldRef = useRef(false);
  const modeRef = useRef(mode);
  modeRef.current = mode;
  const imgRef = useRef<HTMLImageElement | null>(null);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const frameRef = useRef<Frame | null>(null);
  const lastMoveSentRef = useRef(0);

  const setHeld = useCallback((next: boolean) => {
    heldRef.current = next;
    setHeldByMe(next);
  }, []);

  /* ---- Live frame stream ------------------------------------------- */
  useEffect(() => {
    setFrame(null);
    setStreamError(false);
    const es = new EventSource(browserViewUrl(botId));
    const onFrame = (ev: MessageEvent) => {
      try {
        const data: unknown = JSON.parse(ev.data as string);
        if (
          typeof data === "object" &&
          data !== null &&
          typeof (data as { jpeg_base64?: unknown }).jpeg_base64 === "string" &&
          typeof (data as { width?: unknown }).width === "number" &&
          typeof (data as { height?: unknown }).height === "number"
        ) {
          const f = data as { jpeg_base64: string; width: number; height: number };
          const next: Frame = {
            src: `data:image/jpeg;base64,${f.jpeg_base64}`,
            width: f.width,
            height: f.height,
          };
          frameRef.current = next;
          setFrame(next);
          setStreamError(false);
        }
      } catch {
        // A malformed frame is dropped; the next one replaces it.
      }
    };
    es.addEventListener("frame", onFrame);
    es.onerror = () => setStreamError(true);
    return () => {
      es.removeEventListener("frame", onFrame);
      es.close();
      // Leaving while driving: hand the wheel back (best effort).
      if (heldRef.current) {
        heldRef.current = false;
        void postBrowserViewInput({ bot_id: botId, type: "release" }).catch(
          () => undefined,
        );
      }
    };
  }, [botId]);

  /* ---- Pool status (URL / tier / control / help) -------------------- */
  useEffect(() => {
    let cancelled = false;
    const poll = async () => {
      try {
        const status = await getBrowserStatus();
        if (cancelled) return;
        const entry = status.bots.find((b) => b.bot_id === botId) ?? null;
        setBotStatus(entry);
        // The server dropped our hold (bot navigated, pool reset, …): sync.
        if (entry && entry.control_held === false && heldRef.current) {
          setHeld(false);
        }
      } catch {
        // Status is advisory; keep the last known entry.
      }
    };
    void poll();
    const timer = setInterval(() => void poll(), STATUS_POLL_MS);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [botId, setHeld]);

  /* ---- Control take / release --------------------------------------- */
  const takeControl = useCallback(async () => {
    if (controlBusy || heldRef.current) return;
    setControlBusy(true);
    setControlError(null);
    try {
      await postBrowserViewInput({ bot_id: botId, type: "take" });
      setHeld(true);
      rootRef.current?.focus();
    } catch (err) {
      setControlError(
        err instanceof Error ? err.message : t("browserView.controlError"),
      );
    } finally {
      setControlBusy(false);
    }
  }, [botId, controlBusy, setHeld, t]);

  const releaseControl = useCallback(async () => {
    if (controlBusy || !heldRef.current) return;
    setControlBusy(true);
    setControlError(null);
    try {
      await postBrowserViewInput({ bot_id: botId, type: "release" });
      setHeld(false);
    } catch (err) {
      setControlError(
        err instanceof Error ? err.message : t("browserView.controlError"),
      );
    } finally {
      setControlBusy(false);
    }
  }, [botId, controlBusy, setHeld, t]);

  /* ---- Input forwarding (only while this panel holds control) ------- */
  /**
   * Map a pointer position over the <img> to frame pixel coordinates.
   * The image is rendered with object-contain, so the visible picture is
   * letterboxed inside the element box: scale by the fitted size and
   * subtract the letterbox offset before scaling to frame pixels.
   */
  const toFrameCoords = useCallback(
    (clientX: number, clientY: number): { x: number; y: number } | null => {
      const img = imgRef.current;
      const f = frameRef.current;
      if (!img || !f || f.width <= 0 || f.height <= 0) return null;
      const rect = img.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) return null;
      const scale = Math.min(rect.width / f.width, rect.height / f.height);
      const shownW = f.width * scale;
      const shownH = f.height * scale;
      const px = (clientX - rect.left - (rect.width - shownW) / 2) / scale;
      const py = (clientY - rect.top - (rect.height - shownH) / 2) / scale;
      return {
        x: Math.max(0, Math.min(f.width - 1, Math.round(px))),
        y: Math.max(0, Math.min(f.height - 1, Math.round(py))),
      };
    },
    [],
  );

  const sendMouse = useCallback(
    (
      action: "down" | "up" | "move" | "wheel",
      pos: { x: number; y: number },
      extra?: { button?: string; deltaX?: number; deltaY?: number },
    ) => {
      if (!heldRef.current) return;
      void postBrowserViewInput({
        bot_id: botId,
        type: "input",
        kind: "mouse",
        action,
        x: pos.x,
        y: pos.y,
        ...extra,
      }).catch(() => undefined);
    },
    [botId],
  );

  const onMouseDown = (e: React.MouseEvent) => {
    rootRef.current?.focus();
    if (!heldRef.current) return;
    const pos = toFrameCoords(e.clientX, e.clientY);
    if (pos) sendMouse("down", pos, { button: MOUSE_BUTTONS[e.button] ?? "left" });
  };

  const onMouseUp = (e: React.MouseEvent) => {
    if (!heldRef.current) return;
    const pos = toFrameCoords(e.clientX, e.clientY);
    if (pos) sendMouse("up", pos, { button: MOUSE_BUTTONS[e.button] ?? "left" });
  };

  const onMouseMove = (e: React.MouseEvent) => {
    if (!heldRef.current) return;
    const now = performance.now();
    if (now - lastMoveSentRef.current < MOVE_THROTTLE_MS) return;
    const pos = toFrameCoords(e.clientX, e.clientY);
    if (!pos) return;
    lastMoveSentRef.current = now;
    sendMouse("move", pos);
  };

  // Wheel must not scroll the app behind the panel: React attaches wheel
  // listeners passively at the root, so use a native non-passive listener.
  useEffect(() => {
    const el = rootRef.current;
    if (!el) return;
    const onWheel = (e: WheelEvent) => {
      // The mini screen must not trap page scroll; the full drawer
      // (and any held-control session) owns the wheel.
      if (modeRef.current === "mini" && !heldRef.current) return;
      e.preventDefault();
      if (!heldRef.current) return;
      const pos = toFrameCoords(e.clientX, e.clientY);
      if (pos) sendMouse("wheel", pos, { deltaX: e.deltaX, deltaY: e.deltaY });
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, [sendMouse, toFrameCoords]);

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (!heldRef.current) return;
    // Leave OS/app shortcuts (Ctrl/Cmd combos) to the shell.
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    if (e.key.length === 1) {
      e.preventDefault();
      void postBrowserViewInput({
        bot_id: botId,
        type: "input",
        kind: "key",
        key: e.key,
        text: e.key,
      }).catch(() => undefined);
    } else if (NAMED_KEYS.has(e.key)) {
      e.preventDefault();
      void postBrowserViewInput({
        bot_id: botId,
        type: "input",
        kind: "key",
        key: e.key,
      }).catch(() => undefined);
    }
  };

  /* ---- Derived display state ---------------------------------------- */
  const help = botStatus?.help ?? null;
  const heldElsewhere = botStatus?.control_held === true && !heldByMe;
  const tierLabel =
    botStatus?.tier === "hot"
      ? t("browserView.tierHot")
      : botStatus?.tier === "warm"
        ? t("browserView.tierWarm")
        : botStatus?.tier === "cold"
          ? t("browserView.tierCold")
          : (botStatus?.tier ?? "—");

  return (
    <aside
      ref={rootRef}
      tabIndex={0}
      onKeyDown={onKeyDown}
      aria-label={t("browserView.title")}
      className={
        mode === "full"
          ? "absolute inset-y-0 right-0 z-30 flex w-[min(620px,94%)] flex-col border-l border-[var(--border)] bg-[var(--surface)] shadow-2xl outline-none"
          : "absolute bottom-4 right-4 z-30 flex w-[min(340px,92%)] flex-col overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--surface)] shadow-2xl outline-none"
      }
    >
      {/* Header: bot + URL/tier + size toggle + close */}
      {mode === "mini" ? (
        <div className="flex items-center gap-1.5 px-2.5 py-1.5">
          <span className="relative flex h-2 w-2 shrink-0" aria-hidden="true">
            <span className={`absolute inline-flex h-full w-full rounded-full ${frame ? "animate-ping bg-emerald-400 opacity-60" : "bg-[var(--muted)] opacity-40"}`} />
            <span className={`relative inline-flex h-2 w-2 rounded-full ${frame ? "bg-emerald-400" : "bg-[var(--muted)]"}`} />
          </span>
          <div className="min-w-0 flex-1 truncate text-[11px] text-[var(--muted)]" title={botStatus?.last_url ?? undefined}>
            <span className="font-semibold text-[var(--text)]">{botName ?? botId}</span>
            {" · "}
            {botStatus?.last_url ?? t("browserView.urlNone")}
          </div>
          <button
            type="button"
            onClick={() => onModeChange("full")}
            aria-label={t("browserView.expand")}
            title={t("browserView.expand")}
            className="rounded-md p-1 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
          >
            <Maximize2 className="h-3.5 w-3.5" aria-hidden="true" />
          </button>
          <button
            type="button"
            onClick={onClose}
            aria-label={t("common.close")}
            className="rounded-md p-1 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
          >
            <X className="h-3.5 w-3.5" aria-hidden="true" />
          </button>
        </div>
      ) : (
        <div className="flex items-center gap-2 px-4 py-3">
          <Monitor size={16} className="shrink-0 text-[var(--muted)]" aria-hidden="true" />
          <div className="min-w-0 flex-1">
            <div className="truncate text-sm font-semibold text-[var(--text)]">
              {botName ?? botId}
            </div>
            <div className="truncate font-mono text-[11px] text-[var(--muted)]" title={botStatus?.last_url}>
              {botStatus?.last_url ?? t("browserView.urlNone")} · {tierLabel}
            </div>
          </div>
          <button
            type="button"
            onClick={() => onModeChange("mini")}
            aria-label={t("browserView.collapse")}
            title={t("browserView.collapse")}
            className="rounded-lg p-1.5 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
          >
            <Minimize2 className="h-4 w-4" aria-hidden="true" />
          </button>
          <button
            type="button"
            onClick={onClose}
            aria-label={t("common.close")}
            className="rounded-lg p-1.5 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
          >
            <X className="h-4 w-4" aria-hidden="true" />
          </button>
        </div>
      )}

      {/* Help banner: the bot is stuck and asked for a human. */}
      {help && mode === "mini" && (
        <button
          type="button"
          onClick={() => onModeChange("full")}
          className="flex items-center gap-2 border-t border-[var(--border)] bg-[var(--surface-2)] px-2.5 py-1.5 text-left text-[11px] font-medium text-[var(--text)]"
        >
          <AlertTriangle size={12} className="shrink-0" aria-hidden="true" />
          <span className="min-w-0 flex-1 truncate">{t("browserView.helpTitle")} — {help.reason}</span>
        </button>
      )}
      {help && mode === "full" && (
        <div className="mx-4 mb-3 flex items-start gap-2.5 rounded-lg border border-[var(--accent)] bg-[var(--surface-2)] px-3 py-2.5">
          <AlertTriangle size={16} className="mt-0.5 shrink-0 text-[var(--text)]" aria-hidden="true" />
          <div className="min-w-0 flex-1">
            <div className="text-xs font-semibold text-[var(--text)]">
              {t("browserView.helpTitle")}
            </div>
            <div className="mt-0.5 break-words text-xs text-[var(--muted)]">{help.reason}</div>
          </div>
          {!heldByMe && (
            <button
              type="button"
              onClick={() => void takeControl()}
              disabled={controlBusy || heldElsewhere}
              className="btn-hover flex shrink-0 items-center gap-1.5 rounded-lg bg-[var(--accent)] px-3 py-1.5 text-xs font-semibold text-[var(--bg)] disabled:cursor-not-allowed disabled:opacity-50"
            >
              <Hand size={13} aria-hidden="true" />
              {t("browserView.takeControl")}
            </button>
          )}
        </div>
      )}

      {/* Screen */}
      <div
        className={
          mode === "full"
            ? "flex min-h-0 flex-1 items-center justify-center overflow-hidden bg-black p-3"
            : "relative aspect-video w-full shrink-0 overflow-hidden bg-black"
        }
      >
        {frame ? (
          <img
            ref={imgRef}
            src={frame.src}
            alt={t("browserView.title")}
            draggable={false}
            onMouseDown={onMouseDown}
            onMouseUp={onMouseUp}
            onMouseMove={onMouseMove}
            onContextMenu={(e) => e.preventDefault()}
            className={`select-none object-contain ${
              mode === "mini" ? "absolute inset-0 h-full w-full" : "max-h-full max-w-full"
            } ${heldByMe ? "cursor-pointer" : "cursor-default"}`}
          />
        ) : (
          <div className={`flex flex-col items-center gap-2 text-center ${mode === "mini" ? "absolute inset-0 justify-center" : ""}`}>
            {streamError ? (
              <AlertTriangle size={20} className="text-[var(--muted)]" aria-hidden="true" />
            ) : (
              <Loader2 size={20} className="animate-spin text-[var(--muted)]" aria-hidden="true" />
            )}
            <p className={`text-[var(--muted)] ${mode === "mini" ? "max-w-52 px-2 text-[11px]" : "max-w-64 text-xs"}`}>
              {streamError ? t("browserView.connectError") : t("browserView.waiting")}
            </p>
          </div>
        )}
      </div>

      {/* Controls (full mode only — the mini screen is a spectator) */}
      {mode === "full" && (
      <div className="flex flex-wrap items-center gap-2 px-4 py-3">
        {heldByMe ? (
          <>
            <span className="flex items-center gap-1.5 text-xs font-medium text-[var(--text)]">
              <MousePointerClick size={14} aria-hidden="true" />
              {t("browserView.heldByYou")}
            </span>
            <button
              type="button"
              onClick={() => void releaseControl()}
              disabled={controlBusy}
              className="btn-hover ml-auto flex items-center gap-1.5 rounded-lg border border-[var(--border)] bg-[var(--surface-2)] px-3 py-1.5 text-xs font-medium text-[var(--text)] hover:bg-[var(--surface-3)] disabled:cursor-not-allowed disabled:opacity-50"
            >
              {controlBusy && <Loader2 size={13} className="animate-spin" aria-hidden="true" />}
              {t("browserView.release")}
            </button>
          </>
        ) : (
          <>
            <span className="min-w-0 flex-1 text-xs text-[var(--muted)]">
              {heldElsewhere ? t("browserView.heldElsewhere") : t("browserView.takeHint")}
            </span>
            <button
              type="button"
              onClick={() => void takeControl()}
              disabled={controlBusy || heldElsewhere}
              className="btn-hover ml-auto flex shrink-0 items-center gap-1.5 rounded-lg bg-[var(--accent)] px-3 py-1.5 text-xs font-semibold text-[var(--bg)] disabled:cursor-not-allowed disabled:opacity-50"
            >
              {controlBusy ? (
                <Loader2 size={13} className="animate-spin" aria-hidden="true" />
              ) : (
                <Hand size={13} aria-hidden="true" />
              )}
              {t("browserView.takeControl")}
            </button>
          </>
        )}
      </div>
      )}
      {controlError && mode === "full" && (
        <p role="alert" className="px-4 pb-3 text-xs text-[var(--muted)]">
          {controlError}
        </p>
      )}
    </aside>
  );
}
