/**
 * Tests for the TurnRevalidator — the view-level revalidation loop
 * behind the remote-busy presentation in ChatView/GroupChatView
 * (switch-session fix, M1+M2):
 *
 * - entering a conversation whose turn is running flips busy on
 *   (the view renders the disabled composer + stop button from it);
 * - while busy, messages are polled so a reply persisted by the
 *   remote turn is refetched — and thus renders — in place;
 * - when the turn clears, busy flips off and one final refetch runs;
 * - while idle only the light status poll runs (no polling storm);
 * - refetches never run while a locally-started turn is active;
 * - stop() (session switch / unmount) silences everything.
 *
 * Fake timers + injected fetchers stand in for the server. On the
 * pre-fix tree this module does not exist, so the suite fails there.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import {
  BUSY_MESSAGES_POLL_MS,
  TURN_STATUS_POLL_MS,
  TurnRevalidator,
  reconcileGroupMessages,
  reconcilePolledMessages,
} from "./turnRevalidation";

describe("TurnRevalidator", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  function rig(opts: {
    running: () => boolean;
    isLocalTurnActive?: () => boolean;
  }) {
    const fetchStatus = vi.fn(async () => opts.running());
    const refetchMessages = vi.fn(async () => {});
    const onBusyChange = vi.fn((_busy: boolean) => {});
    const rv = new TurnRevalidator({
      fetchStatus,
      refetchMessages,
      onBusyChange,
      isLocalTurnActive: opts.isLocalTurnActive,
    });
    return { rv, fetchStatus, refetchMessages, onBusyChange };
  }

  it("enters busy on entry when the turn is running, polls messages, clears with a final refetch", async () => {
    let running = true;
    const { rv, fetchStatus, refetchMessages, onBusyChange } = rig({
      running: () => running,
    });
    rv.start();
    // The entry check lands: busy flips on (composer disables, stop shows).
    await vi.advanceTimersByTimeAsync(0);
    expect(onBusyChange).toHaveBeenCalledTimes(1);
    expect(onBusyChange).toHaveBeenCalledWith(true);
    expect(rv.isBusy).toBe(true);

    // While busy, the messages poll refetches — this is what renders
    // the remote reply in place when it lands.
    await vi.advanceTimersByTimeAsync(BUSY_MESSAGES_POLL_MS);
    expect(refetchMessages).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(BUSY_MESSAGES_POLL_MS);
    expect(refetchMessages).toHaveBeenCalledTimes(2);

    // The turn finishes server-side: one more message poll lands at
    // 7.5s (still busy), then the 8s status tick flips busy off and
    // runs exactly one final refetch.
    running = false;
    await vi.advanceTimersByTimeAsync(TURN_STATUS_POLL_MS);
    expect(onBusyChange).toHaveBeenCalledTimes(2);
    expect(onBusyChange).toHaveBeenLastCalledWith(false);
    expect(rv.isBusy).toBe(false);
    expect(refetchMessages).toHaveBeenCalledTimes(4);

    // After clearing, message polling stops; only status polls remain.
    const statusCalls = fetchStatus.mock.calls.length;
    await vi.advanceTimersByTimeAsync(BUSY_MESSAGES_POLL_MS * 3);
    expect(refetchMessages).toHaveBeenCalledTimes(4);
    expect(fetchStatus.mock.calls.length).toBeGreaterThan(statusCalls);
    rv.stop();
  });

  it("stays idle (status poll only, no message poll) when no turn is running", async () => {
    const { rv, fetchStatus, refetchMessages, onBusyChange } = rig({
      running: () => false,
    });
    rv.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(onBusyChange).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(TURN_STATUS_POLL_MS * 3);
    expect(fetchStatus.mock.calls.length).toBeGreaterThanOrEqual(4);
    expect(refetchMessages).not.toHaveBeenCalled();
    rv.stop();
  });

  it("picks up a turn that starts while the view stays open (channel-originated)", async () => {
    let running = false;
    const { rv, onBusyChange } = rig({ running: () => running });
    rv.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(rv.isBusy).toBe(false);
    running = true;
    await vi.advanceTimersByTimeAsync(TURN_STATUS_POLL_MS);
    expect(onBusyChange).toHaveBeenCalledWith(true);
    expect(rv.isBusy).toBe(true);
    rv.stop();
  });

  it("never refetches while a locally-started turn is active", async () => {
    let running = true;
    const { rv, refetchMessages, onBusyChange } = rig({
      running: () => running,
      isLocalTurnActive: () => true,
    });
    rv.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(onBusyChange).toHaveBeenCalledWith(true);
    await vi.advanceTimersByTimeAsync(BUSY_MESSAGES_POLL_MS * 3);
    expect(refetchMessages).not.toHaveBeenCalled();
    // Not even the final refetch fires while the local turn owns the UI.
    running = false;
    await vi.advanceTimersByTimeAsync(TURN_STATUS_POLL_MS);
    expect(onBusyChange).toHaveBeenLastCalledWith(false);
    expect(refetchMessages).not.toHaveBeenCalled();
    rv.stop();
  });

  it("keeps its state when a status fetch fails (no busy flicker)", async () => {
    let fail = false;
    const fetchStatus = vi.fn(async () => {
      if (fail) throw new Error("backend blip");
      return true;
    });
    const onBusyChange = vi.fn((_busy: boolean) => {});
    const rv = new TurnRevalidator({
      fetchStatus,
      refetchMessages: vi.fn(async () => {}),
      onBusyChange,
    });
    rv.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(rv.isBusy).toBe(true);
    fail = true;
    await vi.advanceTimersByTimeAsync(TURN_STATUS_POLL_MS);
    expect(rv.isBusy).toBe(true);
    expect(onBusyChange).toHaveBeenCalledTimes(1);
    rv.stop();
  });

  it("stop() silences status checks, message polls and late completions", async () => {
    const { rv, fetchStatus, refetchMessages, onBusyChange } = rig({
      running: () => true,
    });
    rv.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(rv.isBusy).toBe(true);
    rv.stop();
    const statusCalls = fetchStatus.mock.calls.length;
    await vi.advanceTimersByTimeAsync(
      TURN_STATUS_POLL_MS * 2 + BUSY_MESSAGES_POLL_MS * 2,
    );
    expect(fetchStatus.mock.calls.length).toBe(statusCalls);
    expect(refetchMessages).not.toHaveBeenCalled();
    expect(onBusyChange).toHaveBeenCalledTimes(1);
  });
});

describe("reconcilePolledMessages", () => {
  type Row = {
    id: string;
    role: string;
    text: string;
    thoughts?: string[];
    plan?: { text: string; status: string }[];
  };
  const user: Row = { id: "h-1", role: "user", text: "hi" };

  it("renders a reply that landed while watching (new polled row adopted)", () => {
    const prev: Row[] = [user];
    const polled: Row[] = [user, { id: "h-2", role: "assistant", text: "the reply" }];
    const out = reconcilePolledMessages(prev, polled);
    expect(out).toHaveLength(2);
    expect(out[1]).toEqual({ id: "h-2", role: "assistant", text: "the reply" });
  });

  it("returns prev unchanged when the poll matches the display", () => {
    const prev: Row[] = [user, { id: "h-2", role: "assistant", text: "the reply" }];
    const polled: Row[] = [
      { id: "h-1", role: "user", text: "hi" },
      { id: "h-2", role: "assistant", text: "the reply" },
    ];
    expect(reconcilePolledMessages(prev, polled)).toBe(prev);
  });

  it("keeps a settled local reply's thoughts/plan while adopting its server id", () => {
    const local: Row = {
      id: "local-uid",
      role: "assistant",
      text: "the reply",
      thoughts: ["thinking…"],
      plan: [{ text: "step", status: "done" }],
    };
    const prev: Row[] = [user, local];
    const polled: Row[] = [user, { id: "h-2", role: "assistant", text: "the reply" }];
    const out = reconcilePolledMessages(prev, polled);
    expect(out[1].id).toBe("h-2");
    expect(out[1].thoughts).toEqual(["thinking…"]);
    expect(out[1].plan).toEqual([{ text: "step", status: "done" }]);
  });
});

/**
 * Regression tests ported from Hunter A's huntA.test.ts (bughunt
 * 2026-10-29, batch A1–A6). Each asserts the CORRECT behavior and
 * failed on the pre-fix tree:
 * - A1 (bug #3): out-of-order status answers resurrect busy.
 * - A2 (bug #2): the 429 path left the view busy forever because the
 *   view set its own flag and the revalidator never transitioned.
 *   The fix routes the 429 through `noteExternalBusy()`, which owns
 *   the busy flag inside the revalidator and reconciles at once.
 * - A3 (bug #4): the busy messages poll and the final refetch could
 *   overlap, so a stale snapshot could erase the just-landed reply.
 * - A4 (bug #5): duplicate reply texts stole the first match's
 *   thoughts/plan.
 * - A5/A6 (bug #6): polled refetches dropped local image rows and
 *   local-only interrupted partials.
 */
function deferred<T>() {
  let resolve!: (v: T) => void;
  const promise = new Promise<T>((r) => (resolve = r));
  return { promise, resolve };
}

describe("TurnRevalidator races (Hunter A regressions)", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("A1: an out-of-order status check must not resurrect busy after the turn cleared", async () => {
    const answers: Array<ReturnType<typeof deferred<boolean>>> = [];
    const fetchStatus = vi.fn(() => {
      const d = deferred<boolean>();
      answers.push(d);
      return d.promise;
    });
    const onBusyChange = vi.fn((_b: boolean) => {});
    const rv = new TurnRevalidator({
      fetchStatus,
      refetchMessages: vi.fn(async () => {}),
      onBusyChange,
    });
    const entry = rv.checkNow();
    answers[0].resolve(true);
    await entry;
    expect(rv.isBusy).toBe(true);

    const staleCheck = rv.checkNow(); // answers[1], resolves late with true
    const freshCheck = rv.checkNow(); // answers[2], resolves first with false
    answers[2].resolve(false);
    await freshCheck;
    expect(rv.isBusy).toBe(false);
    answers[1].resolve(true); // stale answer lands last
    await staleCheck;
    expect(rv.isBusy).toBe(false);
    expect(onBusyChange).toHaveBeenLastCalledWith(false);
    rv.stop();
  });

  it("A2: a 429 reported via noteExternalBusy clears when the turn already ended", async () => {
    let viewBusy = false;
    const rv = new TurnRevalidator({
      fetchStatus: async () => false, // turn ended before the status fetch landed
      refetchMessages: vi.fn(async () => {}),
      onBusyChange: (b) => {
        viewBusy = b;
      },
    });
    rv.start();
    await Promise.resolve();
    // 429 lands: the view reports it to the revalidator, which owns
    // the busy flag and reconciles against the server immediately.
    await rv.noteExternalBusy();
    expect(viewBusy).toBe(false);
    expect(rv.isBusy).toBe(false);
    rv.stop();
  });

  it("A2b: a 429 reported via noteExternalBusy stays busy while the turn runs, then clears", async () => {
    let running = false;
    let viewBusy = false;
    const refetchMessages = vi.fn(async () => {});
    const rv = new TurnRevalidator({
      fetchStatus: async () => running,
      refetchMessages,
      onBusyChange: (b) => {
        viewBusy = b;
      },
    });
    rv.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(viewBusy).toBe(false);
    // A turn starts elsewhere; this view's probe send hits the 429.
    running = true;
    await rv.noteExternalBusy();
    expect(viewBusy).toBe(true);
    expect(rv.isBusy).toBe(true);
    running = false;
    await vi.advanceTimersByTimeAsync(TURN_STATUS_POLL_MS);
    expect(viewBusy).toBe(false);
    expect(refetchMessages).toHaveBeenCalled();
    rv.stop();
  });

  it("A3: message poll and final refetch must not overlap (out-of-order history writes)", async () => {
    let running = true;
    let active = 0;
    let maxActive = 0;
    const gate = deferred<void>();
    const refetchMessages = vi.fn(async () => {
      active += 1;
      maxActive = Math.max(maxActive, active);
      await gate.promise; // first refetch hangs (slow history fetch)
      active -= 1;
    });
    const rv = new TurnRevalidator({
      fetchStatus: async () => running,
      refetchMessages,
      onBusyChange: () => {},
      statusIntervalMs: 4000,
      messagesIntervalMs: 2500,
    });
    rv.start();
    await vi.advanceTimersByTimeAsync(0); // entry check -> busy
    expect(rv.isBusy).toBe(true);
    await vi.advanceTimersByTimeAsync(2500);
    expect(refetchMessages).toHaveBeenCalledTimes(1);
    running = false;
    await vi.advanceTimersByTimeAsync(1500); // status tick at 4000ms
    expect(maxActive).toBe(1); // refetches are serialized
    gate.resolve();
    rv.stop();
  });
});

describe("reconcilePolledMessages (Hunter A regressions)", () => {
  it("A4: identical reply texts must keep their OWN thoughts (no first-match theft)", () => {
    type Thought = { phase: string; atMs: number; detail: string };
    type R = { id: string; role: string; text: string; thoughts?: Thought[] };
    const thoughtsA: Thought[] = [{ phase: "thinking", atMs: 0, detail: "first turn" }];
    const thoughtsB: Thought[] = [{ phase: "thinking", atMs: 0, detail: "second turn" }];
    const prev: R[] = [
      { id: "u1", role: "user", text: "hi" },
      { id: "local1", role: "assistant", text: "Done!", thoughts: thoughtsA },
      { id: "u2", role: "user", text: "again" },
      { id: "local2", role: "assistant", text: "Done!", thoughts: thoughtsB },
    ];
    const polled: R[] = [
      { id: "h-1", role: "user", text: "hi" },
      { id: "h-2", role: "assistant", text: "Done!" },
      { id: "h-3", role: "user", text: "again" },
      { id: "h-4", role: "assistant", text: "Done!" },
    ];
    const merged = reconcilePolledMessages(prev, polled);
    expect(merged[1].thoughts).toBe(thoughtsA);
    expect(merged[3].thoughts).toBe(thoughtsB);
  });

  it("A5: a user row carrying images must survive a polled refetch", () => {
    const prev = [
      {
        id: "u1",
        role: "user",
        text: "look at this",
        images: ["data:image/png;base64,AAA"],
      },
      { id: "a1", role: "assistant", text: "nice photo", thoughts: [{ phase: "thinking", atMs: 0 }] },
    ];
    const polled = [
      // Server persists the user text with the 📷 suffix (chat.rs stored_prompt).
      { id: "h-1", role: "user", text: "look at this [📷]" },
      { id: "h-2", role: "assistant", text: "nice photo" },
    ];
    const merged = reconcilePolledMessages(prev, polled) as Array<{
      images?: string[];
    }>;
    expect(merged[0].images).toEqual(["data:image/png;base64,AAA"]);
  });

  it("A6: a local-only partial (error/stopped, never persisted) must not vanish on refetch", () => {
    const prev = [
      { id: "h-1", role: "user", text: "hi" },
      {
        id: "local-err",
        role: "assistant",
        text: "partial answer…",
        incomplete: "error" as const,
      },
    ];
    const polled = [{ id: "h-1", role: "user", text: "hi" }];
    const merged = reconcilePolledMessages(prev, polled);
    expect(merged.some((m) => m.id === "local-err")).toBe(true);
  });
});

describe("reconcileGroupMessages (bug #7)", () => {
  type GRow = {
    id: string;
    bot_id: string;
    bot_name: string;
    text: string;
    created_at: string;
    reactions: never[];
    stopped?: boolean;
  };
  const grow = (id: string, bot_id: string, text: string, extra?: Partial<GRow>): GRow => ({
    id,
    bot_id,
    bot_name: bot_id,
    text,
    created_at: "2026-10-29T00:00:00Z",
    reactions: [],
    ...extra,
  });

  it("adopts server rows (updates + new replies) while keeping order", () => {
    const prev = [grow("m1", "user", "hi"), grow("m2", "bot-a", "old text")];
    const polled = [
      grow("m1", "user", "hi"),
      grow("m2", "bot-a", "edited text"),
      grow("m3", "bot-b", "new reply"),
    ];
    const out = reconcileGroupMessages(prev, polled);
    expect(out.map((m) => m.id)).toEqual(["m1", "m2", "m3"]);
    expect(out[1].text).toBe("edited text");
  });

  it("returns prev unchanged when the poll matches the display", () => {
    const prev = [grow("m1", "user", "hi"), grow("m2", "bot-a", "reply")];
    const polled = [grow("m1", "user", "hi"), grow("m2", "bot-a", "reply")];
    expect(reconcileGroupMessages(prev, polled)).toBe(prev);
  });

  it("keeps client-only entries: stopped partials and slash/system rows survive a refetch", () => {
    const stopped = grow("local-stop", "bot-a", "half an answer…", { stopped: true });
    const sys = grow("sys-1", "system", "`/help` — usage");
    const prev = [grow("m1", "user", "hi"), stopped, sys];
    const polled = [grow("m1", "user", "hi"), grow("m2", "bot-b", "remote reply")];
    const out = reconcileGroupMessages(prev, polled);
    expect(out.some((m) => m.id === "local-stop")).toBe(true);
    expect(out.some((m) => m.id === "sys-1")).toBe(true);
    expect(out.some((m) => m.id === "m2")).toBe(true);
    // Preserved entries stay in place — after the rows they followed
    // locally, ahead of the reply that landed remotely afterwards.
    expect(out.map((m) => m.id)).toEqual(["m1", "local-stop", "sys-1", "m2"]);
  });
});
