/**
 * BotPanel — right-side info panel shown when chatting with a bot.
 *
 * Grok-style layout (Son, 2026-10-26): share + close icons top-right,
 * a big centred avatar with the bot's name and label under it, then
 * three small tabs — Details (instructions, model, channels,
 * routines), Library (skills, allowed tools) and Computer (screen,
 * machine folders). One content area, no stacked cards. Inline
 * editing lives in Details; a bot's avatar look is NOT editable
 * here — it is the bot's stored identity.
 */
import { useCallback, useEffect, useState } from "react";
import { X, Settings2, Radio, Check, Share2, FolderOpen, Trash2, Clock, Monitor, Plus } from "lucide-react";
import type { Bot, BotDraft } from "../lib/types";
import { updateBot, API_BASE, getBrowserStatus, type BrowserBotStatus } from "../lib/api";
import { useLanguage } from "../lib/language";
import { formatSmartTime } from "../lib/formatTime";
import ShareTemplateDialog from "./ShareTemplateDialog";
import { BrowserViewPanel, type BrowserViewMode } from "./BrowserViewPanel";
import { BotAvatar } from "./BotAvatar";
import "./BotPanel.css";

export interface BotPanelProps {
  bot: Bot;
  onClose(): void;
  /** Called after the bot is updated — parent refreshes the roster. */
  onBotUpdated(bot: Bot): void;
}

/** Editor field values backing the BotPanel edit form. */
export interface BotEditFields {
  name: string;
  description: string;
  systemPrompt: string;
  providerId: string;
  model: string;
}

/**
 * Build the PUT /api/bots/{id} draft for an edit-save. Fields the panel
 * does not edit (avatar, tools, channel bindings) round-trip from the
 * bot unchanged. Provider/model come from the editor state, which the
 * panel seeds from the bot (`bot.provider_id ?? ""`), so a save that
 * never touched them sends the bot's pinned values back verbatim —
 * sending "" instead would clear the pin (storage treats an empty
 * string as an explicit clear). Exported for tests.
 */
export function buildBotEditDraft(bot: Bot, fields: BotEditFields): BotDraft {
  return {
    name: fields.name.trim(),
    description: fields.description.trim(),
    system_prompt: fields.systemPrompt,
    avatar_emoji: bot.avatar_emoji ?? "",
    avatar_variant: bot.avatar_variant ?? null,
    avatar_color: bot.avatar_color ?? null,
    allowed_tools: bot.allowed_tools ?? [],
    denied_tools: bot.denied_tools ?? [],
    channel_bindings: bot.channel_bindings ?? [],
    provider_id: fields.providerId || "",
    model: fields.model.trim() || "",
  };
}

function Chip({ label }: { label: string }) {
  return <span className="botpanel-chip">{label}</span>;
}


/**
 * Granted folders — the user's exception to the bot's machine jail
 * (NativeSandbox). The bot works inside its own machine workspace;
 * folders listed here are the only outside places its file/shell
 * tools may touch. Backed by GET/PUT /api/bots/{id}/machine-grants.
 */
interface CronJobView {
  id: string;
  name?: string | null;
  prompt: string;
  schedule:
    | {
        EveryMinutes?: { minutes?: number };
        DailyAt?: { time?: string };
        WeeklyAt?: { weekdays?: number[]; time?: string };
      }
    | { kind?: string; minutes?: number; time?: string; weekdays?: number[] };
  enabled: boolean;
  last_run_at?: number | null;
  next_run_at?: number | null;
  disabled_reason?: string | null;
}

/** Schedule shapes accepted by POST /api/bots/{id}/crons. */
type RoutineSchedule =
  | { kind: "daily_at"; time: string }
  | { kind: "every_minutes"; minutes: number }
  | { kind: "weekly_at"; weekdays: number[]; time: string };

/** Next-run label: clock time today, short date + time beyond that.
 *  (formatSmartTime is past-only — it renders "" for future times.) */
function formatNextRun(epochSec: number): string {
  const d = new Date(epochSec * 1000);
  const now = new Date();
  const sameDay =
    d.getFullYear() === now.getFullYear() &&
    d.getMonth() === now.getMonth() &&
    d.getDate() === now.getDate();
  const time = d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  return sameDay
    ? time
    : `${d.toLocaleDateString([], { month: "short", day: "numeric" })} ${time}`;
}

type TranslateFn = (k: string, p?: Record<string, string | number>) => string;

/** Weekday list in words, compressing runs of 3+ into "Mon–Fri". */
function formatDays(days: number[], t: TranslateFn): string {
  const uniq = [...new Set(days.filter((d) => d >= 1 && d <= 7))].sort((a, b) => a - b);
  if (uniq.length === 0) return "";
  const label = (d: number) => t(`bot.routines.day${d}`);
  const parts: string[] = [];
  let i = 0;
  while (i < uniq.length) {
    let j = i;
    while (j + 1 < uniq.length && uniq[j + 1] === uniq[j] + 1) j++;
    if (j - i + 1 >= 3) parts.push(`${label(uniq[i])}–${label(uniq[j])}`);
    else for (let k = i; k <= j; k++) parts.push(label(uniq[k]));
    i = j + 1;
  }
  return parts.join(", ");
}

function scheduleText(job: CronJobView, t: TranslateFn): string {
  // The core serializes schedules internally tagged:
  // {kind:"every_minutes",minutes} | {kind:"daily_at",time} |
  // {kind:"weekly_at",weekdays,time} — with PascalCase variants in
  // some payloads; defend against both, like the original code did.
  const sch = job.schedule as {
    kind?: string;
    minutes?: number;
    time?: string;
    weekdays?: number[];
    EveryMinutes?: { minutes?: number };
    DailyAt?: { time?: string };
    WeeklyAt?: { weekdays?: number[]; time?: string };
  };
  const minutes = sch.kind === "every_minutes" ? sch.minutes : sch.EveryMinutes?.minutes;
  const time = sch.kind === "daily_at" ? sch.time : sch.DailyAt?.time;
  const weekdays = sch.kind === "weekly_at" ? sch.weekdays : sch.WeeklyAt?.weekdays;
  const weeklyTime = sch.kind === "weekly_at" ? sch.time : sch.WeeklyAt?.time;
  if (minutes != null) return t("bot.routines.every", { n: minutes });
  if (weekdays && weekdays.length > 0 && weeklyTime) {
    return t("bot.routines.weekly", { days: formatDays(weekdays, t), time: weeklyTime });
  }
  if (time) return t("bot.routines.daily", { time });
  return "";
}

/** The four real states a bot's computer can be in, for the screen card. */
export type BotScreenStateKind = "live-page" | "live-nopage" | "cold" | "none";

/** Render-ready view of one bot's computer state, derived purely
 *  from its (merged) pool-status entry. Exported for tests. */
export interface BotScreenState {
  kind: BotScreenStateKind;
  /** Open page's title (live-page only; null → fall back to the URL). */
  title: string | null;
  url: string | null;
  /** Epoch ms of last activity (live `used_at_ms`, cold saved-session mtime). */
  lastActiveMs: number | null;
  /** Pending help-request reason, when the bot asked the user for help. */
  helpReason: string | null;
  /** True while a human holds control of this bot's browser. */
  controlHeld: boolean;
}

/**
 * Map a merged `BrowserBotStatus` entry (live entries from the
 * sidecar, cold entries synthesized by `parseBrowserStatus`) onto
 * the card's states: live with a page, live without one, cold with
 * a saved profile, or no entry at all (never browsed — nothing
 * saved). A missing entry is "none", NOT cold: cold requires the
 * sidecar to report a profile on disk.
 */
export function botScreenState(status: BrowserBotStatus | null): BotScreenState {
  if (status == null) {
    return {
      kind: "none",
      title: null,
      url: null,
      lastActiveMs: null,
      helpReason: null,
      controlHeld: false,
    };
  }
  const kind: BotScreenStateKind =
    status.tier === "cold" ? "cold" : status.has_page ? "live-page" : "live-nopage";
  return {
    kind,
    title:
      typeof status.title === "string" && status.title.trim() !== ""
        ? status.title
        : null,
    url: status.last_url ?? null,
    lastActiveMs: status.used_at_ms ?? status.last_active_ms ?? null,
    helpReason: status.help?.reason ?? null,
    controlHeld: status.control_held === true,
  };
}

/**
 * Screen card — Grok Bot's "<Bot>'s screen" panel pattern. Collapsed
 * it is a thumbnail-style status area fed by the existing browser pool
 * status (current page + tier); expanding embeds the existing
 * BrowserViewPanel (its own SSE stream and control arbitration) —
 * no new streaming stack is built here.
 */
function BotScreenCard({ bot }: { bot: Bot }) {
  const { t } = useLanguage();
  const [status, setStatus] = useState<BrowserBotStatus | null>(null);
  const [open, setOpen] = useState(false);
  const [mode, setMode] = useState<BrowserViewMode>("side");

  useEffect(() => {
    if (open) return; // the embedded panel polls status itself
    let live = true;
    const poll = async () => {
      try {
        const s = await getBrowserStatus();
        if (live) setStatus(s.bots.find((b) => b.bot_id === bot.id) ?? null);
      } catch {
        // Status is advisory; keep the last known entry.
      }
    };
    void poll();
    const timer = setInterval(() => void poll(), 15_000);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, [bot.id, open]);

  const tierLabel =
    status == null
      ? ""
      : status.tier === "hot"
        ? t("browserView.tierHot")
        : status.tier === "warm"
          ? t("browserView.tierWarm")
          : t("browserView.tierCold");

  const screen = botScreenState(status);
  const lastActive =
    screen.lastActiveMs != null ? formatSmartTime(screen.lastActiveMs) : "";

  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">
        <Monitor size={14} aria-hidden="true" />
        {t("botPanel.screenOf", { name: bot.name })}
      </h3>
      {open ? (
        <div className="botpanel-screen-embed">
          <BrowserViewPanel
            botId={bot.id}
            botName={bot.name}
            mode={mode}
            onModeChange={setMode}
            onClose={() => {
              setOpen(false);
              setMode("side");
            }}
          />
        </div>
      ) : (
        <>
          <div className="botpanel-screen-thumb">
            <Monitor size={26} aria-hidden="true" />
            {screen.kind === "live-page" ? (
              <>
                <span className="botpanel-screen-url">
                  {screen.title ?? screen.url ?? t("browserView.urlNone")}
                </span>
                {screen.title && screen.url && (
                  <span className="botpanel-screen-url">{screen.url}</span>
                )}
              </>
            ) : screen.kind === "cold" ? (
              <>
                <span className="botpanel-screen-url">
                  {screen.url ?? t("browserView.urlNone")}
                </span>
                <span className="botpanel-note">{t("browserView.savedProfile")}</span>
              </>
            ) : screen.kind === "none" ? (
              <>
                <span className="botpanel-screen-url">{t("browserView.urlNone")}</span>
                <span className="botpanel-note">{t("browserView.neverUsed")}</span>
              </>
            ) : (
              <span className="botpanel-screen-url">{t("browserView.urlNone")}</span>
            )}
            {status && <span className="botpanel-screen-tier">{tierLabel}</span>}
            {lastActive && (
              <span className="botpanel-note">
                {t("browserView.lastActive", { time: lastActive })}
              </span>
            )}
          </div>
          {screen.helpReason && (
            <p className="botpanel-error">
              {t("browserView.helpTitle")}: {screen.helpReason}
            </p>
          )}
          {screen.controlHeld && (
            <p className="botpanel-note">{t("browserView.controlHeldNote")}</p>
          )}
          <button
            type="button"
            className="botpanel-pill-btn"
            onClick={() => setOpen(true)}
          >
            <Monitor size={14} aria-hidden="true" />
            {t("botPanel.openScreen")}
          </button>
        </>
      )}
    </div>
  );
}

type RoutinePreset = "daily" | "weekdays" | "weekly" | "every";

/**
 * Routines — the bot's scheduled jobs, Grok Bot's Routines panel
 * pattern: a status dot (green = active, gray = paused), the routine
 * name, the schedule in words, and a blue chip for the last run.
 * Listed via GET /api/bots/{id}/crons; the "+ Create routine" pill at
 * the bottom opens an inline form that POSTs to the same endpoint.
 */
function BotRoutines({ botId }: { botId: string }) {
  const { t } = useLanguage();
  const [jobs, setJobs] = useState<CronJobView[] | null>(null);
  const [formOpen, setFormOpen] = useState(false);
  const [created, setCreated] = useState(false);
  const [name, setName] = useState("");
  const [prompt, setPrompt] = useState("");
  const [preset, setPreset] = useState<RoutinePreset>("daily");
  const [time, setTime] = useState("09:00");
  const [weekdaySel, setWeekdaySel] = useState<number[]>([1]);
  const [minutes, setMinutes] = useState("30");
  const [busy, setBusy] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      const r = await fetch(`${API_BASE}/api/bots/${botId}/crons`);
      const d = await r.json();
      setJobs(Array.isArray(d.crons) ? (d.crons as CronJobView[]) : []);
    } catch {
      setJobs([]);
    }
  }, [botId]);

  useEffect(() => {
    void load();
  }, [load]);

  const minutesNum = Number.parseInt(minutes, 10);
  const canSubmit =
    !busy &&
    prompt.trim().length > 0 &&
    (preset === "every"
      ? Number.isFinite(minutesNum) && minutesNum >= 5
      : time !== "" && (preset !== "weekly" || weekdaySel.length > 0));

  const toggleDay = (d: number) =>
    setWeekdaySel((prev) =>
      prev.includes(d) ? prev.filter((x) => x !== d) : [...prev, d],
    );

  const submit = async () => {
    let schedule: RoutineSchedule;
    if (preset === "daily") schedule = { kind: "daily_at", time };
    else if (preset === "weekdays")
      schedule = { kind: "weekly_at", weekdays: [1, 2, 3, 4, 5], time };
    else if (preset === "weekly")
      schedule = {
        kind: "weekly_at",
        weekdays: [...weekdaySel].sort((a, b) => a - b),
        time,
      };
    else schedule = { kind: "every_minutes", minutes: minutesNum };

    setBusy(true);
    setFormError(null);
    try {
      const body: { name?: string; prompt: string; schedule: RoutineSchedule } = {
        prompt: prompt.trim(),
        schedule,
      };
      if (name.trim()) body.name = name.trim();
      const r = await fetch(`${API_BASE}/api/bots/${botId}/crons`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      });
      const d = await r.json().catch(() => ({}));
      if (!r.ok) {
        throw new Error(
          String(
            (d as { error?: string }).error ??
              t("botPanel.routine.createFailed"),
          ),
        );
      }
      setName("");
      setPrompt("");
      setFormOpen(false);
      setCreated(true);
      await load();
    } catch (e) {
      setFormError(
        e instanceof Error ? e.message : t("botPanel.routine.createFailed"),
      );
    } finally {
      setBusy(false);
    }
  };

  if (jobs === null) return null;
  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">
        <Clock size={14} aria-hidden="true" />
        {t("bot.routines.title")}
      </h3>
      {jobs.length === 0 ? (
        <p className="botpanel-note">{t("bot.routines.empty")}</p>
      ) : (
        <div className="botpanel-routines">
          {jobs.map((job) => {
            const title = job.name?.trim() ? job.name : job.prompt;
            return (
              <div key={job.id} className="botpanel-routine">
                <span
                  className={`botpanel-routine-dot${job.enabled ? " is-on" : ""}`}
                  aria-hidden="true"
                />
                <div className="botpanel-routine-main">
                  <p className="botpanel-routine-name">{title}</p>
                  {job.name?.trim() && job.prompt && job.prompt !== job.name && (
                    <p className="botpanel-routine-prompt">{job.prompt}</p>
                  )}
                  <p className="botpanel-routine-meta">
                    {job.enabled ? scheduleText(job, t) : t("bot.routines.paused")}
                    {job.next_run_at != null && job.enabled && (
                      <> · {t("bot.routines.nextRun", { when: formatNextRun(job.next_run_at) })}</>
                    )}
                  </p>
                </div>
                {job.last_run_at != null && (
                  <span className="botpanel-run-chip">
                    {t("bot.routines.lastRun", { when: formatSmartTime(job.last_run_at * 1000) })}
                  </span>
                )}
              </div>
            );
          })}
        </div>
      )}

      {formOpen ? (
        <form
          className="botpanel-routine-form"
          onSubmit={(e) => {
            e.preventDefault();
            void submit();
          }}
        >
          <label className="botpanel-field">
            <span className="botpanel-field-label">{t("botPanel.routine.nameLabel")}</span>
            <input
              className="botpanel-routine-input"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder={t("botPanel.routine.namePlaceholder")}
              disabled={busy}
            />
          </label>

          <div className="botpanel-field">
            <span className="botpanel-field-label">{t("botPanel.routine.scheduleLabel")}</span>
            <div className="botpanel-preset-row" role="group" aria-label={t("botPanel.routine.scheduleLabel")}>
              {(
                [
                  ["daily", "botPanel.routine.presetDaily"],
                  ["weekdays", "botPanel.routine.presetWeekdays"],
                  ["weekly", "botPanel.routine.presetWeekly"],
                  ["every", "botPanel.routine.presetEvery"],
                ] as Array<[RoutinePreset, string]>
              ).map(([p, key]) => (
                <button
                  key={p}
                  type="button"
                  className={`botpanel-preset-chip${preset === p ? " is-active" : ""}`}
                  aria-pressed={preset === p}
                  disabled={busy}
                  onClick={() => setPreset(p)}
                >
                  {t(key)}
                </button>
              ))}
            </div>
            {preset === "weekly" && (
              <div className="botpanel-preset-row" role="group" aria-label={t("botPanel.routine.presetWeekly")}>
                {[1, 2, 3, 4, 5, 6, 7].map((d) => (
                  <button
                    key={d}
                    type="button"
                    className={`botpanel-preset-chip${weekdaySel.includes(d) ? " is-active" : ""}`}
                    aria-pressed={weekdaySel.includes(d)}
                    disabled={busy}
                    onClick={() => toggleDay(d)}
                  >
                    {t(`bot.routines.day${d}`)}
                  </button>
                ))}
              </div>
            )}
            {preset !== "every" ? (
              <input
                type="time"
                className="botpanel-routine-input botpanel-routine-time"
                value={time}
                onChange={(e) => setTime(e.target.value)}
                disabled={busy}
                aria-label={t("botPanel.routine.scheduleLabel")}
              />
            ) : (
              <>
                <input
                  type="number"
                  className="botpanel-routine-input botpanel-routine-time"
                  value={minutes}
                  min={5}
                  step={1}
                  onChange={(e) => setMinutes(e.target.value)}
                  disabled={busy}
                  aria-label={t("botPanel.routine.minutesLabel")}
                />
                <span className="botpanel-field-hint">{t("botPanel.routine.minutesLabel")}</span>
              </>
            )}
          </div>

          <label className="botpanel-field">
            <span className="botpanel-field-label">{t("botPanel.routine.promptLabel")}</span>
            <textarea
              className="botpanel-routine-textarea"
              value={prompt}
              onChange={(e) => setPrompt(e.target.value)}
              placeholder={t("botPanel.routine.promptPlaceholder")}
              rows={3}
              disabled={busy}
            />
          </label>

          {formError && (
            <p className="botpanel-form-error" role="alert">
              {formError}
            </p>
          )}

          <div className="botpanel-form-actions">
            <button
              type="submit"
              className="botpanel-pill-btn botpanel-form-save"
              disabled={!canSubmit}
            >
              {busy ? t("common.loading") : t("common.save")}
            </button>
            <button
              type="button"
              className="botpanel-ghost-btn"
              disabled={busy}
              onClick={() => {
                setFormOpen(false);
                setFormError(null);
              }}
            >
              {t("common.cancel")}
            </button>
          </div>
        </form>
      ) : (
        <>
          <button
            type="button"
            className="botpanel-pill-btn"
            onClick={() => {
              setFormOpen(true);
              setCreated(false);
              setFormError(null);
            }}
          >
            <Plus size={14} aria-hidden="true" />
            {t("botPanel.routine.createButton")}
          </button>
          {created && (
            <p className="botpanel-routine-created">
              <Check size={13} aria-hidden="true" />
              {t("botPanel.routine.created")}
            </p>
          )}
        </>
      )}
    </div>
  );
}

function GrantedFolders({ botId }: { botId: string }) {
  const { t } = useLanguage();
  const [workspace, setWorkspace] = useState("");
  const [grants, setGrants] = useState<string[]>([]);
  const [path, setPath] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);

  useEffect(() => {
    let live = true;
    fetch(`${API_BASE}/api/bots/${botId}/machine-grants`)
      .then((r) => r.json())
      .then((d) => {
        if (!live) return;
        setWorkspace(String(d.workspace ?? ""));
        setGrants(Array.isArray(d.grants) ? d.grants.map(String) : []);
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [botId]);

  const save = async (next: string[]) => {
    setBusy(true);
    setErr(null);
    try {
      const r = await fetch(`${API_BASE}/api/bots/${botId}/machine-grants`, {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ paths: next }),
      });
      const d = await r.json().catch(() => ({}));
      if (!r.ok) throw new Error(String((d as { error?: string }).error ?? `HTTP ${r.status}`));
      setGrants(Array.isArray(d.grants) ? d.grants.map(String) : []);
      setPath("");
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">
        <FolderOpen size={14} aria-hidden="true" />
        {t("bot.grants.title")}
      </h3>
      <p className="botpanel-note">{t("bot.grants.hint")}</p>
      {workspace && (
        <p className="botpanel-note">
          {t("bot.grants.workspace")}: <span className="botpanel-mono">{workspace}</span>
        </p>
      )}
      {grants.length === 0 ? (
        <p className="botpanel-note">{t("bot.grants.empty")}</p>
      ) : (
        <div className="botpanel-grants">
          {grants.map((g) => (
            <div key={g} className="botpanel-grant-row">
              <span className="botpanel-mono botpanel-grant-path">{g}</span>
              <button
                type="button"
                className="botpanel-grant-revoke"
                disabled={busy}
                onClick={() => void save(grants.filter((x) => x !== g))}
              >
                <Trash2 size={13} aria-hidden="true" />
                {t("bot.grants.revoke")}
              </button>
            </div>
          ))}
        </div>
      )}
      <div className="botpanel-grant-form">
        <input
          className="botpanel-input"
          value={path}
          onChange={(e) => setPath(e.target.value)}
          placeholder={t("bot.grants.placeholder")}
          disabled={busy}
          aria-label={t("bot.grants.title")}
        />
        <button
          type="button"
          className="botpanel-save-btn"
          disabled={busy || !path.trim()}
          onClick={() => void save([...grants, path.trim()])}
        >
          {t("bot.grants.add")}
        </button>
      </div>
      {err && (
        <p className="botpanel-error" role="alert">
          {err}
        </p>
      )}
    </div>
  );
}

/**
 * Library tab — the bot's attached skills and allowed tools, the
 * knowledge surface the panel actually has (both are stored fields
 * on the bot; an empty tool list means every tool is allowed).
 */
function BotLibrary({ bot }: { bot: Bot }) {
  const { t } = useLanguage();
  const skills = bot.skill_names ?? [];
  const tools = bot.allowed_tools ?? [];
  return (
    <>
      <div className="botpanel-section">
        <h3 className="botpanel-section-title">{t("botPanel.skills")}</h3>
        {skills.length === 0 ? (
          <p className="botpanel-note">{t("botPanel.noSkills")}</p>
        ) : (
          <div className="botpanel-chips" role="list" aria-label={t("botPanel.skills")}>
            {skills.map((s) => (
              <Chip key={s} label={s} />
            ))}
          </div>
        )}
      </div>
      <div className="botpanel-section">
        <h3 className="botpanel-section-title">{t("bot.allowedTools")}</h3>
        {tools.length === 0 ? (
          <p className="botpanel-note">{t("bot.allToolsAllowed")}</p>
        ) : (
          <div className="botpanel-chips" role="list" aria-label={t("bot.allowedTools")}>
            {tools.map((x) => (
              <Chip key={x} label={x} />
            ))}
          </div>
        )}
      </div>
    </>
  );
}

export default function BotPanel({ bot, onClose, onBotUpdated }: BotPanelProps) {
  const { t } = useLanguage();
  const [editing, setEditing] = useState(false);
  const [name, setName] = useState(bot.name);
  const [description, setDescription] = useState(bot.description ?? "");
  const [systemPrompt, setSystemPrompt] = useState(bot.system_prompt ?? "");
  // No avatar editing here (Son, 2026-10-26): the picker is gone —
  // a bot's look is its stored identity, passed through untouched
  // on save; new bots derive their look from the id hash.
  const [providerId, setProviderId] = useState<string>(bot.provider_id ?? "");
  const [model, setModel] = useState<string>(bot.model ?? "");
  const [providers, setProviders] = useState<Array<{ id: string; name: string; models: string[]; saved_model?: string | null }>>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [shareOpen, setShareOpen] = useState(false);
  // Grok-style panel (Son, 2026-10-26): one content area under three
  // small tabs — Details | Library | Computer.
  const [tab, setTab] = useState<"details" | "library" | "computer">("details");

  useEffect(() => {
    fetch(`${API_BASE}/api/providers`)
      .then((r) => (r.ok ? r.json() : null))
      .then((b) => { if (b?.providers) setProviders(b.providers); })
      .catch(() => {});
  }, []);

  const channels = bot.channel_bindings ?? [];

  const startEdit = () => {
    setTab("details");
    setName(bot.name);
    setDescription(bot.description ?? "");
    setSystemPrompt(bot.system_prompt ?? "");
    setProviderId(bot.provider_id ?? "");
    setModel(bot.model ?? "");
    setError(null);
    setEditing(true);
  };

  const saveEdit = async () => {
    if (!name.trim()) {
      setError(t("bot.nameEmpty"));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const updated = await updateBot(bot.id, buildBotEditDraft(bot, {
        name,
        description,
        systemPrompt,
        providerId,
        model,
      }));
      setEditing(false);
      onBotUpdated(updated);
    } catch (e) {
      setError(e instanceof Error ? e.message : t("bot.saveFailed"));
    } finally {
      setBusy(false);
    }
  };

  return (
    <aside className="botpanel" aria-label={`${t("bot.panelAria")} ${bot.name}`}>
      <div className="botpanel-topbar" data-tauri-drag-region="deep">
        <button data-tauri-drag-region="false"
          type="button"
          className="botpanel-close"
          onClick={() => setShareOpen(true)}
          aria-label={t("marketplace.share.button")}
        >
          <Share2 size={16} />
        </button>
        <button data-tauri-drag-region="false"
          type="button"
          className="botpanel-close"
          onClick={onClose}
          aria-label={t("bot.closePanel")}
        >
          <X size={16} />
        </button>
      </div>

      <div className="botpanel-hero">
        <BotAvatar
          botId={bot.id} avatarVariant={bot.avatar_variant}
          name={bot.name}
          emoji={bot.avatar_emoji}
          size={88}
          status="online"
          color={bot.avatar_color ?? undefined}
        />
        {editing ? (
          <input
            value={name}
            onChange={(e) => setName(e.target.value)}
            className="botpanel-input"
            placeholder={t("bot.nameLabel")}
            disabled={busy}
            aria-label={t("bot.nameLabel")}
          />
        ) : (
          <h2 className="botpanel-name">{bot.name}</h2>
        )}
        {editing ? (
          <textarea
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            className="botpanel-textarea botpanel-label-input"
            placeholder={t("botPanel.addLabel")}
            rows={2}
            disabled={busy}
            aria-label={t("bot.descriptionLabel")}
          />
        ) : bot.description?.trim() ? (
          <p className="botpanel-label">{bot.description}</p>
        ) : (
          <p className="botpanel-label is-empty">{t("botPanel.addLabel")}</p>
        )}
      </div>

      <nav className="botpanel-tabs" role="tablist" aria-label={t("bot.title")}>
        {(["details", "library", "computer"] as const).map((id) => (
          <button
            key={id}
            type="button"
            role="tab"
            aria-selected={tab === id}
            className={`botpanel-tab${tab === id ? " is-active" : ""}`}
            onClick={() => setTab(id)}
          >
            {t(`botPanel.tab${id.charAt(0).toUpperCase()}${id.slice(1)}`)}
          </button>
        ))}
      </nav>

      <div className="botpanel-tabbody">
        {tab === "details" && (
          <>
            {editing ? (
              <>
                <div className="botpanel-section">
                  <div className="botpanel-field">
                    <span className="botpanel-field-label">{t("bot.providerLabel")}</span>
                    <select
                      value={providerId}
                      onChange={(e) => { setProviderId(e.target.value); setModel(""); }}
                      className="botpanel-routine-input"
                      disabled={busy}
                      aria-label={t("bot.providerLabel")}
                    >
                      <option value="">{t("bot.useGlobalProvider")}</option>
                      {providers.map((p) => (
                        <option key={p.id} value={p.id}>{p.name}</option>
                      ))}
                    </select>
                  </div>
                  <div className="botpanel-field">
                    <span className="botpanel-field-label">{t("bot.modelLabel")}</span>
                    <input
                      value={model}
                      onChange={(e) => setModel(e.target.value)}
                      className="botpanel-routine-input"
                      placeholder={t("bot.modelPlaceholder")}
                      disabled={busy || !providerId}
                      aria-label={t("bot.modelLabel")}
                      list={`bot-model-${bot.id}`}
                    />
                    <datalist id={`bot-model-${bot.id}`}>
                      {(providers.find((p) => p.id === providerId)?.models ?? []).map((m) => (
                        <option key={m} value={m} />
                      ))}
                    </datalist>
                  </div>
                </div>
                <div className="botpanel-section">
                  <h3 className="botpanel-section-title">{t("bot.systemPrompt")}</h3>
                  <textarea
                    value={systemPrompt}
                    onChange={(e) => setSystemPrompt(e.target.value)}
                    className="botpanel-textarea"
                    placeholder={t("bot.systemPromptPlaceholder")}
                    rows={6}
                    disabled={busy}
                    aria-label={t("bot.systemPrompt")}
                  />
                </div>
              </>
            ) : (
              <>
                {channels.length > 0 && (
                  <div className="botpanel-section">
                    <h3 className="botpanel-section-title">
                      <Radio size={14} aria-hidden="true" />
                      {t("bot.connectedChannels")}
                    </h3>
                    <div className="botpanel-chips" role="list" aria-label={t("bot.connectedChannels")}>
                      {channels.map((c) => (
                        <Chip key={c} label={c} />
                      ))}
                    </div>
                  </div>
                )}

                {bot.system_prompt?.trim() && (
                  <div className="botpanel-section">
                    <h3 className="botpanel-section-title">{t("bot.systemPrompt")}</h3>
                    <p className="botpanel-prompt">{bot.system_prompt}</p>
                  </div>
                )}
              </>
            )}

            <BotRoutines botId={bot.id} />
          </>
        )}

        {tab === "library" && <BotLibrary bot={bot} />}

        {tab === "computer" && (
          <>
            <BotScreenCard bot={bot} />
            <GrantedFolders botId={bot.id} />
          </>
        )}
      </div>

      {error && (
        <p className="botpanel-error" role="alert">
          {error}
        </p>
      )}

      <div className="botpanel-footer">
        {editing ? (
          <>
            <button
              type="button"
              className="botpanel-edit-btn botpanel-save-btn"
              onClick={saveEdit}
              disabled={busy}
            >
              <Check size={15} aria-hidden="true" />
              {busy ? t("bot.saving") : t("providers.save")}
            </button>
            <button
              type="button"
              className="botpanel-edit-btn"
              onClick={() => setEditing(false)}
              disabled={busy}
            >
              {t("common.cancel")}
            </button>
          </>
        ) : (
          <button
            type="button"
            className="botpanel-edit-btn"
            onClick={startEdit}
          >
            <Settings2 size={15} aria-hidden="true" />
            {t("bot.edit")}
          </button>
        )}
      </div>

      <ShareTemplateDialog
        bot={bot}
        open={shareOpen}
        onClose={() => setShareOpen(false)}
      />
    </aside>
  );
}
