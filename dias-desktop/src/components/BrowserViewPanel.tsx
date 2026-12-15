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
 *
 * Zoom is a pure view concern: 100% = fit-to-panel, steppers go
 * 25–400%, the zoomed stage can be panned (wheel / drag), and the
 * transition is a short ease-out transform on the <img> — the frame
 * stream is never re-requested at a different size. Input mapping goes
 * through lib/browserZoom.framePointFromClient, which reads the
 * element's visual rect, so clicks stay exact at every zoom/pan.
 * No bot-action indicator is drawn: the frame payload carries only
 * { jpeg_base64, width, height } — no cursor/action coordinates exist
 * to draw from.
 */

import { useCallback, useEffect, useRef, useState } from "react";
import {
  AlertTriangle,
  Check,
  Copy,
  Hand,
  Loader2,
  Maximize2,
  Minimize2,
  Monitor,
  MousePointerClick,
  X,
  ZoomIn,
  ZoomOut,
} from "lucide-react";
import {
  browserViewUrl,
  getApiToken,
  getBrowserStatus,
  postBrowserViewInput,
  type BrowserBotStatus,
} from "../lib/api";
import {
  clampZoomPercent,
  displayedFrameSize,
  framePointFromClient,
  stepZoomPercent,
  ZOOM_FIT_PERCENT,
  ZOOM_MAX_PERCENT,
  ZOOM_MIN_PERCENT,
} from "../lib/browserZoom";
import {
  formatReadableUrl,
  isWakingUp,
  tierLocaleKey,
} from "../lib/browserDisplay";
import { useLanguage } from "../lib/language";
import { usePrefersReducedMotion } from "../lib/usePrefersReducedMotion";

interface Frame {
  src: string;
  width: number;
  height: number;
}

export type BrowserViewMode = "side" | "takeover";

interface BrowserViewPanelProps {
  botId: string;
  botName?: string;
  onClose: () => void;
  /** Two access levels beyond the status dot: "side" = the
   *  pinned preview panel inside the chat layout (spectator), and
   *  "takeover" = the full-screen driving seat. A floating window
   *  would cover the conversation — so the preview is pinned
   *  in-flow and never overlays the chat. */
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
  const reducedMotion = usePrefersReducedMotion();
  const [frame, setFrame] = useState<Frame | null>(null);
  const [streamError, setStreamError] = useState(false);
  /** The stream died while a frame was on screen: the frame stays
   *  visible but is STALE (dimmed + banner), never presented as live. */
  const [streamStale, setStreamStale] = useState(false);
  const [botStatus, setBotStatus] = useState<BrowserBotStatus | null>(null);
  /** Tier from the FIRST status poll that found this bot (Wave 6):
   *  the honest basis for "Waking up…" — see isWakingUp. */
  const [firstObservedTier, setFirstObservedTier] = useState<string | null>(null);
  /** Transient "copied" confirmation for the header URL copy button. */
  const [urlCopied, setUrlCopied] = useState(false);
  const [heldByMe, setHeldByMe] = useState(false);
  const [controlBusy, setControlBusy] = useState(false);
  const [controlError, setControlError] = useState<string | null>(null);
  /** View zoom in percent; 100% == fit-to-panel (see lib/browserZoom). */
  const [zoom, setZoom] = useState(ZOOM_FIT_PERCENT);
  const [viewportSize, setViewportSize] = useState<{ width: number; height: number } | null>(null);

  const heldRef = useRef(false);
  const modeRef = useRef(mode);
  modeRef.current = mode;
  const imgRef = useRef<HTMLImageElement | null>(null);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const viewportRef = useRef<HTMLDivElement | null>(null);
  const frameRef = useRef<Frame | null>(null);
  const lastMoveSentRef = useRef(0);
  const zoomRef = useRef(zoom);
  zoomRef.current = zoom;
  const prevZoomRef = useRef(zoom);
  /** Scroll fractions captured just before a zoom change, restored
   *  proportionally once the new layout exists (keeps the same part of
   *  the page in view instead of jumping to a corner). */
  const pendingScrollRef = useRef<{ fx: number; fy: number } | null>(null);
  /** Active drag-pan gesture (only while NOT holding control). */
  const panRef = useRef<{
    pointerId: number;
    startX: number;
    startY: number;
    scrollLeft: number;
    scrollTop: number;
  } | null>(null);

  const setHeld = useCallback((next: boolean) => {
    heldRef.current = next;
    setHeldByMe(next);
  }, []);

  /* ---- Zoom (view-only: the frame stream is never re-requested) ----- */
  const changeZoom = useCallback((next: number) => {
    const clamped = clampZoomPercent(next);
    if (clamped === zoomRef.current) return;
    // Remember which part of the page is in view, as fractions of the
    // scrollable range, so the zoom keeps the user's place.
    const el = viewportRef.current;
    if (el) {
      const maxX = el.scrollWidth - el.clientWidth;
      const maxY = el.scrollHeight - el.clientHeight;
      pendingScrollRef.current = {
        fx: maxX > 0 ? el.scrollLeft / maxX : 0.5,
        fy: maxY > 0 ? el.scrollTop / maxY : 0.5,
      };
    }
    setZoom(clamped);
  }, []);

  const zoomIn = useCallback(
    () => changeZoom(stepZoomPercent(zoomRef.current, 1)),
    [changeZoom],
  );
  const zoomOut = useCallback(
    () => changeZoom(stepZoomPercent(zoomRef.current, -1)),
    [changeZoom],
  );
  const zoomFit = useCallback(
    () => changeZoom(ZOOM_FIT_PERCENT),
    [changeZoom],
  );

  /* Track the viewport size so the fit size can be computed. The
   * viewport's padding (p-3 / p-6 by mode) is subtracted: the fit is
   * against the content box the stage actually gets. */
  useEffect(() => {
    const el = viewportRef.current;
    if (!el) return;
    const update = () => {
      const pad = (mode === "takeover" ? 24 : 12) * 2;
      setViewportSize({
        width: Math.max(0, el.clientWidth - pad),
        height: Math.max(0, el.clientHeight - pad),
      });
    };
    update();
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(update);
    ro.observe(el);
    return () => ro.disconnect();
  }, [mode]);

  /* After a zoom change: restore the scroll fractions against the new
   * layout, and animate the frame from the old visual size to the new
   * one with a short ease-out transform. The transform is visual only —
   * framePointFromClient reads the visual rect, so input mapping stays
   * exact even mid-animation. NO bounce/spring (owner rule); under
   * reduced motion the change is instant. */
  useEffect(() => {
    const prev = prevZoomRef.current;
    prevZoomRef.current = zoom;
    const el = viewportRef.current;
    if (el && pendingScrollRef.current) {
      const { fx, fy } = pendingScrollRef.current;
      pendingScrollRef.current = null;
      requestAnimationFrame(() => {
        el.scrollLeft = fx * Math.max(0, el.scrollWidth - el.clientWidth);
        el.scrollTop = fy * Math.max(0, el.scrollHeight - el.clientHeight);
      });
    }
    const img = imgRef.current;
    if (!img || reducedMotion || prev === zoom) return;
    const ratio = prev / zoom;
    if (!Number.isFinite(ratio) || ratio <= 0 || ratio === 1) return;
    img.style.transition = "none";
    img.style.transform = `scale(${ratio})`;
    const raf = requestAnimationFrame(() => {
      img.style.transition = "transform var(--motion-enter-sm)";
      img.style.transform = "scale(1)";
    });
    return () => cancelAnimationFrame(raf);
  }, [zoom, reducedMotion]);

  /* ---- Live frame stream ------------------------------------------- */
  useEffect(() => {
    setFrame(null);
    frameRef.current = null;
    setStreamError(false);
    setStreamStale(false);
    setFirstObservedTier(null);
    setUrlCopied(false);
    setZoom(ZOOM_FIT_PERCENT);
    prevZoomRef.current = ZOOM_FIT_PERCENT;
    // EventSource cannot set headers, so the stream opens only
    // after the token resolves and rides as the scoped ?token=
    // parameter (auth-tighten; the core accepts it on this GET
    // shape only). `disposed` guards the async gap on unmount.
    let es: EventSource | null = null;
    let disposed = false;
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
          setStreamStale(false);
        }
      } catch {
        // A malformed frame is dropped; the next one replaces it.
      }
    };
    /* Stream failure (Finding 1 + N1). Two different failures share
     * the EventSource `error` event type, and this ONE handler tells
     * them apart by PAYLOAD. (Registering both
     * addEventListener("error") and `onerror` conflates them: in a
     * real browser both fire for both kinds, so the bare-error
     * branch below would never run — N1.)
     *
     * - An error event WITH data is the server's named SSE `error`
     *   event: view_start failed terminally and the server is
     *   closing the stream. Definitive — close the EventSource
     *   (otherwise it auto-reconnects every ~3s FOREVER, each retry
     *   re-issuing view_start server-side), show the error when
     *   there is no frame, and mark an existing frame stale.
     * - A BARE error event (no data) is connection-level: the
     *   transport dropped but the server sent no verdict. Do NOT
     *   close. With a frame, mark it stale — the EventSource
     *   retries natively, and if the transport recovers the next
     *   frame clears the mark (onFrame). With no frame yet, stay
     *   in the connecting state and let the native retry run: that
     *   is acceptable ONLY because a genuine view_start failure
     *   always arrives as the data-bearing event above on the
     *   retried connection, which then closes the stream — so the
     *   retry cannot spin forever on a dead view_start, only on a
     *   dead transport, where retrying is the point. */
    const onStreamError = (ev: Event) => {
      const data = (ev as MessageEvent).data;
      if (typeof data === "string" && data.length > 0) {
        es?.close();
        if (frameRef.current) setStreamStale(true);
        setStreamError(true);
      } else if (frameRef.current) {
        setStreamStale(true);
      }
    };
    void (async () => {
      const token = await getApiToken().catch(() => "");
      if (disposed) return;
      es = new EventSource(browserViewUrl(botId, token));
      es.addEventListener("frame", onFrame);
      es.addEventListener("error", onStreamError);
    })();
    return () => {
      disposed = true;
      if (es) {
        es.removeEventListener("frame", onFrame);
        es.removeEventListener("error", onStreamError);
        es.close();
      }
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
        if (entry) {
          setFirstObservedTier((prev) => prev ?? entry.tier);
        }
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

  /**
   * Hand the wheel back. With no argument this is the plain
   * release (no outcome on the wire — the sidecar records
   * nothing). The hand-back window (Wave 6) passes its outcome:
   * "done" for «I'm done, continue», "skipped" for «Skip this
   * step» — genuinely different server-side records, not two
   * labels for one action.
   */
  const releaseControl = useCallback(
    async (helpOutcome?: "done" | "skipped") => {
      if (controlBusy || !heldRef.current) return;
      setControlBusy(true);
      setControlError(null);
      try {
        await postBrowserViewInput({
          bot_id: botId,
          type: "release",
          ...(helpOutcome ? { help_outcome: helpOutcome } : {}),
        });
        setHeld(false);
      } catch (err) {
        setControlError(
          err instanceof Error ? err.message : t("browserView.controlError"),
        );
      } finally {
        setControlBusy(false);
      }
    },
    [botId, controlBusy, setHeld, t],
  );

  /** Back to the side panel: hand the wheel back first if we hold it. */
  const collapseToSide = useCallback(async () => {
    if (heldRef.current) await releaseControl();
    onModeChange("side");
  }, [releaseControl, onModeChange]);

  /** Copy the FULL raw URL (the header displays the readable form). */
  const copyUrl = useCallback(async () => {
    const raw = botStatus?.last_url;
    if (!raw) return;
    try {
      await navigator.clipboard.writeText(raw);
      setUrlCopied(true);
      setTimeout(() => setUrlCopied(false), 1500);
    } catch {
      // Clipboard unavailable (permissions/webview) — the full URL
      // stays available in the header's title tooltip.
    }
  }, [botStatus?.last_url]);

  /* ---- Input forwarding (only while this panel holds control) ------- */
  /**
   * Map a pointer position over the <img> to frame pixel coordinates.
   * The image box is sized to exactly the displayed frame size (same
   * aspect, no letterboxing) at the current zoom, and
   * `getBoundingClientRect()` reports the *visual* box — already
   * accounting for the pan/scroll offset and the animated zoom
   * transform — so the pure mapping in lib/browserZoom stays exact at
   * every zoom level and pan offset (proven in browserZoom.test.ts).
   */
  const toFrameCoords = useCallback(
    (clientX: number, clientY: number): { x: number; y: number } | null => {
      const img = imgRef.current;
      const f = frameRef.current;
      if (!img || !f) return null;
      return framePointFromClient(clientX, clientY, img.getBoundingClientRect(), f);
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
      if (!heldRef.current) {
        // Zoomed past fit and not driving: let the wheel pan the
        // zoomed view natively (the viewport has overflow + overscroll
        // containment) instead of forwarding or trapping it.
        if (zoomRef.current > ZOOM_FIT_PERCENT) return;
        // The mini screen must not trap page scroll; the full drawer
        // (and any held-control session) owns the wheel.
        if (modeRef.current === "side") return;
        e.preventDefault();
        return;
      }
      e.preventDefault();
      const pos = toFrameCoords(e.clientX, e.clientY);
      if (pos) sendMouse("wheel", pos, { deltaX: e.deltaX, deltaY: e.deltaY });
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, [sendMouse, toFrameCoords]);

  /* ---- Drag-pan (spectator only; while driving, drags are the page's) */
  const onViewportPointerDown = (e: React.PointerEvent) => {
    if (heldRef.current || zoomRef.current <= ZOOM_FIT_PERCENT || e.button !== 0) return;
    const el = viewportRef.current;
    if (!el) return;
    panRef.current = {
      pointerId: e.pointerId,
      startX: e.clientX,
      startY: e.clientY,
      scrollLeft: el.scrollLeft,
      scrollTop: el.scrollTop,
    };
    el.setPointerCapture?.(e.pointerId);
  };

  const onViewportPointerMove = (e: React.PointerEvent) => {
    const pan = panRef.current;
    const el = viewportRef.current;
    if (!pan || !el || pan.pointerId !== e.pointerId) return;
    el.scrollLeft = pan.scrollLeft - (e.clientX - pan.startX);
    el.scrollTop = pan.scrollTop - (e.clientY - pan.startY);
  };

  const endViewportPan = (e: React.PointerEvent) => {
    if (panRef.current?.pointerId === e.pointerId) panRef.current = null;
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    // Zoom shortcuts win over page forwarding: Ctrl/Cmd + +/-/0 always;
    // plain +/- only while spectating (while driving, plain keys are
    // text for the bot's page and must reach it untouched).
    const withModifier = e.ctrlKey || e.metaKey;
    if (withModifier && (e.key === "+" || e.key === "=")) {
      e.preventDefault();
      zoomIn();
      return;
    }
    if (withModifier && (e.key === "-" || e.key === "_")) {
      e.preventDefault();
      zoomOut();
      return;
    }
    if (withModifier && e.key === "0") {
      e.preventDefault();
      zoomFit();
      return;
    }
    if (!heldRef.current && (e.key === "+" || e.key === "=")) {
      e.preventDefault();
      zoomIn();
      return;
    }
    if (!heldRef.current && (e.key === "-" || e.key === "_")) {
      e.preventDefault();
      zoomOut();
      return;
    }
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
  /** Wave 6 hand-back window condition: takeover + help pending +
   *  THIS panel holds control. Exactly then, the footer becomes
   *  the two-button hand-back window titled by the task. */
  const handBackActive = mode === "takeover" && help !== null && heldByMe;
  const waking = isWakingUp({
    firstObservedTier,
    hasFrame: frame !== null,
  });
  const knownTier =
    botStatus && ["hot", "warm", "cold"].includes(botStatus.tier)
      ? botStatus.tier
      : null;
  const tierLabel = waking
    ? t("browserView.waking")
    : knownTier
      ? t(tierLocaleKey(knownTier))
      : (botStatus?.tier ?? "—");
  const readableUrl = formatReadableUrl(botStatus?.last_url);
  /** On-screen size of the frame at the current zoom (100% = fit). */
  const displaySize =
    frame && viewportSize ? displayedFrameSize(frame, viewportSize, zoom) : null;
  const pannable = zoom > ZOOM_FIT_PERCENT && !heldByMe;

  return (
    <aside
      ref={rootRef}
      tabIndex={0}
      onKeyDown={onKeyDown}
      aria-label={t("browserView.title")}
      className={
        mode === "takeover"
          ? "panel-slide-in-right fixed inset-0 z-50 flex flex-col bg-[var(--surface)] outline-none"
          : "panel-slide-in-right relative flex h-full w-[400px] shrink-0 flex-col border-l border-[var(--border)] bg-[var(--surface)] outline-none"
      }
    >
      {/* Header: bot + URL/tier + size toggle + close */}
      <div className="flex items-center gap-2 px-4 py-3">
        <Monitor size={16} className="shrink-0 text-[var(--muted)]" aria-hidden="true" />
        <div className="min-w-0 flex-1">
          <div className="truncate text-sm font-semibold text-[var(--text)]">
            {botName ?? botId}
          </div>
          <div className="flex items-start gap-1">
            <div
              className="line-clamp-2 min-w-0 text-[13px] leading-snug text-[var(--muted)] [overflow-wrap:anywhere]"
              title={botStatus?.last_url}
            >
              {readableUrl ?? t("browserView.urlNone")} · {tierLabel}
            </div>
            {botStatus?.last_url && (
              <button
                type="button"
                onClick={() => void copyUrl()}
                aria-label={urlCopied ? t("chat.copied") : t("chat.copy")}
                title={urlCopied ? t("chat.copied") : t("chat.copy")}
                className="shrink-0 rounded-md p-1 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
              >
                {urlCopied ? (
                  <Check className="h-3.5 w-3.5" aria-hidden="true" />
                ) : (
                  <Copy className="h-3.5 w-3.5" aria-hidden="true" />
                )}
              </button>
            )}
          </div>
        </div>
        {mode === "side" ? (
          <button
            type="button"
            onClick={() => onModeChange("takeover")}
            aria-label={t("browserView.expand")}
            title={t("browserView.expand")}
            className="rounded-[var(--radius-control)] p-1.5 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
          >
            <Maximize2 className="h-4 w-4" aria-hidden="true" />
          </button>
        ) : (
          <button
            type="button"
            onClick={() => void collapseToSide()}
            aria-label={t("browserView.collapse")}
            title={t("browserView.collapse")}
            className="rounded-[var(--radius-control)] p-1.5 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
          >
            <Minimize2 className="h-4 w-4" aria-hidden="true" />
          </button>
        )}
        <button
          type="button"
          onClick={onClose}
          aria-label={t("common.close")}
          className="rounded-[var(--radius-control)] p-1.5 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
        >
          <X className="h-4 w-4" aria-hidden="true" />
        </button>
      </div>

      {/* Help banner: the bot is stuck and asked for a human. In the
          side preview the action jumps to the full-screen takeover;
          there the same banner takes control directly. */}
      {help && (
        <div className="mx-4 mb-3 flex items-start gap-2.5 rounded-[var(--radius-control)] border border-[var(--accent)] bg-[var(--surface-2)] px-3 py-2.5">
          <AlertTriangle size={16} className="mt-0.5 shrink-0 text-[var(--text)]" aria-hidden="true" />
          <div className="min-w-0 flex-1">
            <div className="text-xs font-semibold text-[var(--text)]">
              {t("browserView.helpTitle")}
            </div>
            <div className="mt-0.5 break-words text-xs text-[var(--muted)]">{help.reason}</div>
          </div>
          {!heldByMe &&
            (mode === "side" ? (
              <button
                type="button"
                onClick={() => onModeChange("takeover")}
                className="btn-hover flex shrink-0 items-center gap-1.5 rounded-lg bg-[var(--accent)] px-3 py-1.5 text-xs font-semibold text-[var(--bg)]"
              >
                <Maximize2 size={13} aria-hidden="true" />
                {t("browserView.expand")}
              </button>
            ) : (
              <button
                type="button"
                onClick={() => void takeControl()}
                disabled={controlBusy || heldElsewhere}
                className="btn-hover flex shrink-0 items-center gap-1.5 rounded-lg bg-[var(--accent)] px-3 py-1.5 text-xs font-semibold text-[var(--bg)] disabled:cursor-not-allowed disabled:opacity-50"
              >
                <Hand size={13} aria-hidden="true" />
                {t("browserView.takeControl")}
              </button>
            ))}
        </div>
      )}

      {/* Stale-frame banner: the stream died with a frame on screen.
          The frame below is dimmed/desaturated — it is the LAST
          picture, not a live one. */}
      {frame && streamStale && (
        <div
          role="alert"
          className="mx-4 mb-3 flex items-center gap-2 rounded-[var(--radius-control)] border border-[var(--border)] bg-[var(--surface-2)] px-3 py-2 text-xs text-[var(--muted)]"
        >
          <AlertTriangle size={14} className="shrink-0" aria-hidden="true" />
          <span>{t("browserView.connectError")}</span>
        </div>
      )}

      {/* Screen: a scrollable viewport (pan when zoomed past fit) with
          the frame on a stage sized to exactly the displayed frame
          size — margin:auto centres it when smaller than the viewport
          and lets it scroll when larger. Zoom is layout + a visual
          transform transition only; the SSE frame stream is untouched. */}
      <div
        ref={viewportRef}
        onPointerDown={onViewportPointerDown}
        onPointerMove={onViewportPointerMove}
        onPointerUp={endViewportPan}
        onPointerCancel={endViewportPan}
        className={`flex min-h-0 flex-1 overflow-auto overscroll-contain bg-black ${
          mode === "takeover" ? "p-6" : "p-3"
        } ${pannable ? "cursor-grab active:cursor-grabbing" : ""}`}
      >
        {frame ? (
          <div
            className="m-auto shrink-0"
            style={
              displaySize
                ? { width: displaySize.width, height: displaySize.height }
                : undefined
            }
          >
            <img
              ref={imgRef}
              src={frame.src}
              alt={t("browserView.title")}
              draggable={false}
              style={
                streamStale
                  ? { opacity: 0.55, filter: "grayscale(1)" }
                  : undefined
              }
              onMouseDown={onMouseDown}
              onMouseUp={onMouseUp}
              onMouseMove={onMouseMove}
              onContextMenu={(e) => e.preventDefault()}
              className={`block h-full w-full select-none object-contain ${
                heldByMe ? "cursor-pointer" : "cursor-default"
              }`}
            />
          </div>
        ) : (
          <div className="m-auto flex flex-col items-center gap-2 text-center">
            {streamError ? (
              <AlertTriangle size={20} className="text-[var(--muted)]" aria-hidden="true" />
            ) : (
              <Loader2 size={20} className="animate-spin text-[var(--muted)]" aria-hidden="true" />
            )}
            <p className="max-w-64 text-xs text-[var(--muted)]">
              {streamError ? t("browserView.connectError") : t("browserView.waiting")}
            </p>
          </div>
        )}
      </div>

      {/* Zoom controls: Fit (=100%, the default) / steppers / level.
          Clicking the level resets to 100%. Shortcuts: Ctrl/Cmd +/-/0,
          plain +/- while spectating. */}
      {frame && (
        <div
          className="flex items-center justify-center gap-1 px-4 py-2"
          role="group"
          aria-label={t("browserView.zoomLabel")}
        >
          <button
            type="button"
            onClick={zoomFit}
            aria-pressed={zoom === ZOOM_FIT_PERCENT}
            className={`rounded-lg px-2.5 py-1.5 text-xs font-medium transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)] ${
              zoom === ZOOM_FIT_PERCENT
                ? "bg-[var(--surface-2)] text-[var(--text)]"
                : "text-[var(--muted)]"
            }`}
          >
            {t("browserView.zoomFit")}
          </button>
          <button
            type="button"
            onClick={zoomOut}
            disabled={zoom <= ZOOM_MIN_PERCENT}
            aria-label={t("browserView.zoomOut")}
            title={t("browserView.zoomOut")}
            className="rounded-[var(--radius-control)] p-1.5 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)] disabled:cursor-not-allowed disabled:opacity-40"
          >
            <ZoomOut className="h-4 w-4" aria-hidden="true" />
          </button>
          <button
            type="button"
            onClick={zoomFit}
            disabled={zoom === ZOOM_FIT_PERCENT}
            aria-label={t("browserView.zoomReset")}
            title={t("browserView.zoomReset")}
            className="min-w-14 rounded-[var(--radius-control)] px-2 py-1.5 text-center text-xs font-medium tabular-nums text-[var(--text)] transition-colors hover:bg-[var(--surface-2)] disabled:cursor-default disabled:opacity-60"
          >
            {zoom}%
          </button>
          <button
            type="button"
            onClick={zoomIn}
            disabled={zoom >= ZOOM_MAX_PERCENT}
            aria-label={t("browserView.zoomIn")}
            title={t("browserView.zoomIn")}
            className="rounded-[var(--radius-control)] p-1.5 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)] disabled:cursor-not-allowed disabled:opacity-40"
          >
            <ZoomIn className="h-4 w-4" aria-hidden="true" />
          </button>
        </div>
      )}

      {/* Controls: the side preview only offers the jump to takeover
          (watching must not fight the bot); driving lives full-screen. */}
      {mode === "side" ? (
        <div className="flex items-center gap-2 px-4 py-3">
          <span className="min-w-0 flex-1 text-xs text-[var(--muted)]">
            {t("browserView.takeHint")}
          </span>
          <button
            type="button"
            onClick={() => onModeChange("takeover")}
            className="btn-hover ml-auto flex shrink-0 items-center gap-1.5 rounded-lg bg-[var(--accent)] px-3 py-1.5 text-xs font-semibold text-[var(--bg)]"
          >
            <Maximize2 size={13} aria-hidden="true" />
            {t("browserView.expand")}
          </button>
        </div>
      ) : handBackActive ? (
        /* Hand-back window (Wave 6): while a help request is
         * pending and this panel holds control, the footer IS the
         * window titled by the task — the bot's help
         * reason verbatim — with EXACTLY two buttons. Skip and
         * Done are different server-side outcomes, not two labels
         * for one release. */
        <div className="px-4 py-3" data-handback-window="true">
          <div className="break-words text-sm font-semibold text-[var(--text)]">
            {help.reason}
          </div>
          <div className="mt-2.5 flex flex-wrap items-center gap-2">
            <button
              type="button"
              onClick={() => void releaseControl("skipped")}
              disabled={controlBusy}
              className="btn-hover flex items-center gap-1.5 rounded-lg border border-[var(--border)] bg-[var(--surface-2)] px-3 py-1.5 text-xs font-medium text-[var(--text)] hover:bg-[var(--surface-3)] disabled:cursor-not-allowed disabled:opacity-50"
            >
              {controlBusy && <Loader2 size={13} className="animate-spin" aria-hidden="true" />}
              {t("browserView.handBackSkip")}
            </button>
            <button
              type="button"
              onClick={() => void releaseControl("done")}
              disabled={controlBusy}
              className="btn-hover ml-auto flex items-center gap-1.5 rounded-lg bg-[var(--accent)] px-3 py-1.5 text-xs font-semibold text-[var(--bg)] disabled:cursor-not-allowed disabled:opacity-50"
            >
              {controlBusy && <Loader2 size={13} className="animate-spin" aria-hidden="true" />}
              {t("browserView.handBackDone")}
            </button>
          </div>
        </div>
      ) : (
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
      {controlError && mode === "takeover" && (
        <p role="alert" className="px-4 pb-3 text-xs text-[var(--muted)]">
          {controlError}
        </p>
      )}
    </aside>
  );
}
