/**
 * Tests for the saved-tick timing logic (P3.2: tick holds ~1800ms).
 *
 * The vitest env is plain node (no jsdom / testing-library), so the hook
 * itself cannot be rendered; useSavedTick is a thin React adapter over the
 * pure `createSavedTickTimer`, and THAT is what is pinned here with fake
 * timers: fire once at exactly SAVED_TICK_MS, re-trigger restarts the
 * window, reset cancels, dispose cancels and disables.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createSavedTickTimer, SAVED_TICK_MS } from "./useSavedTick";

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
});

describe("createSavedTickTimer", () => {
  it("ST-01: SAVED_TICK_MS is 1800 and fire happens exactly then, once", () => {
    expect(SAVED_TICK_MS).toBe(1800);
    const fire = vi.fn();
    const timer = createSavedTickTimer(fire);
    timer.trigger();
    vi.advanceTimersByTime(1799);
    expect(fire).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(fire).toHaveBeenCalledTimes(1);
    vi.advanceTimersByTime(10000);
    expect(fire).toHaveBeenCalledTimes(1);
  });

  it("ST-02: re-triggering restarts the window from the latest call", () => {
    const fire = vi.fn();
    const timer = createSavedTickTimer(fire);
    timer.trigger();
    vi.advanceTimersByTime(1000);
    timer.trigger();
    vi.advanceTimersByTime(1799);
    expect(fire).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(fire).toHaveBeenCalledTimes(1);
  });

  it("ST-03: reset cancels a pending fire", () => {
    const fire = vi.fn();
    const timer = createSavedTickTimer(fire);
    timer.trigger();
    vi.advanceTimersByTime(500);
    timer.reset();
    vi.advanceTimersByTime(10000);
    expect(fire).not.toHaveBeenCalled();
  });

  it("ST-04: dispose cancels a pending fire and ignores later triggers", () => {
    const fire = vi.fn();
    const timer = createSavedTickTimer(fire);
    timer.trigger();
    timer.dispose();
    vi.advanceTimersByTime(10000);
    expect(fire).not.toHaveBeenCalled();
    timer.trigger();
    vi.advanceTimersByTime(10000);
    expect(fire).not.toHaveBeenCalled();
  });

  it("ST-05: a custom duration overrides the default window", () => {
    const fire = vi.fn();
    const timer = createSavedTickTimer(fire, 250);
    timer.trigger();
    vi.advanceTimersByTime(249);
    expect(fire).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(fire).toHaveBeenCalledTimes(1);
  });
});
