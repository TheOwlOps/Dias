/** @vitest-environment jsdom */
/**
 * Mic-toggle tests: the composer's ONE voice button (merged from
 * the former dictation + voice-memo pair). The contract pinned
 * here:
 *
 * - exactly one button renders; its idle face is the mic OFF
 *   state (slashed mic, `composer.voice` label, aria-pressed
 *   false) and clicking toggles recording on (label
 *   `composer.voiceStop`, aria-pressed true) and off again;
 * - a stopped take is transcribed when STT is up (auto-detect:
 *   no language hint is ever passed) and dispatched as ONE
 *   `dias:voice-memo` event carrying `{ file, transcript,
 *   transcriptError, toDraft: true }` — the detail ChatView
 *   stages into the draft + attachment rail;
 * - recording is NOT gated on STT: with STT down the take still
 *   records and dispatches with transcript null + the
 *   unavailable reason, and transcription failures / empty
 *   transcripts land in `transcriptError` the same way;
 * - cancel throws the take away, a sub-minimum take is dropped
 *   with the too-short hint, and a second click while the mic
 *   prompt is pending starts no second stream.
 */
import { act, StrictMode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import en from "../../public/locales/en.json";
import { LanguageProvider } from "../lib/language";
import type { SpeechStatus } from "../lib/speech";
import { ComposerMicToggle, voiceErrorText } from "./ComposerMenu";

const mocks = vi.hoisted(() => ({
  status: null as SpeechStatus | null,
  transcribeClip: vi.fn(),
}));

vi.mock("../lib/speech", () => ({
  useSpeechStatus: () => mocks.status,
  transcribeClip: mocks.transcribeClip,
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
  toDraft?: boolean;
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

async function mount(strict = false) {
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  const tree = (
    <LanguageProvider>
      <ComposerMicToggle />
    </LanguageProvider>
  );
  await act(async () => {
    root!.render(strict ? <StrictMode>{tree}</StrictMode> : tree);
  });
  await flush();
}

function micButton(): HTMLButtonElement {
  const btn = host.querySelector<HTMLButtonElement>("[data-mic-toggle]");
  expect(btn, "mic toggle mounted").not.toBeNull();
  return btn!;
}

function cancelButton(): HTMLButtonElement {
  const btn = host.querySelector<HTMLButtonElement>(
    `button[aria-label="${en.composer.voiceCancel}"]`,
  );
  expect(btn, "cancel-recording button mounted").not.toBeNull();
  return btn!;
}

async function startRecording() {
  await act(async () => {
    micButton().click();
  });
  await flush(3);
  expect(micButton().getAttribute("aria-label")).toBe(en.composer.voiceStop);
}

async function recordAndStop() {
  await startRecording();
  // A real take must clear the recorder's minimum-take guard
  // (sub-400 ms takes are dropped as mis-taps by design).
  await act(async () => {
    await new Promise((r) => setTimeout(r, 450));
  });
  await act(async () => {
    micButton().click();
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
  window.addEventListener("dias:voice-memo", onMemo);
  mocks.status = {
    available: true,
    provider: "openai",
    reason: null,
    stt: { available: true, engine: "whisper", reason: null, warm: null },
  };
  mocks.transcribeClip.mockReset();
  mocks.transcribeClip.mockResolvedValue({
    text: "  nội dung ghi âm  ",
    language: "vi",
    engine: "whisper",
  });
});

afterEach(async () => {
  window.removeEventListener("dias:voice-memo", onMemo);
  if (root) {
    await act(async () => {
      root!.unmount();
    });
    root = null;
  }
  host?.remove();
  vi.unstubAllGlobals();
});

describe("ComposerMicToggle", () => {
  it("renders ONE button whose idle face is mic-off", async () => {
    await mount();
    expect(host.querySelectorAll("[data-mic-toggle]")).toHaveLength(1);
    const btn = micButton();
    expect(btn.getAttribute("aria-label")).toBe(en.composer.voice);
    expect(btn.getAttribute("aria-pressed")).toBe("false");
    // The off face is the slashed mic, not the old speaker-x.
    expect(btn.querySelector("svg.lucide-mic-off")).not.toBeNull();
    expect(btn.classList.contains("gc-voice-off")).toBe(true);
  });

  it("toggles on → off: one take dispatches dias:voice-memo with file, trimmed transcript and toDraft", async () => {
    await mount();
    await recordAndStop();
    expect(mocks.transcribeClip).toHaveBeenCalledTimes(1);
    // Auto-detect contract: no language hint is passed — the UI
    // locale must never force the recognition language.
    expect(mocks.transcribeClip.mock.calls[0]).toHaveLength(1);
    expect(memoEvents).toHaveLength(1);
    const detail = memoEvents[0];
    expect(detail.file).toBeInstanceOf(File);
    expect(detail.file.name).toMatch(/^voice-memo-\d+\.webm$/);
    expect(detail.file.type).toBe("audio/webm");
    expect(detail.transcript).toBe("nội dung ghi âm");
    expect(detail.transcriptError).toBeNull();
    expect(detail.toDraft).toBe(true);
    // Back to the mic-off face once the take is delivered.
    expect(micButton().getAttribute("aria-label")).toBe(en.composer.voice);
    expect(micButton().getAttribute("aria-pressed")).toBe("false");
  });

  it("shows the live mic face while recording (plain mic, pressed, recording treatment on the button itself)", async () => {
    await mount();
    await startRecording();
    const btn = micButton();
    expect(btn.getAttribute("aria-pressed")).toBe("true");
    expect(btn.querySelector("svg.lucide-mic")).not.toBeNull();
    expect(btn.classList.contains("gc-voice-rec")).toBe(true);
    expect(btn.classList.contains("gc-voice-off")).toBe(false);
  });

  it("a full second on → off cycle records a second take", async () => {
    await mount();
    await recordAndStop();
    await recordAndStop();
    expect(memoEvents).toHaveLength(2);
    expect(mocks.transcribeClip).toHaveBeenCalledTimes(2);
  });

  it("a cold local engine labels the transcribing wait as model loading", async () => {
    mocks.status = {
      available: true,
      provider: "openai",
      reason: null,
      stt: { available: true, engine: "whisper", reason: null, warm: false },
    };
    let release!: (v: { text: string; language: null; engine: string }) => void;
    mocks.transcribeClip.mockImplementation(
      () =>
        new Promise((r) => {
          release = r;
        }),
    );
    await mount();
    await startRecording();
    await act(async () => {
      await new Promise((r) => setTimeout(r, 450));
    });
    await act(async () => {
      micButton().click();
    });
    await flush(3);
    expect(micButton().getAttribute("aria-label")).toBe(
      en.composer.voiceTranscribingCold,
    );
    await act(async () => {
      release({ text: "xin chào", language: null, engine: "whisper" });
    });
    await flush();
    expect(memoEvents).toHaveLength(1);
    expect(memoEvents[0].transcript).toBe("xin chào");
  });

  it("does not call transcription at all when STT is unavailable, but still records and dispatches the take", async () => {
    mocks.status = {
      available: false,
      provider: null,
      reason: "no speech provider",
      stt: { available: false, engine: null, reason: "no model", warm: null },
    };
    await mount();
    await recordAndStop();
    expect(mocks.transcribeClip).not.toHaveBeenCalled();
    expect(memoEvents).toHaveLength(1);
    expect(memoEvents[0].transcript).toBeNull();
    expect(memoEvents[0].transcriptError).toBe(
      en.composer.voiceMemoSttUnavailable,
    );
    expect(memoEvents[0].toDraft).toBe(true);
  });

  it("dispatches transcript null + the error when transcription fails — the take still goes out", async () => {
    mocks.transcribeClip.mockRejectedValue(new Error("whisper exploded"));
    await mount();
    await recordAndStop();
    expect(memoEvents).toHaveLength(1);
    expect(memoEvents[0].transcript).toBeNull();
    expect(memoEvents[0].transcriptError).toBe("whisper exploded");
    expect(memoEvents[0].file.name).toMatch(/^voice-memo-\d+\.webm$/);
  });

  it("a long server error lands in transcriptError as its first sentence only", async () => {
    mocks.transcribeClip.mockRejectedValue(
      new Error(
        "whisper.cpp (local STT) is unavailable: no ffmpeg was found. Install ffmpeg so it is on PATH (or set DIAS_FFMPEG_BIN to the binary) and place a ggml-*.bin model in the models folder, then restart the app to fix this properly.",
      ),
    );
    await mount();
    await recordAndStop();
    expect(memoEvents).toHaveLength(1);
    expect(memoEvents[0].transcriptError).toBe(
      "whisper.cpp (local STT) is unavailable: no ffmpeg was found.",
    );
  });

  it("an empty transcript is reported as no-speech, not as an STT outage", async () => {
    mocks.transcribeClip.mockResolvedValue({
      text: "   ",
      language: null,
      engine: "whisper",
    });
    await mount();
    await recordAndStop();
    expect(memoEvents).toHaveLength(1);
    expect(memoEvents[0].transcript).toBeNull();
    expect(memoEvents[0].transcriptError).toBe(en.composer.voiceNoSpeech);
  });

  it("cancel throws the take away: no event, no transcription", async () => {
    await mount();
    await startRecording();
    await act(async () => {
      cancelButton().click();
    });
    await flush();
    expect(memoEvents).toHaveLength(0);
    expect(mocks.transcribeClip).not.toHaveBeenCalled();
    expect(micButton().getAttribute("aria-label")).toBe(en.composer.voice);
  });

  it("a sub-minimum take is dropped with the too-short hint, never uploaded", async () => {
    await mount();
    await startRecording();
    await act(async () => {
      micButton().click();
    });
    await flush();
    expect(memoEvents).toHaveLength(0);
    expect(mocks.transcribeClip).not.toHaveBeenCalled();
    expect(host.textContent).toContain(en.composer.voiceTooShort);
  });

  it("a second click while the mic prompt is pending starts no second stream", async () => {
    let resolveMic: ((s: unknown) => void) | null = null;
    const gum = vi.fn(
      () =>
        new Promise((res) => {
          resolveMic = res;
        }),
    );
    const stop = vi.fn();
    Object.defineProperty(navigator, "mediaDevices", {
      configurable: true,
      value: { getUserMedia: gum },
    });
    await mount();
    await act(async () => {
      micButton().click();
    });
    await act(async () => {
      micButton().click();
    });
    expect(gum).toHaveBeenCalledTimes(1);
    // The pending start was backed out of: when the stream finally
    // arrives it is released immediately and nothing records.
    await act(async () => {
      resolveMic!({ getTracks: () => [{ stop }] });
    });
    await flush();
    expect(stop).toHaveBeenCalled();
    expect(micButton().getAttribute("aria-label")).toBe(en.composer.voice);
    expect(memoEvents).toHaveLength(0);
  });

  it("renders live level bars driven by the analyser while recording", async () => {
    class FakeAnalyser {
      fftSize = 0;
      smoothingTimeConstant = 0;
      frequencyBinCount = 32;
      getByteFrequencyData(arr: Uint8Array) {
        arr.fill(220);
      }
    }
    class FakeAudioContext {
      createAnalyser() {
        return new FakeAnalyser();
      }
      createMediaStreamSource() {
        return { connect: () => {} };
      }
      resume() {
        return Promise.resolve();
      }
      close() {
        return Promise.resolve();
      }
    }
    vi.stubGlobal("AudioContext", FakeAudioContext);
    await mount();
    await act(async () => {
      micButton().click();
    });
    await flush(6);
    const bars = host.querySelectorAll(".gc-voice-bar");
    expect(bars).toHaveLength(5);
    const m = /scaleY\(([\d.]+)\)/.exec(
      (bars[0] as HTMLElement).style.transform,
    );
    expect(m, "first bar carries a level-driven scaleY").not.toBeNull();
    expect(parseFloat(m![1])).toBeGreaterThan(0.5);
  });

  it("records under React.StrictMode (simulated remount keeps the recorder live)", async () => {
    // Regression: the unmount cleanup marks the recorder disposed;
    // StrictMode's simulated unmount must not leave that flag set
    // for the real mount, or every take silently aborts.
    await mount(true);
    await recordAndStop();
    await vi.waitFor(() => {
      expect(memoEvents).toHaveLength(1);
    });
  });
});

describe("voiceErrorText", () => {
  it("keeps a short message verbatim", () => {
    expect(voiceErrorText(new Error("dias"))).toBe("dias");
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
