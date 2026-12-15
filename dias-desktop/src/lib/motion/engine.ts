/**
 * The motion engine: a single shared rAF loop driving time-based
 * value animations (tweens and exponential springs) for the desktop
 * main path.
 *
 * Principles (from the motion-engine design):
 * - Progress is a function of real elapsed time (delta-time), never
 *   of frame counts — an animation interrupted mid-flight retargets
 *   from its CURRENT value, and a spring reverses by simply pointing
 *   it back, with no velocity pop.
 * - The loop runs only while something is animating; when the last
 *   animation settles, the loop stops and costs zero frames.
 * - Reduced motion is not a duration of 0: callers pass the app's
 *   effective reduced-motion flag and targets land instantly,
 *   synchronously, with the same completion callback.
 *
 * The environment (clock + rAF) is injectable so unit tests can pump
 * frames by hand; production code uses the shared `motionEngine`.
 */
import { easeOutCubic, scaledMs, type Easing } from "./tokens";
import { motionDisabled } from "./settings";

export interface FrameEnv {
  now(): number;
  raf(cb: () => void): number;
  caf(id: number): void;
}

const defaultEnv: FrameEnv = {
  now: () => performance.now(),
  raf: (cb) => requestAnimationFrame(cb),
  caf: (id) => cancelAnimationFrame(id),
};

/** A ticker returns true while it wants another frame. */
type Ticker = (now: number) => boolean;

export class MotionEngine {
  private tickers = new Set<Ticker>();
  private rafId: number | null = null;

  constructor(private env: FrameEnv = defaultEnv) {}

  now(): number {
    return this.env.now();
  }

  /** Register a ticker; starts the shared loop if it was idle. */
  add(ticker: Ticker): () => void {
    this.tickers.add(ticker);
    this.ensureLoop();
    return () => {
      this.tickers.delete(ticker);
    };
  }

  get activeCount(): number {
    return this.tickers.size;
  }

  private ensureLoop() {
    if (this.rafId !== null) return;
    const step = () => {
      this.rafId = null;
      const now = this.env.now();
      for (const ticker of [...this.tickers]) {
        let alive = false;
        try {
          alive = ticker(now);
        } catch {
          alive = false;
        }
        if (!alive) this.tickers.delete(ticker);
      }
      if (this.tickers.size > 0) {
        this.rafId = this.env.raf(step);
      }
    };
    this.rafId = this.env.raf(step);
  }

  /** Tween a value toward `to` over a duration with an easing.
   * Retargeting mid-flight starts from the current value. */
  tween(opts: {
    from: number;
    to: number;
    durationMs: number;
    easing?: Easing;
    reduced?: boolean;
    onUpdate: (v: number) => void;
    onDone?: () => void;
  }): TweenHandle {
    return new TweenHandle(this, opts);
  }

  /** An exponential-approach value (spring without overshoot):
   * `value += (target - value) * (1 - exp(-dt / tau))` per frame.
   * Settles — and stops consuming frames — within `epsilon`. */
  spring(opts: {
    initial: number;
    tauMs: number;
    epsilon?: number;
    reduced?: boolean;
    onUpdate: (v: number) => void;
    onSettle?: () => void;
  }): SpringHandle {
    return new SpringHandle(this, opts);
  }
}

export class TweenHandle {
  private from: number;
  private to: number;
  private startAt: number;
  private durationMs: number;
  private easing: Easing;
  private remove: (() => void) | null = null;
  private finished = false;
  /** The value the in-flight tween started from — reverse()'s home. */
  private origin: number;
  value: number;

  constructor(
    private engine: MotionEngine,
    private opts: {
      from: number;
      to: number;
      durationMs: number;
      easing?: Easing;
      reduced?: boolean;
      onUpdate: (v: number) => void;
      onDone?: () => void;
    },
  ) {
    this.from = opts.from;
    this.origin = opts.from;
    this.to = opts.to;
    this.value = opts.from;
    this.durationMs = scaledMs(opts.durationMs);
    this.easing = opts.easing ?? easeOutCubic;
    this.startAt = this.engine.now();
    if (
      opts.reduced ||
      motionDisabled() ||
      this.durationMs <= 1 ||
      opts.from === opts.to
    ) {
      this.finish(opts.to);
      return;
    }
    this.remove = engine.add((now) => this.tick(now));
  }

  private tick(now: number): boolean {
    if (this.finished) return false;
    // Kill-switch flipped mid-flight: land on the target now.
    if (motionDisabled()) {
      this.finish(this.to);
      return false;
    }
    const p = Math.min(1, (now - this.startAt) / this.durationMs);
    this.value = this.from + (this.to - this.from) * this.easing(p);
    this.opts.onUpdate(this.value);
    if (p >= 1) {
      this.finished = true;
      this.opts.onDone?.();
      return false;
    }
    return true;
  }

  private finish(v: number) {
    this.value = v;
    this.finished = true;
    this.opts.onUpdate(v);
    this.opts.onDone?.();
  }

  /** Retarget mid-flight: the new tween starts from the value the
   * animation has right now, so direction changes never jump. */
  setTarget(to: number, durationMs?: number) {
    if (this.finished) {
      // A finished tween can be re-armed from its resting value.
      this.finished = false;
      this.from = this.value;
      this.origin = this.value;
      this.to = to;
      this.durationMs = scaledMs(durationMs ?? this.durationMs);
      this.startAt = this.engine.now();
      if (this.opts.reduced || motionDisabled() || to === this.value) {
        this.finish(to);
        return;
      }
      this.remove = this.engine.add((now) => this.tick(now));
      return;
    }
    this.from = this.value;
    this.origin = this.value;
    this.to = to;
    this.durationMs = scaledMs(durationMs ?? this.durationMs);
    this.startAt = this.engine.now();
  }

  /** Run back to where the current tween began, over the time it
   * took to get here (symmetric reversal). */
  reverse() {
    const elapsed = Math.min(
      this.durationMs,
      this.engine.now() - this.startAt,
    );
    this.setTarget(this.origin, Math.max(1, elapsed));
  }

  cancel() {
    this.remove?.();
    this.remove = null;
    this.finished = true;
  }

  get done(): boolean {
    return this.finished;
  }
}

export class SpringHandle {
  value: number;
  private target: number;
  private lastAt: number | null = null;
  private remove: (() => void) | null = null;
  private settledFlag = true;

  constructor(
    private engine: MotionEngine,
    private opts: {
      initial: number;
      tauMs: number;
      epsilon?: number;
      reduced?: boolean;
      onUpdate: (v: number) => void;
      onSettle?: () => void;
    },
  ) {
    this.value = opts.initial;
    this.target = opts.initial;
  }

  private get epsilon(): number {
    return this.opts.epsilon ?? 0.05;
  }

  setTarget(to: number) {
    this.target = to;
    if (this.opts.reduced || motionDisabled()) {
      this.value = to;
      this.opts.onUpdate(to);
      this.settle();
      return;
    }
    if (Math.abs(to - this.value) <= this.epsilon) {
      this.value = to;
      this.opts.onUpdate(to);
      this.settle();
      return;
    }
    if (this.remove === null) {
      this.settledFlag = false;
      this.lastAt = null;
      this.remove = this.engine.add((now) => this.tick(now));
    }
  }

  private tick(now: number): boolean {
    // Kill-switch flipped mid-flight: land on the target now.
    if (motionDisabled()) {
      this.value = this.target;
      this.opts.onUpdate(this.value);
      this.settle();
      return false;
    }
    if (this.lastAt === null) {
      this.lastAt = now;
      return true;
    }
    const dt = Math.max(0, now - this.lastAt);
    this.lastAt = now;
    const k = 1 - Math.exp(-dt / this.opts.tauMs);
    this.value += (this.target - this.value) * k;
    if (Math.abs(this.target - this.value) <= this.epsilon) {
      this.value = this.target;
      this.opts.onUpdate(this.value);
      this.settle();
      return false;
    }
    this.opts.onUpdate(this.value);
    return true;
  }

  private settle() {
    this.remove?.();
    this.remove = null;
    if (!this.settledFlag) {
      this.settledFlag = true;
      this.opts.onSettle?.();
    }
  }

  /** Teleport without animating (conversation switches, restores). */
  jump(v: number) {
    this.target = v;
    this.value = v;
    this.remove?.();
    this.remove = null;
    this.settledFlag = true;
  }

  cancel() {
    this.remove?.();
    this.remove = null;
    this.settledFlag = true;
  }

  get settled(): boolean {
    return this.settledFlag;
  }
}

/** The shared production engine. */
export const motionEngine = new MotionEngine();
