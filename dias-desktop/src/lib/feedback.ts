/**
 * Per-message feedback (like / dislike) — module store + React hook.
 *
 * Backend contract (braining/dias-core, routes/message_feedback.rs):
 *   GET  /api/messages/{id}/feedback → {ok, feedback:{value: "like"|"dislike"|null}}
 *   POST /api/messages/{id}/feedback   {value} → replaces the verdict.
 * There is NO clear/delete value: clicking the active verdict again is
 * a no-op here (we never fake a cleared state that a reload would
 * resurrect). Restore is per-id GET — the messages list responses do
 * not embed feedback.
 *
 * A long history mounts many rows at once, so loads are deduped
 * (one in-flight GET per id) and concurrency-limited. Verdict writes
 * are optimistic: the state flips immediately, and a failed POST
 * reverts to the previous value and raises a transient `saveError`
 * flag (cleared after ~3s) for the row to render next to its actions.
 */
import { useEffect, useState } from "react";
import {
  getMessageFeedback,
  postMessageFeedback,
  type MessageFeedbackValue,
} from "./api";

export type FeedbackValue = MessageFeedbackValue;

interface FeedbackEntry {
  value: FeedbackValue | null;
  /** A GET (or a successful/optimistic POST) has settled the value. */
  loaded: boolean;
  /** The last GET for this id failed. */
  loadError: boolean;
  /** The last POST failed (and the value was reverted). Transient. */
  saveError: boolean;
  /** Bumped by every optimistic write; a GET that started earlier must not overwrite it. */
  writeSeq: number;
}

const cache = new Map<string, FeedbackEntry>();
const inflight = new Map<string, Promise<void>>();
const listeners = new Map<string, Set<() => void>>();
const saveErrorTimers = new Map<string, ReturnType<typeof setTimeout>>();

/** Max simultaneous feedback GETs — a long history mounts many rows. */
export const MAX_CONCURRENT_FEEDBACK_LOADS = 4;
let activeLoads = 0;
const loadWaiters: Array<() => void> = [];

function entryFor(id: string): FeedbackEntry {
  let e = cache.get(id);
  if (!e) {
    e = { value: null, loaded: false, loadError: false, saveError: false, writeSeq: 0 };
    cache.set(id, e);
  }
  return e;
}

function notify(id: string): void {
  listeners.get(id)?.forEach((fn) => fn());
}

function subscribe(id: string, fn: () => void): () => void {
  let set = listeners.get(id);
  if (!set) {
    set = new Set();
    listeners.set(id, set);
  }
  set.add(fn);
  return () => {
    set.delete(fn);
    if (set.size === 0) listeners.delete(id);
  };
}

async function withLoadSlot<T>(fn: () => Promise<T>): Promise<T> {
  if (activeLoads >= MAX_CONCURRENT_FEEDBACK_LOADS) {
    await new Promise<void>((resolve) => loadWaiters.push(resolve));
  }
  activeLoads += 1;
  try {
    return await fn();
  } finally {
    activeLoads -= 1;
    const next = loadWaiters.shift();
    if (next) next();
  }
}

/** The cached entry for `id` (no fetch). Exposed for tests/diagnostics. */
export function getFeedbackEntry(id: string): Readonly<FeedbackEntry> | undefined {
  return cache.get(id);
}

/**
 * Load the stored verdict for `id` once. Concurrent and repeat calls
 * share the single in-flight GET; a loaded id never refetches. A failed
 * GET flags `loadError` and leaves the id unloaded, so a later call
 * (e.g. a remount) may retry.
 */
export function ensureLoaded(id: string): Promise<void> {
  const entry = entryFor(id);
  if (entry.loaded) return Promise.resolve();
  const existing = inflight.get(id);
  if (existing) return existing;
  const seqAtStart = entry.writeSeq;
  const p = withLoadSlot(async () => {
    try {
      const value = await getMessageFeedback(id);
      const cur = entryFor(id);
      // An optimistic write that landed while this GET was in flight
      // wins over the (older) fetched value.
      if (cur.writeSeq === seqAtStart) cur.value = value;
      cur.loaded = true;
      cur.loadError = false;
    } catch {
      entryFor(id).loadError = true;
    } finally {
      inflight.delete(id);
      notify(id);
    }
  });
  inflight.set(id, p);
  return p;
}

/**
 * Set the verdict for `id`, optimistically. Same value as the current
 * one is a NO-OP (no POST — the backend cannot clear a verdict, so a
 * toggle-off would be a lie that reload resurrects). On POST failure
 * the previous value is restored, `saveError` is raised for ~3s, and
 * the promise resolves false.
 */
export async function setFeedback(id: string, value: FeedbackValue): Promise<boolean> {
  const entry = entryFor(id);
  if (entry.value === value) return true;
  const prev = entry.value;
  const prevLoaded = entry.loaded;
  entry.value = value;
  entry.loaded = true;
  entry.saveError = false;
  entry.writeSeq += 1;
  notify(id);
  try {
    await postMessageFeedback(id, value);
    return true;
  } catch {
    const cur = entryFor(id);
    cur.value = prev;
    cur.loaded = prevLoaded;
    cur.saveError = true;
    notify(id);
    const old = saveErrorTimers.get(id);
    if (old) clearTimeout(old);
    const timer = setTimeout(() => {
      saveErrorTimers.delete(id);
      const e = cache.get(id);
      if (e && e.saveError) {
        e.saveError = false;
        notify(id);
      }
    }, 3000);
    // In node (tests) don't let the transient timer hold the process open.
    if (typeof timer === "object" && timer !== null && "unref" in timer) {
      (timer as { unref: () => void }).unref();
    }
    saveErrorTimers.set(id, timer);
    return false;
  }
}

export interface MessageFeedbackState {
  value: FeedbackValue | null;
  /** Bound writer for this hook's message id (no-op when the id is null). */
  setFeedback: (value: FeedbackValue) => Promise<boolean>;
  /** The restore GET for this id failed. */
  loadError: boolean;
  /** The last write failed and was reverted; true for ~3s. */
  saveError: boolean;
}

/**
 * React binding for one message row. Triggers the deduped, capped
 * restore GET on mount and re-renders when the verdict changes.
 */
export function useMessageFeedback(messageId: string | null): MessageFeedbackState {
  const [, setTick] = useState(0);
  useEffect(() => {
    if (!messageId) return;
    const unsubscribe = subscribe(messageId, () => setTick((n) => n + 1));
    void ensureLoaded(messageId);
    return unsubscribe;
  }, [messageId]);
  const entry = messageId ? cache.get(messageId) : undefined;
  return {
    value: entry?.value ?? null,
    setFeedback: (value: FeedbackValue) =>
      messageId ? setFeedback(messageId, value) : Promise.resolve(false),
    loadError: entry?.loadError ?? false,
    saveError: entry?.saveError ?? false,
  };
}

/**
 * DM (ChatView) persisted-id predicate: history rows are mapped to
 * `h-<numeric row id>` (see ChatView's getSessionMessages mapping);
 * every live/local message carries a `uid()` (UUID) instead and has no
 * server identity yet, so it must not offer feedback.
 */
export function isPersistedDmMessageId(id: string): boolean {
  return /^h-\d+$/.test(id);
}

/**
 * Group persisted-id predicate: server group messages are stored with
 * `bmsg_<epoch>_<pid>_<counter>` ids (storage/bot_groups.rs,
 * server/defaults.rs) and adopted into live rows by adoptServerIds;
 * local rows that have not been adopted yet carry `uid()` UUIDs (or
 * `sys-…` for local system entries).
 */
export function isPersistedGroupMessageId(id: string): boolean {
  return id.startsWith("bmsg_");
}

/** Test-only: drop all cached state, in-flight loads and timers. */
export function __resetFeedbackStoreForTests(): void {
  cache.clear();
  inflight.clear();
  listeners.clear();
  for (const timer of saveErrorTimers.values()) clearTimeout(timer);
  saveErrorTimers.clear();
  loadWaiters.length = 0;
  activeLoads = 0;
}
