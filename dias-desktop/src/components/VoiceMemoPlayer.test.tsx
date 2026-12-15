/** @vitest-environment jsdom */
/**
 * Voice-memo player tests: an audio attachment on a chat message
 * renders as an inline player (play/pause, progress + duration,
 * speed button), and the speed button cycles
 * 0.5→0.75→1→1.25→1.5→2→0.5 applying the real `playbackRate`.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import en from "../../public/locales/en.json";
import { LanguageProvider } from "../lib/language";
import type { ChatMessage } from "../lib/types";
import { MessageBubble } from "./MessageParts";
import {
  formatMemoTime,
  isAudioAttachment,
  VoiceMemoPlayer,
  VOICE_MEMO_SPEEDS,
} from "./VoiceMemoPlayer";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let host: HTMLDivElement;
let root: Root | null = null;
const playMock = vi.fn(async () => {});
const pauseMock = vi.fn(() => {});

async function flush(times = 6) {
  for (let i = 0; i < times; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });
  }
}

async function mount(node: React.ReactNode) {
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  await act(async () => {
    root!.render(<LanguageProvider>{node}</LanguageProvider>);
  });
  await flush();
}

beforeEach(() => {
  localStorage.clear();
  localStorage.setItem("dias.locale", "en");
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: unknown) => {
      if (String(input).includes("/locales/")) {
        return new Response(JSON.stringify(en), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      return new Response("{}", { status: 404 });
    }),
  );
  playMock.mockClear();
  pauseMock.mockClear();
  Object.defineProperty(window.HTMLMediaElement.prototype, "play", {
    configurable: true,
    value: playMock,
  });
  Object.defineProperty(window.HTMLMediaElement.prototype, "pause", {
    configurable: true,
    value: pauseMock,
  });
});

afterEach(async () => {
  if (root) {
    await act(async () => {
      root!.unmount();
    });
    root = null;
  }
  host?.remove();
  vi.unstubAllGlobals();
});

describe("isAudioAttachment / formatMemoTime", () => {
  it("detects audio by mime, or by extension when mime is missing", () => {
    expect(isAudioAttachment({ mime: "audio/webm", name: "x.bin" })).toBe(true);
    expect(isAudioAttachment({ mime: "", name: "voice-memo-1.ogg" })).toBe(true);
    expect(isAudioAttachment({ mime: "", name: "voice-memo-1.m4a" })).toBe(true);
    expect(isAudioAttachment({ mime: "image/png", name: "photo.png" })).toBe(false);
    expect(isAudioAttachment({ mime: "", name: "notes.txt" })).toBe(false);
  });

  it("formats m:ss and clamps junk to 0:00", () => {
    expect(formatMemoTime(0)).toBe("0:00");
    expect(formatMemoTime(65)).toBe("1:05");
    expect(formatMemoTime(Number.NaN)).toBe("0:00");
  });

  it("speed cycle is exactly 0.5→0.75→1→1.25→1.5→2", () => {
    expect([...VOICE_MEMO_SPEEDS]).toEqual([0.5, 0.75, 1, 1.25, 1.5, 2]);
  });
});

describe("VoiceMemoPlayer in a message", () => {
  const memoMessage: ChatMessage = {
    id: "m1",
    role: "user",
    text: "nội dung ghi âm",
    ts: 1,
    attachments: [
      {
        name: "voice-memo-1.webm",
        mime: "audio/webm",
        dataUrl: "data:audio/webm;base64,AAAA",
      },
    ],
  };

  it("renders the player above the transcript text in MessageBubble", async () => {
    await mount(<MessageBubble message={memoMessage} />);
    const player = host.querySelector("[data-voice-memo-player]");
    expect(player, "player rendered for the audio attachment").not.toBeNull();
    const audio = player!.querySelector("audio");
    expect(audio?.getAttribute("src")).toBe("data:audio/webm;base64,AAAA");
    expect(host.textContent).toContain("nội dung ghi âm");
    expect(player!.querySelector(".gc-voice-player-progress")).not.toBeNull();
    expect(player!.textContent).toContain("0:00 / 0:00");
  });

  it("play button toggles playback", async () => {
    await mount(<MessageBubble message={memoMessage} />);
    const btn = host.querySelector<HTMLButtonElement>(".gc-voice-player-btn")!;
    expect(btn.getAttribute("aria-label")).toBe(en.chat.voiceMemoPlay);
    await act(async () => {
      btn.click();
    });
    expect(playMock).toHaveBeenCalledTimes(1);
    await act(async () => {
      btn.click();
    });
    expect(pauseMock).toHaveBeenCalledTimes(1);
  });

  it("speed button cycles through every speed and wraps, setting playbackRate", async () => {
    await mount(
      <VoiceMemoPlayer attachment={memoMessage.attachments![0]} />,
    );
    const audio = host.querySelector("audio")!;
    const speedBtn = host.querySelector<HTMLButtonElement>(
      ".gc-voice-player-speed",
    )!;
    expect(speedBtn.textContent).toBe("1×");
    const expected = ["1.25×", "1.5×", "2×", "0.5×", "0.75×", "1×"];
    for (const label of expected) {
      await act(async () => {
        speedBtn.click();
      });
      expect(speedBtn.textContent).toBe(label);
      expect(audio.playbackRate).toBe(Number.parseFloat(label));
    }
    expect(speedBtn.getAttribute("aria-label")).toBe(
      en.chat.voiceMemoSpeed.replace("{speed}", "1"),
    );
  });
});
