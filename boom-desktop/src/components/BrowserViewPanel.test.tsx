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
  listeners = new Map<string, Set<(ev: MessageEvent) => void>>();
  onerror: (() => void) | null = null;
  constructor(_url: string) {
    FakeEventSource.latest = this;
  }
  addEventListener(type: string, fn: (ev: MessageEvent) => void) {
    if (!this.listeners.has(type)) this.listeners.set(type, new Set());
    this.listeners.get(type)!.add(fn);
  }
  removeEventListener(type: string, fn: (ev: MessageEvent) => void) {
    this.listeners.get(type)?.delete(fn);
  }
  close() {}
  emitFrame() {
    const ev = {
      data: JSON.stringify({ jpeg_base64: "AAAA", width: 1280, height: 800 }),
    } as MessageEvent;
    for (const fn of this.listeners.get("frame") ?? []) fn(ev);
  }
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  apiMocks.postBrowserViewInput.mockClear();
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

async function mountWithFrame() {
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
