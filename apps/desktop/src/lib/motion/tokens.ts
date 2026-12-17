/**
 * Motion tokens — the single source of speed/easing truth for every
 * JS-driven animation on the desktop's main path (motion engine,
 * DESIGN: dias-ts-bridges/motion-engine-2026-12). CSS keeps the
 * micro-interactions (≤150ms) on the `--motion-*` custom properties
 * in tokens/theme.css; anything the engine drives reads its numbers
 * from here so the two never drift apart in spirit: same ease-out
 * family, same duration scale.
 *
 * The arrive numbers come from the cascade pattern this wave adopts:
 * a ~45ms step between items, movement that leads and a ~0.56s fade
 * that finishes after it, at most 14 items animated — the rest land
 * at rest instantly. Only transform/opacity ever move; layout is
 * never touched.
 */

export type Easing = (t: number) => number;

const clamp01 = (t: number) => (t < 0 ? 0 : t > 1 ? 1 : t);

/** easeOutQuint: fast departure, very soft landing — the arrive and
 * view-switch curve. */
export const easeOutQuint: Easing = (t) => 1 - Math.pow(1 - clamp01(t), 5);

/** easeOutCubic: the general-purpose ease-out (matches the CSS
 * `--motion-*` family's cubic-bezier(0.23, 1, 0.32, 1) closely). */
export const easeOutCubic: Easing = (t) => 1 - Math.pow(1 - clamp01(t), 3);

export const easeInOutCubic: Easing = (t) => {
  const x = clamp01(t);
  return x < 0.5 ? 4 * x * x * x : 1 - Math.pow(-2 * x + 2, 3) / 2;
};

export const linear: Easing = (t) => clamp01(t);

export const MOTION = {
  /** Global speed multiplier (ytm-rs's `anim_speed` idea): every
   * engine duration is divided by this. 1 is the shipped pace. */
  speed: 1,
  arrive: {
    /** Delay between successive items' starts. */
    stepMs: 45,
    /** Items at index >= cap render at rest, no animation. */
    cap: 14,
    /** Rise (translateY) duration — movement leads. */
    riseMs: 380,
    /** Fade duration — starts with the rise but finishes after it,
     * so the eye reads motion first, presence second. */
    fadeMs: 560,
    /** Rise distance in px. */
    risePx: 10,
    easing: easeOutQuint,
  },
  viewSwitch: {
    durationMs: 260,
    risePx: 6,
    easing: easeOutQuint,
  },
  /** Exponential-approach time constant for the streaming
   * scroll-follow: smaller = tighter follow. */
  scrollFollowTauMs: 55,
} as const;

/** Scale a nominal duration by the global speed (and never to 0 —
 * a 0ms tween would divide by zero in progress math; reduced motion
 * is handled by jumping, not by zero durations). */
export function scaledMs(ms: number): number {
  return Math.max(1, ms / MOTION.speed);
}
