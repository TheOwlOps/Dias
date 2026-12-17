// SkydivePanel.tsx — Dias Skydive: real-time computer control in
// the spirit of ChatGPT Skydive (launched 2026-12-14). The owner
// speaks or types, the chosen bot drives THIS desktop with the
// desktop_* tools while the live screen preview streams here.
// Safety, mirroring Skydive: a big Stop button and Esc-Esc engage
// the global desktop kill-switch and cancel the turn; the bot is
// instructed to pause for review before sending messages or
// deleting files. Follow-ups steer the same session mid-flight.
import { useCallback, useEffect, useRef, useState } from "react";
import { AudioLines, GraduationCap, Mic, OctagonX, Play, RotateCcw, Send, Settings2, X } from "lucide-react";
import {
  cancelTurn,
  desktopStreamUrl,
  getApiToken,
  getDesktopElements,
  getDesktopStatus,
  skydiveSetTeach,
  skydiveStart,
  skydiveStatus,
  skydiveStop,
  type DesktopElementInfo,
  postChat,
  setDesktopKillSwitch,
  type DesktopPreview,
} from "../lib/api";
import { useLanguage } from "../lib/language";
import type { Bot } from "../lib/types";
import { BotAvatar } from "./BotAvatar";
import { DiasiAvatar } from "./DiasiAvatar";


const SKYDIVE_INSTRUCTION = `[Skydive session] You are controlling the owner's desktop in real time; the screen streams live to the owner. Do NOT guess pixels from screenshots: read the live accessibility tree with desktop_ui_tree (elements carry element_id), then act with desktop_click_element (exact center resolved by the core), desktop_type, desktop_windows, desktop_drag, desktop_clipboard. Re-read the tree after each action to confirm the new state. Work fast and narrate briefly. Pause and ask for review BEFORE sending any message, submitting any form, or deleting anything permanently. If the owner steers you with a follow-up, adjust immediately.

Instruction: `;

interface LogLine {
  role: "owner" | "bot" | "system";
  text: string;
}

export function SkydivePanel({
  bots,
  onClose,
}: {
  bots: Bot[];
  onClose: () => void;
}) {
  const { t } = useLanguage();
  const [botId, setBotId] = useState<string | null>(bots[0]?.id ?? null);
  const [preview, setPreview] = useState<DesktopPreview | null>(null);
  const [previewError, setPreviewError] = useState<string | null>(null);
  const [input, setInput] = useState("");
  const [busy, setBusy] = useState(false);
  const [stopped, setStopped] = useState(false);
  const [listening, setListening] = useState(false);
  const [voiceMode, setVoiceMode] = useState(false);
  const voiceModeRef = useRef(false);
  const pending = useRef("");
  const turn = useRef<string | undefined>(undefined);
  const halted = useRef(false);
  const [ready, setReady] = useState(false);
  const [step, setStep] = useState("");
  const [target, setTarget] = useState("");
  const busyRef = useRef(false);
  const [log, setLog] = useState<LogLine[]>([]);
  const [teach, setTeach] = useState(false);
  const [showSettings, setShowSettings] = useState(false);
  const [elements, setElements] = useState<DesktopElementInfo[]>([]);
  const [frameSeq, setFrameSeq] = useState(0);
  const [elapsed, setElapsed] = useState(0);
  const [sessionInfo, setSessionInfo] = useState<{ actions: number; blocked: number }>({ actions: 0, blocked: 0 });
  const [mouseSpeed, setMouseSpeed] = useState(
    () => localStorage.getItem("dias.skydive.mouseSpeed") ?? "balanced",
  );
  const [customInstructions, setCustomInstructions] = useState(
    () => localStorage.getItem("dias.skydive.customInstructions") ?? "",
  );
  const startedRef = useRef(Date.now());
  const inputRef = useRef<HTMLInputElement>(null);
  const sessionRef = useRef<string | undefined>(undefined);
  const escRef = useRef(0);
  const recognitionRef = useRef<{ stop: () => void } | null>(null);

  const bot = bots.find((b) => b.id === botId) ?? bots[0] ?? null;

  // Live screen stream only (SSE over the core's continuous
  // capture process). No screenshot polling: if the stream drops,
  // reconnect; the waiting state says so plainly.
  useEffect(() => {
    let alive = true;
    let source: EventSource | null = null;
    let retry: ReturnType<typeof setTimeout> | null = null;
    const connect = async () => {
      try {
        const token = await getApiToken();
        if (!alive) return;
        source = new EventSource(desktopStreamUrl(token || undefined));
        source.addEventListener("frame", (ev) => {
          try {
            const frame = JSON.parse((ev as MessageEvent).data) as DesktopPreview & { seq?: number };
            if (alive) {
              setPreview(frame);
              setPreviewError(null);
              if (frame.seq) setFrameSeq(frame.seq);
            }
          } catch {
            /* malformed frame: skip, next one follows */
          }
        });
        source.onerror = () => {
          source?.close();
          if (alive) {
            setPreview(null);
            setPreviewError(t("app.skydiveWaitingScreen"));
            retry = setTimeout(() => void connect(), 1500);
          }
        };
      } catch {
        if (alive) retry = setTimeout(() => void connect(), 1500);
      }
    };
    void connect();
    return () => {
      alive = false;
      source?.close();
      if (retry) clearTimeout(retry);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    const timer = setInterval(
      () => setElapsed(Math.floor((Date.now() - startedRef.current) / 1000)),
      1000,
    );
    return () => clearInterval(timer);
  }, []);

  const report = useCallback((error: unknown) => {
    setLog((prev) => [...prev, { role: "system", text: String(error) }]);
  }, []);

  // Serialize session changes so a late Stop cannot close the next bot's session.
  const sessionChange = useRef(Promise.resolve());
  useEffect(() => {
    if (!bot) return;
    let alive = true;
    setReady(false);
    halted.current = false;
    sessionChange.current = sessionChange.current.then(async () => {
      if (!alive) return;
      const { paused } = await getDesktopStatus();
      if (!alive) return;
      const session = await skydiveStart(bot.id, teach);
      if (!alive) return;
      if (!session.active || session.teach !== teach) throw Error("Skydive session unavailable");
      halted.current ||= paused;
      setStopped(halted.current);
      setReady(true);
    }).catch(report);
    return () => {
      alive = false;
      halted.current = true;
      pending.current = "";
      voiceModeRef.current = false;
      recognitionRef.current?.stop();
      window.speechSynthesis?.cancel();
      if (busyRef.current) {
        void setDesktopKillSwitch(true).catch(report);
        if (turn.current) void cancelTurn({ turn_id: turn.current });
      }
      sessionChange.current = sessionChange.current.then(async () => {
        await skydiveStop();
      }).catch(report);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [bot?.id]);

  const changeTeach = async () => {
    setReady(false);
    setTarget("");
    try {
      const session = await skydiveSetTeach(!teach);
      if (!session.active || session.teach === teach) throw Error("Skydive mode unavailable");
      setTeach(session.teach);
      setReady(true);
    } catch (e) {
      report(e);
    }
  };

  useEffect(() => {
    const timer = setInterval(() => {
      void skydiveStatus()
        .then((info) => setSessionInfo({ actions: info.actions, blocked: info.blocked }))
        .catch(() => {});
    }, 2000);
    return () => clearInterval(timer);
  }, []);

  useEffect(() => {
    if (!teach || !target) return;
    let alive = true;
    const load = async () => {
      try {
        const els = await getDesktopElements();
        if (alive) setElements(els);
      } catch {
        /* overlay is best-effort */
      }
    };
    void load();
    return () => {
      alive = false;
    };
  }, [teach, target]);

  const stop = useCallback(async () => {
    if (halted.current) return;
    halted.current = true;
    pending.current = "";
    voiceModeRef.current = false;
    setVoiceMode(false);
    recognitionRef.current?.stop();
    setListening(false);
    window.speechSynthesis?.cancel();
    setStopped(true);
    if (turn.current) void cancelTurn({ turn_id: turn.current });
    try {
      await setDesktopKillSwitch(true);
    } catch (e) {
      report(e);
    }
    setLog((prev) => [...prev, { role: "system", text: t("app.skydiveStopped") }]);
  }, [report, t]);

  // Esc twice within a second stops the session (Skydive parity).
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "d") {
        e.preventDefault();
        inputRef.current?.focus();
        return;
      }
      if (e.key !== "Escape") return;
      const now = Date.now();
      if (!e.repeat && now - escRef.current < 1000) void stop();
      escRef.current = now;
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [stop]);

  const resume = async () => {
    try {
      if ((await setDesktopKillSwitch(false)).paused) return;
      halted.current = false;
    } catch (e) {
      report(e);
      return;
    }
    setStopped(false);
  };

  const send = async (override?: string) => {
    const text = (override ?? input).trim();
    if (!text || !bot || !ready || halted.current) return;
    setInput("");
    if (busyRef.current) {
      // Only interrupt this panel's turn, never another chat with the same bot.
      if (!pending.current && turn.current) void cancelTurn({ turn_id: turn.current });
      pending.current = text;
      return;
    }
    setTarget("");
    busyRef.current = true;
    setBusy(true);
    setLog((prev) => [...prev, { role: "owner", text }]);
    try {
      const settingsNote = [
        mouseSpeed !== "balanced"
          ? `Mouse/action speed: ${mouseSpeed}.`
          : "",
        customInstructions.trim()
          ? `Owner custom instructions: ${customInstructions.trim()}`
          : "",
        teach
          ? "TEACH MODE: do not act. Explain where to click and name the exact element (desktop_ui_tree element_id + name) so the overlay can highlight it."
          : "",
      ]
        .filter(Boolean)
        .join("\n");
      const reply = await postChat({
        prompt: SKYDIVE_INSTRUCTION + (settingsNote ? settingsNote + "\n\n" : "") + text,
        bot_id: bot.id,
        session_id: sessionRef.current,
      }, (status) => {
        if (status.turn_id && !turn.current) {
          turn.current = status.turn_id;
          if (pending.current || halted.current) void cancelTurn({ turn_id: status.turn_id });
        }
        if (status.detail?.startsWith("desktop_")) setStep(status.detail);
      });
      if (halted.current) return;
      sessionRef.current = reply.session_id || sessionRef.current;
      if (pending.current) return;
      if (teach) setTarget(reply.reply.match(/\be\d+-[a-f0-9]+\b/i)?.[0] ?? "");
      const response = teach ? reply.reply.replace(/\s*\(?\be\d+-[a-f0-9]+\b\)?/gi, "") : reply.reply;
      setLog((prev) => [...prev, { role: "bot", text: response }]);
      if (voiceModeRef.current && "speechSynthesis" in window) {
        window.speechSynthesis.cancel();
        window.speechSynthesis.speak(new SpeechSynthesisUtterance(response));
      }
    } catch (e) {
      if (!halted.current && !pending.current) report(e);
    } finally {
      turn.current = undefined;
      busyRef.current = false;
      setBusy(false);
      setStep("");
      const next = pending.current;
      pending.current = "";
      if (next && !halted.current) void send(next);
    }
  };

  const toggleMic = () => {
    if (listening) {
      recognitionRef.current?.stop();
      setListening(false);
      return;
    }
    const Ctor =
      (window as unknown as { SpeechRecognition?: unknown }).SpeechRecognition ??
      (window as unknown as { webkitSpeechRecognition?: unknown })
        .webkitSpeechRecognition;
    if (!Ctor) {
      setLog((prev) => [...prev, { role: "system", text: t("app.skydiveNoMic") }]);
      return;
    }
    const rec = new (Ctor as new () => {
      lang: string;
      continuous: boolean;
      interimResults: boolean;
      onresult:
        | ((e: {
            resultIndex: number;
            results: ArrayLike<ArrayLike<{ transcript: string }> & { isFinal: boolean }>;
          }) => void)
        | null;
      onend: (() => void) | null;
      start: () => void;
      stop: () => void;
    })();
    rec.interimResults = true;
    rec.continuous = voiceModeRef.current;
    rec.onresult = (e) => {
      if (halted.current) return;
      let interim = "";
      for (let i = e.resultIndex; i < e.results.length; i++) {
        const result = e.results[i];
        const transcript = result[0]?.transcript ?? "";
        if (result.isFinal && voiceModeRef.current) {
          // Hands-free: a finished sentence is an instruction.
          setInput("");
          void send(transcript);
        } else {
          interim += transcript;
        }
      }
      if (interim) setInput(interim);
    };
    rec.onend = () => {
      setListening(false);
      // Hands-free loop: keep listening until voice mode ends.
      if (voiceModeRef.current) {
        setTimeout(() => {
          if (voiceModeRef.current) toggleMic();
        }, 250);
      }
    };
    recognitionRef.current = rec;
    setListening(true);
    rec.start();
  };

  return (
    <div
      className="fixed inset-0 z-50 flex flex-col bg-black/85 p-4 backdrop-blur-sm"
      role="dialog"
      aria-modal="true"
      aria-label="Skydive"
    >
      <div className="mb-3 flex items-center gap-3">
        <DiasiAvatar size={36} status={busy ? "thinking" : "waving"} alt="Diasi" />
        <div>
          <div className="text-base font-bold leading-tight text-white">
            Skydive
          </div>
          <div className="text-xs leading-tight text-white/60">
            {t("app.skydiveTagline")}
          </div>
        </div>
        <div className="ml-4 flex flex-wrap gap-1.5">
          {bots.map((b) => (
            <button
              key={b.id}
              disabled={busy || voiceMode || listening || !ready}
              type="button"
              onClick={() => {
                setLog([]);
                setTarget("");
                setBotId(b.id);
                sessionRef.current = undefined;
              }}
              className={`flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-xs transition-colors ${
                bot?.id === b.id
                  ? "border-sky-400/70 bg-sky-400/20 font-semibold text-sky-200"
                  : "border-white/20 text-white/70 hover:bg-white/10"
              }`}
            >
              <BotAvatar
                botId={b.id}
                avatarVariant={b.avatar_variant}
                name={b.name}
                emoji={b.avatar_emoji}
                size={18}
                status="idle"
                animated={false}
              />
              {b.name}
            </button>
          ))}
        </div>
        <button
          type="button"
          disabled={busy || !ready || listening || voiceMode}
          aria-pressed={teach}
          onClick={() => void changeTeach()}
          title={t("app.skydiveTeach")}
          className={`ml-2 flex items-center gap-1.5 rounded-full border px-3 py-1.5 text-xs transition-colors ${
            teach
              ? "border-amber-400/70 bg-amber-400/20 font-semibold text-amber-200"
              : "border-white/20 text-white/70 hover:bg-white/10"
          }`}
        >
          <GraduationCap size={14} />
          {t("app.skydiveTeach")}
        </button>
        <button
          type="button"
          onClick={() => setShowSettings((v) => !v)}
          aria-label={t("app.skydiveSettings")}
          className="flex h-8 w-8 items-center justify-center rounded-lg text-white/70 hover:bg-white/10 hover:text-white"
        >
          <Settings2 size={16} />
        </button>
        <button
          type="button"
          onClick={() => {
            sessionRef.current = undefined;
            setLog([]);
            setTarget("");
            startedRef.current = Date.now();
          }}
          disabled={busy}
          title={t("app.skydiveResetMemory")}
          className="flex h-8 w-8 items-center justify-center rounded-lg text-white/70 hover:bg-white/10 hover:text-white"
        >
          <RotateCcw size={15} />
        </button>
        <button
          type="button"
          onClick={onClose}
          aria-label={t("common.close")}
          className="ml-auto flex h-8 w-8 items-center justify-center rounded-lg text-white/70 hover:bg-white/10 hover:text-white"
        >
          <X size={17} />
        </button>
      </div>

      {showSettings && (
        <div className="mb-3 flex flex-wrap items-center gap-3 rounded-2xl border border-white/15 bg-white/5 px-4 py-3 text-xs text-white/80">
          <label className="flex items-center gap-2">
            {t("app.skydiveMouseSpeed")}
            <select
              value={mouseSpeed}
              onChange={(e) => {
                setMouseSpeed(e.target.value);
                localStorage.setItem("dias.skydive.mouseSpeed", e.target.value);
              }}
              className="rounded-lg border border-white/20 bg-black/40 px-2 py-1 text-white"
            >
              <option value="deliberate">Deliberate</option>
              <option value="balanced">Balanced</option>
              <option value="fast">Fast</option>
            </select>
          </label>
          <label className="flex min-w-[260px] flex-1 items-center gap-2">
            {t("app.skydiveCustomInstructions")}
            <input
              value={customInstructions}
              onChange={(e) => {
                setCustomInstructions(e.target.value);
                localStorage.setItem(
                  "dias.skydive.customInstructions",
                  e.target.value,
                );
              }}
              placeholder="Use Apple Mail…"
              className="min-w-0 flex-1 rounded-lg border border-white/20 bg-black/40 px-2 py-1 text-white outline-none placeholder:text-white/30"
            />
          </label>
        </div>
      )}

      <div className="flex min-h-0 flex-1 gap-3">
        {/* Live screen */}
        <div className="relative min-w-0 flex-1 overflow-hidden rounded-2xl border border-white/15 bg-black">
          {preview?.image_base64 ? (
            <img
              src={`data:${preview.mime};base64,${preview.image_base64}`}
              alt=""
              className="h-full w-full object-contain"
              draggable={false}
            />
          ) : (
            <div className="flex h-full items-center justify-center p-6 text-center text-sm text-white/50">
              {previewError ?? t("app.skydiveWaitingScreen")}
            </div>
          )}
          {teach && preview && target && (
            <svg className="pointer-events-none absolute inset-0 h-full w-full"
              viewBox={`0 0 ${preview.width} ${preview.height}`} preserveAspectRatio="xMidYMid meet">
              {elements.filter((el) => el.element_id === target).map(({ bounds: [x, y, w, h], name }) => (
                <g key={target}>
                  <rect x={x} y={y} width={w} height={h} rx={7} stroke="#fbbf24"
                    strokeWidth={3} vectorEffect="non-scaling-stroke" fill="#fbbf2420" />
                  <circle cx={x} cy={y} r={10} fill="#fbbf24" />
                  <title>{name}</title>
                </g>
              ))}
            </svg>
          )}
          <span className="absolute left-3 top-3 flex items-center gap-1.5 rounded-full bg-black/60 px-2.5 py-1 text-[11px] font-semibold text-white">
            <span className={`h-2 w-2 rounded-full ${stopped ? "bg-red-400" : "bg-emerald-400"}`} />
            {stopped ? t("app.skydiveStopped") : !preview ? t("app.skydiveWaitingScreen") : `LIVE · ${Math.floor(elapsed / 60)}:${String(elapsed % 60).padStart(2, "0")} · #${frameSeq} · ✓ ${sessionInfo.actions}${sessionInfo.blocked ? ` · ⊘ ${sessionInfo.blocked}` : ""}`}
          </span>
        </div>

        {/* Session log */}
        <div className="hidden w-[320px] shrink-0 flex-col gap-2 overflow-y-auto rounded-2xl border border-white/15 bg-white/5 p-3 md:flex">
          {log.length === 0 && (
            <p className="text-xs leading-relaxed text-white/50">
              {t("app.skydiveHint")}
            </p>
          )}
          {log.map((line, i) => (
            <div
              key={i}
              className={`rounded-xl px-3 py-2 text-[13px] leading-relaxed ${
                line.role === "owner"
                  ? "self-end bg-sky-500/25 text-sky-100"
                  : line.role === "bot"
                    ? "self-start bg-white/10 text-white/90"
                    : "self-center bg-red-500/20 text-red-200"
              }`}
            >
              {line.text}
            </div>
          ))}
          {busy && (
            <div className="self-start rounded-xl bg-white/10 px-3 py-2 text-[13px] text-white/70">
              {bot?.name} · {step || t("chat.thinking")} …
            </div>
          )}
        </div>
      </div>

      {/* Command bar */}
      <div className="mt-3 flex items-center gap-2">
        {stopped ? (
          <button
            type="button"
            disabled={busy}
            onClick={() => void resume()}
            className="flex items-center gap-1.5 rounded-full bg-emerald-500 px-4 py-2.5 text-sm font-semibold text-white hover:bg-emerald-400"
          >
            <Play size={15} />
            {t("app.skydiveResume")}
          </button>
        ) : (
          <button
            type="button"
            onClick={() => void stop()}
            className="flex items-center gap-1.5 rounded-full bg-red-500 px-4 py-2.5 text-sm font-semibold text-white hover:bg-red-400"
          >
            <OctagonX size={15} />
            {t("app.skydiveStop")}
          </button>
        )}
        <button
          type="button"
          onClick={() => {
            const next = !voiceMode;
            setVoiceMode(next);
            voiceModeRef.current = next;
            if (next && !listening) toggleMic();
            if (!next) {
              recognitionRef.current?.stop();
              setListening(false);
              if ("speechSynthesis" in window) window.speechSynthesis.cancel();
            }
          }}
          disabled={stopped || !ready}
          title={t("app.skydiveVoiceMode")}
          className={`flex items-center gap-1.5 rounded-full border px-3 py-2.5 text-xs transition-colors ${
            voiceMode
              ? "border-sky-400/70 bg-sky-400/20 font-semibold text-sky-200"
              : "border-white/20 text-white/80 hover:bg-white/10"
          }`}
        >
          <AudioLines size={15} />
          {t("app.skydiveVoiceMode")}
        </button>
        <button
          type="button"
          disabled={stopped || !ready}
          onClick={toggleMic}
          aria-label="Micro"
          className={`flex h-10 w-10 shrink-0 items-center justify-center rounded-full border transition-colors ${
            listening
              ? "border-red-400 bg-red-500/25 text-red-200"
              : "border-white/20 text-white/80 hover:bg-white/10"
          }`}
        >
          <Mic size={16} />
        </button>
        <input
          disabled={stopped || !ready}
          ref={inputRef}
          value={input}
          onChange={(e) => setInput(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.nativeEvent.isComposing) void send();
          }}
          placeholder={t("app.skydivePlaceholder")}
          className="min-w-0 flex-1 rounded-full border border-white/20 bg-white/10 px-4 py-2.5 text-sm text-white outline-none placeholder:text-white/40 focus:border-sky-400/70"
        />
        <button
          type="button"
          onClick={() => void send()}
          disabled={!ready || !input.trim() || stopped}
          className="flex items-center gap-1.5 rounded-full bg-sky-500 px-4 py-2.5 text-sm font-semibold text-white hover:bg-sky-400 disabled:opacity-40"
        >
          <Send size={15} />
          {t("chat.sendMessage")}
        </button>
      </div>
    </div>
  );
}
