// SkydivePanel.tsx — Dias Skydive: real-time computer control in
// the spirit of ChatGPT Skydive (launched 2026-12-14). The owner
// speaks or types, the chosen bot drives THIS desktop with the
// desktop_* tools while the live screen preview streams here.
// Safety, mirroring Skydive: a big Stop button and Esc-Esc engage
// the global desktop kill-switch and cancel the turn; the bot is
// instructed to pause for review before sending messages or
// deleting files. Follow-ups steer the same session mid-flight.
import { useCallback, useEffect, useRef, useState } from "react";
import { Mic, OctagonX, Play, Send, X } from "lucide-react";
import {
  cancelTurn,
  captureDesktopPreview,
  desktopStreamUrl,
  getApiToken,
  postChat,
  setDesktopKillSwitch,
  type DesktopPreview,
} from "../lib/api";
import { useLanguage } from "../lib/language";
import type { Bot } from "../lib/types";
import { BotAvatar } from "./BotAvatar";
import { DiasiAvatar } from "./DiasiAvatar";

const PREVIEW_POLL_MS = 800; // fallback only; primary path is the SSE stream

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
  const [log, setLog] = useState<LogLine[]>([]);
  const sessionRef = useRef<string | undefined>(undefined);
  const escRef = useRef(0);
  const recognitionRef = useRef<{ stop: () => void } | null>(null);

  const bot = bots.find((b) => b.id === botId) ?? bots[0] ?? null;

  // Live screen stream (SSE): frames arrive as the desktop
  // changes — no screenshot polling. Falls back to preview
  // polling only if the stream cannot open.
  useEffect(() => {
    let alive = true;
    let source: EventSource | null = null;
    let pollTimer: ReturnType<typeof setInterval> | null = null;
    const startPolling = () => {
      if (pollTimer) return;
      const tick = async () => {
        try {
          const shot = await captureDesktopPreview();
          if (alive) {
            setPreview(shot);
            setPreviewError(null);
          }
        } catch (e) {
          if (alive) setPreviewError(e instanceof Error ? e.message : String(e));
        }
      };
      void tick();
      pollTimer = setInterval(() => void tick(), PREVIEW_POLL_MS);
    };
    void (async () => {
      try {
        const token = await getApiToken();
        if (!alive) return;
        source = new EventSource(desktopStreamUrl(token || undefined));
        source.addEventListener("frame", (ev) => {
          try {
            const frame = JSON.parse((ev as MessageEvent).data) as DesktopPreview;
            if (alive) {
              setPreview(frame);
              setPreviewError(null);
            }
          } catch {
            /* malformed frame: skip, next one follows */
          }
        });
        source.onerror = () => {
          source?.close();
          if (alive) startPolling();
        };
      } catch {
        if (alive) startPolling();
      }
    })();
    return () => {
      alive = false;
      source?.close();
      if (pollTimer) clearInterval(pollTimer);
    };
  }, []);

  const stop = useCallback(async () => {
    setStopped(true);
    try {
      await setDesktopKillSwitch(true);
    } catch {
      /* kill-switch best effort; cancel below still applies */
    }
    if (bot) await cancelTurn({ bot_id: bot.id });
    setLog((prev) => [...prev, { role: "system", text: t("app.skydiveStopped") }]);
  }, [bot, t]);

  // Esc twice within a second stops the session (Skydive parity).
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      const now = Date.now();
      if (now - escRef.current < 1000) void stop();
      escRef.current = now;
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [stop]);

  const resume = async () => {
    try {
      await setDesktopKillSwitch(false);
    } catch {
      /* surfaced by the next action failing */
    }
    setStopped(false);
  };

  const send = async () => {
    const text = input.trim();
    if (!text || !bot || busy) return;
    setInput("");
    setBusy(true);
    setLog((prev) => [...prev, { role: "owner", text }]);
    try {
      const reply = await postChat({
        prompt: SKYDIVE_INSTRUCTION + text,
        bot_id: bot.id,
        session_id: sessionRef.current,
      });
      sessionRef.current = reply.session_id || sessionRef.current;
      setLog((prev) => [...prev, { role: "bot", text: reply.reply }]);
    } catch (e) {
      setLog((prev) => [
        ...prev,
        { role: "system", text: e instanceof Error ? e.message : String(e) },
      ]);
    } finally {
      setBusy(false);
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
      interimResults: boolean;
      onresult: ((e: { results: ArrayLike<ArrayLike<{ transcript: string }>> }) => void) | null;
      onend: (() => void) | null;
      start: () => void;
      stop: () => void;
    })();
    rec.interimResults = true;
    rec.onresult = (e) => {
      const transcript = Array.from(e.results)
        .map((r) => r[0]?.transcript ?? "")
        .join("");
      setInput(transcript);
    };
    rec.onend = () => setListening(false);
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
              type="button"
              onClick={() => {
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
          onClick={onClose}
          aria-label={t("common.close")}
          className="ml-auto flex h-8 w-8 items-center justify-center rounded-lg text-white/70 hover:bg-white/10 hover:text-white"
        >
          <X size={17} />
        </button>
      </div>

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
          <span className="absolute left-3 top-3 flex items-center gap-1.5 rounded-full bg-black/60 px-2.5 py-1 text-[11px] font-semibold text-white">
            <span className={`h-2 w-2 rounded-full ${stopped ? "bg-red-400" : "bg-emerald-400"}`} />
            {stopped ? t("app.skydiveStopped") : "LIVE"}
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
              {bot?.name} …
            </div>
          )}
        </div>
      </div>

      {/* Command bar */}
      <div className="mt-3 flex items-center gap-2">
        {stopped ? (
          <button
            type="button"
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
          value={input}
          onChange={(e) => setInput(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") void send();
          }}
          placeholder={t("app.skydivePlaceholder")}
          className="min-w-0 flex-1 rounded-full border border-white/20 bg-white/10 px-4 py-2.5 text-sm text-white outline-none placeholder:text-white/40 focus:border-sky-400/70"
        />
        <button
          type="button"
          onClick={() => void send()}
          disabled={busy || !input.trim() || stopped}
          className="flex items-center gap-1.5 rounded-full bg-sky-500 px-4 py-2.5 text-sm font-semibold text-white hover:bg-sky-400 disabled:opacity-40"
        >
          <Send size={15} />
          {t("chat.sendMessage")}
        </button>
      </div>
    </div>
  );
}
