import { useEffect, useRef, useState } from "react";
import { Check, ChevronDown, FileUp, FolderUp, Loader2, Mic, Plus, Square, Volume2, VolumeX } from "lucide-react";
import { API_BASE } from "../lib/api";
import { useLanguage } from "../lib/language";
import { speakText, transcribeAudio, useSpeechStatus } from "../lib/speech";

interface ProviderInfo {
  id: string;
  name: string;
  models: string[];
  has_key: boolean;
  effort?: string | null;
}

type Effort = "low" | "medium" | "high";

/** Locale dict dot-paths for the effort labels (read-only display). */
function effortLabelKey(id: Effort): string {
  return `composer.effort${id[0].toUpperCase()}${id.slice(1)}`;
}

/**
 * Composer "+" button only (pill moved to header).
 * Click to open the menu: add file/folder, switch model.
 * Effort is per-provider (Settings → Providers), never set here.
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

  const load = () => {
    fetch(`${API_BASE}/api/providers`)
      .then((r) => (r.ok ? r.json() : Promise.reject()))
      .then((body: { providers?: ProviderInfo[]; active?: string | null }) => {
        setProviders(body.providers ?? []);
        const activeId = body.active ?? null;
        setActiveProvider(activeId);
        if (activeId) {
          const p = (body.providers ?? []).find((x) => x.id === activeId);
          setActiveModel(p?.models[0] ?? activeId);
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
      const res = await fetch(`${API_BASE}/api/providers/config`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ provider_id: providerId, api_key: "", model }),
      });
      if (res.ok) {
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

  return (
    <div ref={ref} className="relative flex shrink-0 items-center gap-1.5">
      <button
        type="button"
        onClick={() => setOpen((o) => !o)}
        className={`gc-plus-btn flex h-9 w-9 items-center justify-center rounded-full border border-[var(--border)] bg-[var(--surface)] text-[var(--muted)] hover:bg-[var(--surface-2)] hover:text-[var(--text)]${open ? " gc-plus-open" : ""}`}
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

      {open && (
        <div className="absolute bottom-full left-0 z-50 mb-2 w-72 overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--surface)] shadow-xl">
          <div className="p-1.5">
            <button
              type="button"
              onClick={() => fileRef.current?.click()}
              className="flex w-full items-center gap-2.5 rounded-lg px-2.5 py-2 text-left text-sm text-[var(--text)] transition-colors hover:bg-[var(--surface-2)]"
            >
              <FileUp size={16} aria-hidden="true" className="shrink-0 text-[var(--muted)]" />
              <span>{t("composer.addFile")}</span>
            </button>
            <button
              type="button"
              onClick={() => setOpen(false)}
              className="flex w-full items-center gap-2.5 rounded-lg px-2.5 py-2 text-left text-sm text-[var(--text)] transition-colors hover:bg-[var(--surface-2)]"
            >
              <FolderUp size={16} aria-hidden="true" className="shrink-0 text-[var(--muted)]" />
              <span>{t("composer.addFolder")}</span>
            </button>
          </div>

          <div className="border-t border-[var(--border)]" />

          <div className="px-3 py-2 text-[11px] font-semibold uppercase tracking-wide text-[var(--muted)]">
            {t("providers.model")}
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

        </div>
      )}
    </div>
  );
}

export type ComposerMode = "chat" | "cowork";

/**
 * Mode switch inside the composer (Claude-Code style chips):
 * Chat = fast reply, no tools. Cowork = full agent loop with tools.
 * The mode is sent with every turn and enforced by the backend.
 */
export function ComposerModeChips({
  mode,
  onChange,
}: {
  mode: ComposerMode;
  onChange: (m: ComposerMode) => void;
}) {
  const { t } = useLanguage();
  const chip = (m: ComposerMode, label: string) => (
    <button
      key={m}
      type="button"
      className={`gc-mode-chip${mode === m ? " gc-mode-chip-active" : ""}`}
      onClick={() => onChange(m)}
      aria-pressed={mode === m}
    >
      {label}
    </button>
  );
  return (
    <div className="gc-mode-chips" role="group" aria-label="Mode">
      {chip("chat", t("composer.modeChat"))}
      {chip("cowork", t("composer.modeCowork"))}
    </div>
  );
}

/** Longest dictation clip: the upload stays small (opus ≈ 16 KB/s)
 * and Whisper-style endpoints cap at 25 MB anyway. */
const MAX_RECORD_MS = 120_000;

/**
 * Voice button — click-to-toggle dictation wired to the core's
 * speech tools (`POST /api/speech/transcribe`). The transcript is
 * dispatched as a `boom:voice-transcript` window event (the same
 * channel the "+" menu's file picker uses for images); ChatView
 * appends it to the draft — editable, never auto-sent.
 *
 * Honest gating: when `/api/speech/status` says no speech-capable
 * provider is active, the button renders dimmed and clicking only
 * explains why (Settings → Providers) instead of recording.
 */
export function ComposerVoiceButton() {
  const { t, locale } = useLanguage();
  const status = useSpeechStatus();
  const [phase, setPhase] = useState<"idle" | "recording" | "transcribing">("idle");
  const [hint, setHint] = useState<string | null>(null);
  const recorderRef = useRef<MediaRecorder | null>(null);
  const streamRef = useRef<MediaStream | null>(null);
  const chunksRef = useRef<Blob[]>([]);
  const stopTimerRef = useRef<number | null>(null);

  useEffect(() => {
    if (!hint) return;
    const id = setTimeout(() => setHint(null), 4500);
    return () => clearTimeout(id);
  }, [hint]);

  const stopStream = () => {
    streamRef.current?.getTracks().forEach((tr) => tr.stop());
    streamRef.current = null;
  };

  // Release the mic if the composer unmounts mid-recording.
  useEffect(
    () => () => {
      if (stopTimerRef.current !== null) window.clearTimeout(stopTimerRef.current);
      try {
        if (recorderRef.current?.state === "recording") recorderRef.current.stop();
      } catch {
        // recorder already stopped
      }
      stopStream();
    },
    [],
  );

  const finishRecording = async (mimeType: string) => {
    stopStream();
    if (stopTimerRef.current !== null) {
      window.clearTimeout(stopTimerRef.current);
      stopTimerRef.current = null;
    }
    const blob = new Blob(chunksRef.current, { type: mimeType || "audio/webm" });
    chunksRef.current = [];
    if (blob.size === 0) {
      setPhase("idle");
      return;
    }
    setPhase("transcribing");
    try {
      const text = (await transcribeAudio(blob, locale)).trim();
      if (text) {
        window.dispatchEvent(
          new CustomEvent("boom:voice-transcript", { detail: { text } }),
        );
      }
    } catch (err) {
      setHint(err instanceof Error ? err.message : String(err));
    } finally {
      setPhase("idle");
    }
  };

  const startRecording = async () => {
    if (
      !navigator.mediaDevices?.getUserMedia ||
      typeof MediaRecorder === "undefined"
    ) {
      setHint(t("composer.voiceUnsupported"));
      return;
    }
    let stream: MediaStream;
    try {
      stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    } catch {
      setHint(t("composer.voiceMicDenied"));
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
    setPhase("recording");
    stopTimerRef.current = window.setTimeout(() => {
      if (recorderRef.current?.state === "recording") recorderRef.current.stop();
    }, MAX_RECORD_MS);
  };

  const unavailable = status !== null && !status.available;

  const onClick = () => {
    if (phase === "transcribing") return;
    if (unavailable) {
      setHint((h) => (h ? null : t("composer.voiceUnavailable")));
      return;
    }
    if (phase === "recording") {
      recorderRef.current?.stop();
      return;
    }
    void startRecording();
  };

  const label =
    phase === "recording"
      ? t("composer.voiceStop")
      : phase === "transcribing"
        ? t("composer.voiceTranscribing")
        : unavailable
          ? t("composer.voiceUnavailable")
          : t("composer.voice");

  return (
    <div className="relative flex shrink-0 items-center">
      <button
        type="button"
        className={`gc-voice-btn${phase === "recording" ? " gc-voice-rec" : ""}${unavailable ? " gc-voice-off" : ""}`}
        onClick={onClick}
        aria-label={label}
        aria-pressed={phase === "recording"}
        aria-disabled={unavailable}
        title={label}
      >
        {phase === "transcribing" ? (
          <Loader2 size={16} aria-hidden="true" className="animate-spin" />
        ) : phase === "recording" ? (
          <Square size={14} aria-hidden="true" />
        ) : unavailable ? (
          <VolumeX size={16} aria-hidden="true" />
        ) : (
          <Mic size={16} aria-hidden="true" />
        )}
      </button>
      {hint && <div className="gc-voice-hint">{hint}</div>}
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
 * Compact provider chip INSIDE the composer's bottom bar (right side):
 * "antigra · Medium ▾" in small muted text, Claude-Code style. Clicking
 * opens the + menu's model list so the user can switch.
 */
export function ComposerProviderChip() {
  const [activeProvider, setActiveProvider] = useState<string | null>(null);
  const [activeModel, setActiveModel] = useState<string | null>(null);
  const [providerName, setProviderName] = useState<string | null>(null);
  const [effort, setEffort] = useState<string | null>(null);
  const { t } = useLanguage();

  useEffect(() => {
    const load = () => {
      fetch(`${API_BASE}/api/providers`)
        .then((r) => (r.ok ? r.json() : Promise.reject()))
        .then((body: { providers?: ProviderInfo[]; active?: string | null }) => {
          const activeId = body.active ?? null;
          setActiveProvider(activeId);
          if (activeId) {
            const p = (body.providers ?? []).find((x) => x.id === activeId);
            setActiveModel(
              (p as { saved_model?: string | null })?.saved_model ??
                p?.models[0] ??
                activeId,
            );
            setProviderName(p?.name ?? null);
            setEffort(p?.effort ?? null);
          } else {
            setActiveModel(null);
            setProviderName(null);
            setEffort(null);
          }
        })
        .catch(() => {});
    };
    load();
    const id = setInterval(load, 5000);
    return () => clearInterval(id);
  }, []);

  if (!activeProvider || !activeModel) return null;
  const shortProvider = (providerName ?? activeProvider).split(" (")[0];
  return (
    <button
      type="button"
      className="gc-provider-chip"
      onClick={() =>
        window.dispatchEvent(new CustomEvent("boom:open-model-menu"))
      }
      title={`${shortProvider} · ${activeModel}`}
    >
      <span className="gc-provider-model">{activeModel}</span>
      {effort && (
        <>
          <span className="gc-provider-dot" aria-hidden="true">·</span>
          <span>{t(effortLabelKey(effort as Effort))}</span>
        </>
      )}
      <ChevronDown size={11} aria-hidden="true" />
    </button>
  );
}

/**
 * Standalone model/effort pill for the chat header (Grok-style).
 * Clicking opens the same menu as the composer + button.
 */
export function HeaderModelPill() {
  const [open, setOpen] = useState(false);
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [activeProvider, setActiveProvider] = useState<string | null>(null);
  const [activeModel, setActiveModel] = useState<string | null>(null);
  const [providerName, setProviderName] = useState<string | null>(null);
  /** Provider-configured effort (Settings → Providers). Read-only here. */
  const [providerEffort, setProviderEffort] = useState<string | null>(null);
  const { t } = useLanguage();
  const [switching, setSwitching] = useState(false);
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const load = () => {
      fetch(`${API_BASE}/api/providers`)
        .then((r) => (r.ok ? r.json() : Promise.reject()))
        .then((body: { providers?: ProviderInfo[]; active?: string | null }) => {
          const activeId = body.active ?? null;
          setActiveProvider(activeId);
          if (activeId) {
            const p = (body.providers ?? []).find((x) => x.id === activeId);
            setProviders(body.providers ?? []);
            setActiveModel((p as { saved_model?: string | null })?.saved_model ?? p?.models[0] ?? activeId);
            setProviderName(p?.name ?? null);
            setProviderEffort(p?.effort ?? null);
          }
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

  const switchModel = async (providerId: string, model: string) => {
    if (switching) return;
    setSwitching(true);
    try {
      const res = await fetch(`${API_BASE}/api/providers/config`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ provider_id: providerId, api_key: "", model }),
      });
      if (res.ok) {
        setActiveProvider(providerId);
        setActiveModel(model);
        const p = providers.find((x) => x.id === providerId);
        setProviderName(p?.name ?? null);
      }
    } catch { /* ignore */ } finally { setSwitching(false); }
  };

  if (!activeModel) return null;

  return (
    <div ref={ref} className="relative">
      <button
        type="button"
        onClick={() => setOpen((o) => !o)}
        className="inline-flex items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1 text-xs text-[var(--text)] transition-colors hover:border-[var(--text)]"
        title={providerEffort ? `${providerName ?? ""} · ${t("composer.effortLevel")}: ${t(effortLabelKey(providerEffort as Effort))}` : (providerName ?? "")}
        aria-expanded={open}
      >
        <span className="max-w-[120px] truncate font-mono font-medium">{activeModel}</span>
        {providerName && providerName.toLowerCase() !== activeModel.toLowerCase() && (
          <span className="rounded bg-[var(--text)] px-1 py-px text-[10px] font-semibold text-[var(--bg)]">
            {providerName.split(" ")[0]}
          </span>
        )}
        {providerEffort && (
          <span className="capitalize text-[var(--muted)]">{t(effortLabelKey(providerEffort as Effort))}</span>
        )}
      </button>

      {open && (
        <div className="absolute left-0 top-full z-50 mt-2 w-72 overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--surface)] shadow-xl">
          <div className="px-3 py-2 text-[11px] font-semibold uppercase tracking-wide text-[var(--muted)]">
            {t("providers.model")}
          </div>
          <div className="max-h-48 overflow-y-auto p-1.5 pt-0">
            {providers.map((p) => (
              <div key={p.id}>
                <div className="px-2.5 pb-0.5 pt-1 text-[11px] font-medium text-[var(--muted)]">{p.name}</div>
                {p.models.length === 0 ? (
                  <div className="px-2.5 py-1.5 text-sm text-[var(--muted)]">
                    {p.id === activeProvider && activeModel ? <span className="font-mono text-[13px] text-[var(--text)]">{activeModel}</span> : t("composer.notConfigured")}
                  </div>
                ) : p.models.map((m) => {
                  const isActive = p.id === activeProvider && m === activeModel;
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
        </div>
      )}
    </div>
  );
}
