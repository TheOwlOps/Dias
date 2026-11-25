// ticker.ts — one requestAnimationFrame loop for every live avatar.
//
// A roster can show dozens of BloubViews at once. Giving each one its
// own rAF callback meant dozens of wake-ups per frame, each landing at
// a different moment of the frame budget and each triggering its own
// React render. This module keeps a single loop: subscribers are
// called in subscription order on the same timestamp, so all avatars
// sample and write on one shared beat. The loop exists only while at
// least one subscriber is registered, and (like every rAF loop) it
// pauses by itself when the tab is hidden.

type TickCallback = (ms: number) => void;

const subscribers = new Set<TickCallback>();
let raf = 0;

function loop(ms: number) {
  // Re-arm BEFORE fanning out: a callback that throws (or unsubscribes
  // itself) must not kill the shared beat for every other avatar.
  raf = requestAnimationFrame(loop);
  for (const cb of [...subscribers]) cb(ms);
}

/** Register `cb` on the shared beat; returns the unsubscribe function. */
export function subscribeTick(cb: TickCallback): () => void {
  subscribers.add(cb);
  if (subscribers.size === 1 && raf === 0) {
    raf = requestAnimationFrame(loop);
  }
  return () => {
    subscribers.delete(cb);
    if (subscribers.size === 0 && raf !== 0) {
      cancelAnimationFrame(raf);
      raf = 0;
    }
  };
}

/** Live subscriber count — lets tests prove the loop is shared. */
export function tickSubscriberCount(): number {
  return subscribers.size;
}
