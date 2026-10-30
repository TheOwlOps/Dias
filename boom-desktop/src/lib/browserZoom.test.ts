/**
 * Zoom math for the bot-browser view (WS-B). The load-bearing test is
 * the coordinate proof: at EVERY zoom level and pan offset, the visual
 * point that displays a given frame pixel must map back to exactly
 * that pixel — otherwise take-control clicks would land in the wrong
 * place on the bot's page as soon as the user zooms.
 */
import { describe, expect, it } from "vitest";
import {
  clampZoomPercent,
  displayedFrameSize,
  fitScale,
  framePointFromClient,
  stepZoomPercent,
  ZOOM_MAX_PERCENT,
  ZOOM_MIN_PERCENT,
  type RectLike,
} from "./browserZoom";

const FRAME = { width: 1280, height: 800 };
const VIEWPORT = { width: 400, height: 300 };

/** The rect the <img> would report if `framePoint` is centred under the
 * cursor at (`clientX`, `clientY`) — derived, not hand-tuned. */
function rectShowingPointAt(
  framePoint: { x: number; y: number },
  display: { width: number; height: number },
  clientX: number,
  clientY: number,
): RectLike {
  return {
    left: clientX - (framePoint.x / FRAME.width) * display.width,
    top: clientY - (framePoint.y / FRAME.height) * display.height,
    width: display.width,
    height: display.height,
  };
}

describe("clampZoomPercent / stepZoomPercent", () => {
  it("clamps into [25, 400] and rounds", () => {
    expect(clampZoomPercent(0)).toBe(ZOOM_MIN_PERCENT);
    expect(clampZoomPercent(10_000)).toBe(ZOOM_MAX_PERCENT);
    expect(clampZoomPercent(137.6)).toBe(138);
    expect(clampZoomPercent(Number.NaN)).toBe(100);
  });

  it("steps by 25 and stops at the bounds", () => {
    expect(stepZoomPercent(100, 1)).toBe(125);
    expect(stepZoomPercent(100, -1)).toBe(75);
    expect(stepZoomPercent(ZOOM_MAX_PERCENT, 1)).toBe(ZOOM_MAX_PERCENT);
    expect(stepZoomPercent(ZOOM_MIN_PERCENT, -1)).toBe(ZOOM_MIN_PERCENT);
  });
});

describe("fitScale / displayedFrameSize", () => {
  it("100% is exactly the fit size", () => {
    expect(fitScale(FRAME, VIEWPORT)).toBeCloseTo(0.3125);
    const fit = displayedFrameSize(FRAME, VIEWPORT, 100);
    expect(fit.width).toBeCloseTo(400);
    expect(fit.height).toBeCloseTo(250);
  });

  it("200% doubles the fit size, 50% halves it", () => {
    const dbl = displayedFrameSize(FRAME, VIEWPORT, 200);
    expect(dbl.width).toBeCloseTo(800);
    expect(dbl.height).toBeCloseTo(500);
    const half = displayedFrameSize(FRAME, VIEWPORT, 50);
    expect(half.width).toBeCloseTo(200);
    expect(half.height).toBeCloseTo(125);
  });

  it("degenerate sizes yield 0", () => {
    expect(fitScale({ width: 0, height: 10 }, VIEWPORT)).toBe(0);
    expect(displayedFrameSize(FRAME, { width: 0, height: 0 }, 100)).toEqual({
      width: 0,
      height: 0,
    });
  });
});

describe("framePointFromClient — take-control mapping proof", () => {
  it("at fit (zoom 100, no pan) matches the pre-zoom mapping", () => {
    const display = displayedFrameSize(FRAME, VIEWPORT, 100);
    // Panel at (10, 20): centre of the fit image is frame (640, 400).
    const rect: RectLike = { left: 10, top: 20, ...display };
    expect(framePointFromClient(10, 20, rect, FRAME)).toEqual({ x: 0, y: 0 });
    expect(framePointFromClient(210, 145, rect, FRAME)).toEqual({
      x: 640,
      y: 400,
    });
    expect(framePointFromClient(409, 269, rect, FRAME)).toEqual({
      x: 1277,
      y: 797,
    });
  });

  it("maps the visual point of a frame pixel back to that pixel at every zoom and pan", () => {
    const framePoints = [
      { x: 0, y: 0 },
      { x: 640, y: 400 },
      { x: 1279, y: 799 },
      { x: 300, y: 123 },
      { x: 1024, y: 640 },
    ];
    // Pan offsets are folded into the rect, exactly as
    // getBoundingClientRect() reports a scrolled/transformed element:
    // rect.left = panelLeft - scrollLeft (+ centre offset when the
    // display is smaller than the viewport).
    const pans = [
      { dx: 0, dy: 0 },
      { dx: -137, dy: -58 },
      { dx: 40, dy: 90 },
      { dx: -640, dy: -401 },
    ];
    for (const zoom of [25, 50, 100, 125, 200, 300, 400]) {
      const display = displayedFrameSize(FRAME, VIEWPORT, zoom);
      for (const pan of pans) {
        const rect: RectLike = {
          left: 10 + pan.dx,
          top: 20 + pan.dy,
          ...display,
        };
        for (const fp of framePoints) {
          // The client position where this frame pixel is displayed.
          const clientX = rect.left + (fp.x / FRAME.width) * rect.width;
          const clientY = rect.top + (fp.y / FRAME.height) * rect.height;
          expect(
            framePointFromClient(clientX, clientY, rect, FRAME),
            `zoom=${zoom} pan=${pan.dx},${pan.dy} point=${fp.x},${fp.y}`,
          ).toEqual(fp);
        }
      }
    }
  });

  it("is invariant under the animated zoom transform (rect is the visual box)", () => {
    // Mid-transition the layout box is already the final 200% size but
    // a scale(0.75) transform makes the *visual* box smaller; the
    // browser reports the visual box, and the mapping must still hold.
    const layout = displayedFrameSize(FRAME, VIEWPORT, 200); // 800×500
    const visual = { width: layout.width * 0.75, height: layout.height * 0.75 };
    const target = { x: 960, y: 600 };
    const rect = rectShowingPointAt(target, visual, 333, 222);
    expect(framePointFromClient(333, 222, rect, FRAME)).toEqual(target);
  });

  it("clamps points outside the image to the frame edges", () => {
    const rect: RectLike = { left: 0, top: 0, width: 400, height: 250 };
    expect(framePointFromClient(-50, -50, rect, FRAME)).toEqual({ x: 0, y: 0 });
    expect(framePointFromClient(9999, 9999, rect, FRAME)).toEqual({
      x: 1279,
      y: 799,
    });
  });

  it("returns null for unusable geometry", () => {
    expect(
      framePointFromClient(0, 0, { left: 0, top: 0, width: 0, height: 10 }, FRAME),
    ).toBeNull();
    expect(
      framePointFromClient(
        0,
        0,
        { left: 0, top: 0, width: 10, height: 10 },
        { width: 0, height: 0 },
      ),
    ).toBeNull();
  });
});
