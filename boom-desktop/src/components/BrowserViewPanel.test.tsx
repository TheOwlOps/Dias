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
  status: {
    bots: [
      {
        bot_id: "bot-1",
        tier: "hot",
        has_page: true,
        last_url: "https://example.com",
        control_held: false,
      },
    ],
  } as { bots: Array<Record<string, unknown>> },
}));
vi.mock("../lib/api", () => ({
  browserViewUrl: (botId: string) => `http://test/browser/view?bot_id=${botId}`,
  getApiToken: async () => "test-token",
  getBrowserStatus: async () => apiMocks.status,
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
  apiMocks.status = {
    bots: [
      {
        bot_id: "bot-1",
        tier: "hot",
        has_page: true,
        last_url: "https://example.com",
        control_held: false,
      },
    ],
  };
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

});

describe("BrowserViewPanel hand-back window (Wave 6 Item 3)", () => {
  const HELP_REASON = "Sign in to Example, then hand back";

  function setHelpStatus() {
    apiMocks.status = {
      bots: [
        {
          bot_id: "bot-1",
          tier: "hot",
          has_page: true,
          last_url: "https://example.com/login",
          control_held: false,
          help: { reason: HELP_REASON, since_ms: 123 },
        },
      ],
    };
  }

  async function mountAndTake() {
    await mountWithFrame();
    await act(async () => {
      buttonByText("browserView.takeControl").click();
    });
    expect(apiMocks.postBrowserViewInput).toHaveBeenCalledWith({
      bot_id: "bot-1",
      type: "take",
    });
    apiMocks.postBrowserViewInput.mockClear();
  }

  it("help pending but NOT held: no hand-back window — the banner offers Take control", async () => {
    setHelpStatus();
    await mountWithFrame();
    expect(container.querySelector("[data-handback-window]")).toBeNull();
    expect(container.textContent).toContain(HELP_REASON);
    expect(buttonByText("browserView.takeControl")).toBeDefined();
  });

  it("help && held && takeover: the footer is the hand-back window — task title + EXACTLY two buttons", async () => {
    setHelpStatus();
    await mountAndTake();
    const win = container.querySelector("[data-handback-window]");
    expect(win, "hand-back window").not.toBeNull();
    // Title = the bot's help reason, verbatim.
    expect(win!.textContent).toContain(HELP_REASON);
    // Exactly two buttons inside the window, with the settled labels.
    const buttons = [...win!.querySelectorAll("button")];
    expect(buttons.map((b) => b.textContent)).toEqual([
      "browserView.handBackSkip",
      "browserView.handBackDone",
    ]);
    // The standard held footer is gone while the window is up.
    expect(container.textContent).not.toContain("browserView.release");
    expect(container.textContent).not.toContain("browserView.heldByYou");
  });

  it("«Skip this step» releases with help_outcome=skipped, then the standard footer returns", async () => {
    setHelpStatus();
    await mountAndTake();
    await act(async () => {
      buttonByText("browserView.handBackSkip").click();
    });
    expect(apiMocks.postBrowserViewInput).toHaveBeenCalledWith({
      bot_id: "bot-1",
      type: "release",
      help_outcome: "skipped",
    });
    // Not held anymore: the window closes and the not-held footer
    // (Take control) is back.
    expect(container.querySelector("[data-handback-window]")).toBeNull();
    expect(buttonByText("browserView.takeControl")).toBeDefined();
  });

  it("«I'm done, continue» releases with help_outcome=done — a different signal from Skip", async () => {
    setHelpStatus();
    await mountAndTake();
    await act(async () => {
      buttonByText("browserView.handBackDone").click();
    });
    expect(apiMocks.postBrowserViewInput).toHaveBeenCalledWith({
      bot_id: "bot-1",
      type: "release",
      help_outcome: "done",
    });
    expect(apiMocks.postBrowserViewInput).not.toHaveBeenCalledWith(
      expect.objectContaining({ help_outcome: "skipped" }),
    );
  });

  it("no help pending: taking control shows the standard You're-driving + Release footer, and plain Release sends NO outcome", async () => {
    await mountAndTake();
    expect(container.querySelector("[data-handback-window]")).toBeNull();
    expect(container.textContent).toContain("browserView.heldByYou");
    await act(async () => {
      buttonByText("browserView.release").click();
    });
    expect(apiMocks.postBrowserViewInput).toHaveBeenCalledWith({
      bot_id: "bot-1",
      type: "release",
    });
    expect(apiMocks.postBrowserViewInput).not.toHaveBeenCalledWith(
      expect.objectContaining({ help_outcome: expect.anything() }),
    );
  });
});

describe("BrowserViewPanel header URL (Wave 6 Items 2 + 4)", () => {
  it("shows the readable URL (host + decoded path, no query) and the Ready word for a hot bot", async () => {
    apiMocks.status = {
      bots: [
        {
          bot_id: "bot-1",
          tier: "hot",
          has_page: true,
          last_url:
            "https://shop.example.com/some%20deep/item%2F42?session=SECRETQUERY#frag",
          control_held: false,
        },
      ],
    };
    await mountWithFrame();
    expect(container.textContent).toContain("shop.example.com/some deep/item/42");
    expect(container.textContent).not.toContain("SECRETQUERY");
    expect(container.textContent).not.toContain("%20");
    // The full raw URL survives only in the title tooltip.
    const titled = [...container.querySelectorAll("[title]")].find((el) =>
      (el.getAttribute("title") ?? "").includes("SECRETQUERY"),
    );
    expect(titled).toBeDefined();
  });

  it("the copy button copies the FULL raw URL and flips to the copied confirmation", async () => {
    const writeText = vi.fn(async (_text: string) => {});
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });
    const raw = "https://example.com/a%20b?token=full-raw-url";
    apiMocks.status = {
      bots: [
        {
          bot_id: "bot-1",
          tier: "hot",
          has_page: true,
          last_url: raw,
          control_held: false,
        },
      ],
    };
    await mountWithFrame();
    await act(async () => {
      buttonByLabel("chat.copy").click();
    });
    expect(writeText).toHaveBeenCalledWith(raw);
    expect(buttonByLabel("chat.copied")).toBeDefined();
  });

  it("a cold bot's panel never reads Ready: the tier word is the cold one, and pre-frame it is Waking up…", async () => {
    apiMocks.status = {
      bots: [
        {
          bot_id: "bot-1",
          tier: "cold",
          has_page: false,
          last_url: "https://example.com/old",
          control_held: false,
        },
      ],
    };
    await mountPanel();
    // First observed tier is cold and no frame yet: the panel is
    // in the view_start wake window — "Waking up…", never "Ready".
    expect(container.textContent).toContain("browserView.waking");
    expect(container.textContent).not.toContain("browserView.tierHot");
    // Once a frame lands, the waking word is gone and the live
    // tier word takes over (the status mock still says cold, so
    // the word shown is the cold one — still never Ready).
    await act(async () => {
      FakeEventSource.latest!.emitFrame();
    });
    expect(container.textContent).not.toContain("browserView.waking");
    expect(container.textContent).toContain("browserView.tierCold");
    expect(container.textContent).not.toContain("browserView.tierHot");
  });
});

describe("BrowserViewPanel stream failure (view_start error)", () => {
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
