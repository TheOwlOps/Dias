import { useEffect, useRef, useState } from "react";
import { Check, ChevronDown, ChevronRight, FileUp, FolderUp, Loader2, Mic, Plus, Square, Volume2, VolumeX, X } from "lucide-react";
import {
  getProvidersState,
  setProviderEffort,
  setProviderModel,
  type ProviderInfo,
} from "../lib/api";
import { buildComposerCommands } from "../lib/commands";
import { useLanguage } from "../lib/language";
import ProviderLogo from "./ProviderLogo";
import {
  isTranscriptionUnavailable,
  speakText,
  transcribeAudio,
  transcribeClip,
  useSpeechStatus,
} from "../lib/speech";

type Effort = "low" | "medium" | "high";

/** Locale dict dot-paths for the effort labels (read-only display). */
function effortLabelKey(id: Effort): string {
  return `composer.effort${id[0].toUpperCase()}${id.slice(1)}`;
}

/**
 * Composer "+" button — the only control on the composer bar
 * besides voice and send (pill layout). Its menu carries:
 * add file/folder, switch model, and the active provider's
 * reasoning effort (stored per provider, same config route
 * Settings uses).
 */
export function ComposerMenuWithPill() {
  const [open, setOpen] = useState(false);
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [activeProvider, setActiveProvider] = useState<string | null>(null);
  const [activeModel, setActiveModel] = useState<string | null>(null);
  const [providerName, setProviderName] = useState<string | null>(null);
  const { t } = useLanguage();
  const [switching, setSwitching] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const fileRef = useRef<HTMLInputElement>(null);
  const folderRef = useRef<HTMLInputElement | null>(null);

  const load = () => {
    getProvidersState()
      .then((body) => {
        setProviders(body.providers);
        const activeId = body.active;
        setActiveProvider(activeId);
        if (activeId) {
          const p = body.providers.find((x) => x.id === activeId);
          setActiveModel(p?.saved_model ?? p?.models[0] ?? null);
          setProviderName(p?.name ?? null);
        } else {
          setActiveModel(null);
          setProviderName(null);
        }
      })
      .catch(() => {});
  };

  useEffect(() => {
    load();
    const id = setInterval(load, 5000);
    const onOpenModelMenu = () => setOpen(true);
    window.addEventListener("boom:open-model-menu", onOpenModelMenu);
    return () => {
      clearInterval(id);
      window.removeEventListener("boom:open-model-menu", onOpenModelMenu);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    if (!open) return;
    const onClick = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", onClick);
    return () => document.removeEventListener("mousedown", onClick);
  }, [open ]);

  const switchModel = async (providerId: string, model: string) => {
    if (switching) return;
    setSwitching(true);
    try {
      const ok = await setProviderModel(providerId, model);
      if (ok) {
        setActiveProvider(providerId);
        setActiveModel(model);
        const p = providers.find((x) => x.id === providerId);
        setProviderName(p?.name ?? null);
      }
    } catch {
      // ignore
    } finally {
      setSwitching(false);
    }
  };

  // Effort is stored per provider; the config route keeps the saved
  // key/model when only {provider_id, effort} is sent.
  const setEffort = async (effort: Effort) => {
    if (!activeProvider || switching) return;
    setSwitching(true);
    try {
      const ok = await setProviderEffort(activeProvider, effort);
      if (ok) load();
    } catch {
      // ignore
    } finally {
      setSwitching(false);
    }
  };
  const activeEffort = (
    providers.find((p) => p.id === activeProvider)?.effort ?? null
  )?.toLowerCase();

  // The "+" menu's attach actions and its model/effort section titles
  // come from the ONE command registry (lib/commands) — no forked
  // definitions. The provider-grouped model rows and the effort rows
  // stay component-rendered (they are data, not actions) but every
  // switch goes through the shared lib/api helpers above.
  const composerCommands = buildComposerCommands({
    t,
    onAttachFile: () => fileRef.current?.click(),
    onAttachFolder: () => folderRef.current?.click(),
  });
  const attachCommands = composerCommands.filter((c) =>
    c.id.startsWith("attach-"),
  );
  const modelSectionTitle =
    composerCommands.find((c) => c.id === "switch-model")?.title ??
    t("providers.model");
  const effortSectionTitle =
    composerCommands.find((c) => c.id === "set-effort")?.title ??
    t("composer.effortLevel");

  return (
    <div ref={ref} className="relative flex shrink-0 items-center gap-1.5">
      <button
        type="button"
        onClick={() => setOpen((o) => !o)}
        className={`gc-plus-btn flex h-8 w-8 items-center justify-center rounded-full border border-transparent bg-[var(--surface-2)] text-[var(--muted)] hover:text-[var(--text)]${open ? " gc-plus-open" : ""}`}
        aria-label={t("composer.addAttachmentOrChangeModel")}
        aria-expanded={open}
      >
        <Plus size={18} aria-hidden="true" />
      </button>

      <input
        ref={fileRef}
        type="file"
        className="hidden"
        multiple
        accept="image/png,image/jpeg,image/webp,image/gif"
        onChange={(e) => {
          const files = Array.from(e.target.files ?? []);
          e.target.value = "";
          setOpen(false);
          if (files.length > 0) {
            // ChatView owns the attachment state and the send path.
            window.dispatchEvent(
              new CustomEvent("boom:attach-images", { detail: { files } }),
            );
          }
        }}
      />

      <input
        ref={(el) => {
          folderRef.current = el;
          // Directory picking is non-standard — set the attribute
          // imperatively so it works regardless of JSX typings.
          if (el) el.setAttribute("webkitdirectory", "");
        }}
        type="file"
        className="hidden"
        multiple
        accept="image/png,image/jpeg,image/webp,image/gif"
        onChange={(e) => {
          const files = Array.from(e.target.files ?? []);
          e.target.value = "";
          setOpen(false);
          if (files.length > 0) {
            // Same downstream path as Add file: the folder's files go
            // through ChatView's one attachment pipeline.
            window.dispatchEvent(
              new CustomEvent("boom:attach-images", { detail: { files } }),
            );
          }
        }}
      />

      {open && (
        <div className="menu-pop-in-up absolute bottom-full left-0 z-50 mb-2 w-72 overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--surface)] shadow-xl">
          <div className="p-1.5">
            {attachCommands.map((cmd) => {
              const CmdIcon = cmd.icon ?? FileUp;
              return (
                <button
                  key={cmd.id}
                  type="button"
                  onClick={cmd.run}
                  className="flex w-full items-center gap-2.5 rounded-lg px-2.5 py-2 text-left text-sm text-[var(--text)] transition-colors hover:bg-[var(--surface-2)]"
                >
                  <CmdIcon size={16} aria-hidden="true" className="shrink-0 text-[var(--muted)]" />
                  <span>{cmd.title}</span>
                </button>
              );
            })}
          </div>

          <div className="border-t border-[var(--border)]" />

          <div className="px-3 py-2 text-[11px] font-semibold uppercase tracking-wide text-[var(--muted)]">
            {modelSectionTitle}
          </div>
          <div className="max-h-48 overflow-y-auto p-1.5 pt-0">
            {providers.map((p) => (
              <div key={p.id}>
                <div className="px-2.5 pb-0.5 pt-1 text-[11px] font-medium text-[var(--muted)]">
                  {p.name}
                </div>
                {p.models.length === 0 ? (
                  <button
                    type="button"
                    onClick={() => setOpen(false)}
                    disabled={switching}
                    className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-sm text-[var(--text)] transition-colors hover:bg-[var(--surface-2)] disabled:opacity-50"
                  >
                    <span className="flex-1 truncate font-mono text-[13px]">
                      {p.id === activeProvider && activeModel ? activeModel : t("composer.notConfigured")}
                    </span>
                    {p.id === activeProvider && <Check size={14} aria-hidden="true" className="shrink-0 text-green-500" />}
                  </button>
                ) : (
                  p.models.map((m) => {
                    const isActive = p.id === activeProvider && m === activeModel;
                    return (
                      <button
                        key={`${p.id}-${m}`}
                        type="button"
                        onClick={() => {
                          void switchModel(p.id, m);
                          setOpen(false);
                        }}
                        disabled={switching}
                        className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-sm text-[var(--text)] transition-colors hover:bg-[var(--surface-2)] disabled:opacity-50"
                      >
                        <span className="flex-1 truncate font-mono text-[13px]">{m}</span>
                        {isActive && <Check size={14} aria-hidden="true" className="shrink-0 text-green-500" />}
                      </button>
                    );
                  })
                )}
              </div>
            ))}
          </div>

          <div className="border-t border-[var(--border)]" />

          <div className="px-3 py-2 text-[11px] font-semibold uppercase tracking-wide text-[var(--muted)]">
            {effortSectionTitle}
          </div>
          <div className="p-1.5 pt-0">
            {(["low", "medium", "high"] as Effort[]).map((e) => {
              const isActive = activeEffort === e;
              return (
                <button
                  key={e}
                  type="button"
                  onClick={() => {
                    void setEffort(e);
                    setOpen(false);
                  }}
                  disabled={switching || !activeProvider}
                  className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-sm text-[var(--text)] transition-colors hover:bg-[var(--surface-2)] disabled:opacity-50"
                >
                  <span className="flex-1">{t(effortLabelKey(e))}</span>
                  {isActive && <Check size={14} aria-hidden="true" className="shrink-0 text-green-500" />}
                </button>
              );
            })}
          </div>

        </div>
      )}
    </div>
  );
}

/** Longest dictation clip: the upload stays small (opus ≈ 16 KB/s)
 * and Whisper-style endpoints cap at 25 MB anyway. */
const MAX_RECORD_MS = 120_000;

/** Shortest take worth uploading: below this the clip is a
 * mis-tap, not speech — it is dropped with an explanation instead
 * of being sent up to be transcribed into noise. */
const MIN_TAKE_MS = 400;

/** Frequency bands shown by the recording level meter. */
const LEVEL_BANDS = 5;

type RecorderPhase = "idle" | "starting" | "recording" | "transcribing";

/**
 * One actionable sentence from a thrown error: server messages can
 * run to a remediation paragraph, but the voice hint bubble shows
 * a single sentence — the first one, whitespace-collapsed, capped.
 */
export function voiceErrorText(err: unknown): string {
  const raw = err instanceof Error ? err.message : String(err);
  const flat = raw.replace(/\s+/g, " ").trim();
  if (flat.length <= 160) return flat;
  const end = flat.indexOf(". ");
  if (end > 0 && end <= 160) return flat.slice(0, end + 1);
  return `${flat.slice(0, 157).trimEnd()}…`;
}

/** File extension for a recorded clip's mime type (memo file names). */
export function extensionForAudioMime(mime: string): string {
  if (mime.includes("ogg")) return "ogg";
  if (mime.includes("mp4") || mime.includes("m4a")) return "m4a";
  if (mime.includes("mpeg") || mime.includes("mp3")) return "mp3";
  if (mime.includes("wav")) return "wav";
  return "webm";
}

/** Wrap a recorded clip as the File a voice memo travels as. */
export function voiceMemoFile(blob: Blob, now = Date.now()): File {
  const mime = blob.type || "audio/webm";
  return new File([blob], `voice-memo-${now}.${extensionForAudioMime(mime)}`, {
    type: mime,
  });
}

/** m:ss clock for the recording elapsed readout. */
export function formatRecordingElapsed(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  return `${Math.floor(total / 60)}:${String(total % 60).padStart(2, "0")}`;
}

/**
 * Shared click-to-toggle recording for the composer voice buttons
 * (dictation + voice memo): MediaRecorder (opus webm preferred),
 * auto-stop at MAX_RECORD_MS, mic cleanup on unmount, and the
 * recorded Blob handed to the caller's `finish` in the
 * "transcribing" phase — a `finish` throw surfaces as the hint.
 *
 * The phase machine is explicit — idle → starting (waiting on the
 * mic permission prompt) → recording → transcribing → idle — and
 * mirrored into a ref, because the recorder callbacks and rapid
 * clicks must see the current phase synchronously, not one render
 * later. While recording, an AnalyserNode on the live stream
 * drives the level meter (real per-band levels, never a canned
 * loop). A take can be cancelled (thrown away, never uploaded),
 * and a take that ends because the composer unmounted is dropped
 * rather than delivered into whatever chat mounts next.
 */
function useAudioRecorder(finish: (blob: Blob) => Promise<void>) {
  const { t } = useLanguage();
  const [phase, setPhaseState] = useState<RecorderPhase>("idle");
  const [hint, setHint] = useState<string | null>(null);
  const [elapsedMs, setElapsedMs] = useState(0);
  const [levels, setLevels] = useState<number[]>(() =>
    Array(LEVEL_BANDS).fill(0),
  );
  const recorderRef = useRef<MediaRecorder | null>(null);
  const streamRef = useRef<MediaStream | null>(null);
  const chunksRef = useRef<Blob[]>([]);
  const stopTimerRef = useRef<number | null>(null);
  const elapsedTimerRef = useRef<number | null>(null);
  const startedAtRef = useRef(0);
  const phaseRef = useRef<RecorderPhase>("idle");
  /** The current take is thrown away when the recorder stops. */
  const discardRef = useRef(false);
  /** The user backed out while the permission prompt was up. */
  const cancelStartRef = useRef(false);
  /** The composer unmounted: a finishing take is dropped, never
   * delivered into a different chat's draft. */
  const disposedRef = useRef(false);
  const audioCtxRef = useRef<AudioContext | null>(null);
  const rafRef = useRef<number | null>(null);
  // The recorder callbacks outlive a render; always call the latest
  // finish (it closes over the current speech status).
  const finishRef = useRef(finish);
  finishRef.current = finish;

  const setPhase = (p: RecorderPhase) => {
    phaseRef.current = p;
    setPhaseState(p);
  };

  useEffect(() => {
    if (!hint) return;
    const id = setTimeout(() => setHint(null), 8000);
    return () => clearTimeout(id);
  }, [hint]);

  const stopStream = () => {
    streamRef.current?.getTracks().forEach((tr) => tr.stop());
    streamRef.current = null;
  };

  const clearTimers = () => {
    if (stopTimerRef.current !== null) {
      window.clearTimeout(stopTimerRef.current);
      stopTimerRef.current = null;
    }
    if (elapsedTimerRef.current !== null) {
      window.clearInterval(elapsedTimerRef.current);
      elapsedTimerRef.current = null;
    }
  };

  const stopMeter = () => {
    if (rafRef.current !== null) {
      cancelAnimationFrame(rafRef.current);
      rafRef.current = null;
    }
    if (audioCtxRef.current) {
      void audioCtxRef.current.close().catch(() => {});
      audioCtxRef.current = null;
    }
    setLevels(Array(LEVEL_BANDS).fill(0));
  };

  /** Level meter: per-band means of the live stream's frequency
   * data, lightly decayed so the bars fall smoothly. */
  const startMeter = (stream: MediaStream) => {
    const Ctor =
      window.AudioContext ??
      (window as unknown as { webkitAudioContext?: typeof AudioContext })
        .webkitAudioContext;
    if (!Ctor) return;
    try {
      const ctx = new Ctor();
      void ctx.resume().catch(() => {});
      const analyser = ctx.createAnalyser();
      analyser.fftSize = 64;
      analyser.smoothingTimeConstant = 0.55;
      ctx.createMediaStreamSource(stream).connect(analyser);
      audioCtxRef.current = ctx;
      const data = new Uint8Array(analyser.frequencyBinCount);
      let prev: number[] = Array(LEVEL_BANDS).fill(0);
      let frame = 0;
      const tick = () => {
        rafRef.current = requestAnimationFrame(tick);
        if (frame++ % 2) return; // ~30 fps is plenty for a meter
        analyser.getByteFrequencyData(data);
        // Five bands across the audible range (DC bin skipped);
        // every bar is the mean level of its band in THIS frame.
        const usable = Math.min(data.length - 1, 24);
        const next = Array.from({ length: LEVEL_BANDS }, (_, b) => {
          const from = 1 + Math.floor((usable * b) / LEVEL_BANDS);
          const to = 1 + Math.floor((usable * (b + 1)) / LEVEL_BANDS);
          let sum = 0;
          for (let i = from; i < to; i++) sum += data[i];
          const v = sum / Math.max(1, to - from) / 255;
          return Math.max(v, prev[b] * 0.72);
        });
        prev = next;
        setLevels(next);
      };
      rafRef.current = requestAnimationFrame(tick);
    } catch {
      // No usable WebAudio in this webview: recording still works,
      // the meter simply stays flat.
    }
  };

  // Release the mic if the composer unmounts mid-recording. The
  // recorder's onstop still fires, but finishRecording sees the
  // disposed flag and drops the take instead of delivering it.
  // The setup RESETS the flag: StrictMode mounts, unmounts and
  // remounts effects in dev, and a flag left set by the simulated
  // unmount would silently disable recording for the real mount.
  useEffect(() => {
    disposedRef.current = false;
    return () => {
      disposedRef.current = true;
      clearTimers();
      try {
        if (recorderRef.current?.state === "recording") recorderRef.current.stop();
      } catch {
        // recorder already stopped
      }
      stopStream();
      stopMeter();
    };
  }, []);

  const finishRecording = async (mimeType: string) => {
    stopStream();
    clearTimers();
    stopMeter();
    const blob = new Blob(chunksRef.current, { type: mimeType || "audio/webm" });
    chunksRef.current = [];
    const discard = discardRef.current;
    discardRef.current = false;
    if (discard || disposedRef.current) {
      setPhase("idle");
      return;
    }
    if (blob.size === 0 || Date.now() - startedAtRef.current < MIN_TAKE_MS) {
      // Silence, an empty buffer, or a mis-tap: say so in one
      // sentence instead of vanishing (or uploading noise).
      setHint(t("composer.voiceTooShort"));
      setPhase("idle");
      return;
    }
    setPhase("transcribing");
    try {
      await finishRef.current(blob);
    } catch (err) {
      setHint(voiceErrorText(err));
    } finally {
      setPhase("idle");
    }
  };

  const startRecording = async () => {
    if (phaseRef.current !== "idle") return;
    if (
      !navigator.mediaDevices?.getUserMedia ||
      typeof MediaRecorder === "undefined"
    ) {
      setHint(t("composer.voiceUnsupported"));
      return;
    }
    setPhase("starting");
    cancelStartRef.current = false;
    let stream: MediaStream;
    try {
      stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    } catch {
      setPhase("idle");
      setHint(t("composer.voiceMicDenied"));
      return;
    }
    if (cancelStartRef.current || disposedRef.current) {
      // Backed out (or unmounted) while the permission prompt was
      // up: release the mic the moment it arrives.
      stream.getTracks().forEach((tr) => tr.stop());
      setPhase("idle");
      return;
    }
    streamRef.current = stream;
    const mime = [
      "audio/webm;codecs=opus",
      "audio/webm",
      "audio/ogg;codecs=opus",
      "audio/mp4",
    ].find((m) => MediaRecorder.isTypeSupported(m));
    const rec = new MediaRecorder(stream, mime ? { mimeType: mime } : undefined);
    chunksRef.current = [];
    rec.ondataavailable = (e) => {
      if (e.data.size > 0) chunksRef.current.push(e.data);
    };
    rec.onstop = () => {
      void finishRecording(rec.mimeType);
    };
    recorderRef.current = rec;
    rec.start();
    startMeter(stream);
    setPhase("recording");
    startedAtRef.current = Date.now();
    setElapsedMs(0);
    elapsedTimerRef.current = window.setInterval(() => {
      setElapsedMs(Date.now() - startedAtRef.current);
    }, 250);
    stopTimerRef.current = window.setTimeout(() => {
      if (recorderRef.current?.state === "recording") recorderRef.current.stop();
    }, MAX_RECORD_MS);
  };

  const toggle = () => {
    if (phaseRef.current === "transcribing") return;
    if (phaseRef.current === "starting") {
      // A click while the permission prompt is up backs out.
      cancelStartRef.current = true;
      return;
    }
    if (phaseRef.current === "recording") {
      recorderRef.current?.stop();
      return;
    }
    void startRecording();
  };

  /** Throw the current take away: it is never uploaded, never
   * transcribed, never sent. */
  const cancel = () => {
    if (phaseRef.current === "starting") {
      cancelStartRef.current = true;
      return;
    }
    if (phaseRef.current === "recording") {
      discardRef.current = true;
      recorderRef.current?.stop();
    }
  };

  return { phase, hint, setHint, elapsedMs, levels, toggle, cancel };
}

/**
 * The live cluster shown beside a voice button while its recorder
 * runs: cancel (throw the take away), the level meter — bars
 * driven by the real mic stream — and the elapsed clock. It
 * springs in from the button it belongs to.
 */
function VoiceRecordingCluster({
  levels,
  elapsedMs,
  onCancel,
  cancelLabel,
}: {
  levels: number[];
  elapsedMs: number;
  onCancel: () => void;
  cancelLabel: string;
}) {
  return (
    <span className="gc-voice-cluster">
      <button
        type="button"
        className="gc-voice-btn gc-voice-cancel"
        onClick={onCancel}
        aria-label={cancelLabel}
        title={cancelLabel}
      >
        <X size={14} aria-hidden="true" />
      </button>
      <span className="gc-voice-bars" aria-hidden="true">
        {levels.map((v, i) => (
          <span
            key={i}
            className="gc-voice-bar"
            style={{
              transform: `scaleY(${0.15 + Math.min(1, Math.max(0, v)) * 0.85})`,
            }}
          />
        ))}
      </span>
      <span className="gc-voice-elapsed" aria-hidden="true">
        {formatRecordingElapsed(elapsedMs)}
      </span>
    </span>
  );
}

/**
 * Voice button — click-to-toggle dictation wired to the core's
 * speech tools (`POST /api/speech/transcribe`). The transcript is
 * dispatched as a `boom:voice-transcript` window event (the same
 * channel the "+" menu's file picker uses for images); ChatView
 * appends it to the draft — editable, never auto-sent.
 *
 * Honest gating: transcription availability comes from the status
 * payload's dedicated `stt` gate when the server reports one
 * (local STT can be up while the speak/provider gate is down);
 * older servers fall back to the top-level gate. When unavailable
 * the button renders dimmed and clicking only explains why instead
 * of recording.
 */
export function ComposerVoiceButton() {
  const { t } = useLanguage();
  const status = useSpeechStatus();
  const rec = useAudioRecorder(async (blob) => {
    // No language hint: the engine auto-detects what was actually
    // spoken. Passing the UI locale here would force recognition
    // into the interface's language even when the user dictated
    // in another one.
    const text = (await transcribeAudio(blob)).trim();
    if (!text) {
      // The take transcribed to nothing (silence, noise): say so
      // instead of leaving the user staring at an unchanged draft.
      throw new Error(t("composer.voiceNoSpeech"));
    }
    window.dispatchEvent(
      new CustomEvent("boom:voice-transcript", { detail: { text } }),
    );
  });

  const unavailable = isTranscriptionUnavailable(status);

  // A cold local engine pays the model load inside this wait;
  // name it instead of presenting the whole wait as recognition.
  const stt = status?.stt;
  const transcribingLabel =
    stt && stt.engine === "whisper" && stt.warm === false
      ? t("composer.voiceTranscribingCold")
      : t("composer.voiceTranscribing");

  const onClick = () => {
    if (rec.phase === "transcribing") return;
    if (unavailable && rec.phase === "idle") {
      rec.setHint((h) => (h ? null : t("composer.voiceUnavailable")));
      return;
    }
    rec.toggle();
  };

  const label =
    rec.phase === "recording"
      ? t("composer.voiceStop")
      : rec.phase === "starting"
        ? t("composer.voiceMicStarting")
        : rec.phase === "transcribing"
          ? transcribingLabel
          : unavailable
            ? t("composer.voiceUnavailable")
            : t("composer.voice");

  return (
    <div className="relative flex shrink-0 items-center">
      {rec.phase === "recording" && (
        <VoiceRecordingCluster
          levels={rec.levels}
          elapsedMs={rec.elapsedMs}
          onCancel={rec.cancel}
          cancelLabel={t("composer.voiceCancel")}
        />
      )}
      <button
        type="button"
        className={`gc-voice-btn${rec.phase === "recording" ? " gc-voice-rec" : ""}${rec.phase === "starting" ? " gc-voice-starting" : ""}${unavailable ? " gc-voice-off" : ""}`}
        onClick={onClick}
        aria-label={label}
        aria-pressed={rec.phase === "recording"}
        aria-busy={rec.phase === "starting" || rec.phase === "transcribing"}
        aria-disabled={unavailable}
        title={label}
      >
        {rec.phase === "transcribing" ? (
          <span className="gc-voice-shimmer skeleton-shimmer" aria-hidden="true" />
        ) : rec.phase === "recording" ? (
          <Square size={14} aria-hidden="true" />
        ) : unavailable ? (
          <VolumeX size={16} aria-hidden="true" />
        ) : (
          <Mic size={16} aria-hidden="true" />
        )}
      </button>
      {rec.hint && (
        <div className="gc-voice-hint" role="alert">
          {rec.hint}
        </div>
      )}
    </div>
  );
}

/**
 * Voice-memo button — the second mic, next to dictation: click to
 * record, click again to stop, and the clip is SENT as a voice memo
 * message (dictation-as-memo), not pasted into the
 * draft. On stop it transcribes when STT is available and dispatches
 * `boom:voice-memo` with `{ file, transcript, transcriptError }`;
 * ChatView owns the rest (attachment pipeline + send). When STT is
 * unavailable or transcription fails, `transcript` is null and
 * `transcriptError` carries the short reason — the memo still sends
 * as audio with an honest no-transcript note as its text.
 *
 * The button is deliberately NOT gated on STT availability (a memo
 * is audio first; only its transcript needs STT). It renders with a
 * dot badge so it never reads as the dictation mic.
 */
export function ComposerVoiceMemoButton() {
  const { t } = useLanguage();
  const status = useSpeechStatus();
  const rec = useAudioRecorder(async (blob) => {
    const file = voiceMemoFile(blob);
    let transcript: string | null = null;
    let transcriptError: string | null = null;
    if (isTranscriptionUnavailable(status)) {
      transcriptError = t("composer.voiceMemoSttUnavailable");
    } else {
      try {
        // No language hint — auto-detect, same as dictation.
        const result = await transcribeClip(blob);
        const text = result.text.trim();
        if (text) {
          transcript = text;
        } else {
          // STT ran fine — the take simply held no speech. Name
          // that, not an STT outage.
          transcriptError = t("composer.voiceNoSpeech");
        }
      } catch (err) {
        transcriptError = voiceErrorText(err);
      }
    }
    window.dispatchEvent(
      new CustomEvent("boom:voice-memo", {
        detail: { file, transcript, transcriptError },
      }),
    );
  });

  // Same cold-engine honesty as the dictation button.
  const stt = status?.stt;
  const transcribingLabel =
    stt && stt.engine === "whisper" && stt.warm === false
      ? t("composer.voiceTranscribingCold")
      : t("composer.voiceTranscribing");

  const label =
    rec.phase === "recording"
      ? t("composer.voiceStop")
      : rec.phase === "starting"
        ? t("composer.voiceMicStarting")
        : rec.phase === "transcribing"
          ? transcribingLabel
          : t("composer.voiceMemo");

  return (
    <div className="relative flex shrink-0 items-center">
      {rec.phase === "recording" && (
        <VoiceRecordingCluster
          levels={rec.levels}
          elapsedMs={rec.elapsedMs}
          onCancel={rec.cancel}
          cancelLabel={t("composer.voiceCancel")}
        />
      )}
      <button
        type="button"
        data-voice-memo-btn
        className={`gc-voice-btn gc-memo-btn${rec.phase === "recording" ? " gc-voice-rec" : ""}${rec.phase === "starting" ? " gc-voice-starting" : ""}`}
        onClick={rec.toggle}
        aria-label={label}
        aria-pressed={rec.phase === "recording"}
        aria-busy={rec.phase === "starting" || rec.phase === "transcribing"}
        title={label}
      >
        {rec.phase === "transcribing" ? (
          <span className="gc-voice-shimmer skeleton-shimmer" aria-hidden="true" />
        ) : rec.phase === "recording" ? (
          <Square size={14} aria-hidden="true" />
        ) : (
          <>
            <Mic size={16} aria-hidden="true" />
            <span className="gc-memo-dot" aria-hidden="true" />
          </>
        )}
      </button>
      {rec.hint && (
        <div className="gc-voice-hint" role="alert">
          {rec.hint}
        </div>
      )}
    </div>
  );
}

/**
 * Read-aloud button for one bot message (rendered in ChatView's
 * message-actions toolbar). Plays the core's TTS (`POST
 * /api/speech/speak`) for the message text; clicking again stops.
 * Starting playback anywhere stops every other message's playback
 * (the `boom:speak-stop` broadcast). When no speech provider is
 * configured the button is disabled with the reason as its tooltip.
 */
export function MessageSpeakButton({ text }: { text: string }) {
  const { t } = useLanguage();
  const status = useSpeechStatus();
  const [state, setState] = useState<"idle" | "loading" | "playing">("idle");
  const [error, setError] = useState<string | null>(null);
  const audioRef = useRef<HTMLAudioElement | null>(null);

  const stop = () => {
    if (audioRef.current) {
      audioRef.current.pause();
      audioRef.current = null;
    }
    setState("idle");
  };

  // Another message started playing: stop ours.
  useEffect(() => {
    const onStopOthers = () => stop();
    window.addEventListener("boom:speak-stop", onStopOthers);
    return () => window.removeEventListener("boom:speak-stop", onStopOthers);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => () => stop(), []); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    if (!error) return;
    const id = setTimeout(() => setError(null), 4500);
    return () => clearTimeout(id);
  }, [error]);

  if (status !== null && !status.available) {
    return (
      <button
        type="button"
        className="gc-action-btn"
        disabled
        aria-label={t("composer.voiceSpeak")}
        title={t("composer.voiceUnavailable")}
      >
        <VolumeX size={13} aria-hidden="true" />
      </button>
    );
  }

  const onClick = async () => {
    if (state !== "idle") {
      stop();
      return;
    }
    // Stop any other message's playback before ours starts.
    window.dispatchEvent(new CustomEvent("boom:speak-stop"));
    setError(null);
    setState("loading");
    try {
      const url = await speakText(text);
      const audio = new Audio(url);
      audioRef.current = audio;
      audio.onended = () => {
        if (audioRef.current === audio) stop();
      };
      audio.onerror = () => {
        if (audioRef.current === audio) stop();
      };
      await audio.play();
      if (audioRef.current === audio) setState("playing");
    } catch (err) {
      stop();
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const label =
    state === "idle" ? t("composer.voiceSpeak") : t("composer.voiceSpeakStop");
  return (
    <span className="relative inline-flex">
      <button
        type="button"
        className="gc-action-btn"
        onClick={() => void onClick()}
        aria-label={label}
        title={label}
      >
        {state === "loading" ? (
          <Loader2 size={13} aria-hidden="true" className="animate-spin" />
        ) : state === "playing" ? (
          <Square size={13} aria-hidden="true" />
        ) : (
          <Volume2 size={13} aria-hidden="true" />
        )}
      </button>
      {error && <div className="gc-voice-hint">{error}</div>}
    </span>
  );
}

/**
 * Header model pill (UI Slim S3/G14) — the ONE model element in the
 * chat headers, converged from the previous dead-code pill (it was
 * exported but never rendered; the "model pill when configured"
 * was this component's earlier life).
 *
 * Construction (ModelPicker metrics): 32px
 * height, 13px/18px text, 14px provider glyph in a rounded-full
 * frame, pl-2.5 pr-2, gap-1.5, rounded-full, flat fill + hairline —
 * never a black slab. It shows the ACTIVE BOT's current model (the
 * bot's own pin when it has one, else the global active provider's
 * saved model) and its menu is the same configured-model list the
 * composer "+" menu offers: switching goes through the shared
 * lib/api `setProviderModel` — the exact call the "+" menu makes,
 * one source of truth, no second switch path. Models come only from
 * the Settings-configured provider list; there is no free-text entry.
 */
export function HeaderModelPill({
  bot,
  onManageAccounts,
}: {
  bot?: { provider_id?: string | null; model?: string | null } | null;
  /**
   * W7: the dropdown footer's "Manage AI accounts ›" — opens Settings
   * at Providers. Optional: surfaces that cannot open Settings render
   * the dropdown without the footer.
   */
  onManageAccounts?: () => void;
}) {
  const [open, setOpen] = useState(false);
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [activeProvider, setActiveProvider] = useState<string | null>(null);
  const { t } = useLanguage();
  const [switching, setSwitching] = useState(false);
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const load = () => {
      getProvidersState()
        .then((body) => {
          setProviders(body.providers);
          setActiveProvider(body.active);
        })
        .catch(() => {});
    };
    load();
    const id = setInterval(load, 5000);
    return () => clearInterval(id);
  }, []);

  useEffect(() => {
    if (!open) return;
    const onClick = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", onClick);
    return () => document.removeEventListener("mousedown", onClick);
  }, [open ]);

  // A switch lands immediately in the label via this local pick; the
  // 5s providers poll (shared with the "+" menu) confirms it and the
  // pick is dropped once the polled state agrees.
  const [localPick, setLocalPick] = useState<{ providerId: string; model: string } | null>(null);

  const switchModel = async (providerId: string, model: string) => {
    if (switching) return;
    setSwitching(true);
    try {
      const ok = await setProviderModel(providerId, model);
      if (ok) setLocalPick({ providerId, model });
    } catch { /* ignore */ } finally { setSwitching(false); }
  };

  // The bot's effective model: its own pin wins; otherwise the global
  // active provider's saved model (or its first configured model).
  const polledProviderId = bot?.provider_id ?? activeProvider;
  const polledProvider = providers.find((p) => p.id === polledProviderId) ?? null;
  const polledModel =
    bot?.model ?? polledProvider?.saved_model ?? polledProvider?.models[0] ?? null;
  useEffect(() => {
    if (localPick && polledModel === localPick.model && polledProviderId === localPick.providerId) {
      setLocalPick(null);
    }
  }, [localPick, polledModel, polledProviderId]);
  const effectiveProviderId = localPick?.providerId ?? polledProviderId;
  const effectiveModel = localPick?.model ?? polledModel;

  if (!effectiveModel || !effectiveProviderId) return null;

  const label = `${t("providers.model")}: ${effectiveModel}`;

  return (
    <div ref={ref} className="relative shrink-0">
      <button
        type="button"
        data-model-pill
        data-tauri-drag-region="false"
        onClick={() => setOpen((o) => !o)}
        className="flex h-8 items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--surface)] pl-2.5 pr-2 text-[13px] leading-[18px] text-[var(--text)] transition-colors hover:bg-[var(--surface-2)]"
        title={label}
        aria-label={label}
        aria-haspopup="menu"
        aria-expanded={open}
      >
        <ProviderLogo providerId={effectiveProviderId} size={14} className="shrink-0 rounded-full" />
        <span className="max-w-[160px] truncate font-medium">{effectiveModel}</span>
        <ChevronDown size={14} aria-hidden="true" className="shrink-0 text-[var(--muted)]" />
      </button>

      {open && (
        <div data-model-pill-menu className="menu-pop-in-tr absolute right-0 top-full z-50 mt-2 w-72 overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--surface)] shadow-xl">
          <div className="px-3 py-2 text-[11px] font-semibold uppercase tracking-wide text-[var(--muted)]">
            {t("providers.model")}
          </div>
          <div className="max-h-48 overflow-y-auto p-1.5 pt-0">
            {providers.map((p) => (
              <div key={p.id}>
                {/* W7 account row: logo + name + the truthful stored-
                    credential state (the same 'Connected' label the
                    Providers settings use for has_key). Boom's
                    providers state carries no account email, so no
                    identity is shown — never invented. */}
                <div className="flex items-center gap-1.5 px-2.5 pb-0.5 pt-1">
                  <ProviderLogo providerId={p.id} size={14} className="shrink-0 rounded-full" />
                  <span className="flex-1 truncate text-[11px] font-medium text-[var(--muted)]">{p.name}</span>
                  {p.has_key && (
                    <span className="shrink-0 text-[11px] text-[var(--muted)]">{t("providers.connected")}</span>
                  )}
                </div>
                {p.models.length === 0 ? (
                  <div className="px-2.5 py-1.5 text-sm text-[var(--muted)]">
                    {p.id === effectiveProviderId && effectiveModel ? <span className="font-mono text-[13px] text-[var(--text)]">{effectiveModel}</span> : t("composer.notConfigured")}
                  </div>
                ) : p.models.map((m) => {
                  const isActive = p.id === effectiveProviderId && m === effectiveModel;
                  return (
                    <button
                      key={`${p.id}-${m}`}
                      type="button"
                      onClick={() => { void switchModel(p.id, m); setOpen(false); }}
                      disabled={switching}
                      className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-sm text-[var(--text)] transition-colors hover:bg-[var(--surface-2)] disabled:opacity-50"
                    >
                      <span className="flex-1 truncate font-mono text-[13px]">{m}</span>
                      {isActive && <Check size={14} aria-hidden="true" className="shrink-0 text-green-500" />}
                    </button>
                  );
                })}
              </div>
            ))}
          </div>
          {onManageAccounts && (
            <div className="border-t border-[var(--border)] p-1.5">
              <button
                type="button"
                onClick={() => { setOpen(false); onManageAccounts(); }}
                className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-sm text-[var(--text)] transition-colors hover:bg-[var(--surface-2)]"
              >
                <span className="flex-1">{t("providers.manageAccounts")}</span>
                <ChevronRight size={14} aria-hidden="true" className="shrink-0 text-[var(--muted)]" />
              </button>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
