/** @vitest-environment jsdom */
/**
 * The kill-switch token (lib/motion/settings.ts): one storage key
 * turns the whole motion engine off. These tests pin the token
 * contract — default on, "off" disables, change events fire so
 * hooks can react mid-session.
 */
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  motionDisabled,
  onMotionDisabledChange,
  resetMotionOverride,
  setMotionDisabled,
} from "./settings";

afterEach(() => {
  resetMotionOverride();
  window.localStorage.clear();
});

describe("motion kill-switch", () => {
  it("is enabled by default", () => {
    expect(motionDisabled()).toBe(false);
  });

  it("the stored token disables, and clearing re-enables", () => {
    window.localStorage.setItem("boom.motion", "off");
    expect(motionDisabled()).toBe(true);
    window.localStorage.removeItem("boom.motion");
    expect(motionDisabled()).toBe(false);
  });

  it("setMotionDisabled writes the token and notifies listeners", () => {
    const cb = vi.fn();
    const off = onMotionDisabledChange(cb);
    setMotionDisabled(true);
    expect(window.localStorage.getItem("boom.motion")).toBe("off");
    expect(motionDisabled()).toBe(true);
    expect(cb).toHaveBeenCalled();
    setMotionDisabled(false);
    expect(window.localStorage.getItem("boom.motion")).toBeNull();
    expect(motionDisabled()).toBe(false);
    off();
  });
});
