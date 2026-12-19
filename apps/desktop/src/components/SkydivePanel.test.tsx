/** @vitest-environment jsdom */
/** Skydive panel: live preview, instruction goes to the chosen bot
 *  with the Skydive brief, Stop engages the kill-switch. */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { LanguageProvider } from "../lib/language";
import type { Bot } from "../lib/types";

const postChat = vi.fn(async () => ({
  reply: "**Đang mở ứng dụng…**\n\n![pixel](https://example.org/pixel)",
  session_id: "sess_1",
  strategy: "auto",
  errors: [],
}));
const setDesktopKillSwitch = vi.fn(async () => ({ paused: true }));
const cancelTurn = vi.fn(async () => true);

vi.mock("../lib/speech", () => ({ fetchSpeechStatus: async () => ({ stt: null }) }));

vi.mock("../lib/api", () => ({
  postChat: (...args: unknown[]) => postChat(...(args as [])),
  setDesktopKillSwitch: (...args: unknown[]) =>
    setDesktopKillSwitch(...(args as [])),
  cancelTurn: (...args: unknown[]) => cancelTurn(...(args as [])),
  getApiToken: async () => "",
  getDesktopStatus: async () => ({ paused: false }),
  getDesktopElements: async () => [],
  skydiveStart: async () => ({ active: true, teach: false, actions: 0, blocked: 0 }),
  skydiveStop: async () => ({ active: false, teach: false, actions: 0, blocked: 0 }),
  skydiveSetTeach: async () => ({ active: true, teach: true, actions: 0, blocked: 0 }),
  skydiveStatus: async () => ({ active: true, teach: false, actions: 0, blocked: 0 }),
  desktopStreamUrl: () => "http://localhost/api/desktop/stream",
  captureDesktopPreview: async () => ({
    image_base64: "iVBORw0KGgo=",
    mime: "image/png",
    width: 1920,
    height: 1080,
  }),
}));

import { SkydivePanel } from "./SkydivePanel";

/* Fake EventSource feeding one streamed frame. */
class FakeEventSource {
  static last: FakeEventSource | null = null;
  listeners: Record<string, Array<(ev: unknown) => void>> = {};
  onerror: (() => void) | null = null;
  constructor(public url: string) {
    FakeEventSource.last = this;
    queueMicrotask(() => {
      for (const fn of this.listeners["frame"] ?? []) {
        fn({
          data: JSON.stringify({
            seq: 1,
            ts_ms: 1,
            width: 1920,
            height: 1080,
            mime: "image/png",
            image_base64: "iVBORw0KGgo=",
          }),
        });
      }
    });
  }
  addEventListener(type: string, fn: (ev: unknown) => void) {
    (this.listeners[type] ??= []).push(fn);
  }
  close() {}
}
(globalThis as { EventSource?: unknown }).EventSource = FakeEventSource;

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

const bot = {
  id: "bot_1",
  name: "Coder",
  description: "",
  system_prompt: "",
  avatar_emoji: "",
  avatar_variant: "daruma-do",
  allowed_tools: [],
  denied_tools: [],
  channel_bindings: [],
} as unknown as Bot;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  vi.clearAllMocks();
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

describe("SkydivePanel", () => {
  it("keeps Voice in the header and releases a late microphone after mute", async () => {
    let grant!: (stream: MediaStream) => void;
    const stop = vi.fn();
    const getUserMedia = vi.fn(() => new Promise<MediaStream>(resolve => { grant = resolve; }));
    vi.stubGlobal("navigator", { mediaDevices: { getUserMedia } });
    try {
      await act(async () => {
        root.render(<LanguageProvider><SkydivePanel bots={[bot]} onClose={() => {}} /></LanguageProvider>);
      });
      const voice = container.querySelector<HTMLButtonElement>('[role="dialog"] > :first-child button[title][aria-pressed]')!;
      await act(async () => voice.click());
      expect(getUserMedia).toHaveBeenCalledTimes(1);
      await act(async () => voice.click());
      await act(async () => grant({ getTracks: () => [{ stop }] } as unknown as MediaStream));
      expect(stop).toHaveBeenCalledOnce();
      expect(postChat).not.toHaveBeenCalled();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("shows the live screen and sends the instruction with the Skydive brief", async () => {
    await act(async () => {
      root.render(
        <LanguageProvider>
          <SkydivePanel bots={[bot]} onClose={() => {}} />
        </LanguageProvider>,
      );
    });
    expect(container.textContent).toContain("Skydive");
    expect(container.textContent).toContain("LIVE");
    expect(container.querySelector("img")).not.toBeNull();

    const input = container.querySelector("input")!;
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(
        HTMLInputElement.prototype,
        "value",
      )!.set!;
      setter.call(input, "Mở VS Code");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    const send = [...container.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("Gửi") || b.textContent?.includes("Send") || b.textContent?.includes("sendMessage"),
    );
    await act(async () => send!.click());
    expect(postChat).toHaveBeenCalledOnce();
    const req = (postChat.mock.calls[0] as unknown[])[0] as {
      prompt: string;
      bot_id: string;
    };
    expect(req.bot_id).toBe("bot_1");
    expect(req.prompt).toContain("[Skydive session]");
    expect(req.prompt).toContain("Mở VS Code");
    expect(container.textContent).toContain("Đang mở ứng dụng");
    expect(container.querySelector(".gc-md strong")?.textContent).toContain("Đang mở ứng dụng");
    expect(container.querySelector(".gc-md img")).toBeNull();
  });

  it("Stop engages the kill-switch and cancels the turn", async () => {
    await act(async () => {
      root.render(
        <LanguageProvider>
          <SkydivePanel bots={[bot]} onClose={() => {}} />
        </LanguageProvider>,
      );
    });
    let finish!: () => void;
    postChat.mockImplementationOnce(() => new Promise(resolve => {
      finish = () => resolve({ reply: "stale", session_id: "old", strategy: "auto", errors: [] });
    }));
    const input = container.querySelector("input")!;
    const send = async (text: string) => {
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, text);
        input.dispatchEvent(new Event("input", { bubbles: true }));
      });
      await act(async () => {
        input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
      });
    };
    await send("First");
    expect(container.querySelector('[role="status"]')?.textContent).toContain(bot.name);
    const status = (postChat.mock.calls[0] as unknown[])[1] as (s: { turn_id: string }) => void;
    status({ turn_id: "turn_1" });
    await send("Change direction");
    expect(cancelTurn).toHaveBeenCalledWith({ turn_id: "turn_1" });
    expect(postChat).toHaveBeenCalledTimes(1);
    cancelTurn.mockClear();
    const stop = [...container.querySelectorAll("button")].find(
      (b) =>
        b.textContent?.includes("Dừng") ||
        b.textContent?.includes("Stop") ||
        b.textContent?.includes("skydiveStop"),
    );
    await act(async () => stop!.click());
    expect(setDesktopKillSwitch).toHaveBeenCalledWith(true);
    expect(cancelTurn).toHaveBeenCalledWith({ turn_id: "turn_1" });
    await act(async () => finish());
    expect(postChat).toHaveBeenCalledTimes(1);
    expect(container.textContent).not.toContain("stale");
    expect(input.disabled).toBe(true);
  });
});
