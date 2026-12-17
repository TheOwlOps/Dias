/** @vitest-environment jsdom */
/** Skydive panel: live preview, instruction goes to the chosen bot
 *  with the Skydive brief, Stop engages the kill-switch. */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { LanguageProvider } from "../lib/language";
import type { Bot } from "../lib/types";

const postChat = vi.fn(async () => ({
  reply: "Đang mở ứng dụng…",
  session_id: "sess_1",
  strategy: "auto",
  errors: [],
}));
const setDesktopKillSwitch = vi.fn(async () => ({ paused: true }));
const cancelTurn = vi.fn(async () => true);

vi.mock("../lib/api", () => ({
  postChat: (...args: unknown[]) => postChat(...(args as [])),
  setDesktopKillSwitch: (...args: unknown[]) =>
    setDesktopKillSwitch(...(args as [])),
  cancelTurn: (...args: unknown[]) => cancelTurn(...(args as [])),
  getApiToken: async () => "",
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
  });

  it("Stop engages the kill-switch and cancels the turn", async () => {
    await act(async () => {
      root.render(
        <LanguageProvider>
          <SkydivePanel bots={[bot]} onClose={() => {}} />
        </LanguageProvider>,
      );
    });
    const stop = [...container.querySelectorAll("button")].find(
      (b) =>
        b.textContent?.includes("Dừng") ||
        b.textContent?.includes("Stop") ||
        b.textContent?.includes("skydiveStop"),
    );
    await act(async () => stop!.click());
    expect(setDesktopKillSwitch).toHaveBeenCalledWith(true);
    expect(cancelTurn).toHaveBeenCalledWith({ bot_id: "bot_1" });
  });
});
