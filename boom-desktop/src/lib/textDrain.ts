/**
 * Streaming text drain: the network delivers answer tokens in
 * bursts (whole chunks per SSE flush), but the reader's eye wants a
 * steady cadence. TextDrain owns the gap between the two: callers
 * `push()` the FULL accumulated buffer whenever more text arrives;
 * the drain reveals a prefix of it on the motion engine's rAF loop
 * at an even rate — fast enough that the reveal never lags the
 * stream by more than `maxLagMs`, never slower than
 * `minCharsPerSec` while text is waiting.
 *
 * Invariants (risk test (c) pins them):
 * - The revealed text is ALWAYS a prefix of the pushed buffer:
 *   characters are never lost, duplicated, or reordered.
 * - `stop()` freezes the reveal where it is (the Stop button path);
 *   `flush()` reveals everything at once (turn settle);
 *   `reset()` empties the drain for a new segment.
 * - Under reduced motion or the motion kill-switch, `push()`
 *   reveals instantly — identical to the pre-engine behaviour.
 */
import { motionEngine, type MotionEngine } from "./motion/engine";
import { motionDisabled } from "./motion/settings";

export interface TextDrainOpts {
  /** Called with the newly revealed prefix whenever it grows. */
  onReveal: (text: string) => void;
  /** Reduced-motion signal: boolean or a live getter. */
  reduced?: boolean | (() => boolean);
  /** Floor reveal rate while a backlog exists. */
  minCharsPerSec?: number;
  /** The backlog must clear within this window; the effective rate
   * is max(minCharsPerSec, backlog / maxLag). */
  maxLagMs?: number;
  engine?: MotionEngine;
}

const DEFAULT_MIN_CPS = 300;
const DEFAULT_MAX_LAG_MS = 900;

export class TextDrain {
  private source = "";
  private revealedCount = 0;
  private carry = 0; // fractional characters owed by the rate math
  private lastTickAt: number | null = null;
  private removeTicker: (() => void) | null = null;
  private disposed = false;

  constructor(private opts: TextDrainOpts) {}

  private get engine(): MotionEngine {
    return this.opts.engine ?? motionEngine;
  }

  private get instant(): boolean {
    const r =
      typeof this.opts.reduced === "function"
        ? this.opts.reduced()
        : this.opts.reduced;
    return r === true || motionDisabled();
  }

  /** The currently revealed prefix. */
  get text(): string {
    return this.source.slice(0, this.revealedCount);
  }

  /** True while unrevealed backlog remains. */
  get pending(): boolean {
    return this.revealedCount < this.source.length;
  }

  /** Offer the full accumulated buffer (append-only). A buffer
   * that is not an extension of the previous one is treated as a
   * fresh segment: the reveal restarts from its beginning. */
  push(fullText: string): void {
    if (this.disposed) return;
    if (!fullText.startsWith(this.source)) {
      this.source = fullText;
      this.revealedCount = 0;
      this.carry = 0;
    } else {
      this.source = fullText;
    }
    if (this.instant) {
      this.revealAll();
      return;
    }
    if (this.pending) this.startTicker();
  }

  /** Reveal everything now and stop (turn settle). */
  flush(): void {
    if (this.disposed) return;
    this.revealAll();
  }

  /** Freeze the reveal where it is (user pressed Stop). */
  stop(): void {
    this.stopTicker();
  }

  /** Empty the drain for a new segment; reveals nothing. */
  reset(): void {
    this.stopTicker();
    this.source = "";
    this.revealedCount = 0;
    this.carry = 0;
  }

  /** Freeze permanently; later pushes are ignored. */
  dispose(): void {
    this.disposed = true;
    this.stopTicker();
  }

  private revealAll(): void {
    this.stopTicker();
    if (this.revealedCount < this.source.length) {
      this.revealedCount = this.source.length;
      this.opts.onReveal(this.text);
    }
  }

  private startTicker(): void {
    if (this.removeTicker !== null) return;
    this.lastTickAt = null;
    this.removeTicker = this.engine.add((now) => this.tick(now));
  }

  private stopTicker(): void {
    this.removeTicker?.();
    this.removeTicker = null;
    this.lastTickAt = null;
  }

  private tick(now: number): boolean {
    if (this.lastTickAt === null) {
      this.lastTickAt = now;
      return this.stayAlive();
    }
    const dtMs = Math.max(0, now - this.lastTickAt);
    this.lastTickAt = now;
    const backlog = this.source.length - this.revealedCount;
    if (backlog <= 0) return this.stayAlive();
    const minCps = this.opts.minCharsPerSec ?? DEFAULT_MIN_CPS;
    const maxLagMs = this.opts.maxLagMs ?? DEFAULT_MAX_LAG_MS;
    const rate = Math.max(minCps, (backlog * 1000) / maxLagMs);
    this.carry += (rate * dtMs) / 1000;
    const step = Math.min(backlog, Math.floor(this.carry));
    if (step > 0) {
      this.carry -= step;
      this.revealedCount += step;
      this.opts.onReveal(this.text);
    }
    return this.stayAlive();
  }

  /** The engine drops a ticker that returns false; mirror that
   * here so a later push() can start a fresh ticker (without this,
   * the drain would believe its dead ticker is still registered
   * and never reveal again after the first settle). */
  private stayAlive(): boolean {
    const alive = this.pending;
    if (!alive) this.removeTicker = null;
    return alive;
  }
}
