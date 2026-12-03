/** @vitest-environment jsdom */
/**
 * Unit tests for the motion engine core (lib/motion/engine.ts).
 * Time is a hand-pumped fake clock + rAF queue, so every assertion
 * is about *elapsed time*, never frame counts: irregular pump
 * intervals must trace the same easing curve.
 */
import { afterEach, describe, expect, it, vi } from "vitest";
import { MotionEngine, type FrameEnv } from "./engine";
import { linear } from "./tokens";
import { resetMotionOverride, setMotionDisabled } from "./settings";

class FakeEnv implements FrameEnv {
  t = 0;
  private queue = new Map<number, () => void>();
  private nextId = 1;
  now() {
    return this.t;
  }
  raf(cb: () => void) {
    const id = this.nextId++;
    this.queue.set(id, cb);
    return id;
  }
  caf(id: number) {
    this.queue.delete(id);
  }
  /** Advance the clock and run one frame of queued callbacks. */
  pump(t: number) {
    this.t = t;
    const cbs = [...this.queue.values()];
    this.queue.clear();
    for (const cb of cbs) cb();
  }
  get pending() {
    return this.queue.size;
  }
}

afterEach(() => {
  resetMotionOverride();
  window.localStorage.clear();
});

describe("MotionEngine tween", () => {
  it("progress is a function of elapsed time, not frame count", () => {
    const env = new FakeEnv();
    const engine = new MotionEngine(env);
    const seen: number[] = [];
    engine.tween({
      from: 0,
      to: 100,
      durationMs: 200,
      easing: linear,
      onUpdate: (v) => seen.push(v),
    });
    env.pump(50); // 25%
    env.pump(190); // 95% — one irregular jump
    expect(seen).toEqual([25, 95]);
    env.pump(200);
    expect(seen).toEqual([25, 95, 100]);
  });

  it("stops consuming frames once settled", () => {
    const env = new FakeEnv();
    const engine = new MotionEngine(env);
    const done = vi.fn();
    engine.tween({
      from: 0,
      to: 1,
      durationMs: 100,
      onUpdate: () => {},
      onDone: done,
    });
    env.pump(100);
    expect(done).toHaveBeenCalledTimes(1);
    expect(engine.activeCount).toBe(0);
    expect(env.pending).toBe(0);
  });

  it("retargets mid-flight from the current value — no jump", () => {
    const env = new FakeEnv();
    const engine = new MotionEngine(env);
    const seen: number[] = [];
    const h = engine.tween({
      from: 0,
      to: 100,
      durationMs: 200,
      easing: linear,
      onUpdate: (v) => seen.push(v),
    });
    env.pump(100); // value 50
    h.setTarget(0, 100);
    expect(h.value).toBe(50); // retarget itself moves nothing
    env.pump(150); // halfway back
    expect(seen[seen.length - 1]).toBe(25);
    env.pump(200);
    expect(h.value).toBe(0);
    expect(h.done).toBe(true);
  });

  it("reverse() runs back to the tween's origin", () => {
    const env = new FakeEnv();
    const engine = new MotionEngine(env);
    const h = engine.tween({
      from: 10,
      to: 110,
      durationMs: 200,
      easing: linear,
      onUpdate: () => {},
    });
    env.pump(80); // value 50, 80ms in
    h.reverse(); // back to 10 over 80ms
    env.pump(120);
    expect(h.value).toBeCloseTo(30);
    env.pump(160);
    expect(h.value).toBe(10);
    expect(h.done).toBe(true);
  });

  it("cancel() stops updates where they are", () => {
    const env = new FakeEnv();
    const engine = new MotionEngine(env);
    const seen: number[] = [];
    const h = engine.tween({
      from: 0,
      to: 100,
      durationMs: 200,
      easing: linear,
      onUpdate: (v) => seen.push(v),
    });
    env.pump(50);
    h.cancel();
    env.pump(200);
    expect(seen).toEqual([25]);
    expect(engine.activeCount).toBe(0);
  });

  it("reduced motion lands instantly and synchronously", () => {
    const env = new FakeEnv();
    const engine = new MotionEngine(env);
    const seen: number[] = [];
    const done = vi.fn();
    const h = engine.tween({
      from: 0,
      to: 42,
      durationMs: 500,
      reduced: true,
      onUpdate: (v) => seen.push(v),
      onDone: done,
    });
    expect(seen).toEqual([42]);
    expect(done).toHaveBeenCalledTimes(1);
    expect(h.done).toBe(true);
    expect(env.pending).toBe(0);
  });
});

describe("MotionEngine spring", () => {
  it("approaches exponentially and settles within epsilon, then stops", () => {
    const env = new FakeEnv();
    const engine = new MotionEngine(env);
    const seen: number[] = [];
    const settle = vi.fn();
    const s = engine.spring({
      initial: 0,
      tauMs: 50,
      epsilon: 0.5,
      onUpdate: (v) => seen.push(v),
      onSettle: settle,
    });
    s.setTarget(100);
    env.pump(16); // first tick only establishes the dt baseline
    env.pump(32);
    env.pump(48);
    // Monotonic approach, no overshoot.
    expect(seen[0]).toBeGreaterThan(0);
    expect(seen[1]).toBeGreaterThan(seen[0]);
    expect(seen[1]).toBeLessThan(100);
    for (let t = 64; t <= 2000 && !s.settled; t += 16) env.pump(t);
    expect(s.settled).toBe(true);
    expect(s.value).toBe(100);
    expect(settle).toHaveBeenCalledTimes(1);
    expect(engine.activeCount).toBe(0);
    expect(env.pending).toBe(0);
  });

  it("reversing the target mid-flight is continuous (no velocity pop)", () => {
    const env = new FakeEnv();
    const engine = new MotionEngine(env);
    const s = engine.spring({
      initial: 0,
      tauMs: 50,
      onUpdate: () => {},
    });
    s.setTarget(100);
    env.pump(16); // dt baseline
    env.pump(32);
    const mid = s.value;
    expect(mid).toBeGreaterThan(0);
    s.setTarget(0);
    expect(s.value).toBe(mid); // setTarget itself moves nothing
    env.pump(48);
    expect(s.value).toBeLessThan(mid);
    expect(s.value).toBeGreaterThan(0);
  });

  it("jump() teleports and settles without frames", () => {
    const env = new FakeEnv();
    const engine = new MotionEngine(env);
    const seen: number[] = [];
    const s = engine.spring({
      initial: 0,
      tauMs: 50,
      onUpdate: (v) => seen.push(v),
    });
    s.setTarget(100);
    env.pump(16);
    s.jump(7);
    expect(s.value).toBe(7);
    expect(s.settled).toBe(true);
    env.pump(1000);
    expect(seen[seen.length - 1]).not.toBe(100);
    expect(engine.activeCount).toBe(0);
  });

  it("reduced motion setTarget lands instantly", () => {
    const env = new FakeEnv();
    const engine = new MotionEngine(env);
    const seen: number[] = [];
    const s = engine.spring({
      initial: 0,
      tauMs: 50,
      reduced: true,
      onUpdate: (v) => seen.push(v),
    });
    s.setTarget(88);
    expect(seen).toEqual([88]);
    expect(s.settled).toBe(true);
    expect(env.pending).toBe(0);
  });
});

describe("kill-switch (settings.ts) reaches the engine", () => {
  it("tween jumps straight to target while disabled", () => {
    setMotionDisabled(true);
    const env = new FakeEnv();
    const engine = new MotionEngine(env);
    const seen: number[] = [];
    const h = engine.tween({
      from: 0,
      to: 5,
      durationMs: 300,
      onUpdate: (v) => seen.push(v),
    });
    expect(seen).toEqual([5]);
    expect(h.done).toBe(true);
    expect(env.pending).toBe(0);
  });

  it("spring setTarget jumps while disabled", () => {
    setMotionDisabled(true);
    const env = new FakeEnv();
    const engine = new MotionEngine(env);
    const seen: number[] = [];
    const s = engine.spring({
      initial: 0,
      tauMs: 50,
      onUpdate: (v) => seen.push(v),
    });
    s.setTarget(9);
    expect(seen).toEqual([9]);
    expect(s.settled).toBe(true);
  });

  it("flipping the switch mid-flight lands in-flight animations", () => {
    const env = new FakeEnv();
    const engine = new MotionEngine(env);
    const seen: number[] = [];
    engine.tween({
      from: 0,
      to: 100,
      durationMs: 200,
      easing: linear,
      onUpdate: (v) => seen.push(v),
    });
    env.pump(50);
    setMotionDisabled(true);
    env.pump(66);
    expect(seen[seen.length - 1]).toBe(100);
    expect(engine.activeCount).toBe(0);
  });
});
