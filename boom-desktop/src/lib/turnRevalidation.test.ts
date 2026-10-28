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
