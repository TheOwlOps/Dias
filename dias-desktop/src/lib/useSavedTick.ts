/**
 * In-place "saved" tick for settings save buttons (P3.2): after a real async
 * save succeeds, the button swaps its Save icon/label for a Check + the
 * "saved" label for ~1800ms instead of firing a toast — the confirmation
 * lives exactly where the user's eyes already are.
 */
import { useCallback, useEffect, useRef, useState } from "react";

/** How long the tick stays visible (ms). */
export const SAVED_TICK_MS = 1800;

/**
 * Pure timer behind useSavedTick — extracted so the timing logic is testable
 * in the node-only vitest env (no DOM / renderer available for hook tests).
 *
 * `fire` is invoked once, SAVED_TICK_MS after the LATEST trigger() call
 * (re-triggering restarts the window). dispose() cancels a pending fire and
 * makes later triggers no-ops.
 */
export function createSavedTickTimer(
  fire: () => void,
  ms: number = SAVED_TICK_MS,
): { trigger: () => void; reset: () => void; dispose: () => void } {
  let timer: ReturnType<typeof setTimeout> | null = null;
  let disposed = false;

  const clear = () => {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
  };

  return {
    trigger() {
      if (disposed) return;
      clear();
      timer = setTimeout(() => {
        timer = null;
        if (!disposed) fire();
      }, ms);
    },
    reset() {
      clear();
    },
    dispose() {
      disposed = true;
      clear();
    },
  };
}

export interface SavedTick {
  /** True while the Check + "saved" label should be shown. */
  saved: boolean;
  /** Call after a save succeeds — shows the tick for SAVED_TICK_MS. */
  markSaved: () => void;
  /** Hide the tick immediately (e.g. the form became dirty again). */
  resetSaved: () => void;
}

export function useSavedTick(): SavedTick {
  const [saved, setSaved] = useState(false);
  const timerRef = useRef<ReturnType<typeof createSavedTickTimer> | null>(null);
  if (timerRef.current === null) {
    timerRef.current = createSavedTickTimer(() => setSaved(false));
  }

  useEffect(() => {
    const timer = timerRef.current;
    return () => timer?.dispose();
  }, []);

  const markSaved = useCallback(() => {
    setSaved(true);
    timerRef.current?.trigger();
  }, []);

  const resetSaved = useCallback(() => {
    timerRef.current?.reset();
    setSaved(false);
  }, []);

  return { saved, markSaved, resetSaved };
}
