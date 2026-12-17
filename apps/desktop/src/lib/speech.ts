/**
 * Speech client for the composer's voice button and the message
 * read-aloud button. Wraps the core's `/api/speech/*` routes, which
 * are thin wrappers over the shipped `speech_speak` /
 * `speech_transcribe` tools — provider gating lives server-side.
 *
 * Availability is provider-dependent (an OpenAI-compatible API-key
 * provider must be active), so `useSpeechStatus` mirrors the gate:
 * the UI disables itself honestly with the server's reason instead
 * of pretending to record.
 */
import { useEffect, useState } from "react";
import { API_BASE, apiAuthHeaders } from "./api";

export interface SpeechSttStatus {
  available: boolean;
  /** STT engine serving transcription ("whisper" | "provider"), when known. */
  engine: string | null;
  /** Why transcription is unavailable (server wording), when it is. */
  reason: string | null;
  /**
   * Whether the local engine's model is already resident (warm)
   * — a first transcription on a cold engine pays the model
   * load. Null on older servers that don't report it.
   */
  warm: boolean | null;
}

export interface SpeechStatus {
  available: boolean;
  provider: string | null;
  /** Why speech is unavailable (server wording), when it is. */
  reason: string | null;
  /**
   * Speech-to-text availability, reported separately by newer
   * servers: the top-level `available` gates SPEAK (TTS / provider),
   * while transcription may be served by a local engine even when
   * no speech provider is configured. Null on older servers (or
   * when the status fetch failed) — callers then fall back to the
   * top-level gate, the pre-STT-split behaviour.
   */
  stt: SpeechSttStatus | null;
}

/** Parse the optional `stt` sub-object of a status payload safely. */
export function parseSttStatus(raw: unknown): SpeechSttStatus | null {
  if (raw === null || typeof raw !== "object") return null;
  const stt = raw as Record<string, unknown>;
  return {
    available: stt.available === true,
    engine: typeof stt.engine === "string" ? stt.engine : null,
    reason: typeof stt.reason === "string" ? stt.reason : null,
    warm: typeof stt.warm === "boolean" ? stt.warm : null,
  };
}

/**
 * Whether transcription is known to be unavailable. Prefers the
 * dedicated `stt` gate when the server reports one; older servers
 * (no `stt`) fall back to the top-level `available` flag. A null
 * status (first fetch still running) is NOT unavailable — the
 * buttons stay optimistic until the server answers, as before.
 */
export function isTranscriptionUnavailable(
  status: SpeechStatus | null,
): boolean {
  if (!status) return false;
  if (status.stt) return !status.stt.available;
  return !status.available;
}

let cachedStatus: SpeechStatus | null = null;
let cachedAt = 0;
let inflight: Promise<SpeechStatus> | null = null;

/**
 * How long a fetched status stays fresh. The server re-probes its
 * engines on every status call, so a short client TTL is the only
 * thing standing between "user dropped a whisper model into place
 * / switched provider" and the voice buttons noticing: with an
 * unbounded cache they stayed gated on the first snapshot until
 * the app restarted.
 */
const STATUS_TTL_MS = 30_000;

/** Fetch (and briefly cache) the speech availability snapshot. */
export function fetchSpeechStatus(force = false): Promise<SpeechStatus> {
  if (!force && cachedStatus && Date.now() - cachedAt < STATUS_TTL_MS) {
    return Promise.resolve(cachedStatus);
  }
  if (!inflight) {
    inflight = (async () => {
      try {
        const r = await fetch(`${API_BASE}/api/speech/status`, {
          headers: { ...(await apiAuthHeaders()) },
        });
        if (!r.ok) throw new Error(`speech status ${r.status}`);
        const body = (await r.json()) as Partial<SpeechStatus>;
        cachedStatus = {
          available: body.available === true,
          provider: typeof body.provider === "string" ? body.provider : null,
          reason: typeof body.reason === "string" ? body.reason : null,
          stt: parseSttStatus((body as Record<string, unknown>).stt),
        };
      } catch {
        // Backend unreachable: report unavailable with no reason —
        // the button's tooltip falls back to the Settings pointer.
        cachedStatus = {
          available: false,
          provider: null,
          reason: null,
          stt: null,
        };
      } finally {
        inflight = null;
      }
      cachedAt = Date.now();
      return cachedStatus;
    })();
  }
  return inflight;
}

/** The last known speech status (null while the first fetch runs). */
export function useSpeechStatus(): SpeechStatus | null {
  const [status, setStatus] = useState<SpeechStatus | null>(cachedStatus);
  useEffect(() => {
    let cancelled = false;
    const load = () => {
      void fetchSpeechStatus().then((s) => {
        if (!cancelled) setStatus(s);
      });
    };
    load();
    // Re-check when the window regains focus (TTL-respecting, so
    // this costs a request at most every STATUS_TTL_MS).
    window.addEventListener("focus", load);
    return () => {
      cancelled = true;
      window.removeEventListener("focus", load);
    };
  }, []);
  return status;
}

function blobToBase64(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const s = String(reader.result ?? "");
      const comma = s.indexOf(",");
      resolve(comma >= 0 ? s.slice(comma + 1) : s);
    };
    reader.onerror = () =>
      reject(reader.error ?? new Error("could not read the recording"));
    reader.readAsDataURL(blob);
  });
}

/** One transcription result: the text plus what produced it. */
export interface TranscriptResult {
  text: string;
  /** Detected/used language (BCP-47-ish), null when unreported. */
  language: string | null;
  /** Engine that transcribed ("whisper" | "provider"), null when unreported. */
  engine: string | null;
}

/**
 * Transcribe one recorded clip; resolves with the transcript text
 * plus the engine/language the server reports (older servers omit
 * both — they parse as null). Throws with the server's own error
 * message on failure.
 */
export async function transcribeClip(
  blob: Blob,
  language?: string,
  engine?: "whisper",
): Promise<TranscriptResult> {
  const audio_b64 = await blobToBase64(blob);
  const r = await fetch(`${API_BASE}/api/speech/transcribe`, {
    method: "POST",
    headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
    body: JSON.stringify({
      audio_b64,
      engine,
      mime: blob.type || "audio/webm",
      ...(language ? { language } : {}),
    }),
  });
  const body = (await r.json().catch(() => ({}))) as {
    text?: unknown;
    error?: unknown;
    language?: unknown;
    engine?: unknown;
  };
  if (!r.ok || typeof body.text !== "string") {
    throw new Error(
      typeof body.error === "string"
        ? body.error
        : `transcription failed (${r.status})`,
    );
  }
  return {
    text: body.text,
    language: typeof body.language === "string" ? body.language : null,
    engine: typeof body.engine === "string" ? body.engine : null,
  };
}

/**
 * Transcribe one recorded clip; resolves with the transcript text.
 * Thin wrapper over {@link transcribeClip} kept for the dictation
 * path, which only needs the words.
 */
export async function transcribeAudio(
  blob: Blob,
  language?: string,
): Promise<string> {
  return (await transcribeClip(blob, language)).text;
}

/**
 * Synthesize speech for `text`; resolves with a playable
 * `data:` URL (the route returns the MP3 base64-encoded).
 */
export async function speakText(text: string): Promise<string> {
  const r = await fetch(`${API_BASE}/api/speech/speak`, {
    method: "POST",
    headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
    body: JSON.stringify({ text }),
  });
  const body = (await r.json().catch(() => ({}))) as {
    audio_b64?: unknown;
    mime?: unknown;
    error?: unknown;
  };
  if (!r.ok || typeof body.audio_b64 !== "string") {
    throw new Error(
      typeof body.error === "string"
        ? body.error
        : `speech synthesis failed (${r.status})`,
    );
  }
  const mime = typeof body.mime === "string" ? body.mime : "audio/mpeg";
  return `data:${mime};base64,${body.audio_b64}`;
}
