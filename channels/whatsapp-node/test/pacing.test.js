// Pacer tests with an injected fake clock/timer/RNG — no real
// waiting. The pacing values are the bridge.json ones (1200ms min
// interval, 800ms jitter, daily soft cap 250).

import { test } from "node:test";
import assert from "node:assert/strict";

const { Pacer, PacingCapError } = await import("../src/pacing.js");
const { PACING } = await import("../src/bbp-constants.js");

function fakeClock() {
  const clock = { now: 1_700_000_000_000 };
  clock.sleep = async (ms) => {
    clock.now += ms;
  };
  return clock;
}

function makePacer(clock, { random = () => 0, cap = PACING.daily_soft_cap } = {}) {
  return new Pacer({
    minIntervalMs: PACING.min_interval_ms,
    jitterMs: PACING.jitter_ms,
    dailySoftCap: cap,
    now: () => clock.now,
    sleep: clock.sleep,
    random,
  });
}

test("consecutive sends are spaced by at least min_interval (FIFO order kept)", async () => {
  const clock = fakeClock();
  const pacer = makePacer(clock);
  const starts = [];
  const order = [];
  await Promise.all(
    [0, 1, 2].map((i) =>
      pacer.run(async () => {
        starts.push(clock.now);
        order.push(i);
      }),
    ),
  );
  assert.deepEqual(order, [0, 1, 2]);
  assert.equal(starts[1] - starts[0], 1200);
  assert.equal(starts[2] - starts[1], 1200);
});

test("jitter widens the gap within [min, min+jitter]", async () => {
  const clock = fakeClock();
  const pacer = makePacer(clock, { random: () => 0.5 });
  const starts = [];
  await pacer.run(async () => starts.push(clock.now));
  await pacer.run(async () => starts.push(clock.now));
  assert.equal(starts[1] - starts[0], 1200 + 400); // 0.5 * 800

  const clock2 = fakeClock();
  const pacer2 = makePacer(clock2, { random: () => 0.999 });
  const starts2 = [];
  await pacer2.run(async () => starts2.push(clock2.now));
  await pacer2.run(async () => starts2.push(clock2.now));
  const gap = starts2[1] - starts2[0];
  assert.ok(gap >= 1200 && gap < 2000, `gap ${gap} within jitter range`);
});

test("the daily soft cap refuses the 251st send with PacingCapError and never runs it", async () => {
  const clock = fakeClock();
  const pacer = makePacer(clock);
  let ran = 0;
  for (let i = 0; i < 250; i++) {
    await pacer.run(async () => {
      ran += 1;
    });
  }
  assert.equal(ran, 250);
  assert.equal(pacer.countToday, 250);
  await assert.rejects(
    pacer.run(async () => {
      ran += 1;
    }),
    (e) => e instanceof PacingCapError && e.code === "PACING_DAILY_CAP",
  );
  assert.equal(ran, 250, "the refused send must not execute");
});

test("the cap resets on a new day", async () => {
  const clock = fakeClock();
  const pacer = makePacer(clock, { cap: 2 });
  await pacer.run(async () => {});
  await pacer.run(async () => {});
  await assert.rejects(pacer.run(async () => {}), PacingCapError);
  clock.now += 24 * 3600 * 1000; // next day
  await pacer.run(async () => {});
  assert.equal(pacer.countToday, 1);
});

test("a failed send does not break the FIFO chain", async () => {
  const clock = fakeClock();
  const pacer = makePacer(clock);
  await assert.rejects(
    pacer.run(async () => {
      throw new Error("platform down");
    }),
    /platform down/,
  );
  let ran = false;
  await pacer.run(async () => {
    ran = true;
  });
  assert.equal(ran, true);
});
