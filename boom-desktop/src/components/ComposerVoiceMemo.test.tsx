/** @vitest-environment jsdom */
/**
 * Voice-memo button tests: click records (fake MediaRecorder),
 * click again stops → the clip is transcribed (when STT is up) and
 * dispatched as a `boom:voice-memo` window event carrying
 * `{ file, transcript, transcriptError }` — the exact detail
 * ChatView consumes. When STT is down or transcription fails, the
 * event still fires with transcript null + the reason, so the memo
 * can send as audio with a no-transcript note.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import en from "../../public/locales/en.json";
import { LanguageProvider } from "../lib/language";
import type { SpeechStatus } from "../lib/speech";
import { ComposerVoiceMemoButton } from "./ComposerMenu";

const mocks = vi.hoisted(() => ({
  status: null as SpeechStatus | null,
  transcribeClip: vi.fn(),
}));

vi.mock("../lib/speech", () => ({
  useSpeechStatus: () => mocks.status,
  transcribeClip: mocks.transcribeClip,
  transcribeAudio: vi.fn(async () => ""),
  speakText: vi.fn(async () => ""),
  // Same logic as the real helper (kept in sync deliberately: the
  // real one is unit-tested in lib/speech.test.ts).
  isTranscriptionUnavailable: (s: SpeechStatus | null) =>
    !s ? false : s.stt ? !s.stt.available : !s.available,
}));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

/** Minimal MediaRecorder stand-in: stop() emits one chunk + onstop. */
class FakeMediaRecorder {
  static isTypeSupported = () => true;
  state: "inactive" | "recording" = "inactive";
  mimeType = "audio/webm";
  ondataavailable: ((e: { data: Blob }) => void) | null = null;
  onstop: (() => void) | null = null;
  start() {
    this.state = "recording";
  }
  stop() {
    this.state = "inactive";
    this.ondataavailable?.({
      data: new Blob(["fake-audio"], { type: "audio/webm" }),
    });
    this.onstop?.();
  }
}

interface MemoDetail {
  file: File;
  transcript: string | null;
  transcriptError: string | null;
}

let host: HTMLDivElement;
let root: Root | null = null;
let memoEvents: MemoDetail[] = [];
const onMemo = (e: Event) => {
  memoEvents.push((e as CustomEvent<MemoDetail>).detail);
};

async function flush(times = 8) {
  for (let i = 0; i < times; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });
  }
}

async function mount() {
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  await act(async () => {
    root!.render(
      <LanguageProvider>
        <ComposerVoiceMemoButton />
      </LanguageProvider>,
    );
  });
  await flush();
}

function memoButton(): HTMLButtonElement {
  const btn = host.querySelector<HTMLButtonElement>("[data-voice-memo-btn]");
  expect(btn, "voice memo button mounted").not.toBeNull();
  return btn!;
}

async function recordAndStop() {
  await act(async () => {
    memoButton().click();
  });
  await flush(3);
  expect(memoButton().getAttribute("aria-label")).toBe(
    en.composer.voiceStop,
  );
  await act(async () => {
    memoButton().click();
  });
  await flush();
}

beforeEach(() => {
  localStorage.clear();
  localStorage.setItem("boom.locale", "en");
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
  vi.stubGlobal("MediaRecorder", FakeMediaRecorder);
  Object.defineProperty(navigator, "mediaDevices", {
    configurable: true,
    value: {
      getUserMedia: vi.fn(async () => ({
        getTracks: () => [{ stop: () => {} }],
      })),
    },
  });
  memoEvents = [];
  window.addEventListener("boom:voice-memo", onMemo);
  mocks.status = {
    available: true,
    provider: "openai",
    reason: null,
    stt: { available: true, engine: "whisper", reason: null },
  };
  mocks.transcribeClip.mockReset();
  mocks.transcribeClip.mockResolvedValue({
    text: "  nội dung ghi âm  ",
    language: "vi",
    engine: "whisper",
  });
});

afterEach(async () => {
  window.removeEventListener("boom:voice-memo", onMemo);
  if (root) {
    await act(async () => {
      root!.unmount();
    });
    root = null;
  }
  host?.remove();
  vi.unstubAllGlobals();
});

describe("ComposerVoiceMemoButton", () => {
  it("has its own localized label, distinct from dictation", async () => {
    await mount();
    expect(memoButton().getAttribute("aria-label")).toBe(
      en.composer.voiceMemo,
    );
  });

  it("dispatches boom:voice-memo with the recorded File and trimmed transcript on stop", async () => {
    await mount();
    await recordAndStop();
    expect(mocks.transcribeClip).toHaveBeenCalledTimes(1);
    expect(memoEvents).toHaveLength(1);
    const detail = memoEvents[0];
    expect(detail.file).toBeInstanceOf(File);
    expect(detail.file.name).toMatch(/^voice-memo-\d+\.webm$/);
    expect(detail.file.type).toBe("audio/webm");
    expect(detail.transcript).toBe("nội dung ghi âm");
    expect(detail.transcriptError).toBeNull();
  });

  it("dispatches transcript null + the error when transcription fails — memo still goes out", async () => {
    mocks.transcribeClip.mockRejectedValue(new Error("whisper exploded"));
    await mount();
    await recordAndStop();
    expect(memoEvents).toHaveLength(1);
    expect(memoEvents[0].transcript).toBeNull();
    expect(memoEvents[0].transcriptError).toBe("whisper exploded");
    expect(memoEvents[0].file.name).toMatch(/^voice-memo-\d+\.webm$/);
  });

  it("does not call transcription at all when STT is unavailable, but still dispatches the memo", async () => {
    mocks.status = {
      available: false,
      provider: null,
      reason: "no speech provider",
      stt: { available: false, engine: null, reason: "no model" },
    };
    await mount();
    await recordAndStop();
    expect(mocks.transcribeClip).not.toHaveBeenCalled();
    expect(memoEvents).toHaveLength(1);
    expect(memoEvents[0].transcript).toBeNull();
    expect(memoEvents[0].transcriptError).toBe(
      en.composer.voiceMemoSttUnavailable,
    );
  });
});
