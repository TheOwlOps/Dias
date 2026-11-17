/**
 * JS-side reduced-motion signal (Phase 2 — P2.8).
 *
 * CSS can gate keyframes behind `@media (prefers-reduced-motion)`,
 * but the JS-driven motion in the chat views (rAF reveal ticks,
 * programmatic scrolling, avatar loops) cannot see that media query
 * reactively — and an OS setting does not always propagate into
 * Tauri webviews. So the effective preference is:
 *
 *   in-app setting (`boom.reduceMotion`: "auto" | "on" | "off")
 *     "on"  → reduced, always
 *     "off" → full motion, always
 *     "auto" → follow the OS media query (with a change listener)
 *
 * The hook also mirrors the effective value onto
 * `document.documentElement[data-reduce-motion="true"]` so CSS that
 * cannot be media-gated (e.g. segment rise keyed off a class) can key
 * off the same signal.
 */
import { useEffect, useState } from "react";

export type ReduceMotionSetting = "auto" | "on" | "off";

const STORAGE_KEY = "boom.reduceMotion";
const CHANGE_EVENT = "boom:reduce-motion-change";
const MEDIA = "(prefers-reduced-motion: reduce)";

export function getReduceMotionSetting(): ReduceMotionSetting {
  try {
    const v = window.localStorage.getItem(STORAGE_KEY);
    return v === "on" || v === "off" ? v : "auto";
  } catch {
    return "auto";
  }
}

export function setReduceMotionSetting(v: ReduceMotionSetting): void {
  try {
    window.localStorage.setItem(STORAGE_KEY, v);
  } catch {
    /* storage unavailable — the event still notifies this window */
  }
  window.dispatchEvent(new Event(CHANGE_EVENT));
}

function osReduced(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia(MEDIA).matches
  );
}

/** Effective reduced-motion preference, reactive to both the OS
 * media query and the in-app setting. */
export function usePrefersReducedMotion(): boolean {
  const [os, setOs] = useState<boolean>(osReduced);
  const [setting, setSetting] = useState<ReduceMotionSetting>(
    getReduceMotionSetting,
  );

  useEffect(() => {
    const onSetting = () => setSetting(getReduceMotionSetting());
    window.addEventListener(CHANGE_EVENT, onSetting);
    window.addEventListener("storage", onSetting);
    // matchMedia can be absent (bare jsdom in component tests) —
    // the OS signal then simply stays at its initial value, the
    // same guard osReduced() already applies.
    if (typeof window.matchMedia !== "function") {
      return () => {
        window.removeEventListener(CHANGE_EVENT, onSetting);
        window.removeEventListener("storage", onSetting);
      };
    }
    const mq = window.matchMedia(MEDIA);
    const onMq = () => setOs(mq.matches);
    mq.addEventListener("change", onMq);
    return () => {
      mq.removeEventListener("change", onMq);
      window.removeEventListener(CHANGE_EVENT, onSetting);
      window.removeEventListener("storage", onSetting);
    };
  }, []);

  const effective = setting === "on" ? true : setting === "off" ? false : os;

  useEffect(() => {
    if (effective) {
      document.documentElement.setAttribute("data-reduce-motion", "true");
    } else {
      document.documentElement.removeAttribute("data-reduce-motion");
    }
  }, [effective]);

  return effective;
}
