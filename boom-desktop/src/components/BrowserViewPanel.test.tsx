/** @vitest-environment jsdom */
/**
 * Interactive tests for BrowserViewPanel zoom (WS-B), mounted in jsdom
 * with the browser-view API mocked and a fake EventSource feeding one
 * frame. The end-to-end assertion that matters: after zooming in, a
 * click whose visual position shows frame pixel (640, 400) is forwarded
 * to the bot's page as exactly (640, 400) — zoom/pan must never shift
 * take-control coordinates. Rendered without a LanguageProvider, so
 * labels are the i18n keys themselves.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const apiMocks = vi.hoisted(() => ({
  postBrowserViewInput: vi.fn(async (_input: unknown) => ({})),
}));
vi.mock("../lib/api", () => ({
  browserViewUrl: (botId: string) => `http://test/browser/view?bot_id=${botId}`,
  getApiToken: async () => "test-token",
  getBrowserStatus: async () => ({
    bots: [
      {
        bot_id: "bot-1",
        tier: "hot",
        has_page: true,
        last_url: "https://example.com",
        control_held: false,
      },
    ],
  }),
  postBrowserViewInput: apiMocks.postBrowserViewInput,
}));

import { BrowserViewPanel } from "./BrowserViewPanel";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

/* Fake EventSource: captures the panel's frame listener. */
class FakeEventSource {
  static latest: FakeEventSource | null = null;
  static instances: FakeEventSource[] = [];
  listeners = new Map<string, Set<(ev: MessageEvent) => void>>();
  onerror: (() => void) | null = null;
  closed = false;
  constructor(_url: string) {
    FakeEventSource.latest = this;
    FakeEventSource.instances.push(this);
  }
  addEventListener(type: string, fn: (ev: MessageEvent) => void) {
    if (!this.listeners.has(type)) this.listeners.set(type, new Set());
    this.listeners.get(type)!.add(fn);
  }
  removeEventListener(type: string, fn: (ev: MessageEvent) => void) {
    this.listeners.get(type)?.delete(fn);
  }
  close() {
    this.closed = true;
  }
  emitFrame() {
    const ev = {
      data: JSON.stringify({ jpeg_base64: "AAAA", width: 1280, height: 800 }),
    } as MessageEvent;
    for (const fn of this.listeners.get("frame") ?? []) fn(ev);
  }
  /** Deliver an `error` event the way a real browser does: the
   *  SAME event object goes to every 'error' listener AND to the
   *  onerror property handler — for server-sent error events and
   *  connection-level failures alike. (The previous fake invoked
   *  only onerror for connection errors, which hid the panel's
   *  dual-handler conflation — review finding N1.) */
  dispatchError(ev: unknown) {
    for (const fn of this.listeners.get("error") ?? []) {
      fn(ev as MessageEvent);
    }
    this.onerror?.();
  }
  /** A server-sent SSE `event: error` (the view_start failure
   *  signal): a MessageEvent carrying data. */
  emitStreamError(message: string) {
    this.dispatchError({
      data: JSON.stringify({ error: message }),
    });
  }
  /** A connection-level failure (transport dropped; no server
   *  verdict): a plain Event with NO data property. */
  emitConnectionError() {
    this.dispatchError({});
  }
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  apiMocks.postBrowserViewInput.mockClear();
  FakeEventSource.latest = null;
  FakeEventSource.instances = [];
  vi.stubGlobal("EventSource", FakeEventSource);
  window.matchMedia = vi.fn(() => ({
    matches: false,
    media: "(prefers-reduced-motion: reduce)",
    onchange: null,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
    addListener: vi.fn(),
    removeListener: vi.fn(),
    dispatchEvent: () => false,
  })) as unknown as typeof window.matchMedia;
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
  vi.unstubAllGlobals();
});

async function mountPanel() {
  await act(async () => {
    root.render(
      <BrowserViewPanel
        botId="bot-1"
        botName="Zoom Bot"
        mode="takeover"
        onModeChange={() => {}}
        onClose={() => {}}
      />,
    );
  });
}

async function mountWithFrame() {
  await mountPanel();
  await act(async () => {
    FakeEventSource.latest!.emitFrame();
  });
}

function buttonByLabel(label: string): HTMLButtonElement {
  const el = container.querySelector(`button[aria-label="${label}"]`);
  expect(el, `button ${label}`).not.toBeNull();
  return el as HTMLButtonElement;
}

function buttonByText(text: string): HTMLButtonElement {
  const el = [...container.querySelectorAll("button")].find(
    (b) => b.textContent === text,
  );
  expect(el, `button "${text}"`).toBeDefined();
  return el as HTMLButtonElement;
}

describe("BrowserViewPanel zoom", () => {
  it("shows the zoom toolbar at Fit/100% once a frame arrives", async () => {
    await mountWithFrame();
    expect(buttonByText("browserView.zoomFit")).toBeDefined();
    expect(buttonByLabel("browserView.zoomIn")).toBeDefined();
    expect(buttonByLabel("browserView.zoomOut")).toBeDefined();
    expect(buttonByText("100%")).toBeDefined();
  });

  it("steppers change the displayed level and Fit resets it", async () => {
    await mountWithFrame();
    await act(async () => {
      buttonByLabel("browserView.zoomIn").click();
    });
    expect(buttonByText("125%")).toBeDefined();
    await act(async () => {
      buttonByLabel("browserView.zoomIn").click();
    });
    await act(async () => {
      buttonByLabel("browserView.zoomOut").click();
    });
    expect(buttonByText("125%")).toBeDefined();
    await act(async () => {
      buttonByText("browserView.zoomFit").click();
    });
    expect(buttonByText("100%")).toBeDefined();
  });

  it("forwards clicks at the correct frame coordinates while zoomed + panned", async () => {
    await mountWithFrame();
    // Drive: take control first.
    await act(async () => {
      buttonByText("browserView.takeControl").click();
    });
    expect(apiMocks.postBrowserViewInput).toHaveBeenCalledWith({
      bot_id: "bot-1",
      type: "take",
    });
    apiMocks.postBrowserViewInput.mockClear();

    // Zoom to 200%, then simulate the panned visual box the browser
    // would report: at 200% the 1280×800 frame displays at 800×500
    // (fit was 400×250 in a 400×300 viewport) and pan has scrolled it
    // so its top-left sits at (-190, -130).
    for (let i = 0; i < 4; i++) {
      // One click per act: a real user's clicks render in between, and
      // each stepper step reads the level the previous one set.
      await act(async () => {
        buttonByLabel("browserView.zoomIn").click();
      });
    }
    expect(buttonByText("200%")).toBeDefined();

    const img = container.querySelector("img")!;
    const rect = {
      left: -190,
      top: -130,
      width: 800,
      height: 500,
      right: 610,
      bottom: 370,
      x: -190,
      y: -130,
      toJSON: () => ({}),
    } as DOMRect;
    img.getBoundingClientRect = () => rect;

    // The visual point (210, 120) shows frame pixel (640, 400):
    // (210 - -190) / 800 * 1280 = 640; (120 - -130) / 500 * 800 = 400.
    await act(async () => {
      img.dispatchEvent(
        new MouseEvent("mousedown", {
          bubbles: true,
          clientX: 210,
          clientY: 120,
          button: 0,
        }),
      );
    });
    expect(apiMocks.postBrowserViewInput).toHaveBeenCalledWith({
      bot_id: "bot-1",
      type: "input",
      kind: "mouse",
      action: "down",
      x: 640,
      y: 400,
      button: "left",
    });
  });
});

describe("BrowserViewPanel stream failure (view_start error)", () => {
  it("closes the EventSource on a server error event with no frame yet — no reconnect loop, error shown", async () => {
    await mountPanel();
    const es = FakeEventSource.latest!;
    await act(async () => {
      es.emitStreamError("view_start failed: sidecar exploded");
    });
    // Bounded: the panel closed its one EventSource instead of
    // letting it auto-reconnect forever, and created no new one.
    expect(es.closed).toBe(true);
    expect(FakeEventSource.instances).toHaveLength(1);
    expect(container.textContent).toContain("browserView.connectError");
  });

  it("keeps the EventSource open on a bare connection error with no frame yet — native retry is the recovery path", async () => {
    await mountPanel();
    const es = FakeEventSource.latest!;
    await act(async () => {
      es.emitConnectionError();
    });
    // A bare error carries no server verdict: the panel must NOT
    // close (the EventSource retries natively), must NOT create a
    // replacement source itself (no manual retry loop), and stays
    // in the connecting presentation.
    expect(es.closed).toBe(false);
    expect(FakeEventSource.instances).toHaveLength(1);
    expect(container.textContent).toContain("browserView.waiting");
    expect(container.textContent).not.toContain("browserView.connectError");
  });

  it("a bare error does not settle the view: the retried stream's server error still closes it", async () => {
    await mountPanel();
    const es = FakeEventSource.latest!;
    await act(async () => {
      es.emitConnectionError();
    });
    expect(es.closed).toBe(false);
    // The native retry reconnects; if view_start genuinely failed,
    // the server answers with its data-bearing error event — THAT
    // is what closes the stream (this invariant is why leaving
    // bare errors to the native retry cannot spin forever).
    await act(async () => {
      es.emitStreamError("view_start failed: sidecar exploded");
    });
    expect(es.closed).toBe(true);
    expect(FakeEventSource.instances).toHaveLength(1);
    expect(container.textContent).toContain("browserView.connectError");
  });

  it("marks an existing frame stale on a bare connection error WITHOUT closing — and the next frame clears it", async () => {
    await mountWithFrame();
    const es = FakeEventSource.latest!;
    await act(async () => {
      es.emitConnectionError();
    });
    // Transient transport drop: the stream stays open so it can
    // self-recover; the on-screen frame is marked stale meanwhile.
    expect(es.closed).toBe(false);
    const alert = container.querySelector('[role="alert"]');
    expect(alert?.textContent).toContain("browserView.connectError");
    const img = container.querySelector("img")!;
    expect(img.style.opacity).toBe("0.55");
    // Transport recovers (native retry): the next frame clears the
    // stale mark and the view is live again.
    await act(async () => {
      es.emitFrame();
    });
    expect(es.closed).toBe(false);
    expect(container.querySelector('[role="alert"]')).toBeNull();
    expect(container.querySelector("img")!.style.opacity).toBe("");
  });

  it("marks an existing frame stale (not live) when the stream dies", async () => {
    await mountWithFrame();
    const es = FakeEventSource.latest!;
    await act(async () => {
      es.emitStreamError("view_start failed");
    });
    expect(es.closed).toBe(true);
    // The frame stays visible but is visibly marked as stale: an
    // alert banner appears and the image is dimmed/desaturated.
    const alert = container.querySelector('[role="alert"]');
    expect(alert?.textContent).toContain("browserView.connectError");
    const img = container.querySelector("img")!;
    expect(img.style.opacity).toBe("0.55");
  });
});
