/**
 * The pinned/detached scroll machine shared by ChatView and
 * GroupChatView (Phase 2 — P2.1). Pure decisions live in
 * lib/scrollMachine.ts; this hook owns the DOM machinery:
 *
 * - PINNED detection: a 1px bottom sentinel observed with
 *   `IntersectionObserver` (`rootMargin: 0px 0px 120px 0px`) plus the
 *   distance formula as fallback on every scroll event. Pinned is
 *   derived from geometry, so a programmatic scroll never *forces*
 *   the state — it moves the viewport and the state follows.
 * - While PINNED, a ResizeObserver on the content wrapper follows
 *   every growth — appends AND block-reveal resizes of the last
 *   bubble — to the bottom with `behavior: 'auto'` in the same frame.
 *   Smooth scrolling during a stream is banned (it queues and lags).
 *   Views without a single content wrapper (group list) instead call
 *   `followIfPinned()` from their own change effects.
 * - While DETACHED the viewport is never moved by the app; arrivals
 *   are counted by message id (see `notifyAppended`) for the
 *   jump-to-latest badge, and `firstUnreadId` marks where the unread
 *   region starts (the group view renders its hairline there).
 * - Sending and jump-to-latest are the two sanctioned transitions
 *   back to pinned: a smooth 200–300ms scroll (instant under reduced
 *   motion) that also clears the unread state.
 */
import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type RefObject,
} from "react";
import {
  addedIds,
  distanceFromBottom,
  isPinnedDistance,
  PIN_THRESHOLD_PX,
} from "./scrollMachine";

export interface UseChatScroll {
  pinned: boolean;
  unreadCount: number;
  /** Id of the first message that arrived while detached. */
  firstUnreadId: string | null;
  /** Scroll-event handler for the list element (distance fallback). */
  onScroll: () => void;
  /** Call with the conversation's current message ids on every
   * change; the first call after a conversation switch only sets the
   * baseline (history loads are not "new messages"). */
  notifyAppended: (ids: readonly string[]) => void;
  /** Follows to the bottom instantly when pinned (for views whose
   * content growth the ResizeObserver cannot see as one wrapper). */
  followIfPinned: () => void;
  /** Jump button: smooth-scroll to the latest and re-pin. */
  jumpToLatest: () => void;
  /** Sending a message: force-pin (same motion as jump). */
  forcePinOnSend: () => void;
  /** Directly set the machine state — used by the view's
   * restore-by-identity step (P2.12) right after it repositions the
   * viewport to a saved non-bottom anchor. */
  setPinned: (v: boolean) => void;
}

export function useChatScroll(opts: {
  scrollRef: RefObject<HTMLDivElement | null>;
  sentinelRef: RefObject<HTMLDivElement | null>;
  /** Content wrapper whose resizes should be followed while pinned.
   * Omit when the view follows via `followIfPinned` effects instead. */
  contentRef?: RefObject<HTMLDivElement | null>;
  conversationKey: string;
  reducedMotion: boolean;
}): UseChatScroll {
  const { scrollRef, sentinelRef, contentRef, conversationKey } = opts;
  const reducedRef = useRef(opts.reducedMotion);
  reducedRef.current = opts.reducedMotion;

  const [pinned, setPinnedState] = useState(true);
  const [unreadCount, setUnreadCount] = useState(0);
  const [firstUnreadId, setFirstUnreadId] = useState<string | null>(null);
  const pinnedRef = useRef(true);
  const lastIdsRef = useRef<string[] | null>(null);
  /** While a sanctioned animated scroll (jump/send) is in flight,
   * intermediate positions must not flip the machine to detached. */
  const suppressDetachUntilRef = useRef(0);

  const setPinned = useCallback((v: boolean) => {
    pinnedRef.current = v;
    setPinnedState(v);
    if (v) {
      setUnreadCount(0);
      setFirstUnreadId(null);
    }
  }, []);

  // Conversation switch: fresh baseline, start pinned at the bottom —
  // the view's restore step (P2.12) may immediately reposition.
  useEffect(() => {
    lastIdsRef.current = null;
    pinnedRef.current = true;
    setPinnedState(true);
    setUnreadCount(0);
    setFirstUnreadId(null);
  }, [conversationKey]);

  // Sentinel intersection = the primary pinned signal.
  useEffect(() => {
    const root = scrollRef.current;
    const sentinel = sentinelRef.current;
    if (!root || !sentinel || typeof IntersectionObserver === "undefined") {
      return;
    }
    const io = new IntersectionObserver(
      (entries) => {
        for (const e of entries) {
          if (e.isIntersecting) {
            setPinned(true);
          } else if (
            distanceFromBottom(root) > PIN_THRESHOLD_PX &&
            Date.now() > suppressDetachUntilRef.current
          ) {
            setPinned(false);
          }
        }
      },
      { root, rootMargin: `0px 0px ${PIN_THRESHOLD_PX}px 0px`, threshold: 0 },
    );
    io.observe(sentinel);
    return () => io.disconnect();
    // Re-bind when the conversation changes (refs are stable, but the
    // list element can be remounted by the view switch).
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [conversationKey, setPinned]);

  // Follow content growth while pinned — same frame, never smooth.
  useEffect(() => {
    const content = contentRef?.current;
    const el = scrollRef.current;
    if (!content || !el || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => {
      if (pinnedRef.current) el.scrollTop = el.scrollHeight;
    });
    ro.observe(content);
    return () => ro.disconnect();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [conversationKey]);

  const onScroll = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    const d = distanceFromBottom(el);
    if (isPinnedDistance(d)) {
      setPinned(true);
    } else if (Date.now() > suppressDetachUntilRef.current) {
      setPinned(false);
    }
  }, [scrollRef, setPinned]);

  const notifyAppended = useCallback((ids: readonly string[]) => {
    const prev = lastIdsRef.current;
    lastIdsRef.current = [...ids];
    if (prev === null) return; // baseline: history load, not arrivals
    const added = addedIds(prev, ids);
    if (added.length === 0) return;
    if (!pinnedRef.current) {
      setUnreadCount((c) => c + added.length);
      setFirstUnreadId((f) => f ?? added[0]);
    }
  }, []);

  const followIfPinned = useCallback(() => {
    const el = scrollRef.current;
    if (el && pinnedRef.current) el.scrollTop = el.scrollHeight;
  }, [scrollRef]);

  const scrollToBottomPinned = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    suppressDetachUntilRef.current = Date.now() + 600;
    el.scrollTo({
      top: el.scrollHeight,
      behavior: reducedRef.current ? "auto" : "smooth",
    });
    setPinned(true);
  }, [scrollRef, setPinned]);

  return {
    pinned,
    unreadCount,
    firstUnreadId,
    onScroll,
    notifyAppended,
    followIfPinned,
    jumpToLatest: scrollToBottomPinned,
    forcePinOnSend: scrollToBottomPinned,
    setPinned,
  };
}
