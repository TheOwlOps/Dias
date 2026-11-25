// ticker.test.ts — the shared beat: one rAF loop for every subscriber,
// disarmed when the last one leaves.
import { afterEach, describe, expect, it, vi } from "vitest";
import { subscribeTick, tickSubscriberCount } from "./ticker";

/** Manual rAF: callbacks queue up and are flushed with a chosen clock. */
function stubRaf() {
  const pending = new Map<number, (ms: number) => void>();
  let nextId = 1;
  const raf = vi.fn((cb: (ms: number) => void) => {
    const id = nextId++;
    pending.set(id, cb);
    return id;
  });
  const cancel = vi.fn((id: number) => {
    pending.delete(id);
  });
  vi.stubGlobal("requestAnimationFrame", raf);
  vi.stubGlobal("cancelAnimationFrame", cancel);
  return {
    raf,
    cancel,
    flush(ms: number) {
      const cbs = [...pending.values()];
      pending.clear();
      for (const cb of cbs) cb(ms);
    },
    armed: () => pending.size,
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("subscribeTick", () => {
  it("drives every subscriber from a single rAF loop, on the same timestamp", () => {
    const { raf, flush, armed } = stubRaf();
    const a = vi.fn();
    const b = vi.fn();
    const offA = subscribeTick(a);
    const offB = subscribeTick(b);
    expect(tickSubscriberCount()).toBe(2);
    expect(raf).toHaveBeenCalledTimes(1); // one loop, not one per subscriber
    expect(armed()).toBe(1);
    flush(100);
    expect(a).toHaveBeenCalledWith(100);
    expect(b).toHaveBeenCalledWith(100);
    expect(armed()).toBe(1); // re-armed for the next beat
    flush(116.7);
    expect(a).toHaveBeenCalledTimes(2);
    offA();
    expect(tickSubscriberCount()).toBe(1);
    flush(133.3);
    expect(a).toHaveBeenCalledTimes(2); // unsubscribed: no more beats
    expect(b).toHaveBeenCalledTimes(3);
    offB();
  });

  it("disarms the loop when the last subscriber leaves", () => {
    const { cancel, armed } = stubRaf();
    const off = subscribeTick(vi.fn());
    expect(armed()).toBe(1);
    off();
    expect(tickSubscriberCount()).toBe(0);
    expect(cancel).toHaveBeenCalledTimes(1);
    expect(armed()).toBe(0);
  });

  it("survives a throwing subscriber: the beat goes on for the others", () => {
    const { flush, armed } = stubRaf();
    const good = vi.fn();
    const offBad = subscribeTick(() => {
      throw new Error("boom");
    });
    const offGood = subscribeTick(good);
    expect(() => flush(50)).toThrow("boom");
    expect(armed()).toBe(1); // re-armed before fan-out
    offBad();
    flush(66.7);
    expect(good).toHaveBeenCalledWith(66.7);
    offGood();
  });
});
