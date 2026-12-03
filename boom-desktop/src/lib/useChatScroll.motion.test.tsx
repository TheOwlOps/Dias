/** @vitest-environment jsdom */
/**
 * Risk test (a) for the motion-engine scroll-follow (P2):
 * the interpolated follow must
 *  - glide scrollTop toward the bottom instead of jumping per chunk,
 *  - yield INSTANTLY to a user gesture (wheel) — never yank a
 *    reader who scrolled up back down,
 *  - never move the viewport while a text selection is active
 *    inside the list (select/copy must not fight the stream),
 *  - fall back to the old instant jump under the kill-switch.
 *
 * jsdom has no layout: geometry is stubbed per element, and the
 * engine runs on the real rAF clock (spring tau is 55ms, so the
 * glide settles well inside the wait windows).
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import {
  afterEach,
  beforeEach,
  describe,
  expect,
  it,
  vi,
  type MutableRefObject,
} from "vitest";
import { useRef } from "react";
import { useChatScroll, type UseChatScroll } from "./useChatScroll";
import { resetMotionOverride, setMotionDisabled } from "./motion/settings";

const HEIGHT = 3000;
const CLIENT = 500;

let container: HTMLDivElement;
let root: Root;
let api: MutableRefObject<UseChatScroll | null>;
let listEl: HTMLDivElement;

function Harness() {
  const scrollRef = useRef<HTMLDivElement>(null);
  const sentinelRef = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  const s = useChatScroll({
    scrollRef,
    sentinelRef,
    contentRef,
    conversationKey: "conv-1",
    reducedMotion: false,
  });
  api.current = s;
  return (
    <div ref={scrollRef} onScroll={s.onScroll} data-testid="list">
      <div ref={contentRef}>streamed answer text</div>
      <div ref={sentinelRef} />
    </div>
  );
}

beforeEach(() => {
  api = { current: null };
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  act(() => root.render(<Harness />));
  listEl = container.querySelector<HTMLElement>("[data-testid=list]") as HTMLDivElement;
  Object.defineProperty(listEl, "scrollHeight", {
    configurable: true,
    get: () => HEIGHT,
  });
  Object.defineProperty(listEl, "clientHeight", {
    configurable: true,
    get: () => CLIENT,
  });
  listEl.scrollTop = 0;
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  window.getSelection()?.removeAllRanges();
  resetMotionOverride();
  window.localStorage.clear();
});

describe("useChatScroll motion follow", () => {
  it("glides to the bottom instead of jumping", async () => {
    act(() => api.current!.followIfPinned());
    // Not instant: synchronously after the call nothing has moved
    // (the old code set scrollTop = scrollHeight in the same frame).
    expect(listEl.scrollTop).toBe(0);
    await vi.waitFor(() => expect(listEl.scrollTop).toBeGreaterThan(50), {
      timeout: 2000,
    });
    await vi.waitFor(() => expect(listEl.scrollTop).toBe(HEIGHT), {
      timeout: 3000,
    });
  });

  it("a wheel gesture cancels the follow and the reader stays put", async () => {
    act(() => api.current!.followIfPinned());
    await vi.waitFor(() => expect(listEl.scrollTop).toBeGreaterThan(100), {
      timeout: 2000,
    });
    // The reader grabs the wheel and scrolls up to re-read history.
    act(() => {
      listEl.dispatchEvent(new Event("wheel"));
      listEl.scrollTop = 400;
      listEl.dispatchEvent(new Event("scroll", { bubbles: true }));
    });
    expect(api.current!.pinned).toBe(false);
    // The spring must not resume and drag the viewport back down.
    await new Promise((r) => setTimeout(r, 600));
    expect(listEl.scrollTop).toBe(400);
  });

  it("never moves the viewport under an active text selection", async () => {
    const textNode = listEl.querySelector("div")!.firstChild!;
    const range = document.createRange();
    range.selectNodeContents(textNode.parentNode as Node);
    const sel = window.getSelection()!;
    sel.removeAllRanges();
    sel.addRange(range);
    expect(sel.isCollapsed).toBe(false);
    act(() => api.current!.followIfPinned());
    await new Promise((r) => setTimeout(r, 400));
    expect(listEl.scrollTop).toBe(0);
  });

  it("kill-switch restores the old instant jump", () => {
    setMotionDisabled(true);
    act(() => api.current!.followIfPinned());
    expect(listEl.scrollTop).toBe(HEIGHT);
  });
});
