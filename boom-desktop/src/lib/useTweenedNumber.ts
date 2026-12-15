import { useEffect, useRef, useState } from "react";
import { usePrefersReducedMotion } from "./usePrefersReducedMotion";

/**
 * Tween a displayed number toward its target over the panel motion
 * token (~300ms, ease-out). Used by the usage surfaces so refreshed
 * ledger figures glide to their new values instead of snapping.
 *
 * The first real value renders immediately — a panel whose data
 * loads async opens ON its figures, never counting up from the
 * empty state; only changes after that first settle animate.
 * Reduced motion snaps straight to the target. A settle timer
 * guarantees the exact target lands even if rAF is throttled or
 * stalls, so the settled display always equals the real figure.
 */
export function useTweenedNumber(target: number, durationMs = 300): number {
  const reduced = usePrefersReducedMotion();
  const [display, setDisplay] = useState(target);
  const displayRef = useRef(target);
  const settledOnceRef = useRef(false);
  const rafRef = useRef(0);
  const timerRef = useRef<number | null>(null);

  useEffect(() => {
    const from = displayRef.current;
    if (
      reduced ||
      from === target ||
      !Number.isFinite(from) ||
      !Number.isFinite(target)
    ) {
      if (from !== target) settledOnceRef.current = true;
      displayRef.current = target;
      setDisplay(target);
      return;
    }
    if (!settledOnceRef.current) {
      // First real value (e.g. the initial fetch landing): present
      // it as-is instead of counting up from the empty state.
      settledOnceRef.current = true;
      displayRef.current = target;
      setDisplay(target);
      return;
    }
    const start = performance.now();
    const tick = (now: number) => {
      // rAF frame timestamps can precede performance.now() taken in the same
      // commit; clamp to [0, 1] so the cubic ease never overshoots negative.
      const p = Math.max(0, Math.min(1, (now - start) / durationMs));
      const eased = 1 - Math.pow(1 - p, 3);
      const v = from + (target - from) * eased;
      displayRef.current = v;
      setDisplay(v);
      if (p < 1) rafRef.current = requestAnimationFrame(tick);
    };
    rafRef.current = requestAnimationFrame(tick);
    timerRef.current = window.setTimeout(() => {
      cancelAnimationFrame(rafRef.current);
      displayRef.current = target;
      setDisplay(target);
    }, durationMs + 60);
    return () => {
      cancelAnimationFrame(rafRef.current);
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
        timerRef.current = null;
      }
    };
  }, [target, durationMs, reduced]);

  return display;
}
