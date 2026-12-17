/** @vitest-environment jsdom */
/**
 * Unit tests for the streaming text drain (lib/textDrain.ts) —
 * risk test (c) at the mechanism level: the reveal is always a
 * prefix of the pushed buffer (no lost/duplicated/reordered
 * characters), Stop freezes it mid-word, settle flushes it whole.
 * Time is a hand-pumped fake clock on an injected engine.
 */
import { afterEach, describe, expect, it } from "vitest";
import { MotionEngine, type FrameEnv } from "./motion/engine";
import { resetMotionOverride, setMotionDisabled } from "./motion/settings";
import { TextDrain } from "./textDrain";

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
  pump(t: number) {
    this.t = t;
    const cbs = [...this.queue.values()];
    this.queue.clear();
    for (const cb of cbs) cb();
  }
  /** Pump 16ms frames for the given duration of fake time. */
  run(durationMs: number) {
    const until = this.t + durationMs;
    for (let t = this.t + 16; t <= until; t += 16) this.pump(t);
  }
}

function setup() {
  const env = new FakeEnv();
  const engine = new MotionEngine(env);
  const revealed: string[] = [];
  const drain = new TextDrain({
    engine,
    onReveal: (text) => revealed.push(text),
  });
  return { env, drain, revealed };
}

afterEach(() => {
  resetMotionOverride();
  window.localStorage.clear();
});

describe("TextDrain", () => {
  it("reveals a burst gradually, always a prefix, in order", () => {
    const { env, drain, revealed } = setup();
    const full = "x".repeat(900);
    drain.push(full);
    env.run(160);
    // Steady cadence: after ~150ms the reveal is well underway but
    // nowhere near dumping the whole burst at once.
    expect(drain.text.length).toBeGreaterThan(0);
    expect(drain.text.length).toBeLessThan(900);
    for (const r of revealed) {
      expect(full.startsWith(r)).toBe(true);
      expect(r.length).toBeLessThanOrEqual(full.length);
    }
    // Monotonic growth.
    for (let i = 1; i < revealed.length; i++) {
      expect(revealed[i].length).toBeGreaterThan(revealed[i - 1].length);
    }
    env.run(5000);
    expect(drain.text).toBe(full);
    expect(drain.pending).toBe(false);
  });

  it("appends extend the same reveal — final text is exact", () => {
    const { env, drain } = setup();
    drain.push("Hello, ");
    env.run(200);
    drain.push("Hello, world");
    env.run(200);
    drain.push("Hello, world!");
    env.run(2000);
    expect(drain.text).toBe("Hello, world!");
  });

  it("stop() freezes the reveal mid-stream (Stop button)", () => {
    const { env, drain, revealed } = setup();
    drain.push("y".repeat(2000));
    env.run(160);
    const frozen = drain.text;
    expect(frozen.length).toBeGreaterThan(0);
    expect(frozen.length).toBeLessThan(2000);
    drain.stop();
    const callsAtStop = revealed.length;
    env.run(3000);
    expect(drain.text).toBe(frozen);
    expect(revealed.length).toBe(callsAtStop);
  });

  it("flush() reveals the whole buffer at once (settle)", () => {
    const { env, drain } = setup();
    drain.push("z".repeat(500));
    env.run(64);
    drain.flush();
    expect(drain.text).toBe("z".repeat(500));
    expect(drain.pending).toBe(false);
  });

  it("reset() empties the drain for the next segment", () => {
    const { env, drain } = setup();
    drain.push("first segment");
    env.run(1000);
    expect(drain.text).toBe("first segment");
    drain.reset();
    expect(drain.text).toBe("");
    drain.push("second");
    env.run(1000);
    expect(drain.text).toBe("second");
  });

  it("a non-extension push restarts the reveal (segment semantics)", () => {
    const { env, drain } = setup();
    drain.push("abcdef");
    env.run(1000);
    expect(drain.text).toBe("abcdef");
    drain.push("xy");
    env.run(1000);
    expect(drain.text).toBe("xy");
  });

  it("reduced motion reveals instantly on push", () => {
    const env = new FakeEnv();
    const engine = new MotionEngine(env);
    const drain = new TextDrain({
      engine,
      reduced: true,
      onReveal: () => {},
    });
    drain.push("instant");
    expect(drain.text).toBe("instant");
    expect(drain.pending).toBe(false);
  });

  it("the kill-switch reveals instantly on push", () => {
    setMotionDisabled(true);
    const { drain } = setup();
    drain.push("instant too");
    expect(drain.text).toBe("instant too");
    expect(drain.pending).toBe(false);
  });

  it("dispose() ignores later pushes", () => {
    const { env, drain } = setup();
    drain.push("abc");
    drain.dispose();
    drain.push("abcdef");
    env.run(1000);
    expect(drain.text).toBe("");
  });
});
