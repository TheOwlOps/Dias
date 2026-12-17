// DevelopMosConsole.tsx — the Develop Mos mode: an operations
// console in the Mos spirit (overview / activity / channels /
// doctor) over the same dias-core engine and the same bots.
// Normal mode is untouched; this shell only re-seats real panels
// Dias already has (BotActivityPanel, ChannelMonitor,
// BackendStatus) behind a Mos-style nav, plus a Doctor view that
// probes the backend and surfaces its recent stderr.
import { useCallback, useEffect, useState } from "react";
import {
  Activity,
  Gauge,
  HeartPulse,
  Radio,
  Wrench,
} from "lucide-react";
import { API_BASE } from "../lib/api";
import { useLanguage } from "../lib/language";
import type { Bot } from "../lib/types";
import BackendStatus from "./BackendStatus";
import { BotActivityPanel } from "./BotActivityPanel";
import { BotAvatar } from "./BotAvatar";
import { ChannelMonitor } from "./ChannelMonitor";
import { DiasiAvatar } from "./DiasiAvatar";

type ConsoleTab = "overview" | "activity" | "channels" | "doctor";

const TABS: Array<{ id: ConsoleTab; icon: typeof Gauge; labelKey: string }> = [
  { id: "overview", icon: Gauge, labelKey: "app.consoleOverview" },
  { id: "activity", icon: Activity, labelKey: "app.consoleActivity" },
  { id: "channels", icon: Radio, labelKey: "app.consoleChannels" },
  { id: "doctor", icon: HeartPulse, labelKey: "app.consoleDoctor" },
];

/** Doctor: live health probe + backend stderr tail (Tauri only). */
function DoctorPanel() {
  const [health, setHealth] = useState<"checking" | "ok" | "down">("checking");
  const [latencyMs, setLatencyMs] = useState<number | null>(null);
  const [stderr, setStderr] = useState<string>("");

  const probe = useCallback(async () => {
    setHealth("checking");
    const started = performance.now();
    try {
      const res = await fetch(`${API_BASE}/api/health`);
      setLatencyMs(Math.round(performance.now() - started));
      setHealth(res.ok ? "ok" : "down");
    } catch {
      setLatencyMs(null);
      setHealth("down");
    }
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      setStderr(await invoke<string>("get_backend_error"));
    } catch {
      setStderr("");
    }
  }, []);

  useEffect(() => {
    void probe();
    const timer = setInterval(() => void probe(), 10_000);
    return () => clearInterval(timer);
  }, [probe]);

  return (
    <div className="space-y-4">
      <div className="rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-4">
        <div className="flex items-center gap-3">
          <span
            className={`h-3 w-3 rounded-full ${
              health === "ok"
                ? "bg-emerald-400"
                : health === "down"
                  ? "bg-red-400"
                  : "bg-amber-400"
            }`}
          />
          <div>
            <div className="text-sm font-semibold text-[var(--text)]">
              dias-core {health === "ok" ? "OK" : health === "down" ? "DOWN" : "…"}
              {latencyMs !== null && (
                <span className="ml-2 font-normal text-[var(--muted)]">
                  {latencyMs}ms
                </span>
              )}
            </div>
            <div className="text-xs text-[var(--muted)]">{API_BASE}/api/health</div>
          </div>
          <button
            type="button"
            onClick={() => void probe()}
            className="ml-auto rounded-full border border-[var(--border)] px-3 py-1.5 text-xs text-[var(--muted)] hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
          >
            <Wrench size={13} className="mr-1 inline" />
            Probe
          </button>
        </div>
      </div>
      <BackendStatus />
      <div className="rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-4">
        <div className="mb-2 text-[13px] font-semibold text-[var(--text)]">
          Backend stderr
        </div>
        <pre className="max-h-80 overflow-auto whitespace-pre-wrap break-words rounded-xl bg-[var(--surface-2)] p-3 font-mono text-[11px] leading-relaxed text-[var(--muted)]">
          {stderr.trim() || "—"}
        </pre>
      </div>
    </div>
  );
}

export function DevelopMosConsole({
  bots,
  workingBotId,
  onExit,
}: {
  bots: Bot[];
  workingBotId: string | null;
  onExit: () => void;
}) {
  const { t } = useLanguage();
  const [tab, setTab] = useState<ConsoleTab>("overview");
  const [activityBotId, setActivityBotId] = useState<string | null>(null);
  const activityBot =
    bots.find((b) => b.id === activityBotId) ?? bots[0] ?? null;

  return (
    <div className="flex min-h-0 flex-1 overflow-hidden">
      {/* Console nav */}
      <nav
        className="flex w-[220px] shrink-0 flex-col gap-1 border-r border-[var(--border)] bg-[var(--surface)] p-3"
        aria-label={t("app.developMos")}
      >
        <div className="mb-3 flex items-center gap-2.5 px-2 pt-1">
          <DiasiAvatar size={34} status="thinking" alt="Diasi" />
          <div>
            <div className="text-sm font-bold leading-tight text-[var(--text)]">
              Develop Mos
            </div>
            <div className="text-[11px] leading-tight text-emerald-400">
              Dias console
            </div>
          </div>
        </div>
        {TABS.map(({ id, icon: Icon, labelKey }) => (
          <button
            key={id}
            type="button"
            onClick={() => setTab(id)}
            aria-current={tab === id ? "page" : undefined}
            className={`flex items-center gap-2.5 rounded-xl px-3 py-2 text-left text-[13px] transition-colors ${
              tab === id
                ? "bg-emerald-400/15 font-semibold text-emerald-300"
                : "text-[var(--muted)] hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
            }`}
          >
            <Icon size={16} />
            {t(labelKey)}
          </button>
        ))}
        <button
          type="button"
          onClick={onExit}
          className="mt-auto rounded-xl border border-[var(--border)] px-3 py-2 text-[13px] text-[var(--muted)] hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
        >
          ← {t("app.normalMode")}
        </button>
      </nav>

      {/* Console body */}
      <div className="min-w-0 flex-1 overflow-y-auto p-5">
        {tab === "overview" && (
          <div className="space-y-4">
            <BackendStatus />
            <div className="grid grid-cols-2 gap-3 lg:grid-cols-3">
              {bots.map((bot) => (
                <button
                  key={bot.id}
                  type="button"
                  onClick={() => {
                    setActivityBotId(bot.id);
                    setTab("activity");
                  }}
                  className="flex items-center gap-3 rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-3.5 text-left transition-colors hover:bg-[var(--surface-2)]"
                >
                  <BotAvatar
                    botId={bot.id}
                    avatarVariant={bot.avatar_variant}
                    name={bot.name}
                    emoji={bot.avatar_emoji}
                    size={44}
                    status={workingBotId === bot.id ? "working" : "idle"}
                    color={bot.avatar_color ?? undefined}
                  />
                  <div className="min-w-0">
                    <div className="truncate text-sm font-semibold text-[var(--text)]">
                      {bot.name}
                    </div>
                    <div className="truncate text-xs text-[var(--muted)]">
                      {workingBotId === bot.id
                        ? t("sidebar.working")
                        : bot.model || bot.provider_id || "—"}
                    </div>
                  </div>
                  <span
                    className={`ml-auto h-2.5 w-2.5 shrink-0 rounded-full ${
                      workingBotId === bot.id ? "bg-amber-400" : "bg-emerald-400"
                    }`}
                  />
                </button>
              ))}
            </div>
          </div>
        )}

        {tab === "activity" &&
          (activityBot ? (
            <div className="space-y-4">
              <div className="flex flex-wrap gap-2">
                {bots.map((bot) => (
                  <button
                    key={bot.id}
                    type="button"
                    onClick={() => setActivityBotId(bot.id)}
                    className={`flex items-center gap-2 rounded-full border px-3 py-1.5 text-xs transition-colors ${
                      bot.id === activityBot.id
                        ? "border-emerald-400/60 bg-emerald-400/15 font-semibold text-emerald-300"
                        : "border-[var(--border)] text-[var(--muted)] hover:bg-[var(--surface-2)]"
                    }`}
                  >
                    <BotAvatar
                      botId={bot.id}
                      avatarVariant={bot.avatar_variant}
                      name={bot.name}
                      emoji={bot.avatar_emoji}
                      size={20}
                      status="idle"
                      animated={false}
                    />
                    {bot.name}
                  </button>
                ))}
              </div>
              <BotActivityPanel botId={activityBot.id} />
            </div>
          ) : (
            <p className="text-sm text-[var(--muted)]">—</p>
          ))}

        {tab === "channels" && <ChannelMonitor />}
        {tab === "doctor" && <DoctorPanel />}
      </div>
    </div>
  );
}
