// Outbound pacing for the WhatsApp Personal bridge (design §5.1 /
// §8 sketch values, mirrored in bridge.json): EVERY outbound send
// (message.send, message.react, message.edit, message.delete) passes
// through one Pacer, which serializes sends FIFO and enforces
//
//   gap between send starts = min_interval_ms + rand * jitter_ms
//
// plus a daily soft cap: once `daily_soft_cap` sends have gone out
// on the current (local) day, further sends FAIL with a distinct
// PacingCapError (surfaced by the BBP surface as retcode 5003 /
// code PACING_DAILY_CAP) — they are never queued or silently
// dropped. Pacing reduces — never eliminates — ban risk.
//
// Clock, timer and RNG are injectable for tests.

export interface PacerOptions {
  minIntervalMs: number;
  jitterMs: number;
  dailySoftCap: number | null;
  now?: () => number;
  sleep?: (ms: number) => Promise<void>;
  random?: () => number;
}

export class PacingCapError extends Error {
  code = "PACING_DAILY_CAP" as const;
  constructor(public readonly cap: number) {
    super(`pacing daily soft cap reached (${cap} sends today)`);
    this.name = "PacingCapError";
  }
}

function dayKey(ts: number): string {
  const d = new Date(ts);
  return `${d.getFullYear()}-${d.getMonth()}-${d.getDate()}`;
}

export class Pacer {
  readonly minIntervalMs: number;
  readonly jitterMs: number;
  readonly dailySoftCap: number | null;
  #now: () => number;
  #sleep: (ms: number) => Promise<void>;
  #random: () => number;
  #tail: Promise<unknown> = Promise.resolve();
  #lastStartAt: number | null = null;
  #day = "";
  #countToday = 0;

  constructor(opts: PacerOptions) {
    this.minIntervalMs = opts.minIntervalMs;
    this.jitterMs = opts.jitterMs;
    this.dailySoftCap = opts.dailySoftCap;
    this.#now = opts.now ?? (() => Date.now());
    this.#sleep =
      opts.sleep ?? ((ms: number) => new Promise((r) => setTimeout(r, ms)));
    this.#random = opts.random ?? (() => Math.random());
  }

  /** Sends already executed on the current day (per the clock). */
  get countToday(): number {
    this.#rollDay();
    return this.#countToday;
  }

  #rollDay(): void {
    const key = dayKey(this.#now());
    if (key !== this.#day) {
      this.#day = key;
      this.#countToday = 0;
    }
  }

  /** The gap that will apply before the next send starts. */
  nextGapMs(): number {
    return this.minIntervalMs + this.#random() * this.jitterMs;
  }

  /**
   * Run `fn` as the next paced send. FIFO: calls execute strictly
   * in submission order. Rejects with PacingCapError when the daily
   * cap is already exhausted (checked inside the serialized section,
   * so queued callers cannot race past the cap).
   */
  run<T>(fn: () => Promise<T>): Promise<T> {
    const result = this.#tail.then(() => this.#gated(fn));
    // Keep the chain alive across failures; callers still see them.
    this.#tail = result.then(
      () => undefined,
      () => undefined,
    );
    return result;
  }

  async #gated<T>(fn: () => Promise<T>): Promise<T> {
    this.#rollDay();
    if (this.dailySoftCap != null && this.#countToday >= this.dailySoftCap) {
      throw new PacingCapError(this.dailySoftCap);
    }
    if (this.#lastStartAt != null) {
      const wait = this.#lastStartAt + this.nextGapMs() - this.#now();
      if (wait > 0) await this.#sleep(wait);
    }
    this.#rollDay();
    if (this.dailySoftCap != null && this.#countToday >= this.dailySoftCap) {
      throw new PacingCapError(this.dailySoftCap);
    }
    this.#lastStartAt = this.#now();
    this.#countToday += 1;
    return fn();
  }
}
