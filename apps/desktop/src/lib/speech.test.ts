/** @vitest-environment jsdom */
/**
 * Speech client tests: the `stt` status sub-object (new server
 * contract — STT availability/engine reported separately from the
 * speak/provider gate), the gate fallback for older servers, and
 * `transcribeClip` returning engine/language alongside the text
 * while `transcribeAudio` keeps its plain-string contract.
 */
import { afterEach, describe, expect, it, vi } from "vitest";

function jsonResponse(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

/** Fresh module per test: the status cache is module-level. */
async function loadSpeech(fetchImpl: (url: string) => Promise<Response>) {
  vi.resetModules();
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: unknown) => fetchImpl(String(input))),
  );
  return import("./speech");
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("fetchSpeechStatus stt parsing", () => {
  it("parses the stt sub-object (available / engine / reason)", async () => {
    const speech = await loadSpeech(async () =>
      jsonResponse(200, {
        available: false,
        provider: null,
        reason: "no speech provider",
        stt: { available: true, engine: "whisper", reason: null, warm: null },
      }),
    );
    const status = await speech.fetchSpeechStatus();
    expect(status.available).toBe(false);
    expect(status.stt).toEqual({
      available: true,
      engine: "whisper",
      reason: null,
      warm: null,
    });
  });

  it("parses a missing stt field as null (older server)", async () => {
    const speech = await loadSpeech(async () =>
      jsonResponse(200, { available: true, provider: "openai", reason: null }),
    );
    const status = await speech.fetchSpeechStatus();
    expect(status.available).toBe(true);
    expect(status.stt).toBeNull();
  });

  it("parses a malformed stt field as null, never a crash", async () => {
    const speech = await loadSpeech(async () =>
      jsonResponse(200, {
        available: true,
        provider: "openai",
        reason: null,
        stt: "yes",
      }),
    );
    const status = await speech.fetchSpeechStatus();
    expect(status.stt).toBeNull();
    expect(speech.parseSttStatus(undefined)).toBeNull();
    expect(speech.parseSttStatus({ available: "yes" })).toEqual({
      available: false,
      engine: null,
      reason: null,
      warm: null,
    });
    expect(
      speech.parseSttStatus({
        available: true,
        engine: "whisper",
        reason: null,
        warm: false,
      }),
    ).toEqual({
      available: true,
      engine: "whisper",
      reason: null,
      warm: false,
    });
  });
});

describe("isTranscriptionUnavailable gate", () => {
  it("prefers stt.available when stt is reported", async () => {
    const speech = await loadSpeech(async () =>
      jsonResponse(404, { error: "unused" }),
    );
    // Local STT up while the speak/provider gate is down: dictation works.
    expect(
      speech.isTranscriptionUnavailable({
        available: false,
        provider: null,
        reason: null,
        stt: { available: true, engine: "whisper", reason: null, warm: null },
      }),
    ).toBe(false);
    // STT down while speak is up: dictation is unavailable.
    expect(
      speech.isTranscriptionUnavailable({
        available: true,
        provider: "openai",
        reason: null,
        stt: { available: false, engine: null, reason: "no model", warm: null },
      }),
    ).toBe(true);
  });

  it("falls back to the top-level gate without stt; null status is optimistic", async () => {
    const speech = await loadSpeech(async () =>
      jsonResponse(404, { error: "unused" }),
    );
    expect(
      speech.isTranscriptionUnavailable({
        available: false,
        provider: null,
        reason: null,
        stt: null,
      }),
    ).toBe(true);
    expect(
      speech.isTranscriptionUnavailable({
        available: true,
        provider: "openai",
        reason: null,
        stt: null,
      }),
    ).toBe(false);
    expect(speech.isTranscriptionUnavailable(null)).toBe(false);
  });
});

describe("transcribeClip / transcribeAudio", () => {
  it("returns text + language + engine; transcribeAudio returns just the text", async () => {
    const speech = await loadSpeech(async (url) => {
      if (url.includes("/api/speech/transcribe")) {
        return jsonResponse(200, {
          text: "xin chào",
          language: "vi",
          engine: "whisper",
          model: "whisper-1",
          provider: null,
        });
      }
      return jsonResponse(404, { error: "not found" });
    });
    const blob = new Blob(["audio"], { type: "audio/webm" });
    await expect(speech.transcribeClip(blob)).resolves.toEqual({
      text: "xin chào",
      language: "vi",
      engine: "whisper",
    });
    await expect(speech.transcribeAudio(blob)).resolves.toBe("xin chào");
  });

  it("parses missing language/engine as null (older server)", async () => {
    const speech = await loadSpeech(async () =>
      jsonResponse(200, { text: "hello" }),
    );
    await expect(
      speech.transcribeClip(new Blob(["a"], { type: "audio/webm" })),
    ).resolves.toEqual({ text: "hello", language: null, engine: null });
  });

  it("throws the server's error message on failure", async () => {
    const speech = await loadSpeech(async () =>
      jsonResponse(503, { error: "no transcription engine" }),
    );
    await expect(
      speech.transcribeClip(new Blob(["a"], { type: "audio/webm" })),
    ).rejects.toThrow("no transcription engine");
  });
});
