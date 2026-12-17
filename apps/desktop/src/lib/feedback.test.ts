/**
 * Tests for lib/feedback — the per-message like/dislike store.
 * The api.ts transport is mocked (vi.mock), so no network happens;
 * the store's dedupe / concurrency / optimistic-revert semantics are
 * asserted against the mock call log and the cached entries.
 */
import { beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("./api", () => ({
  getMessageFeedback: vi.fn(),
  postMessageFeedback: vi.fn(),
}));

import { getMessageFeedback, postMessageFeedback } from "./api";
import {
  __resetFeedbackStoreForTests,
  ensureLoaded,
  getFeedbackEntry,
  isPersistedDmMessageId,
  isPersistedGroupMessageId,
  setFeedback,
  MAX_CONCURRENT_FEEDBACK_LOADS,
} from "./feedback";

const mockGet = vi.mocked(getMessageFeedback);
const mockPost = vi.mocked(postMessageFeedback);

function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

beforeEach(() => {
  __resetFeedbackStoreForTests();
  mockGet.mockReset();
  mockPost.mockReset();
  mockGet.mockResolvedValue(null);
  mockPost.mockResolvedValue(undefined);
});

describe("lib/feedback setFeedback", () => {
  it("flips the value optimistically and POSTs with the right args", async () => {
    const post = deferred<void>();
    mockPost.mockReturnValue(post.promise);
    const pending = setFeedback("h-1", "like");
    // The optimistic flip is visible before the POST settles.
    expect(getFeedbackEntry("h-1")?.value).toBe("like");
    expect(mockPost).toHaveBeenCalledTimes(1);
    expect(mockPost).toHaveBeenCalledWith("h-1", "like");
    post.resolve(undefined);
    await expect(pending).resolves.toBe(true);
    expect(getFeedbackEntry("h-1")?.value).toBe("like");
    expect(getFeedbackEntry("h-1")?.saveError).toBe(false);
  });

  it("reverts to the previous value and flags saveError when the POST fails", async () => {
    mockGet.mockResolvedValue("like");
    await ensureLoaded("h-2");
    expect(getFeedbackEntry("h-2")?.value).toBe("like");
    mockPost.mockRejectedValue(new Error("backend down"));
    await expect(setFeedback("h-2", "dislike")).resolves.toBe(false);
    expect(getFeedbackEntry("h-2")?.value).toBe("like");
    expect(getFeedbackEntry("h-2")?.saveError).toBe(true);
  });

  it("reverts to null when a first verdict fails to save", async () => {
    mockPost.mockRejectedValue(new Error("backend down"));
    await expect(setFeedback("h-3", "like")).resolves.toBe(false);
    expect(getFeedbackEntry("h-3")?.value).toBeNull();
    expect(getFeedbackEntry("h-3")?.saveError).toBe(true);
  });

  it("same-value click is a no-op: no POST (the backend cannot clear)", async () => {
    mockGet.mockResolvedValue("dislike");
    await ensureLoaded("h-4");
    await expect(setFeedback("h-4", "dislike")).resolves.toBe(true);
    expect(mockPost).not.toHaveBeenCalled();
    expect(getFeedbackEntry("h-4")?.value).toBe("dislike");
  });

  it("clicking the opposite verdict switches it (POST replace)", async () => {
    mockGet.mockResolvedValue("like");
    await ensureLoaded("h-5");
    await expect(setFeedback("h-5", "dislike")).resolves.toBe(true);
    expect(mockPost).toHaveBeenCalledTimes(1);
    expect(mockPost).toHaveBeenCalledWith("h-5", "dislike");
    expect(getFeedbackEntry("h-5")?.value).toBe("dislike");
  });
});

describe("lib/feedback ensureLoaded", () => {
  it("dedupes concurrent loads: two ensureLoaded calls → one GET", async () => {
    const get = deferred<"like" | "dislike" | null>();
    mockGet.mockReturnValue(get.promise);
    const a = ensureLoaded("h-6");
    const b = ensureLoaded("h-6");
    expect(mockGet).toHaveBeenCalledTimes(1);
    expect(mockGet).toHaveBeenCalledWith("h-6");
    get.resolve("like");
    await Promise.all([a, b]);
    expect(getFeedbackEntry("h-6")?.value).toBe("like");
    expect(getFeedbackEntry("h-6")?.loaded).toBe(true);
    // A loaded id never refetches.
    await ensureLoaded("h-6");
    expect(mockGet).toHaveBeenCalledTimes(1);
  });

  it("flags loadError (and stays unloaded) when the GET fails", async () => {
    mockGet.mockRejectedValue(new Error("backend down"));
    await ensureLoaded("h-7");
    expect(getFeedbackEntry("h-7")?.loadError).toBe(true);
    expect(getFeedbackEntry("h-7")?.loaded).toBe(false);
    expect(getFeedbackEntry("h-7")?.value).toBeNull();
  });

  it("caps simultaneous GETs at MAX_CONCURRENT_FEEDBACK_LOADS", async () => {
    const pending: Array<ReturnType<typeof deferred<"like" | "dislike" | null>>> = [];
    let started = 0;
    let active = 0;
    let maxActive = 0;
    mockGet.mockImplementation(() => {
      started += 1;
      active += 1;
      maxActive = Math.max(maxActive, active);
      const d = deferred<"like" | "dislike" | null>();
      pending.push(d);
      return d.promise.finally(() => {
        active -= 1;
      });
    });
    const ids = ["h-10", "h-11", "h-12", "h-13", "h-14", "h-15"];
    const loads = ids.map((id) => ensureLoaded(id));
    // Only the cap's worth of GETs start synchronously; the rest queue.
    expect(started).toBe(MAX_CONCURRENT_FEEDBACK_LOADS);
    // Drain: resolving one load admits exactly one queued load.
    while (pending.length > 0) {
      pending.shift()!.resolve(null);
      // Let the finally + slot handoff run.
      await new Promise((r) => setTimeout(r, 0));
    }
    await Promise.all(loads);
    expect(started).toBe(ids.length);
    expect(maxActive).toBeLessThanOrEqual(MAX_CONCURRENT_FEEDBACK_LOADS);
    for (const id of ids) expect(getFeedbackEntry(id)?.loaded).toBe(true);
  });
});

describe("lib/feedback persisted-id predicates", () => {
  it("DM: only h-<numeric> history ids are persisted", () => {
    expect(isPersistedDmMessageId("h-123")).toBe(true);
    expect(isPersistedDmMessageId("h-0")).toBe(true);
    // Live/local ids (uid() UUIDs) and malformed h- ids are not.
    expect(isPersistedDmMessageId("9b1deb4d-3b7d-4bad-9bdd-2b0d7b3dcb6d")).toBe(false);
    expect(isPersistedDmMessageId("h-abc")).toBe(false);
    expect(isPersistedDmMessageId("h-")).toBe(false);
    expect(isPersistedDmMessageId("bmsg_1_2_3")).toBe(false);
  });

  it("group: only bmsg_ server ids are persisted", () => {
    expect(isPersistedGroupMessageId("bmsg_1700000000_42_7")).toBe(true);
    // Local rows: uid() UUIDs and sys- entries are not server ids.
    expect(isPersistedGroupMessageId("9b1deb4d-3b7d-4bad-9bdd-2b0d7b3dcb6d")).toBe(false);
    expect(isPersistedGroupMessageId("sys-1700000000")).toBe(false);
    expect(isPersistedGroupMessageId("h-123")).toBe(false);
  });
});
