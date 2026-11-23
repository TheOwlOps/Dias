// Pure helpers for Part B (meeting-audio wave): the global
// heavy-operation semaphore and the per-bot shard RSS allowance.
// Kept in their own module so the unit tests can drive them
// directly without a browser (server.mjs is a stdio process, not
// an importable library).

/// Methods that read a whole page or capture an image — the heavy
/// operations bounded by the global semaphore in server.mjs.
export const HEAVY_METHODS = new Set(["snapshot", "screenshot"]);

export function isHeavyMethod(method) {
  return HEAVY_METHODS.has(method);
}

/// A FIFO counting semaphore. `acquire(timeoutMs)` resolves true
/// when a slot was granted, false when the wait timed out (the
/// caller then fails the call with a clear code instead of
/// queueing forever). Release wakes exactly the oldest waiter.
export class HeavySemaphore {
  constructor(cap) {
    this.cap = Math.max(1, cap | 0);
    this.inFlight = 0;
    this.waiters = []; // FIFO of {resolve, timer}
    this.maxInFlightSeen = 0;
  }

  acquire(timeoutMs) {
    if (this.inFlight < this.cap) {
      this.inFlight += 1;
      this.maxInFlightSeen = Math.max(this.maxInFlightSeen, this.inFlight);
      return Promise.resolve(true);
    }
    return new Promise((resolve) => {
      const waiter = { resolve, timer: null };
      if (Number.isFinite(timeoutMs)) {
        waiter.timer = setTimeout(() => {
          const idx = this.waiters.indexOf(waiter);
          if (idx !== -1) this.waiters.splice(idx, 1);
          resolve(false);
        }, Math.max(0, timeoutMs));
        if (waiter.timer.unref) waiter.timer.unref();
      }
      this.waiters.push(waiter);
    });
  }

  release() {
    if (this.inFlight > 0) this.inFlight -= 1;
    while (this.inFlight < this.cap && this.waiters.length) {
      const waiter = this.waiters.shift();
      if (waiter.timer) clearTimeout(waiter.timer);
      this.inFlight += 1;
      this.maxInFlightSeen = Math.max(this.maxInFlightSeen, this.inFlight);
      waiter.resolve(true);
    }
  }
}

/// Total RSS allowance (MB) for one shard: every hosted bot
/// contributes its override when one is set, else the default
/// per-bot cap. `overrides` is a Map<botId, capMb>.
export function shardAllowanceMb(botIds, overrides, defaultCapMb) {
  let total = 0;
  let count = 0;
  for (const botId of botIds) {
    count += 1;
    const o = overrides && typeof overrides.get === "function" ? overrides.get(botId) : undefined;
    total += typeof o === "number" && o > 0 ? o : defaultCapMb;
  }
  // A shard with no recorded bots keeps the historical floor of
  // one bot's allowance (planRecycle's old max(1, botCount)).
  return count === 0 ? defaultCapMb : total;
}
