/**
 * React bindings for the motion engine.
 *
 * - `useMotionEnabled` — reactive kill-switch state (settings.ts).
 * - `useArrive(index)` — the arrive cascade: attach the returned ref
 *   to a list item; on mount it rises + fades in, staggered by
 *   `MOTION.arrive.stepMs` per index, capped at `MOTION.arrive.cap`
 *   (items past the cap render at rest). Movement leads, the fade
 *   finishes after it; only transform/opacity are written, layout
 *   never moves, and pointer events are never touched — an item is
 *   clickable from its first painted frame.
 * - `useViewSwitchIn()` — attach to a container that remounts when
 *   the view/conversation changes (key change): the incoming view
 *   crossfades + rises gently via the engine instead of a one-way
 *   CSS keyframe.
 *
 * Both animation hooks are inert — the element renders at rest —
 * when the kill-switch is off, when the user prefers reduced
 * motion, or before the ref attaches. Styles are written directly
 * to the element (no per-frame React state) and cleared on settle
 * so component CSS owns the resting presentation.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { motionEngine, type TweenHandle } from "./engine";
import { MOTION } from "./tokens";
import { motionDisabled, onMotionDisabledChange } from "./settings";
import { getReduceMotionSetting } from "../usePrefersReducedMotion";

/** Effective reduced motion, read once (entrance animations do not
 * need to react mid-flight; the app-level hook owns the live signal). */
function reducedMotionSnapshot(): boolean {
  const setting = getReduceMotionSetting();
  if (setting === "on") return true;
  if (setting === "off") return false;
  return (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}

export function useMotionEnabled(): boolean {
  const [enabled, setEnabled] = useState(() => !motionDisabled());
  useEffect(() => onMotionDisabledChange(() => setEnabled(!motionDisabled())), []);
  return enabled;
}

export function useArrive<T extends HTMLElement>(index: number) {
  const cleanupRef = useRef<(() => void) | null>(null);
  /** The cascade is an *entrance*: it plays at most once per
   * component instance (first attach). Reorders and index shifts
   * must never replay it — the item has already arrived. */
  const arrivedRef = useRef(false);

  const ref = useCallback(
    (el: T | null) => {
      cleanupRef.current?.();
      cleanupRef.current = null;
      if (!el) return;
      if (arrivedRef.current) return;
      arrivedRef.current = true;
      if (index >= MOTION.arrive.cap) return;
      if (motionDisabled() || reducedMotionSnapshot()) return;
      const { stepMs, riseMs, fadeMs, risePx, easing } = MOTION.arrive;
      const startAt = motionEngine.now() + index * stepMs;
      el.style.opacity = "0";
      el.style.transform = `translateY(${risePx}px)`;
      const remove = motionEngine.add((now) => {
        if (now < startAt) return true;
        const riseP = Math.min(1, (now - startAt) / riseMs);
        const fadeP = Math.min(1, (now - startAt) / fadeMs);
        el.style.transform = `translateY(${risePx * (1 - easing(riseP))}px)`;
        el.style.opacity = String(easing(fadeP));
        if (riseP >= 1 && fadeP >= 1) {
          el.style.transform = "";
          el.style.opacity = "";
          return false;
        }
        return true;
      });
      cleanupRef.current = () => {
        remove();
        el.style.transform = "";
        el.style.opacity = "";
      };
    },
    [index],
  );

  useEffect(
    () => () => {
      cleanupRef.current?.();
      cleanupRef.current = null;
    },
    [],
  );

  return ref;
}

export function useViewSwitchIn<T extends HTMLElement>() {
  const handleRef = useRef<TweenHandle | null>(null);

  const ref = useCallback((el: T | null) => {
    handleRef.current?.cancel();
    handleRef.current = null;
    if (!el) return;
    if (motionDisabled() || reducedMotionSnapshot()) return;
    const { durationMs, risePx, easing } = MOTION.viewSwitch;
    el.style.opacity = "0";
    el.style.transform = `translateY(${risePx}px)`;
    handleRef.current = motionEngine.tween({
      from: 0,
      to: 1,
      durationMs,
      easing,
      onUpdate: (v) => {
        el.style.opacity = String(v);
        el.style.transform = `translateY(${risePx * (1 - v)}px)`;
      },
      onDone: () => {
        el.style.opacity = "";
        el.style.transform = "";
      },
    });
  }, []);

  useEffect(
    () => () => {
      handleRef.current?.cancel();
      handleRef.current = null;
    },
    [],
  );

  return ref;
}
