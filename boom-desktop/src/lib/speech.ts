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

export interface SpeechStatus {
  available: boolean;
  provider: string | null;
  /** Why speech is unavailable (server wording), when it is. */
  reason: string | null;
}

let cachedStatus: SpeechStatus | null = null;
let inflight: Promise<SpeechStatus> | null = null;

/** Fetch (and cache) the speech availability snapshot. */
export function fetchSpeechStatus(force = false): Promise<SpeechStatus> {
  if (!force && cachedStatus) return Promise.resolve(cachedStatus);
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
        };
      } catch {
        // Backend unreachable: report unavailable with no reason —
        // the button's tooltip falls back to the Settings pointer.
        cachedStatus = { available: false, provider: null, reason: null };
      } finally {
        inflight = null;
      }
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
    void fetchSpeechStatus().then((s) => {
      if (!cancelled) setStatus(s);
    });
    return () => {
      cancelled = true;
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

/**
 * Transcribe one recorded clip; resolves with the transcript text.
 * Throws with the server's own error message on failure.
 */
export async function transcribeAudio(
  blob: Blob,
  language?: string,
): Promise<string> {
  const audio_b64 = await blobToBase64(blob);
  const r = await fetch(`${API_BASE}/api/speech/transcribe`, {
    method: "POST",
    headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
    body: JSON.stringify({
      audio_b64,
      mime: blob.type || "audio/webm",
      ...(language ? { language } : {}),
    }),
  });
  const body = (await r.json().catch(() => ({}))) as {
    text?: unknown;
    error?: unknown;
  };
  if (!r.ok || typeof body.text !== "string") {
    throw new Error(
      typeof body.error === "string"
        ? body.error
        : `transcription failed (${r.status})`,
    );
  }
  return body.text;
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
