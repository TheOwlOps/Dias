/**
 * The motion kill-switch: ONE token that turns the whole JS motion
 * engine off and returns every surface it drives to the pre-engine
 * behaviour (instant scroll-follow, content at rest, no cascade, no
 * view-switch animation) without reverting any code.
 *
 *   localStorage `dias.motion` = "off"  → engine disabled
 *   anything else / absent              → engine enabled
 *
 * The engine core (engine.ts) consults `motionDisabled()` at every
 * entry point, and the React hooks consult it before starting any
 * animation, so flipping the token mid-session takes effect on the
 * next animation that starts. Same storage + change-event pattern
 * as the reduced-motion setting (lib/usePrefersReducedMotion.ts).
 */

const STORAGE_KEY = "dias.motion";
const CHANGE_EVENT = "dias:motion-change";

/** Test/runtime override; wins over storage when set. */
let override: boolean | null = null;

export function motionDisabled(): boolean {
  if (override !== null) return override;
  try {
    return window.localStorage.getItem(STORAGE_KEY) === "off";
  } catch {
    return false;
  }
}

export function setMotionDisabled(disabled: boolean): void {
  override = disabled;
  try {
    if (disabled) {
      window.localStorage.setItem(STORAGE_KEY, "off");
    } else {
      window.localStorage.removeItem(STORAGE_KEY);
    }
  } catch {
    /* storage unavailable — the override + event still apply */
  }
  window.dispatchEvent(new Event(CHANGE_EVENT));
}

/** Subscribe to kill-switch flips (React hooks); returns unsubscribe. */
export function onMotionDisabledChange(cb: () => void): () => void {
  window.addEventListener(CHANGE_EVENT, cb);
  window.addEventListener("storage", cb);
  return () => {
    window.removeEventListener(CHANGE_EVENT, cb);
    window.removeEventListener("storage", cb);
  };
}

/** Test-only: clear the in-memory override so storage rules again. */
export function resetMotionOverride(): void {
  override = null;
}
