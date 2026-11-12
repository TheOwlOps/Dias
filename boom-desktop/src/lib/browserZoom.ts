/**
 * Browser-view zoom math (WS-B) — pure helpers behind BrowserViewPanel.
 *
 * Model: 100% == fit-to-panel. The bot's frame is scaled so the whole
 * screen fits the viewport (that is the default and the GrokBot-evidenced
 * behaviour, see wsb-grokbot-findings.md); a zoom of 200% shows the frame
 * at twice the fit size, 50% at half. Zoom only changes how the already
 * received frame is laid out — it never asks the sidecar for a different
 * stream.
 *
 * Coordinate correctness: the rendered <img> box is sized to exactly the
 * displayed frame size (same aspect ratio, no letterboxing), so a visual
 * point maps to frame pixels by a pure linear scale from the element's
 * bounding rect. That rect already accounts for CSS transforms (the
 * animated zoom transition), scroll/pan offsets of the viewport, and the
 * panel's position — so `framePointFromClient` stays correct at every
 * zoom level, every pan offset, and even mid-transition.
 */

export interface SizeLike {
  width: number;
  height: number;
}

export interface RectLike {
  left: number;
  top: number;
  width: number;
  height: number;
}

/** Zoom percent where the whole frame exactly fits the viewport. */
export const ZOOM_FIT_PERCENT = 100;
export const ZOOM_MIN_PERCENT = 25;
export const ZOOM_MAX_PERCENT = 400;
export const ZOOM_STEP_PERCENT = 25;

/** Clamp (and round) a zoom percent into the supported range. */
export function clampZoomPercent(percent: number): number {
  if (!Number.isFinite(percent)) return ZOOM_FIT_PERCENT;
  return Math.max(
    ZOOM_MIN_PERCENT,
    Math.min(ZOOM_MAX_PERCENT, Math.round(percent)),
  );
}

/** One stepper click from `percent` in `direction` (+1 in, -1 out). */
export function stepZoomPercent(percent: number, direction: 1 | -1): number {
  return clampZoomPercent(percent + direction * ZOOM_STEP_PERCENT);
}

/** Scale factor that fits `frame` entirely inside `viewport` (<= axes). */
export function fitScale(frame: SizeLike, viewport: SizeLike): number {
  if (
    frame.width <= 0 ||
    frame.height <= 0 ||
    viewport.width <= 0 ||
    viewport.height <= 0
  ) {
    return 0;
  }
  return Math.min(
    viewport.width / frame.width,
    viewport.height / frame.height,
  );
}

/**
 * On-screen (CSS px) size of the frame at `zoomPercent`, where 100% is
 * the fit size. Returns 0×0 when either size is unusable.
 */
export function displayedFrameSize(
  frame: SizeLike,
  viewport: SizeLike,
  zoomPercent: number,
): SizeLike {
  const scale = fitScale(frame, viewport);
  if (scale <= 0) return { width: 0, height: 0 };
  const z = clampZoomPercent(zoomPercent) / 100;
  return { width: frame.width * scale * z, height: frame.height * scale * z };
}

/**
 * Map a pointer position (client coordinates) over the rendered frame
 * element to frame pixel coordinates.
 *
 * `rect` is the element's *visual* box (e.g. `getBoundingClientRect()`),
 * which already includes any transform, pan/scroll offset, and panel
 * position — the mapping is a linear scale from that box onto the frame,
 * clamped to the frame's pixel bounds. This is exactly the pre-zoom
 * mapping generalised: at zoom 100% with no pan it reduces to scaling
 * the fit box, and under zoom z + pan p the visual point that shows a
 * given frame pixel maps back to that same pixel.
 *
 * Returns null when the rect or frame has no usable size.
 */
export function framePointFromClient(
  clientX: number,
  clientY: number,
  rect: RectLike,
  frame: SizeLike,
): { x: number; y: number } | null {
  if (
    rect.width <= 0 ||
    rect.height <= 0 ||
    frame.width <= 0 ||
    frame.height <= 0
  ) {
    return null;
  }
  const px = ((clientX - rect.left) / rect.width) * frame.width;
  const py = ((clientY - rect.top) / rect.height) * frame.height;
  return {
    x: Math.max(0, Math.min(frame.width - 1, Math.round(px))),
    y: Math.max(0, Math.min(frame.height - 1, Math.round(py))),
  };
}
