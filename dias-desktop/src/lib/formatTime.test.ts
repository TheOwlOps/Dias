/**
 * Day-boundary helpers behind the transcript day separators (W1):
 * sameLocalDay / localDayDiff / formatDayLabel.
 */
import { describe, expect, it } from "vitest";

import { formatDayLabel, localDayDiff, sameLocalDay } from "./formatTime";

const at = (y: number, m: number, d: number, h = 12, min = 0) =>
  new Date(y, m, d, h, min).getTime();

describe("sameLocalDay", () => {
  it("is true for two times on the same local day", () => {
    expect(sameLocalDay(at(2026, 10, 12, 0, 1), at(2026, 10, 12, 23, 59))).toBe(true);
  });

  it("is false across a midnight boundary", () => {
    expect(sameLocalDay(at(2026, 10, 12, 23, 59), at(2026, 10, 13, 0, 1))).toBe(false);
  });

  it("is false for invalid input", () => {
    expect(sameLocalDay(Number.NaN, at(2026, 10, 12))).toBe(false);
    expect(sameLocalDay(at(2026, 10, 12), 0)).toBe(false);
  });
});

describe("localDayDiff", () => {
  const now = at(2026, 10, 13, 9, 0);

  it("returns 0 for today regardless of clock time", () => {
    expect(localDayDiff(at(2026, 10, 13, 0, 5), now)).toBe(0);
    expect(localDayDiff(at(2026, 10, 13, 23, 55), now)).toBe(0);
  });

  it("returns 1 for yesterday even when less than 24h ago", () => {
    expect(localDayDiff(at(2026, 10, 12, 23, 30), now)).toBe(1);
  });

  it("counts whole calendar days for older dates", () => {
    expect(localDayDiff(at(2026, 10, 3, 12), now)).toBe(10);
    expect(localDayDiff(at(2026, 9, 13, 12), now)).toBe(31);
  });

  it("returns null for invalid input", () => {
    expect(localDayDiff(Number.NaN, now)).toBeNull();
  });
});

describe("formatDayLabel", () => {
  it("returns a non-empty locale label for a real date", () => {
    expect(formatDayLabel(at(2026, 10, 3))).not.toBe("");
  });

  it("returns empty string for invalid input", () => {
    expect(formatDayLabel(Number.NaN)).toBe("");
    expect(formatDayLabel(0)).toBe("");
  });
});
