/** @vitest-environment jsdom */
/**
 * Group voice-memo rendering: a group message carrying audio
 * attachments renders the same inline VoiceMemoPlayer as 1:1
 * chat (play/pause + speed cycle), above the message body;
 * non-audio attachments and absent attachments render nothing.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import en from "../../public/locales/en.json";
import { LanguageProvider } from "../lib/language";
import type { MessageAttachment } from "../lib/types";
import { GroupVoiceMemos } from "./GroupMessageParts";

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

const MEMO: MessageAttachment = {
  name: "voice-memo-1.webm",
  mime: "audio/webm",
  dataUrl: "data:audio/webm;base64,AAAA",
};

describe("GroupVoiceMemos", () => {
  it("renders an inline player for an audio attachment", async () => {
    await mount(<GroupVoiceMemos attachments={[MEMO]} />);
    const player = host.querySelector("[data-voice-memo-player]");
    expect(player, "player rendered for the group memo").not.toBeNull();
    const audio = player!.querySelector("audio");
    expect(audio?.getAttribute("src")).toBe("data:audio/webm;base64,AAAA");
    const btn = player!.querySelector<HTMLButtonElement>(".gc-voice-player-btn")!;
    expect(btn.getAttribute("aria-label")).toBe(en.chat.voiceMemoPlay);
    await act(async () => {
      btn.click();
    });
    expect(playMock).toHaveBeenCalledTimes(1);
  });

  it("speed button cycles playbackRate on the group player", async () => {
    await mount(<GroupVoiceMemos attachments={[MEMO]} />);
    const player = host.querySelector("[data-voice-memo-player]")!;
    const audio = player.querySelector("audio")!;
    const speedBtn = player.querySelector<HTMLButtonElement>(
      ".gc-voice-player-speed",
    )!;
    expect(speedBtn, "speed button present").not.toBeNull();
    expect(speedBtn.textContent).toBe("1×");
    await act(async () => {
      speedBtn.click();
    });
    expect(audio.playbackRate).toBe(1.25);
    expect(speedBtn.textContent).toBe("1.25×");
  });

  it("renders nothing for image-only or missing attachments", async () => {
    await mount(
      <GroupVoiceMemos
        attachments={[
          { name: "photo.png", mime: "image/png", dataUrl: "data:image/png;base64,AAAA" },
        ]}
      />,
    );
    expect(host.querySelector("[data-voice-memo-player]")).toBeNull();
    await mount(<GroupVoiceMemos attachments={undefined} />);
    expect(host.querySelector("[data-voice-memo-player]")).toBeNull();
  });
});
