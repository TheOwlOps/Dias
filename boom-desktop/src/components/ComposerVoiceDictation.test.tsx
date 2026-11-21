/** @vitest-environment jsdom */
/**
 * Dictation button tests: click records (fake MediaRecorder),
 * click again stops → the transcript is dispatched as a
 * `boom:voice-transcript` window event for ChatView to append to
 * the draft. The polish contract pinned here: an empty transcript
 * explains itself (no-speech hint) instead of silently doing
 * nothing, a sub-minimum take is dropped with the too-short hint,
 * cancel throws the take away, and thrown server errors surface
 * as ONE sentence via `voiceErrorText`.
 */
import { act, StrictMode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import en from "../../public/locales/en.json";
import { LanguageProvider } from "../lib/language";
import type { SpeechStatus } from "../lib/speech";
import { ComposerVoiceButton, voiceErrorText } from "./ComposerMenu";

const mocks = vi.hoisted(() => ({
  status: null as SpeechStatus | null,
  transcribeAudio: vi.fn(),
}));

vi.mock("../lib/speech", () => ({
  useSpeechStatus: () => mocks.status,
  transcribeAudio: mocks.transcribeAudio,
  transcribeClip: vi.fn(async () => ({ text: "", language: null, engine: null })),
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

let host: HTMLDivElement;
let root: Root | null = null;
let transcripts: string[] = [];
const onTranscript = (e: Event) => {
  transcripts.push((e as CustomEvent<{ text: string }>).detail.text);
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
        <ComposerVoiceButton />
      </LanguageProvider>,
    );
  });
  await flush();
}

function voiceButton(): HTMLButtonElement {
  const btn = host.querySelector<HTMLButtonElement>(
    `button[aria-label="${en.composer.voice}"], button[aria-label="${en.composer.voiceStop}"], button[aria-label="${en.composer.voiceTranscribing}"], button[aria-label="${en.composer.voiceTranscribingCold}"], button[aria-label="${en.composer.voiceMicStarting}"]`,
  );
  expect(btn, "dictation button mounted").not.toBeNull();
  return btn!;
}

async function startRecording() {
  await act(async () => {
    voiceButton().click();
  });
  await flush(3);
  expect(voiceButton().getAttribute("aria-label")).toBe(
    en.composer.voiceStop,
  );
}

async function recordAndStop() {
  await startRecording();
  // A real take must clear the minimum-take guard.
  await act(async () => {
    await new Promise((r) => setTimeout(r, 450));
  });
  await act(async () => {
    voiceButton().click();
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
  transcripts = [];
  window.addEventListener("boom:voice-transcript", onTranscript);
  mocks.status = {
    available: true,
    provider: "openai",
    reason: null,
    stt: { available: true, engine: "whisper", reason: null, warm: null },
  };
  mocks.transcribeAudio.mockReset();
  mocks.transcribeAudio.mockResolvedValue("  xin chào  ");
});

afterEach(async () => {
  window.removeEventListener("boom:voice-transcript", onTranscript);
  if (root) {
    await act(async () => {
      root!.unmount();
    });
    root = null;
  }
  host?.remove();
  vi.unstubAllGlobals();
});

describe("ComposerVoiceButton (dictation)", () => {
  it("dispatches the trimmed transcript on stop", async () => {
    await mount();
    await recordAndStop();
    expect(mocks.transcribeAudio).toHaveBeenCalledTimes(1);
    // Auto-detect contract: no language hint is passed — the UI
    // locale must never force the recognition language.
    expect(mocks.transcribeAudio.mock.calls[0]).toHaveLength(1);
    expect(transcripts).toEqual(["xin chào"]);
  });

  it("a cold local engine labels the wait as model loading", async () => {
    mocks.status = {
      available: true,
      provider: "openai",
      reason: null,
      stt: { available: true, engine: "whisper", reason: null, warm: false },
    };
    let release!: (v: string) => void;
    mocks.transcribeAudio.mockImplementation(
      () =>
        new Promise<string>((r) => {
          release = r;
        }),
    );
    await mount();
    await recordAndStop();
    expect(voiceButton().getAttribute("aria-label")).toBe(
      en.composer.voiceTranscribingCold,
    );
    await act(async () => {
      release("xin chào");
    });
    await flush();
    expect(transcripts).toEqual(["xin chào"]);
  });

  it("an empty transcript shows the no-speech hint and dispatches nothing", async () => {
    mocks.transcribeAudio.mockResolvedValue("   ");
    await mount();
    await recordAndStop();
    expect(transcripts).toEqual([]);
    expect(host.textContent).toContain(en.composer.voiceNoSpeech);
  });

  it("a sub-minimum take is dropped with the too-short hint", async () => {
    await mount();
    await startRecording();
    await act(async () => {
      voiceButton().click();
    });
    await flush();
    expect(mocks.transcribeAudio).not.toHaveBeenCalled();
    expect(transcripts).toEqual([]);
    expect(host.textContent).toContain(en.composer.voiceTooShort);
  });

  it("cancel throws the take away", async () => {
    await mount();
    await startRecording();
    const cancel = host.querySelector<HTMLButtonElement>(
      `button[aria-label="${en.composer.voiceCancel}"]`,
    );
    expect(cancel).not.toBeNull();
    await act(async () => {
      cancel!.click();
    });
    await flush();
    expect(mocks.transcribeAudio).not.toHaveBeenCalled();
    expect(transcripts).toEqual([]);
    expect(voiceButton().getAttribute("aria-label")).toBe(en.composer.voice);
  });

  it("records under React.StrictMode (simulated remount keeps the recorder live)", async () => {
    // Regression: the unmount cleanup marks the recorder disposed;
    // StrictMode's simulated unmount must not leave that flag set
    // for the real mount, or every take silently aborts. Same
    // mount as mount(), wrapped in StrictMode (as the app is).
    host = document.createElement("div");
    document.body.appendChild(host);
    root = createRoot(host);
    await act(async () => {
      root!.render(
        <StrictMode>
          <LanguageProvider>
            <ComposerVoiceButton />
          </LanguageProvider>
        </StrictMode>,
      );
    });
    await flush();
    await recordAndStop();
    await vi.waitFor(() => {
      expect(transcripts).toEqual(["xin chào"]);
    });
  });

  it("a long server error surfaces as its first sentence only", async () => {
    mocks.transcribeAudio.mockRejectedValue(
      new Error(
        "whisper.cpp (local STT) is unavailable: no ffmpeg was found. Install ffmpeg so it is on PATH (or set BOOM_FFMPEG_BIN to the binary) and place a ggml-*.bin model in the models folder, then restart the app to fix this properly.",
      ),
    );
    await mount();
    await recordAndStop();
    expect(host.textContent).toContain(
      "whisper.cpp (local STT) is unavailable: no ffmpeg was found.",
    );
    expect(host.textContent).not.toContain("Install ffmpeg");
  });
});

describe("voiceErrorText", () => {
  it("keeps a short message verbatim", () => {
    expect(voiceErrorText(new Error("boom"))).toBe("boom");
  });
  it("collapses whitespace and takes the first sentence of a long one", () => {
    const long =
      "First sentence here.  Second sentence follows with plenty of extra detail to push the whole message well past the one-hundred-and-sixty character display cap for hints.";
    expect(voiceErrorText(new Error(long))).toBe("First sentence here.");
  });
  it("hard-truncates a single very long sentence", () => {
    const long = `Error: ${"x".repeat(300)}`;
    const out = voiceErrorText(new Error(long));
    expect(out.length).toBeLessThanOrEqual(160);
    expect(out.endsWith("…")).toBe(true);
  });
  it("stringifies non-Error throws", () => {
    expect(voiceErrorText("plain failure")).toBe("plain failure");
  });
});
