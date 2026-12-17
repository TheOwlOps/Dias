/**
 * VoiceModeOverlay — full-screen duplex Voice Conversation UI (Grok Voice style).
 * Records from the microphone with a live Web Audio API level orb and silence
 * VAD (~1.6s), transcribes via `transcribeClip`, sends the turn through the
 * active chat, automatically plays the assistant reply via `speakText`, and
 * supports one-tap barge-in to interrupt playback and listen again.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { Mic, MicOff, Volume2, X } from "lucide-react";
import { useLanguage } from "../lib/language";
import { speakText, transcribeClip } from "../lib/speech";

export type VoicePhase = "idle" | "listening" | "processing" | "speaking";

interface Props {
  botName: string;
  lastAssistantText: string;
  lastAssistantId: string | null;
  busy: boolean;
  onSendMessage: (text: string) => void;
  onClose: () => void;
}

export function VoiceModeOverlay({
  botName,
  lastAssistantText,
  lastAssistantId,
  busy,
  onSendMessage,
  onClose,
}: Props) {
  const { t } = useLanguage();
  const [phase, setPhase] = useState<VoicePhase>("idle");
  const [level, setLevel] = useState(0);
  const [transcript, setTranscript] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [autoListen, setAutoListen] = useState(true);

  const recorderRef = useRef<MediaRecorder | null>(null);
  const streamRef = useRef<MediaStream | null>(null);
  const audioCtxRef = useRef<AudioContext | null>(null);
  const rafRef = useRef<number | null>(null);
  const audioElRef = useRef<HTMLAudioElement | null>(null);
  const spokenIdRef = useRef<string | null>(lastAssistantId);
  const awaitingReplyRef = useRef(false);

  const cleanupCapture = useCallback(() => {
    if (rafRef.current !== null) {
      cancelAnimationFrame(rafRef.current);
      rafRef.current = null;
    }
    if (recorderRef.current && recorderRef.current.state !== "inactive") {
      try {
        recorderRef.current.stop();
      } catch {}
    }
    recorderRef.current = null;
    if (streamRef.current) {
      streamRef.current.getTracks().forEach((tr) => tr.stop());
      streamRef.current = null;
    }
    if (audioCtxRef.current) {
      void audioCtxRef.current.close().catch(() => {});
      audioCtxRef.current = null;
    }
    setLevel(0);
  }, []);

  const stopPlayback = useCallback(() => {
    if (audioElRef.current) {
      audioElRef.current.pause();
      audioElRef.current.src = "";
      audioElRef.current = null;
    }
  }, []);

  useEffect(() => {
    return () => {
      cleanupCapture();
      stopPlayback();
    };
  }, [cleanupCapture, stopPlayback]);

  const startListening = useCallback(async () => {
    stopPlayback();
    cleanupCapture();
    setError(null);
    if (!navigator.mediaDevices?.getUserMedia) {
      setError(t("voiceMode.micUnavailable"));
      setPhase("idle");
      return;
    }
    try {
      const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
      streamRef.current = stream;
      const chunks: Blob[] = [];
      const rec = new MediaRecorder(stream);
      recorderRef.current = rec;
      rec.ondataavailable = (ev) => {
        if (ev.data.size > 0) chunks.push(ev.data);
      };
      rec.onstop = async () => {
        const mime = rec.mimeType || "audio/webm";
        const blob = new Blob(chunks, { type: mime });
        cleanupCapture();
        if (blob.size < 400) {
          setPhase("idle");
          return;
        }
        setPhase("processing");
        try {
          const res = await transcribeClip(blob, mime);
          const text = res.text.trim();
          if (!text) {
            setError(t("voiceMode.noSpeech"));
            setPhase("idle");
            return;
          }
          setTranscript(text);
          awaitingReplyRef.current = true;
          onSendMessage(text);
        } catch (e) {
          setError(e instanceof Error ? e.message : String(e));
          setPhase("idle");
        }
      };

      // Live audio level meter + simple silence VAD (1.6s quiet after speech)
      if (typeof AudioContext !== "undefined") {
        const ctx = new AudioContext();
        audioCtxRef.current = ctx;
        const src = ctx.createMediaStreamSource(stream);
        const analyser = ctx.createAnalyser();
        analyser.fftSize = 256;
        src.connect(analyser);
        const data = new Uint8Array(analyser.frequencyBinCount);
        let heardSpeech = false;
        let silenceSince = 0;
        const tick = () => {
          analyser.getByteTimeDomainData(data);
          let sum = 0;
          for (let i = 0; i < data.length; i++) {
            const d = (data[i] - 128) / 128;
            sum += d * d;
          }
          const rms = Math.sqrt(sum / data.length);
          setLevel(Math.min(1, rms * 5));
          const now = performance.now();
          if (rms > 0.035) {
            heardSpeech = true;
            silenceSince = 0;
          } else if (heardSpeech) {
            if (silenceSince === 0) silenceSince = now;
            else if (now - silenceSince > 1600 && rec.state === "recording") {
              rec.stop();
              return;
            }
          }
          rafRef.current = requestAnimationFrame(tick);
        };
        rafRef.current = requestAnimationFrame(tick);
      }

      rec.start();
      setPhase("listening");
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setPhase("idle");
    }
  }, [cleanupCapture, onSendMessage, stopPlayback, t]);

  // Speak new assistant reply once the turn settles, then loop back to listening.
  useEffect(() => {
    if (busy || !awaitingReplyRef.current) return;
    if (!lastAssistantId || lastAssistantId === spokenIdRef.current) return;
    const text = lastAssistantText.trim();
    if (!text) return;
    spokenIdRef.current = lastAssistantId;
    awaitingReplyRef.current = false;
    setPhase("speaking");
    void speakText(text.slice(0, 1500))
      .then((url) => {
        const el = new Audio(url);
        audioElRef.current = el;
        el.onended = () => {
          URL.revokeObjectURL(url);
          audioElRef.current = null;
          if (autoListen) void startListening();
          else setPhase("idle");
        };
        el.onerror = () => {
          URL.revokeObjectURL(url);
          audioElRef.current = null;
          setPhase("idle");
        };
        void el.play().catch(() => setPhase("idle"));
      })
      .catch((e) => {
        setError(e instanceof Error ? e.message : String(e));
        setPhase("idle");
      });
  }, [autoListen, busy, lastAssistantId, lastAssistantText, startListening]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const handleOrbClick = () => {
    if (phase === "listening") {
      if (recorderRef.current && recorderRef.current.state === "recording") {
        recorderRef.current.stop();
      }
      return;
    }
    if (phase === "speaking") {
      // Barge-in: interrupt playback and listen immediately.
      stopPlayback();
      void startListening();
      return;
    }
    if (phase === "idle") {
      void startListening();
    }
  };

  const orbScale = phase === "listening" ? 1 + level * 0.35 : phase === "speaking" ? 1.12 : 1;

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label={t("voiceMode.title")}
      className="fixed inset-0 z-50 flex flex-col items-center justify-between bg-[var(--bg)]/95 p-8 backdrop-blur-md"
    >
      <header className="flex w-full max-w-2xl items-center justify-between">
        <div className="text-sm font-semibold text-[var(--text)]">
          {t("voiceMode.title")} · {botName}
        </div>
        <button
          type="button"
          onClick={onClose}
          aria-label={t("common.close")}
          className="rounded-full border border-[var(--border)] p-2 text-[var(--muted)] hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
        >
          <X className="h-5 w-5" aria-hidden="true" />
        </button>
      </header>

      <div className="flex flex-col items-center gap-6 text-center">
        <button
          type="button"
          onClick={handleOrbClick}
          aria-label={t(`voiceMode.phase.${phase}`)}
          style={{ transform: `scale(${orbScale.toFixed(3)})` }}
          className={`flex h-40 w-40 items-center justify-center rounded-full border-2 shadow-2xl transition-transform duration-100 ${
            phase === "listening"
              ? "border-emerald-400 bg-emerald-500/20 text-emerald-300"
              : phase === "speaking"
                ? "border-sky-400 bg-sky-500/20 text-sky-300"
                : phase === "processing"
                  ? "animate-pulse border-amber-400 bg-amber-500/20 text-amber-300"
                  : "border-[var(--border)] bg-[var(--surface-2)] text-[var(--text)]"
          }`}
        >
          {phase === "speaking" ? (
            <Volume2 className="h-12 w-12" aria-hidden="true" />
          ) : phase === "listening" ? (
            <Mic className="h-12 w-12" aria-hidden="true" />
          ) : (
            <MicOff className="h-12 w-12" aria-hidden="true" />
          )}
        </button>

        <div className="text-base font-medium text-[var(--text)]">
          {t(`voiceMode.phase.${phase}`)}
        </div>
        {transcript && (
          <p className="max-w-lg text-sm text-[var(--muted)]">“{transcript}”</p>
        )}
        {error && (
          <p role="alert" className="max-w-md text-xs text-rose-400">
            {error}
          </p>
        )}
      </div>

      <footer className="flex items-center gap-4 text-xs text-[var(--muted)]">
        <label className="inline-flex cursor-pointer items-center gap-1.5">
          <input
            type="checkbox"
            checked={autoListen}
            onChange={(e) => setAutoListen(e.target.checked)}
          />
          {t("voiceMode.autoLoop")}
        </label>
        <span>{t("voiceMode.bargeInHint")}</span>
      </footer>
    </div>
  );
}
