/**
 * Unit tests for the pure scroll-state logic (lib/scrollMachine.ts)
 * behind the pinned/detached machine (P2.1) and restore-by-identity
 * (P2.12). Plain node, no DOM — same style as planState.test.ts.
 */
import { describe, expect, it } from "vitest";
import {
  addedIds,
  anchorDelta,
  badgeLabel,
  captureAnchor,
  distanceFromBottom,
  isPinnedDistance,
  PIN_THRESHOLD_PX,
} from "./scrollMachine";

describe("distanceFromBottom / isPinnedDistance", () => {
  it("is zero at the very bottom and pinned", () => {
    const d = distanceFromBottom({
      scrollHeight: 1000,
      scrollTop: 400,
      clientHeight: 600,
    });
    expect(d).toBe(0);
    expect(isPinnedDistance(d)).toBe(true);
  });

  it("pins at exactly the threshold and detaches one pixel past it", () => {
    expect(isPinnedDistance(PIN_THRESHOLD_PX)).toBe(true);
    expect(isPinnedDistance(PIN_THRESHOLD_PX + 1)).toBe(false);
  });

  it("grows as the user scrolls up", () => {
    expect(
      distanceFromBottom({
        scrollHeight: 2000,
        scrollTop: 100,
        clientHeight: 600,
      }),
    ).toBe(1300);
  });
});

describe("badgeLabel", () => {
  it("shows the raw count up to the cap", () => {
    expect(badgeLabel(1)).toBe("1");
    expect(badgeLabel(99)).toBe("99");
  });

  it("caps above 99 as 99+", () => {
    expect(badgeLabel(100)).toBe("99+");
    expect(badgeLabel(1250)).toBe("99+");
  });
});

describe("addedIds", () => {
  it("returns only the newly appended ids, in order", () => {
    expect(addedIds(["a", "b"], ["a", "b", "c", "d"])).toEqual(["c", "d"]);
  });

  it("a growing streaming bubble (same ids) adds nothing", () => {
    expect(addedIds(["a", "b"], ["a", "b"])).toEqual([]);
  });

  it("a replaced list (history reload) reports the new ids", () => {
    expect(addedIds(["a"], ["h-1", "h-2"])).toEqual(["h-1", "h-2"]);
  });
});

describe("captureAnchor / anchorDelta (restore by identity)", () => {
  const rows = [
    { id: "m1", top: -120, bottom: -20 }, // fully above the viewport
    { id: "m2", top: -20, bottom: 80 }, // first partly visible
    { id: "m3", top: 80, bottom: 300 },
  ];

  it("anchors on the first at-least-partly visible row", () => {
    expect(captureAnchor(rows)).toEqual({ anchorId: "m2", offsetPx: -20 });
  });

  it("returns null when nothing is visible", () => {
    expect(captureAnchor([{ id: "m1", top: -50, bottom: -1 }])).toBeNull();
    expect(captureAnchor([])).toBeNull();
  });

  it("the delta restores the captured offset after a prepend", () => {
    // After prepending, m2 now sits 500px lower: its top is 480.
    // scrollTop must increase by the same 500 to hold the offset.
    expect(anchorDelta(480, -20)).toBe(500);
    // No movement needed when the row is already at its offset.
    expect(anchorDelta(-20, -20)).toBe(0);
  });
});
