/**
 * BotPanel — right-side info panel shown when chatting with a bot.
 *
 * MausBot panel language (owner directive, 2026-11-06; design
 * studied from OpenMausBot, Apache-2.0, values re-implemented in
 * Dias's token CSS): round header buttons top-right, a centred
 * avatar with the bot's name and label under it, then three quiet
 * text tabs — Details (channels, routines, and the heavy blocks
 * seated behind nav rows: system prompt, allowed senders,
 * admission decisions — each opens in a dialog), Library (results,
 * skills, allowed tools) and Computer (screen, machine folders).
 * Sections are a quiet label above one subtle grouped card.
 * Inline editing lives in Details, including the bot's Rogue
 * character (the shared CharacterPicker in the hero).
 */
import { useCallback, useEffect, useRef, useState, type CSSProperties, type KeyboardEvent as ReactKeyboardEvent, type PointerEvent as ReactPointerEvent } from "react";
import { X, Settings2, Radio, Check, Share2, FolderOpen, Trash2, Clock, Monitor, Plus, Copy, ArrowLeft, RotateCw, ChevronRight, FileText, Users, Activity, KeyRound, ClipboardList, ListChecks, Newspaper } from "lucide-react";
import type { Bot, BotDraft } from "../lib/types";
import { updateBot, API_BASE, apiAuthHeaders, getBrowserStatus, parseBot, listPages, deletePage, getBotSubagentJobs, getSessionMessages, getBotDms, getApprovals, getBotTickets, getOsLocation, getBotPriceWatches, markPriceAlertSeen, type BrowserBotStatus, type BotSubagentJob, type SessionMessage, type BotDmView, type ParkQuestionView, type TicketSummary, type PriceAlertView, type PriceRestockView, type PriceWatchView } from "../lib/api";
import {
  clampPanelWidth,
  groupResults,
  loadPanelWidth,
  mergeLibraryResults,
  savePanelWidth,
  PANEL_WIDTH_MAX,
  PANEL_WIDTH_MIN,
  type KnowledgeResultRaw,
  type LibraryResult,
  type MemoryResultRaw,
} from "../lib/botLibrary";
import { PageViewer } from "./PageViewer";
import { AllowedSendersEditor } from "./AllowedSendersEditor";
import { BotSshHosts } from "./BotSshHosts";
import { BotActivityPanel } from "./BotActivityPanel";
import type { AllowedSender } from "../lib/types";
import { useLanguage } from "../lib/language";
import { useBotIdentity } from "../lib/botIdentity";
import { formatSmartTime, formatFullTime } from "../lib/formatTime";
import { formatReadableUrl, tierLocaleKey } from "../lib/browserDisplay";
import BotMarketplaceCard from "./BotMarketplaceCard";
import { BotInitiative } from "./BotInitiative";
import { BotProactive } from "./BotProactive";
import BotPrimary from "./BotPrimary";
import BotSuperAgent from "./BotSuperAgent";
import { BotGoalPanel } from "./BotGoalPanel";
import { BotUsageSection } from "./BotUsageSection";
import ShareTemplateDialog from "./ShareTemplateDialog";
import { BrowserViewPanel, type BrowserViewMode } from "./BrowserViewPanel";
import { BotAvatar, botCharacter } from "./BotAvatar";
import { CharacterPicker } from "./CharacterPicker";
import ChannelLogo, { CHANNEL_LABELS } from "./ChannelLogo";
import { BotCustomSkills } from "./BotSkillInstall";
import "./BotPanel.css";

export interface BotPanelProps {
  bot: Bot;
  onClose(): void;
  /** Wave 3: routine-draft auto-open signal from App (draft id). */
  routineDraftSignal?: string | null;
  /** Wave 4: bumped on every transcript draft-card click so the
   *  (signal, nonce) pair re-opens the editor even for a draft whose
   *  id the one-time auto-open already consumed. */
  routineDraftSignalNonce?: number;
  /** Called after the bot is updated — parent refreshes the roster. */
  onBotUpdated(bot: Bot): void;
  /** Called when a change affects the WHOLE roster, not just this
   * bot (Primary Bot designation moves between bots) — the parent
   * refetches the full roster so the previous holder's badge flips. */
  onRosterRefresh?(): void;
  /** True while THIS bot is mid-turn in the 1:1 chat (App's
   *  turn-active signal). Drives the usage section's live state. */
  botWorking?: boolean;
  /** Opens the unified Tasks panel (owned by App): the roster-wide
   *  roll-up of the background work whose per-bot slices live in
   *  this panel (routines, subagent jobs, goal runs). Optional —
   *  the nav row renders only when a host wires it. */
  onOpenTasks?: () => void;
}

/** Editor field values backing the BotPanel edit form. */
export interface BotEditFields {
  name: string;
  description: string;
  systemPrompt: string;
  providerId: string;
  model: string;
  /** Rogue character id picked in the edit form, or the bot's
   *  stored variant when untouched. */
  avatarVariant: string | null;
}

/**
 * Build the PUT /api/bots/{id} draft for an edit-save. Fields the panel
 * does not edit (tools, channel bindings) round-trip from the
 * bot unchanged. Picking a Rogue character clears a custom emoji
 * avatar — the character is what shows. Provider/model come from the editor state, which the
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
    avatar_emoji:
      fields.avatarVariant && botCharacter(bot.id, fields.avatarVariant).id === fields.avatarVariant
        ? ""
        : (bot.avatar_emoji ?? ""),
    avatar_variant: fields.avatarVariant,
    avatar_color: bot.avatar_color ?? null,
    allowed_tools: bot.allowed_tools ?? [],
    denied_tools: bot.denied_tools ?? [],
    channel_bindings: bot.channel_bindings ?? [],
    ssh_host_ids: bot.ssh_host_ids ?? [],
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
/** Trigger shapes (event-triggered routines contract): a job carries
 *  EITHER a schedule OR a trigger. Triggered jobs have `schedule: null`
 *  and `next_run_at: 0`. The one exception is `web_change`: its job
 *  carries a schedule TOO — the schedule is the page-check interval
 *  and `next_run_at` is the next check, never a timed prompt fire.
 *  A `location` job carries no schedule either: the core watches the
 *  owner's reported position against the geofence (place + radius)
 *  and fires on the arrive/leave edge. */
export type RoutineTrigger =
  | {
      kind: "channel_message";
      channel: string;
      chat_id?: string;
      sender?: string;
      keyword?: string;
      allow_bot_messages: boolean;
    }
  | { kind: "webhook"; token: string }
  | {
      kind: "email";
      account?: string;
      from_contains?: string;
      subject_contains?: string;
      allow_bot_messages: boolean;
    }
  | { kind: "web_change"; url: string; only_main_content: boolean }
  | {
      kind: "location";
      place_name: string;
      lat: number;
      lon: number;
      radius_m: number;
      on: "arrive" | "leave";
    };

export interface RoutineRateLimit {
  min_interval_secs: number;
  max_per_hour: number;
}

export interface CronJobView {
  id: string;
  name?: string | null;
  prompt: string;
  schedule:
    | {
        EveryMinutes?: { minutes?: number };
        DailyAt?: { time?: string };
        WeeklyAt?: { weekdays?: number[]; time?: string };
      }
    | { kind?: string; minutes?: number; time?: string; weekdays?: number[] }
    | null;
  /** Present only on event-triggered jobs. */
  trigger?: RoutineTrigger | null;
  /** Present on triggered jobs: the core's fire-rate cap. */
  rate_limit?: RoutineRateLimit | null;
  /** Admission accept mode (IDEA 2) on triggered jobs: auto|observe|off. */
  accept_mode?: string | null;
  /** Plaintext webhook secret — present ONLY in the create response. */
  webhook_secret?: string;
  enabled: boolean;
  last_run_at?: number | null;
  next_run_at?: number | null;
  disabled_reason?: string | null;
  /** Wave 3: user pause flag (absent = false). Distinct from the
   *  core's auto-disable (`enabled: false` + `disabled_reason`). */
  paused?: boolean;
  /** Wave 3: consecutive failed runs, for the health state. */
  consecutive_failures?: number;
  /** Wave 3: recent run outcomes, newest LAST. */
  history?: RoutineHistoryEntry[];
  /** Wave 3: where run replies are delivered (null/absent = none). */
  deliver_to?: string | null;
}

/** One run outcome from a job view's `history` (Wave 3 contract). */
export interface RoutineHistoryEntry {
  /** Epoch seconds (core convention) or ms — see routineEpochMs. */
  at: number;
  status: "ok" | "error" | "busy" | "skipped";
  duration_ms?: number;
  reply_excerpt?: string;
  error?: string;
  delivery?: string;
  /** "schedule" | "channel_message:<channel>" | "webhook" | "email" | "test". */
  trigger_source?: string;
  ticket_id?: string;
}

/** One chat-created routine draft (Wave 3 contract):
 *  GET /api/bots/{id}/routine-drafts. `schedule`/`trigger` ride in
 *  the same JSON shapes as the create body. */
export interface RoutineDraft {
  id: string;
  bot_id: string;
  name?: string | null;
  prompt: string;
  schedule?: {
    kind?: string;
    time?: string;
    minutes?: number;
    weekdays?: number[];
    DailyAt?: { time?: string };
    WeeklyAt?: { weekdays?: number[]; time?: string };
    EveryMinutes?: { minutes?: number };
  } | null;
  trigger?: RoutineTrigger | { kind: string } | null;
  deliver_to?: string | null;
  created_at?: number;
}

/** Display state of one routine (Wave 3), in priority order:
 *  auto-disabled beats user-paused beats needs-you beats failing. */
export type RoutineDisplayState =
  | "disabled"
  | "paused"
  | "needs-you"
  | "failing"
  | "active";

/**
 * Derive a job's display state. `needsYouTicketIds` is the id set of
 * the owner's needs_human tickets (GET /api/tickets?state=needs_human):
 * a job needs you when any of its LAST 3 outcomes carries a ticket_id
 * in that set. Exported for tests.
 */
export function routineDisplayState(
  job: CronJobView,
  needsYouTicketIds: ReadonlySet<string>,
): RoutineDisplayState {
  if (!job.enabled) return "disabled";
  if (job.paused) return "paused";
  const recent = (job.history ?? []).slice(-3);
  if (recent.some((h) => h.ticket_id != null && needsYouTicketIds.has(h.ticket_id))) {
    return "needs-you";
  }
  if ((job.consecutive_failures ?? 0) >= 2) return "failing";
  return "active";
}

/** Core timestamps are epoch seconds; tolerate ms defensively. */
export function routineEpochMs(v: number): number {
  return v > 1e11 ? v : v * 1000;
}

/** Source badge text for one history entry, or null when the entry
 *  carries no source. Exported for tests. */
export function routineHistorySourceLabel(
  entry: RoutineHistoryEntry,
  t: TranslateFn,
): string | null {
  const src = entry.trigger_source;
  if (!src) return null;
  if (src === "schedule") return t("botPanel.routine.sourceSchedule");
  if (src === "webhook") return t("botPanel.routine.sourceWebhook");
  if (src === "email") return t("botPanel.routine.sourceEmail");
  if (src === "web_change") return t("botPanel.routine.sourceWebChange");
  if (src === "location") return t("botPanel.routine.sourceLocation");
  if (src === "test") return t("botPanel.routine.sourceTest");
  if (src.startsWith("channel_message:")) {
    return t("botPanel.routine.sourceChannel", {
      channel: src.slice("channel_message:".length),
    });
  }
  if (src === "channel_message") return t("botPanel.routine.triggerChannel");
  return src;
}

/**
 * The slice of a job's `cron_<job_id>` session that belongs to one
 * recorded run (Q3 UI): the session is per-JOB, so a run's messages
 * are the ones stamped inside its wall-clock window — the outcome's
 * finish time minus its duration, with a small slack on both ends
 * for clock rounding. Outcomes recorded before durations existed
 * fall back to a 30-minute window ending at the finish time.
 * Exported for tests.
 */
export function routineTranscriptWindow(entry: RoutineHistoryEntry): {
  startMs: number;
  endMs: number;
} {
  const endBase = routineEpochMs(entry.at);
  const dur =
    typeof entry.duration_ms === "number" && entry.duration_ms > 0
      ? entry.duration_ms
      : 30 * 60_000;
  return { startMs: endBase - dur - 15_000, endMs: endBase + 15_000 };
}

/** Messages of one run, in stored order. Exported for tests. */
export function filterRoutineTranscript(
  messages: SessionMessage[],
  entry: RoutineHistoryEntry,
): SessionMessage[] {
  const { startMs, endMs } = routineTranscriptWindow(entry);
  return messages.filter((m) => {
    const ms = routineEpochMs(m.created_at);
    return ms >= startMs && ms <= endMs;
  });
}

/**
 * A failed ticket is a DEFERRED routine run when it carries a job
 * and a scheduled next attempt: the pump put it back to sleep
 * (accept-mode / inactive defer, or plain failure backoff) instead
 * of dropping the work. Exported for tests.
 */
export function isDeferredRoutineTicket(ticket: TicketSummary): boolean {
  return ticket.job_id !== null && ticket.next_attempt_at !== null;
}

/** Locale key for why a deferred ticket is waiting. Exported for tests. */
export function deferredTicketReasonKey(ticket: TicketSummary): string {
  if (ticket.last_note === "deferred_accept_mode_off") {
    return "botPanel.routine.deferredReasonAcceptOff";
  }
  if (ticket.last_note === "deferred_routine_inactive") {
    return "botPanel.routine.deferredReasonInactive";
  }
  return "botPanel.routine.deferredReasonRetry";
}

/** Locale key for a park kind label. Exported for tests. */
export function parkKindKey(kind: string): string {
  switch (kind) {
    case "payment":
      return "botPanel.parks.kindPayment";
    case "challenge":
      return "botPanel.parks.kindChallenge";
    case "plan":
      return "botPanel.parks.kindPlan";
    default:
      return "botPanel.parks.kindQuestion";
  }
}

/** Locale key for a cold-DM status, or null for an unknown status. */
export function dmStatusKey(status: string): string | null {
  switch (status) {
    case "pending":
      return "botPanel.coldDms.statusPending";
    case "replied":
      return "botPanel.coldDms.statusReplied";
    case "timeout":
      return "botPanel.coldDms.statusTimeout";
    case "failed":
      return "botPanel.coldDms.statusFailed";
    case "blocked":
      return "botPanel.coldDms.statusBlocked";
    default:
      return null;
  }
}

/** Schedule shapes accepted by POST /api/bots/{id}/crons. */
type RoutineSchedule =
  | { kind: "daily_at"; time: string }
  | { kind: "every_minutes"; minutes: number }
  | { kind: "weekly_at"; weekdays: number[]; time: string };

export type RoutineTriggerKind = "schedule" | "channel" | "webhook" | "email" | "web_change" | "location";

/** Direction a location trigger fires on. */
export type LocationOn = "arrive" | "leave";

/**
 * Client-side mirror of the core's location-trigger validation:
 * place name non-empty and at most 120 chars, lat in [-90, 90],
 * lon in [-180, 180], radius in [50, 50000] metres, all coordinates
 * finite. Exported for tests.
 */
export function isValidLocationTrigger(input: {
  placeName: string;
  lat: number;
  lon: number;
  radiusM: number;
}): boolean {
  const name = input.placeName.trim();
  return (
    name.length > 0 &&
    name.length <= 120 &&
    Number.isFinite(input.lat) &&
    input.lat >= -90 &&
    input.lat <= 90 &&
    Number.isFinite(input.lon) &&
    input.lon >= -180 &&
    input.lon <= 180 &&
    Number.isFinite(input.radiusM) &&
    input.radiusM >= 50 &&
    input.radiusM <= 50000
  );
}

/** Admission accept mode for triggered routines (IDEA 2). */
export type AcceptMode = "auto" | "observe" | "off";

/** Everything the create form can submit, in one place so the body
 *  builder below is the single source of truth (form + tests). */
export interface RoutineCreateInput {
  name: string;
  prompt: string;
  triggerKind: RoutineTriggerKind;
  preset: RoutinePreset;
  time: string;
  weekdays: number[];
  minutes: number;
  channel: string;
  chatId: string;
  sender: string;
  keyword: string;
  /** Email trigger filters (kind=email); blank = filter unset. */
  emailAccount: string;
  emailFrom: string;
  emailSubject: string;
  /** Web-change trigger (kind=web_change): the watched page URL and
   *  whether only its main content is compared. The check interval
   *  rides the schedule fields above (preset/time/weekdays/minutes). */
  webUrl: string;
  webOnlyMain: boolean;
  /** Location trigger (kind=location): the geofence the core watches.
   *  Numbers here are already parsed from the form's text fields;
   *  `isValidLocationTrigger` gates the submit. */
  locationPlaceName: string;
  locationLat: number;
  locationLon: number;
  locationRadiusM: number;
  locationOn: LocationOn;
  allowBotMessages: boolean;
  /** Admission accept mode (IDEA 2); only sent when not the "auto" default. */
  acceptMode?: AcceptMode;
}

/** Trigger as sent on CREATE: for webhooks the client sends only the
 *  kind — the core mints the token + secret and returns them once. */
export type RoutineCreateTrigger =
  | Extract<RoutineTrigger, { kind: "channel_message" }>
  | Extract<RoutineTrigger, { kind: "email" }>
  | Extract<RoutineTrigger, { kind: "web_change" }>
  | Extract<RoutineTrigger, { kind: "location" }>
  | { kind: "webhook" };

/** Build the POST /api/bots/{id}/crons body. Schedule jobs send
 *  `schedule` and no `trigger`; triggered jobs send `trigger` and NO
 *  schedule key at all (core treats schedule as null for them) —
 *  except web_change, which sends BOTH: its schedule is the
 *  page-check interval. Optional channel filters are omitted when
 *  blank. Exported for tests. */
export function buildRoutineCreateBody(input: RoutineCreateInput): {
  name?: string;
  prompt: string;
  schedule?: RoutineSchedule;
  trigger?: RoutineCreateTrigger;
  accept_mode?: AcceptMode;
} {
  const body: {
    name?: string;
    prompt: string;
    schedule?: RoutineSchedule;
    trigger?: RoutineCreateTrigger;
    accept_mode?: AcceptMode;
  } = { prompt: input.prompt.trim() };
  if (input.name.trim()) body.name = input.name.trim();
  if (input.triggerKind === "channel") {
    const trigger: Extract<RoutineTrigger, { kind: "channel_message" }> = {
      kind: "channel_message",
      channel: input.channel.trim(),
      allow_bot_messages: input.allowBotMessages,
    };
    if (input.chatId.trim()) trigger.chat_id = input.chatId.trim();
    if (input.sender.trim()) trigger.sender = input.sender.trim();
    if (input.keyword.trim()) trigger.keyword = input.keyword.trim();
    body.trigger = trigger;
  } else if (input.triggerKind === "email") {
    const trigger: Extract<RoutineTrigger, { kind: "email" }> = {
      kind: "email",
      allow_bot_messages: input.allowBotMessages,
    };
    if (input.emailAccount.trim()) trigger.account = input.emailAccount.trim();
    if (input.emailFrom.trim()) trigger.from_contains = input.emailFrom.trim();
    if (input.emailSubject.trim()) trigger.subject_contains = input.emailSubject.trim();
    body.trigger = trigger;
  } else if (input.triggerKind === "webhook") {
    // The core mints the token (and secret) — the client sends only
    // the kind, exactly as the core's create handler documents.
    body.trigger = { kind: "webhook" };
  } else if (input.triggerKind === "web_change") {
    body.trigger = {
      kind: "web_change",
      url: input.webUrl.trim(),
      only_main_content: input.webOnlyMain,
    };
  } else if (input.triggerKind === "location") {
    // Location jobs send ONLY the trigger — no schedule key (the
    // withSchedule check below stays schedule/web_change only).
    body.trigger = {
      kind: "location",
      place_name: input.locationPlaceName.trim(),
      lat: input.locationLat,
      lon: input.locationLon,
      radius_m: input.locationRadiusM,
      on: input.locationOn,
    };
  }
  // IDEA 2: accept mode rides along for triggered kinds only, and
  // only when it differs from the "auto" default (the core defaults
  // it server-side; schedule jobs reject it).
  if (input.triggerKind !== "schedule" && input.acceptMode && input.acceptMode !== "auto") {
    body.accept_mode = input.acceptMode;
  }
  // web_change carries a schedule too: it is the page-check interval.
  const withSchedule = input.triggerKind === "schedule" || input.triggerKind === "web_change";
  if (withSchedule && input.preset === "daily") {
    body.schedule = { kind: "daily_at", time: input.time };
  } else if (withSchedule && input.preset === "weekdays") {
    body.schedule = { kind: "weekly_at", weekdays: [1, 2, 3, 4, 5], time: input.time };
  } else if (withSchedule && input.preset === "weekly") {
    body.schedule = {
      kind: "weekly_at",
      weekdays: [...input.weekdays].sort((a, b) => a - b),
      time: input.time,
    };
  } else if (withSchedule) {
    body.schedule = { kind: "every_minutes", minutes: input.minutes };
  }
  return body;
}

/** Form state a routine draft prefills (Wave 3). `unmapped` is true
 *  when some draft field could NOT be carried onto the create form
 *  (unknown schedule/trigger shape, a deliver_to the form has no
 *  field for, a webhook token that saving would re-mint) — the form
 *  banner says so instead of silently dropping it. */
export interface RoutineDraftFormState {
  name: string;
  prompt: string;
  triggerKind: RoutineTriggerKind;
  preset: RoutinePreset;
  time: string;
  weekdays: number[];
  minutes: number;
  channel: string;
  chatId: string;
  sender: string;
  keyword: string;
  emailAccount: string;
  emailFrom: string;
  emailSubject: string;
  webUrl: string;
  webOnlyMain: boolean;
  /** Location fields as form text (parsed on submit), mirroring the
   *  create form's string state for the numeric inputs. */
  locationPlaceName: string;
  locationLat: string;
  locationLon: string;
  locationRadiusM: string;
  locationOn: LocationOn;
  allowBotMessages: boolean;
  acceptMode: AcceptMode;
  unmapped: boolean;
}

/**
 * Invert `buildRoutineCreateBody` for a chat draft: map the draft's
 * schedule/trigger JSON back onto the form's preset model. Anything
 * unrecognized leaves that part at the form defaults and flags
 * `unmapped`. Exported for tests.
 */
export function routineDraftToForm(draft: RoutineDraft): RoutineDraftFormState {
  const out: RoutineDraftFormState = {
    name: draft.name ?? "",
    prompt: draft.prompt ?? "",
    triggerKind: "schedule",
    preset: "daily",
    time: "09:00",
    weekdays: [1],
    minutes: 30,
    channel: "",
    chatId: "",
    sender: "",
    keyword: "",
    emailAccount: "",
    emailFrom: "",
    emailSubject: "",
    webUrl: "",
    webOnlyMain: true,
    locationPlaceName: "",
    locationLat: "",
    locationLon: "",
    locationRadiusM: "200",
    locationOn: "arrive",
    allowBotMessages: false,
    acceptMode: "auto",
    unmapped: false,
  };
  const sch = draft.schedule;
  if (sch) {
    const minutes = sch.kind === "every_minutes" ? sch.minutes : sch.EveryMinutes?.minutes;
    const dailyTime = sch.kind === "daily_at" ? sch.time : sch.DailyAt?.time;
    const weeklyDays = sch.kind === "weekly_at" ? sch.weekdays : sch.WeeklyAt?.weekdays;
    const weeklyTime = sch.kind === "weekly_at" ? sch.time : sch.WeeklyAt?.time;
    if (minutes != null) {
      out.preset = "every";
      out.minutes = minutes;
    } else if (weeklyDays && weeklyDays.length > 0 && weeklyTime) {
      out.time = weeklyTime;
      if (weeklyDays.length === 5 && [1, 2, 3, 4, 5].every((d) => weeklyDays.includes(d))) {
        out.preset = "weekdays";
      } else {
        out.preset = "weekly";
        out.weekdays = [...weeklyDays];
      }
    } else if (dailyTime) {
      out.preset = "daily";
      out.time = dailyTime;
    } else {
      out.unmapped = true;
    }
  }
  const trigger = draft.trigger as
    | (RoutineTrigger & { accept_mode?: string })
    | { kind: string }
    | null
    | undefined;
  if (trigger) {
    if (trigger.kind === "channel_message") {
      const cm = trigger as Extract<RoutineTrigger, { kind: "channel_message" }>;
      out.triggerKind = "channel";
      out.channel = cm.channel ?? "";
      out.chatId = cm.chat_id ?? "";
      out.sender = cm.sender ?? "";
      out.keyword = cm.keyword ?? "";
      out.allowBotMessages = cm.allow_bot_messages === true;
    } else if (trigger.kind === "webhook") {
      out.triggerKind = "webhook";
      // Saving mints a fresh token/secret — the draft's token (when
      // it carries one) does not survive, so say so in the banner.
      if ((trigger as { token?: string }).token) out.unmapped = true;
    } else if (trigger.kind === "email") {
      const em = trigger as Extract<RoutineTrigger, { kind: "email" }>;
      out.triggerKind = "email";
      out.emailAccount = em.account ?? "";
      out.emailFrom = em.from_contains ?? "";
      out.emailSubject = em.subject_contains ?? "";
      out.allowBotMessages = em.allow_bot_messages === true;
    } else if (trigger.kind === "web_change") {
      const wc = trigger as Extract<RoutineTrigger, { kind: "web_change" }>;
      out.triggerKind = "web_change";
      out.webUrl = wc.url ?? "";
      out.webOnlyMain = wc.only_main_content !== false;
      // The draft's schedule (its check interval) is mapped by the
      // schedule block above, like any scheduled draft.
    } else if (trigger.kind === "location") {
      const loc = trigger as Extract<RoutineTrigger, { kind: "location" }>;
      out.triggerKind = "location";
      out.locationPlaceName = loc.place_name ?? "";
      out.locationLat = loc.lat != null ? String(loc.lat) : "";
      out.locationLon = loc.lon != null ? String(loc.lon) : "";
      out.locationRadiusM = loc.radius_m != null ? String(loc.radius_m) : "200";
      out.locationOn = loc.on === "leave" ? "leave" : "arrive";
      // Location jobs carry no schedule — nothing else to map.
    } else {
      out.unmapped = true;
    }
  }
  if (draft.deliver_to != null && draft.deliver_to !== "") out.unmapped = true;
  return out;
}

/** One-line trigger summary for a job row, e.g.
 *  `Channel: telegram · chat -100… · keyword "deploy"` — only the
 *  filters actually set are included. Null for schedule jobs.
 *  Exported for tests. */
export function routineTriggerSummary(job: CronJobView, t: TranslateFn): string | null {
  const trigger = job.trigger;
  if (!trigger) return null;
  if (trigger.kind === "webhook") return t("botPanel.routine.badgeWebhook");
  if (trigger.kind === "email") {
    const parts = [t("botPanel.routine.badgeEmail")];
    if (trigger.account) parts.push(t("botPanel.routine.badgeEmailAccount", { account: trigger.account }));
    if (trigger.from_contains) parts.push(t("botPanel.routine.badgeEmailFrom", { value: trigger.from_contains }));
    if (trigger.subject_contains) parts.push(t("botPanel.routine.badgeEmailSubject", { value: trigger.subject_contains }));
    return parts.join(" · ");
  }
  if (trigger.kind === "web_change") {
    return [t("botPanel.routine.badgeWebChange"), trigger.url].join(" · ");
  }
  if (trigger.kind === "location") {
    return t("botPanel.routine.badgeLocation", {
      place: trigger.place_name,
      direction: t(
        trigger.on === "leave"
          ? "botPanel.routine.locationOnLeave"
          : "botPanel.routine.locationOnArrive",
      ),
      radius: trigger.radius_m,
    });
  }
  const parts = [t("botPanel.routine.badgeChannel", { channel: trigger.channel })];
  if (trigger.chat_id) parts.push(t("botPanel.routine.badgeChat", { id: trigger.chat_id }));
  if (trigger.sender) parts.push(t("botPanel.routine.badgeSender", { sender: trigger.sender }));
  if (trigger.keyword) parts.push(t("botPanel.routine.badgeKeyword", { keyword: trigger.keyword }));
  return parts.join(" · ");
}

/** The callable webhook URL for a webhook job, or null. Exported for tests. */
export function routineWebhookUrl(job: CronJobView): string | null {
  if (job.trigger?.kind !== "webhook" || !job.trigger.token) return null;
  return `${API_BASE}/api/routines/webhook/${job.trigger.token}`;
}

/** Muted rate-cap line for a triggered job, or null. Exported for tests. */
export function routineRateLimitText(job: CronJobView, t: TranslateFn): string | null {
  if (!job.trigger || !job.rate_limit) return null;
  return t("botPanel.routine.rateLimit", {
    max: job.rate_limit.max_per_hour,
    secs: job.rate_limit.min_interval_secs,
  });
}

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
  // Triggered jobs carry `schedule: null` — they never reach this via
  // the row renderer, but stay null-safe regardless.
  if (!job.schedule) return "";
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
 * Screen card — the "<Bot>'s screen" panel. Collapsed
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

  // Wave 6: the card speaks the same tier vocabulary as the
  // panel (shared mapping — cold can never read "Ready" here).
  const tierLabel = status == null ? "" : t(tierLocaleKey(status.tier));

  const screen = botScreenState(status);
  /** Wave 6: the card shows the same readable URL form as the
   *  panel header (host + decoded path); the raw URL stays in the
   *  title tooltip. */
  const readableUrl = formatReadableUrl(screen.url);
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
                <span className="botpanel-screen-url" title={screen.url ?? undefined}>
                  {screen.title ?? readableUrl ?? t("browserView.urlNone")}
                </span>
                {screen.title && screen.url && (
                  <span className="botpanel-screen-url" title={screen.url}>
                    {readableUrl}
                  </span>
                )}
              </>
            ) : screen.kind === "cold" ? (
              <>
                <span className="botpanel-screen-url" title={screen.url ?? undefined}>
                  {readableUrl ?? t("browserView.urlNone")}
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
 * Routines — the bot's scheduled jobs: a status dot
 * (green = active, gray = paused), the routine
 * name, the schedule in words, and a blue chip for the last run.
 * Listed via GET /api/bots/{id}/crons; the "+ Create routine" pill at
 * the bottom opens an inline form that POSTs to the same endpoint.
 */
/** Small copy-to-clipboard button used by the webhook rows/block. */
function CopyButton({ text, label }: { text: string; label: string }) {
  const { t } = useLanguage();
  const [copied, setCopied] = useState(false);
  return (
    <button
      type="button"
      className="botpanel-copy-btn"
      aria-label={`${label}: ${t("botPanel.routine.copy")}`}
      title={t("botPanel.routine.copy")}
      onClick={() => {
        void (async () => {
          try {
            await navigator.clipboard.writeText(text);
            setCopied(true);
            setTimeout(() => setCopied(false), 1500);
          } catch {
            // Clipboard unavailable (permissions/webview) — no-op; the
            // value stays visible for manual copying.
          }
        })();
      }}
    >
      {copied ? <Check size={13} aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
    </button>
  );
}

/** Exported for tests; rendered by BotPanel's Details tab. */
/** Accept-mode segmented control (IDEA 2): Auto | Observe | Off. */
export function AcceptModeControl({
  value,
  onChange,
  disabled,
}: {
  value: AcceptMode;
  onChange(mode: AcceptMode): void;
  disabled?: boolean;
}) {
  const { t } = useLanguage();
  return (
    <div className="botpanel-preset-row" role="group" aria-label={t("botPanel.admission.modeLabel")}>
      {(
        [
          ["auto", "botPanel.admission.modeAuto"],
          ["observe", "botPanel.admission.modeObserve"],
          ["off", "botPanel.admission.modeOff"],
        ] as Array<[AcceptMode, string]>
      ).map(([mode, key]) => (
        <button
          key={mode}
          type="button"
          className={`botpanel-preset-chip${value === mode ? " is-active" : ""}`}
          aria-pressed={value === mode}
          disabled={disabled}
          onClick={() => onChange(mode)}
        >
          {t(key)}
        </button>
      ))}
    </div>
  );
}

/**
 * Subagent jobs section (subagent design W3): the durable record
 * of work this bot delegated to BACKGROUND subagents — the panel
 * counterpart of the live delegation whisper. Each row is the job
 * digest + status + duration; expanding a finished row shows the
 * result contract (summary, evidence with its harness-verification
 * marks, errors). Blocking children leave no job record by design;
 * they are visible in their spawning turn's transcript instead.
 */
export function BotSubagents({ botId }: { botId: string }) {
  const { t } = useLanguage();
  const [jobs, setJobs] = useState<BotSubagentJob[] | null>(null);
  const [expanded, setExpanded] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      setJobs(await getBotSubagentJobs(botId));
    } catch {
      // An older core without the route: the empty state, never a
      // broken panel.
      setJobs([]);
    }
  }, [botId]);

  useEffect(() => {
    void load();
  }, [load]);

  // While any job is running, refresh on a light poll so rows
  // settle live; the poll stops itself when nothing runs.
  useEffect(() => {
    if (!jobs?.some((j) => j.status === "running")) return;
    const id = setInterval(() => void load(), 4000);
    return () => clearInterval(id);
  }, [jobs, load]);

  const statusLabel = (status: string): string =>
    t(
      status === "running"
        ? "botPanel.subagents.statusRunning"
        : status === "done"
          ? "botPanel.subagents.statusDone"
          : status === "failed"
            ? "botPanel.subagents.statusFailed"
            : "botPanel.subagents.statusInterrupted",
    );

  const duration = (j: BotSubagentJob): string => {
    const end = j.finished_at ?? Math.floor(Date.now() / 1000);
    const secs = Math.max(0, end - j.started_at);
    return secs < 60 ? `${secs}s` : `${Math.floor(secs / 60)}m ${secs % 60}s`;
  };

  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">
        <Users size={14} aria-hidden="true" />
        {t("botPanel.subagents.title")}
      </h3>
      <div className="botpanel-card botpanel-card-padded">
        {jobs === null ? (
          <p className="botpanel-note">{t("botPanel.subagents.loading")}</p>
        ) : jobs.length === 0 ? (
          <p className="botpanel-note">{t("botPanel.subagents.empty")}</p>
        ) : (
          jobs.map((j) => (
            <div key={j.subagent_id} className="botpanel-subagent">
              <button
                type="button"
                className="botpanel-subagent-head"
                onClick={() =>
                  setExpanded(expanded === j.subagent_id ? null : j.subagent_id)
                }
                aria-expanded={expanded === j.subagent_id}
              >
                <span className="botpanel-subagent-task">{j.task}</span>
                <span className="botpanel-chip">{statusLabel(j.status)}</span>
                <span className="botpanel-subagent-duration">{duration(j)}</span>
              </button>
              {expanded === j.subagent_id && j.report && (
                <div className="botpanel-subagent-detail">
                  <p className="botpanel-subagent-summary">{j.report.summary}</p>
                  {j.report.evidence.length > 0 && (
                    <ul className="botpanel-subagent-list">
                      {j.report.evidence.map((e, i) => (
                        <li key={i}>
                          {e.verified === true
                            ? "✓ "
                            : e.verified === false
                              ? "✗ "
                              : ""}
                          {e.claim}
                          {e.verified === true && (
                            <span className="botpanel-subagent-verified">
                              {" "}
                              {t("botPanel.subagents.evidenceVerified")}
                            </span>
                          )}
                        </li>
                      ))}
                    </ul>
                  )}
                  {j.report.errors.length > 0 && (
                    <ul className="botpanel-subagent-list">
                      {j.report.errors.map((err, i) => (
                        <li key={i}>{err}</li>
                      ))}
                    </ul>
                  )}
                </div>
              )}
            </div>
          ))
        )}
      </div>
    </div>
  );
}

export function BotRoutines({
  botId,
  channels,
  routineDraftSignal,
  routineDraftSignalNonce,
  isPrimary,
}: {
  botId: string;
  channels: string[];
  /** Wave 3 (App auto-open): id of a chat draft App saw while the
   *  panel was closed; BotRoutines opens its prefilled form once. */
  routineDraftSignal?: string | null;
  /** Wave 4: nonce paired with the signal — a fresh nonce re-opens
   *  the form for the same draft id (transcript card clicks). */
  routineDraftSignalNonce?: number;
  /** Primary Bot P3 (design §3.6 tier B): this bot currently holds
   *  the roster's primary designation — only its Routines panel
   *  offers the prefilled "Team digest" routine form. The routine
   *  itself is an ordinary owner-created routine: nothing is
   *  created until the owner reviews the prefill and saves. */
  isPrimary?: boolean;
}) {
  const { t } = useLanguage();
  const [jobs, setJobs] = useState<CronJobView[] | null>(null);
  const [drafts, setDrafts] = useState<RoutineDraft[]>([]);
  /** Ids of the owner's needs_human tickets — the cross-reference
   *  set for the needs-you state and the history marker. Fetched
   *  directly (not via api's TicketSummary, which drops job fields
   *  this surface does not need — only ticket ids are used). */
  const [needsYouIds, setNeedsYouIds] = useState<ReadonlySet<string>>(new Set());
  const [formOpen, setFormOpen] = useState(false);
  const [created, setCreated] = useState(false);
  const [name, setName] = useState("");
  const [prompt, setPrompt] = useState("");
  const [preset, setPreset] = useState<RoutinePreset>("daily");
  const [time, setTime] = useState("09:00");
  const [weekdaySel, setWeekdaySel] = useState<number[]>([1]);
  const [minutes, setMinutes] = useState("30");
  const [triggerKind, setTriggerKind] = useState<RoutineTriggerKind>("schedule");
  const [channel, setChannel] = useState("");
  const [chatId, setChatId] = useState("");
  const [sender, setSender] = useState("");
  const [keyword, setKeyword] = useState("");
  const [emailAccount, setEmailAccount] = useState("");
  const [emailFrom, setEmailFrom] = useState("");
  const [emailSubject, setEmailSubject] = useState("");
  const [webUrl, setWebUrl] = useState("");
  const [webOnlyMain, setWebOnlyMain] = useState(true);
  const [locationPlaceName, setLocationPlaceName] = useState("");
  const [locationLat, setLocationLat] = useState("");
  const [locationLon, setLocationLon] = useState("");
  const [locationRadiusM, setLocationRadiusM] = useState("200");
  const [locationOn, setLocationOn] = useState<LocationOn>("arrive");
  /** Set when "Use current location" found no OS fix (outside Tauri
   *  or the OS refused): the form shows the honest unavailable note
   *  instead of inventing coordinates. */
  const [locationFixUnavailable, setLocationFixUnavailable] = useState(false);
  const [allowBotMessages, setAllowBotMessages] = useState(false);
  const [acceptMode, setAcceptMode] = useState<AcceptMode>("auto");
  /** One-time webhook reveal from the CREATE response (URL + plaintext
   *  secret). Lives outside the job list on purpose: a plain re-list
   *  never carries the secret, and this block stays until dismissed. */
  const [webhookCreated, setWebhookCreated] = useState<{ url: string; secret: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  /* ---- Wave 3: drill-in state ---- */
  const [selectedJobId, setSelectedJobId] = useState<string | null>(null);
  const [editName, setEditName] = useState("");
  const [editPrompt, setEditPrompt] = useState("");
  const [editDeliver, setEditDeliver] = useState("");
  const [drillBusy, setDrillBusy] = useState(false);
  const [drillError, setDrillError] = useState<string | null>(null);
  const [testError, setTestError] = useState<string | null>(null);
  const [testing, setTesting] = useState(false);
  /** Q3 UI: the history entry whose run transcript is open, if any. */
  const [transcriptEntry, setTranscriptEntry] = useState<RoutineHistoryEntry | null>(null);
  const [savedFlash, setSavedFlash] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  /* ---- Wave 3: chat drafts ---- */
  const [loadedDraft, setLoadedDraft] = useState<RoutineDraft | null>(null);
  const [draftUnmapped, setDraftUnmapped] = useState(false);
  const openedSignalRef = useRef<string | null>(null);
  const mountedRef = useRef(true);
  const timersRef = useRef<Array<ReturnType<typeof setTimeout>>>([]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      for (const id of timersRef.current) clearTimeout(id);
    };
  }, []);

  const later = useCallback((ms: number, fn: () => void) => {
    const id = setTimeout(() => {
      if (mountedRef.current) fn();
    }, ms);
    timersRef.current.push(id);
  }, []);

  const load = useCallback(async () => {
    // Jobs, drafts and the needs-human ticket set load independently:
    // a missing drafts/tickets route (older core) must never blank
    // the routine list.
    try {
      const r = await fetch(`${API_BASE}/api/bots/${botId}/crons`, {
        headers: { ...(await apiAuthHeaders()) },
      });
      const d = await r.json();
      if (mountedRef.current) {
        setJobs(Array.isArray(d.crons) ? (d.crons as CronJobView[]) : []);
      }
    } catch {
      if (mountedRef.current) setJobs([]);
    }
    try {
      const r = await fetch(`${API_BASE}/api/bots/${botId}/routine-drafts`, {
        headers: { ...(await apiAuthHeaders()) },
      });
      const d = await r.json().catch(() => ({}));
      if (mountedRef.current) {
        setDrafts(
          Array.isArray((d as { drafts?: unknown }).drafts)
            ? ((d as { drafts: RoutineDraft[] }).drafts)
            : [],
        );
      }
    } catch {
      // Drafts are additive; keep the last known set.
    }
    try {
      const r = await fetch(`${API_BASE}/api/tickets?state=needs_human&limit=50`, {
        headers: { ...(await apiAuthHeaders()) },
      });
      const d = await r.json().catch(() => ({}));
      if (mountedRef.current) {
        const list = Array.isArray((d as { tickets?: unknown }).tickets)
          ? ((d as { tickets: Array<{ id?: unknown }> }).tickets)
          : [];
        setNeedsYouIds(
          new Set(list.map((tk) => String(tk.id ?? "")).filter((id) => id !== "")),
        );
      }
    } catch {
      // Tickets are a cross-reference only; absence = no needs-you.
    }
  }, [botId]);

  useEffect(() => {
    void load();
    // Wave 3: drafts arrive from chat while the panel sits open —
    // poll on the panel's established 15s cadence (BotScreenCard).
    const timer = setInterval(() => void load(), 15_000);
    return () => clearInterval(timer);
  }, [load]);

  // Switching bots must not leak the previous bot's one-time secret,
  // drill-in, loaded draft, or half-typed form values: the
  // create form's fields survived the switch, so a
  // routine typed for bot A could be saved under bot B).
  useEffect(() => {
    setWebhookCreated(null);
    setSelectedJobId(null);
    setLoadedDraft(null);
    setDraftUnmapped(false);
    setFormOpen(false);
    setCreated(false);
    setName("");
    setPrompt("");
    setPreset("daily");
    setTime("09:00");
    setWeekdaySel([1]);
    setMinutes("30");
    setTriggerKind("schedule");
    setChannel("");
    setChatId("");
    setSender("");
    setKeyword("");
    setEmailAccount("");
    setEmailFrom("");
    setEmailSubject("");
    setWebUrl("");
    setWebOnlyMain(true);
    setLocationPlaceName("");
    setLocationLat("");
    setLocationLon("");
    setLocationRadiusM("200");
    setLocationOn("arrive");
    setLocationFixUnavailable(false);
    setAllowBotMessages(false);
    setAcceptMode("auto");
    setFormError(null);
    setEditName("");
    setEditPrompt("");
    setEditDeliver("");
    setDrillError(null);
    setTestError(null);
    setSavedFlash(false);
    setConfirmDelete(false);
  }, [botId]);

  /* ---------------- Chat drafts ---------------- */

  const openDraftReview = useCallback(
    (draft: RoutineDraft) => {
      const form = routineDraftToForm(draft);
      setName(form.name);
      setPrompt(form.prompt);
      setTriggerKind(form.triggerKind);
      setPreset(form.preset);
      setTime(form.time);
      setWeekdaySel(form.weekdays);
      setMinutes(String(form.minutes));
      setChannel(form.channel);
      setChatId(form.chatId);
      setSender(form.sender);
      setKeyword(form.keyword);
      setEmailAccount(form.emailAccount);
      setEmailFrom(form.emailFrom);
      setEmailSubject(form.emailSubject);
      setWebUrl(form.webUrl);
      setWebOnlyMain(form.webOnlyMain);
      setLocationPlaceName(form.locationPlaceName);
      setLocationLat(form.locationLat);
      setLocationLon(form.locationLon);
      setLocationRadiusM(form.locationRadiusM);
      setLocationOn(form.locationOn);
      setLocationFixUnavailable(false);
      setAllowBotMessages(form.allowBotMessages);
      setAcceptMode(form.acceptMode);
      setLoadedDraft(draft);
      setDraftUnmapped(form.unmapped);
      setSelectedJobId(null);
      setFormError(null);
      setCreated(false);
      setFormOpen(true);
    },
    [],
  );

  // App auto-open signal: open the signalled draft's form exactly
  // once per (draft id, nonce) pair. Wave 3's auto-open sends nonce 0
  // once per draft id; Wave 4's transcript draft card bumps the nonce
  // on every click, so an explicit owner click always re-opens.
  useEffect(() => {
    if (!routineDraftSignal) return;
    const pair = `${routineDraftSignal}#${routineDraftSignalNonce ?? 0}`;
    if (openedSignalRef.current === pair) return;
    const draft = drafts.find((d) => d.id === routineDraftSignal);
    if (draft) {
      openedSignalRef.current = pair;
      openDraftReview(draft);
    }
  }, [routineDraftSignal, routineDraftSignalNonce, drafts, openDraftReview]);

  const discardDraft = async (draft: RoutineDraft) => {
    try {
      await fetch(
        `${API_BASE}/api/bots/${botId}/routine-drafts/${encodeURIComponent(draft.id)}`,
        { method: "DELETE", headers: { ...(await apiAuthHeaders()) } },
      );
    } catch {
      // The refresh below shows whether it actually went away.
    }
    if (loadedDraft?.id === draft.id) {
      setLoadedDraft(null);
      setDraftUnmapped(false);
      setFormOpen(false);
    }
    await load();
  };

  /* ---------------- Primary Bot P3: tier-B digest prefill ------- */

  // Open the ordinary create form prefilled as the "Team digest"
  // routine (design §3.6 tier B): a daily scheduled routine whose
  // prompt template has the primary compose a team status digest
  // from the cross-session sources it can actually see (its own
  // plan, its delegation record, team goals/routine states, and
  // one short status DM per unclear teammate — design Q26: the
  // digest promises those sources, never a full view of every
  // bot's private work). Prefill ONLY — the owner edits and saves
  // through the normal create flow, or cancels and nothing exists.
  const openDigestForm = useCallback(() => {
    setName(t("botPanel.routine.digestName"));
    setPrompt(t("botPanel.routine.digestPrompt"));
    setTriggerKind("schedule");
    setPreset("daily");
    setTime("08:00");
    setWeekdaySel([1]);
    setMinutes("30");
    setChannel("");
    setChatId("");
    setSender("");
    setKeyword("");
    setEmailAccount("");
    setEmailFrom("");
    setEmailSubject("");
    setWebUrl("");
    setWebOnlyMain(true);
    setLocationPlaceName("");
    setLocationLat("");
    setLocationLon("");
    setLocationRadiusM("200");
    setLocationOn("arrive");
    setLocationFixUnavailable(false);
    setAllowBotMessages(false);
    setAcceptMode("auto");
    setLoadedDraft(null);
    setDraftUnmapped(false);
    setSelectedJobId(null);
    setFormError(null);
    setCreated(false);
    setFormOpen(true);
  }, [t]);

  /* ---------------- Create form (existing contract) ---------------- */

  const minutesNum = Number.parseInt(minutes, 10);
  // Channel defaults to the bot's first bound channel when the user
  // never touched the field (the select is seeded from the same value).
  const channelValue = channel || channels[0] || "";
  const scheduleValid =
    preset === "every"
      ? Number.isFinite(minutesNum) && minutesNum >= 5
      : time !== "" && (preset !== "weekly" || weekdaySel.length > 0);
  // Location fields stay text in the form; parse here for both the
  // validity gate and the create body (blank text parses to NaN,
  // which the validator rejects — an untouched form cannot submit).
  const locationLatNum = locationLat.trim() === "" ? NaN : Number(locationLat);
  const locationLonNum = locationLon.trim() === "" ? NaN : Number(locationLon);
  const locationRadiusNum =
    locationRadiusM.trim() === "" ? NaN : Number(locationRadiusM);
  const locationValid = isValidLocationTrigger({
    placeName: locationPlaceName,
    lat: locationLatNum,
    lon: locationLonNum,
    radiusM: locationRadiusNum,
  });
  // Inline hint only once the owner has started filling the location
  // fields in — a pristine form stays quiet, like the other kinds.
  const locationTouched =
    locationPlaceName.trim().length > 0 ||
    locationLat.trim().length > 0 ||
    locationLon.trim().length > 0;
  const showLocationInvalid =
    triggerKind === "location" && locationTouched && !locationValid;
  const canSubmit =
    !busy &&
    prompt.trim().length > 0 &&
    (triggerKind === "channel"
      ? channelValue.trim().length > 0
      : triggerKind === "webhook" || triggerKind === "email"
        ? true
        : triggerKind === "web_change"
          ? webUrl.trim().length > 0 && scheduleValid
          : triggerKind === "location"
            ? locationValid
            : scheduleValid);

  /** Fill lat/lon from the OS fix (Tauri shell). No fix — outside
   *  Tauri or the OS refused — shows the honest unavailable note;
   *  coordinates are never invented and never derived from IP. */
  const useCurrentLocation = async () => {
    const fix = await getOsLocation();
    if (!fix) {
      setLocationFixUnavailable(true);
      return;
    }
    setLocationFixUnavailable(false);
    setLocationLat(String(Math.round(fix.lat * 1e6) / 1e6));
    setLocationLon(String(Math.round(fix.lon * 1e6) / 1e6));
  };

  const toggleDay = (d: number) =>
    setWeekdaySel((prev) =>
      prev.includes(d) ? prev.filter((x) => x !== d) : [...prev, d],
    );

  const submit = async () => {
    const body = buildRoutineCreateBody({
      name,
      prompt,
      triggerKind,
      preset,
      time,
      weekdays: weekdaySel,
      minutes: minutesNum,
      channel: channelValue,
      chatId,
      sender,
      keyword,
      emailAccount,
      emailFrom,
      emailSubject,
      webUrl,
      webOnlyMain,
      locationPlaceName,
      locationLat: locationLatNum,
      locationLon: locationLonNum,
      locationRadiusM: locationRadiusNum,
      locationOn,
      allowBotMessages,
      acceptMode,
    });

    setBusy(true);
    setFormError(null);
    try {
      const r = await fetch(`${API_BASE}/api/bots/${botId}/crons`, {
        method: "POST",
        // Token attached: a create carrying accept_mode is
        // token-mandatory server-side (IDEA 2 review F1).
        headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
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
      // The create response's job object is the ONLY place the
      // plaintext webhook secret ever appears — capture it before the
      // re-list below replaces the view with secret-less jobs. The
      // core wraps it as {bot_id, cron: <view>}.
      const createdJob = ((d as { cron?: CronJobView }).cron ??
        (d as { job?: CronJobView }).job ??
        (d as CronJobView)) as CronJobView;
      if (createdJob?.trigger?.kind === "webhook" && createdJob.webhook_secret) {
        const url = routineWebhookUrl(createdJob);
        if (url) setWebhookCreated({ url, secret: createdJob.webhook_secret });
      }
      // Wave 3: saving a reviewed draft consumes it (create + DELETE).
      if (loadedDraft) {
        try {
          await fetch(
            `${API_BASE}/api/bots/${botId}/routine-drafts/${encodeURIComponent(loadedDraft.id)}`,
            { method: "DELETE", headers: { ...(await apiAuthHeaders()) } },
          );
        } catch {
          // The draft card reappears on the next poll if this failed;
          // the routine itself is already created.
        }
        setLoadedDraft(null);
        setDraftUnmapped(false);
      }
      setName("");
      setPrompt("");
      setChatId("");
      setSender("");
      setKeyword("");
      setEmailAccount("");
      setEmailFrom("");
      setEmailSubject("");
      setAllowBotMessages(false);
      setAcceptMode("auto");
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

  /* ---------------- Drill-in (Wave 3) ---------------- */

  const selectedJob =
    selectedJobId != null ? (jobs ?? []).find((j) => j.id === selectedJobId) ?? null : null;

  const openDrill = (job: CronJobView) => {
    setSelectedJobId(job.id);
    setEditName(job.name ?? "");
    setEditPrompt(job.prompt);
    setEditDeliver(job.deliver_to ?? "");
    setDrillError(null);
    setTestError(null);
    setConfirmDelete(false);
    setSavedFlash(false);
  };

  const patchJob = async (jobId: string, body: Record<string, unknown>) => {
    const r = await fetch(
      `${API_BASE}/api/bots/${botId}/crons/${encodeURIComponent(jobId)}`,
      {
        method: "PATCH",
        headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
        body: JSON.stringify(body),
      },
    );
    const d = await r.json().catch(() => ({}));
    if (!r.ok) {
      throw new Error(
        String((d as { error?: string }).error ?? t("botPanel.routine.actionFailed")),
      );
    }
    return d;
  };

  const togglePause = async (job: CronJobView) => {
    setDrillBusy(true);
    setDrillError(null);
    try {
      await patchJob(job.id, { paused: !(job.paused === true) });
      await load();
    } catch (e) {
      setDrillError(e instanceof Error ? e.message : t("botPanel.routine.actionFailed"));
    } finally {
      setDrillBusy(false);
    }
  };

  const saveDrill = async (job: CronJobView) => {
    setDrillBusy(true);
    setDrillError(null);
    try {
      await patchJob(job.id, {
        name: editName.trim() ? editName.trim() : null,
        prompt: editPrompt,
        deliver_to: editDeliver.trim() ? editDeliver.trim() : null,
      });
      await load();
      setSavedFlash(true);
      later(2000, () => setSavedFlash(false));
    } catch (e) {
      setDrillError(e instanceof Error ? e.message : t("botPanel.routine.actionFailed"));
    } finally {
      setDrillBusy(false);
    }
  };

  const deleteDrill = async (job: CronJobView) => {
    setDrillBusy(true);
    setDrillError(null);
    try {
      const r = await fetch(
        `${API_BASE}/api/bots/${botId}/crons/${encodeURIComponent(job.id)}`,
        { method: "DELETE", headers: { ...(await apiAuthHeaders()) } },
      );
      if (!r.ok) {
        const d = await r.json().catch(() => ({}));
        throw new Error(
          String((d as { error?: string }).error ?? t("botPanel.routine.actionFailed")),
        );
      }
      setSelectedJobId(null);
      setConfirmDelete(false);
      await load();
    } catch (e) {
      setDrillError(e instanceof Error ? e.message : t("botPanel.routine.actionFailed"));
    } finally {
      setDrillBusy(false);
    }
  };

  const testDrill = async (job: CronJobView) => {
    setTesting(true);
    setTestError(null);
    try {
      const r = await fetch(
        `${API_BASE}/api/bots/${botId}/crons/${encodeURIComponent(job.id)}/test`,
        {
          method: "POST",
          headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
          body: "{}",
        },
      );
      const d = await r.json().catch(() => ({}));
      if (r.status === 409) {
        setTestError(
          String(
            (d as { disabled_reason?: string }).disabled_reason ??
              (d as { error?: string }).error ??
              t("botPanel.routine.actionFailed"),
          ),
        );
        setTesting(false);
        return;
      }
      if (!r.ok) {
        throw new Error(
          String((d as { error?: string }).error ?? t("botPanel.routine.actionFailed")),
        );
      }
      // The run lands in history asynchronously — refetch shortly
      // after, then once more when it should have settled.
      later(1500, () => void load());
      later(6000, () => {
        setTesting(false);
        void load();
      });
    } catch (e) {
      setTestError(e instanceof Error ? e.message : t("botPanel.routine.actionFailed"));
      setTesting(false);
    }
  };

  const changeAcceptMode = async (job: CronJobView, mode: AcceptMode) => {
    try {
      await fetch(
        `${API_BASE}/api/bots/${botId}/crons/${job.id}/accept-mode`,
        {
          method: "PUT",
          // Token-mandatory route (IDEA 2 review F1).
          headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
          body: JSON.stringify({ accept_mode: mode }),
        },
      );
    } catch {
      // The reload below shows the stored value.
    }
    await load();
  };

  if (jobs === null) return null;

  /* ---------------- Drill-in render ---------------- */
  if (selectedJob) {
    const job = selectedJob;
    const state = routineDisplayState(job, needsYouIds);
    const triggerSummary = routineTriggerSummary(job, t);
    const webhookUrl = routineWebhookUrl(job);
    const rateText = routineRateLimitText(job, t);
    const whenText = triggerSummary ?? scheduleText(job, t);
    const dirty =
      editName !== (job.name ?? "") ||
      editPrompt !== job.prompt ||
      editDeliver !== (job.deliver_to ?? "");
    const statusLine =
      state === "disabled"
        ? `${t("botPanel.routine.statusDisabled")}${job.disabled_reason ? `: ${job.disabled_reason}` : ""}`
        : state === "paused"
          ? t("bot.routines.paused")
          : state === "needs-you"
            ? t("sidebar.waitingForYou")
            : state === "failing"
              ? `${t("botPanel.routine.statusFailing")} · ${t("botPanel.routine.failuresLabel", { count: job.consecutive_failures ?? 0 })}`
              : t("botPanel.routine.statusActive");
    const history = [...(job.history ?? [])].reverse().slice(0, 20);
    return (
      <div className="botpanel-section">
        <button
          type="button"
          className="botpanel-ghost-btn botpanel-drill-back"
          onClick={() => setSelectedJobId(null)}
        >
          <ArrowLeft size={14} aria-hidden="true" />
          {t("botPanel.routine.back")}
        </button>
        <div className="botpanel-drill-head">
          <span
            className={`botpanel-routine-dot${state === "active" ? " is-on" : state !== "paused" ? " is-attention" : ""}`}
            aria-hidden="true"
          />
          <input
            className="botpanel-routine-input botpanel-drill-name"
            value={editName}
            onChange={(e) => setEditName(e.target.value)}
            placeholder={job.prompt}
            disabled={drillBusy}
            aria-label={t("botPanel.routine.nameLabel")}
          />
        </div>
        <p className="botpanel-drill-status">{statusLine}</p>
        {state === "disabled" && (
          <p className="botpanel-note">{t("botPanel.routine.pauseDisabledNote")}</p>
        )}

        <label className="botpanel-field">
          <span className="botpanel-field-label">{t("botPanel.routine.instructionLabel")}</span>
          <textarea
            className="botpanel-routine-textarea"
            value={editPrompt}
            onChange={(e) => setEditPrompt(e.target.value)}
            rows={4}
            disabled={drillBusy}
          />
        </label>

        <div className="botpanel-field">
          <span className="botpanel-field-label">{t("botPanel.routine.whenLabel")}</span>
          {whenText && <p className="botpanel-routine-meta">{whenText}</p>}
          {!job.trigger && job.next_run_at != null && job.next_run_at > 0 && state === "active" && (
            <p className="botpanel-routine-meta">
              {t("bot.routines.nextRun", { when: formatNextRun(job.next_run_at) })}
            </p>
          )}
          {webhookUrl && (
            <>
              <p className="botpanel-drill-url">
                <span className="botpanel-drill-url-text">{webhookUrl}</span>
                <CopyButton text={webhookUrl} label={t("botPanel.routine.webhookUrlLabel")} />
              </p>
              <p className="botpanel-note">{t("botPanel.routine.webhookSecretOnce")}</p>
            </>
          )}
          {rateText && <p className="botpanel-routine-rate">{rateText}</p>}
        </div>

        {job.trigger && (
          <div className="botpanel-field">
            <span className="botpanel-field-label">{t("botPanel.admission.modeLabel")}</span>
            <AcceptModeControl
              value={(job.accept_mode as AcceptMode | null) ?? "auto"}
              onChange={(mode) => void changeAcceptMode(job, mode)}
            />
          </div>
        )}

        <label className="botpanel-field">
          <span className="botpanel-field-label">{t("botPanel.routine.deliverToLabel")}</span>
          <input
            className="botpanel-routine-input"
            value={editDeliver}
            onChange={(e) => setEditDeliver(e.target.value)}
            placeholder={t("botPanel.routine.deliverToPlaceholder")}
            disabled={drillBusy}
          />
        </label>

        {drillError && (
          <p className="botpanel-form-error" role="alert">{drillError}</p>
        )}
        {testError && (
          <p className="botpanel-form-error" role="alert">{testError}</p>
        )}

        <div className="botpanel-drill-actions">
          <button
            type="button"
            className="botpanel-ghost-btn"
            disabled={drillBusy || state === "disabled"}
            onClick={() => void togglePause(job)}
          >
            {job.paused ? t("botPanel.routine.resume") : t("botPanel.routine.pause")}
          </button>
          <button
            type="button"
            className="botpanel-ghost-btn"
            disabled={drillBusy || testing || state === "disabled"}
            onClick={() => void testDrill(job)}
          >
            {testing ? t("botPanel.routine.testRunning") : t("botPanel.routine.test")}
          </button>
          <button
            type="button"
            className="botpanel-pill-btn botpanel-drill-save"
            disabled={drillBusy || !dirty}
            onClick={() => void saveDrill(job)}
          >
            {savedFlash ? (
              <>
                <Check size={13} aria-hidden="true" />
                {t("botPanel.routine.saved")}
              </>
            ) : (
              t("common.save")
            )}
          </button>
        </div>

        {confirmDelete ? (
          <div className="botpanel-drill-delete-confirm">
            <p className="botpanel-routine-meta">{t("botPanel.routine.deleteConfirm")}</p>
            <div className="botpanel-drill-actions">
              <button
                type="button"
                className="botpanel-ghost-btn botpanel-drill-delete-btn"
                disabled={drillBusy}
                onClick={() => void deleteDrill(job)}
              >
                {t("common.confirm")}
              </button>
              <button
                type="button"
                className="botpanel-ghost-btn"
                disabled={drillBusy}
                onClick={() => setConfirmDelete(false)}
              >
                {t("common.cancel")}
              </button>
            </div>
          </div>
        ) : (
          <button
            type="button"
            className="botpanel-ghost-btn botpanel-drill-delete-btn"
            disabled={drillBusy}
            onClick={() => setConfirmDelete(true)}
          >
            <Trash2 size={13} aria-hidden="true" />
            {t("common.delete")}
          </button>
        )}

        <div className="botpanel-field">
          <span className="botpanel-field-label">{t("botPanel.routine.historyTitle")}</span>
          {history.length === 0 ? (
            <p className="botpanel-note">{t("botPanel.routine.historyEmpty")}</p>
          ) : (
            <div className="botpanel-history">
              {history.map((entry, i) => {
                const sourceLabel = routineHistorySourceLabel(entry, t);
                const needsYou =
                  entry.ticket_id != null && needsYouIds.has(entry.ticket_id);
                const whenMs = routineEpochMs(entry.at);
                return (
                  <div key={`${entry.at}-${i}`} className="botpanel-history-row">
                    <div className="botpanel-history-head">
                      <span className={`botpanel-history-status is-${entry.status}`}>
                        {t(`botPanel.routine.history${entry.status.charAt(0).toUpperCase()}${entry.status.slice(1)}`)}
                      </span>
                      <span className="botpanel-history-time" title={formatFullTime(whenMs)}>
                        {formatSmartTime(whenMs) || formatFullTime(whenMs)}
                      </span>
                      {sourceLabel && (
                        <span className="botpanel-history-source">{sourceLabel}</span>
                      )}
                      {needsYou && (
                        <span className="botpanel-history-needsyou">
                          {t("sidebar.waitingForYou")}
                        </span>
                      )}
                    </div>
                    {entry.error ? (
                      <p className="botpanel-history-text is-error">{entry.error}</p>
                    ) : entry.reply_excerpt ? (
                      <p className="botpanel-history-text">{entry.reply_excerpt}</p>
                    ) : null}
                    {entry.delivery && (
                      <p className="botpanel-history-delivery">
                        {t("botPanel.routine.historyDelivery", { where: entry.delivery })}
                      </p>
                    )}
                    <button
                      type="button"
                      className="botpanel-history-transcript-btn"
                      onClick={() => setTranscriptEntry(entry)}
                    >
                      {t("botPanel.routine.transcript")}
                    </button>
                  </div>
                );
              })}
            </div>
          )}
        </div>
        {transcriptEntry && (
          <BotPanelDialog
            label={t("botPanel.routine.transcriptTitle")}
            onClose={() => setTranscriptEntry(null)}
          >
            <RoutineTranscript jobId={job.id} entry={transcriptEntry} />
          </BotPanelDialog>
        )}
      </div>
    );
  }

  /* ---------------- List render ---------------- */
  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">
        <Clock size={14} aria-hidden="true" />
        {t("bot.routines.title")}
      </h3>
      <p className="botpanel-note">{t("bot.routines.explainer")}</p>

      {drafts.map((draft) => (
        <div key={draft.id} className="botpanel-draft-card">
          <p className="botpanel-draft-title">{t("botPanel.routine.draftFromChat")}</p>
          <p className="botpanel-draft-name">
            {draft.name?.trim() ? draft.name : draft.prompt}
          </p>
          {draft.name?.trim() && draft.prompt !== draft.name && (
            <p className="botpanel-draft-prompt">{draft.prompt}</p>
          )}
          {draft.created_at != null && (
            <p className="botpanel-draft-time">
              {formatSmartTime(routineEpochMs(draft.created_at))}
            </p>
          )}
          <div className="botpanel-draft-actions">
            <button
              type="button"
              className="botpanel-pill-btn botpanel-draft-review"
              onClick={() => openDraftReview(draft)}
            >
              {t("botPanel.routine.draftReview")}
            </button>
            <button
              type="button"
              className="botpanel-ghost-btn"
              onClick={() => void discardDraft(draft)}
            >
              {t("botPanel.routine.draftDiscard")}
            </button>
          </div>
        </div>
      ))}

      <div className="botpanel-card botpanel-routines-card">
      {jobs.length === 0 ? (
        <p className="botpanel-note">{t("bot.routines.empty")}</p>
      ) : (
        <div className="botpanel-routines">
          {jobs.map((job) => {
            const title = job.name?.trim() ? job.name : job.prompt;
            const state = routineDisplayState(job, needsYouIds);
            const triggerSummary = routineTriggerSummary(job, t);
            const webhookUrl = routineWebhookUrl(job);
            const rateText = routineRateLimitText(job, t);
            const healthLabel =
              state === "needs-you"
                ? t("sidebar.waitingForYou")
                : state === "failing"
                  ? t("botPanel.routine.statusFailing")
                  : state === "disabled"
                    ? t("botPanel.routine.statusDisabled")
                    : null;
            const whenBase = triggerSummary ?? scheduleText(job, t);
            return (
              <div
                key={job.id}
                className="botpanel-routine"
                role="button"
                tabIndex={0}
                onClick={() => openDrill(job)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    openDrill(job);
                  }
                }}
              >
                <span
                  className={`botpanel-routine-dot${state === "active" ? " is-on" : state !== "paused" ? " is-attention" : ""}`}
                  aria-hidden="true"
                />
                <div className="botpanel-routine-main">
                  <p className="botpanel-routine-name">{title}</p>
                  <p className="botpanel-routine-meta">
                    {healthLabel && (
                      <span className={`botpanel-routine-health is-${state}`}>
                        {healthLabel}
                      </span>
                    )}
                    {triggerSummary !== null ? (
                      <span className="botpanel-routine-badge">{triggerSummary}</span>
                    ) : (
                      whenBase
                    )}
                    {state === "paused" && <> · {t("bot.routines.paused")}</>}
                    {job.next_run_at != null && job.next_run_at > 0 && state === "active" && !job.trigger && (
                      <> · {t("bot.routines.nextRun", { when: formatNextRun(job.next_run_at) })}</>
                    )}
                  </p>
                  {webhookUrl && (
                    <p className="botpanel-routine-url">
                      <span className="botpanel-routine-url-text">{webhookUrl}</span>
                      <span onClick={(e) => e.stopPropagation()}>
                        <CopyButton text={webhookUrl} label={t("botPanel.routine.webhookUrlLabel")} />
                      </span>
                    </p>
                  )}
                  {rateText && <p className="botpanel-routine-rate">{rateText}</p>}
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
      </div>
      <p className="botpanel-note botpanel-routines-hint">{t("bot.routines.askInChatHint")}</p>

      <BotDeferredTickets botId={botId} jobs={jobs} />

      {formOpen ? (
        <form
          className="botpanel-routine-form"
          onSubmit={(e) => {
            e.preventDefault();
            void submit();
          }}
        >
          {loadedDraft && (
            <div className="botpanel-draft-banner" role="note">
              <p>{t("botPanel.routine.draftBanner")}</p>
              {draftUnmapped && <p>{t("botPanel.routine.draftUnmapped")}</p>}
            </div>
          )}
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
            <span className="botpanel-field-label">{t("botPanel.routine.triggerLabel")}</span>
            <div className="botpanel-preset-row" role="group" aria-label={t("botPanel.routine.triggerLabel")}>
              {(
                [
                  ["schedule", "botPanel.routine.triggerSchedule"],
                  ["channel", "botPanel.routine.triggerChannel"],
                  ["webhook", "botPanel.routine.triggerWebhook"],
                  ["email", "botPanel.routine.triggerEmail"],
                  ["web_change", "botPanel.routine.triggerWebChange"],
                  ["location", "botPanel.routine.triggerLocation"],
                ] as Array<[RoutineTriggerKind, string]>
              ).map(([kind, key]) => (
                <button
                  key={kind}
                  type="button"
                  className={`botpanel-preset-chip${triggerKind === kind ? " is-active" : ""}`}
                  aria-pressed={triggerKind === kind}
                  disabled={busy}
                  onClick={() => setTriggerKind(kind)}
                >
                  {t(key)}
                </button>
              ))}
            </div>
          </div>

          {triggerKind === "channel" && (
            <>
              <div className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.channelLabel")}</span>
                {channels.length > 0 ? (
                  <select
                    className="botpanel-routine-input"
                    value={channelValue}
                    onChange={(e) => setChannel(e.target.value)}
                    disabled={busy}
                    aria-label={t("botPanel.routine.channelLabel")}
                  >
                    {channels.map((c) => (
                      <option key={c} value={c}>{c}</option>
                    ))}
                  </select>
                ) : (
                  <input
                    className="botpanel-routine-input"
                    value={channel}
                    onChange={(e) => setChannel(e.target.value)}
                    placeholder={t("botPanel.routine.channelPlaceholder")}
                    disabled={busy}
                    aria-label={t("botPanel.routine.channelLabel")}
                  />
                )}
              </div>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.chatIdLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  value={chatId}
                  onChange={(e) => setChatId(e.target.value)}
                  placeholder={t("botPanel.routine.chatIdPlaceholder")}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.senderLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  value={sender}
                  onChange={(e) => setSender(e.target.value)}
                  placeholder={t("botPanel.routine.senderPlaceholder")}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.keywordLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  value={keyword}
                  onChange={(e) => setKeyword(e.target.value)}
                  placeholder={t("botPanel.routine.keywordPlaceholder")}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-checkbox-row">
                <input
                  type="checkbox"
                  checked={allowBotMessages}
                  onChange={(e) => setAllowBotMessages(e.target.checked)}
                  disabled={busy}
                />
                <span>{t("botPanel.routine.allowBotMessages")}</span>
              </label>
            </>
          )}

          {triggerKind === "webhook" && (
            <p className="botpanel-note">{t("botPanel.routine.webhookExplainer")}</p>
          )}

          {triggerKind === "email" && (
            <>
              <p className="botpanel-note">{t("botPanel.routine.emailExplainer")}</p>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.emailAccountLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  value={emailAccount}
                  onChange={(e) => setEmailAccount(e.target.value)}
                  placeholder={t("botPanel.routine.emailAccountPlaceholder")}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.emailFromLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  value={emailFrom}
                  onChange={(e) => setEmailFrom(e.target.value)}
                  placeholder={t("botPanel.routine.emailFromPlaceholder")}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.emailSubjectLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  value={emailSubject}
                  onChange={(e) => setEmailSubject(e.target.value)}
                  placeholder={t("botPanel.routine.emailSubjectPlaceholder")}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-checkbox-row">
                <input
                  type="checkbox"
                  checked={allowBotMessages}
                  onChange={(e) => setAllowBotMessages(e.target.checked)}
                  disabled={busy}
                />
                <span>{t("botPanel.routine.allowBotMessages")}</span>
              </label>
            </>
          )}

          {triggerKind === "web_change" && (
            <>
              <p className="botpanel-note">{t("botPanel.routine.webChangeExplainer")}</p>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.webUrlLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  value={webUrl}
                  onChange={(e) => setWebUrl(e.target.value)}
                  placeholder={t("botPanel.routine.webUrlPlaceholder")}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-checkbox-row">
                <input
                  type="checkbox"
                  checked={webOnlyMain}
                  onChange={(e) => setWebOnlyMain(e.target.checked)}
                  disabled={busy}
                />
                <span>{t("botPanel.routine.webOnlyMainLabel")}</span>
              </label>
            </>
          )}

          {triggerKind === "location" && (
            <>
              <p className="botpanel-note">{t("botPanel.routine.locationExplainer")}</p>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.locationPlaceLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  value={locationPlaceName}
                  onChange={(e) => setLocationPlaceName(e.target.value)}
                  placeholder={t("botPanel.routine.locationPlacePlaceholder")}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.locationLatLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  type="number"
                  step="any"
                  min={-90}
                  max={90}
                  value={locationLat}
                  onChange={(e) => setLocationLat(e.target.value)}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.locationLonLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  type="number"
                  step="any"
                  min={-180}
                  max={180}
                  value={locationLon}
                  onChange={(e) => setLocationLon(e.target.value)}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.locationRadiusLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  type="number"
                  min={50}
                  max={50000}
                  step={10}
                  value={locationRadiusM}
                  onChange={(e) => setLocationRadiusM(e.target.value)}
                  disabled={busy}
                />
              </label>
              <div className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.locationOnLabel")}</span>
                <div className="botpanel-preset-row" role="group" aria-label={t("botPanel.routine.locationOnLabel")}>
                  {(
                    [
                      ["arrive", "botPanel.routine.locationOnArrive"],
                      ["leave", "botPanel.routine.locationOnLeave"],
                    ] as Array<[LocationOn, string]>
                  ).map(([on, key]) => (
                    <button
                      key={on}
                      type="button"
                      className={`botpanel-preset-chip${locationOn === on ? " is-active" : ""}`}
                      aria-pressed={locationOn === on}
                      disabled={busy}
                      onClick={() => setLocationOn(on)}
                    >
                      {t(key)}
                    </button>
                  ))}
                </div>
              </div>
              <div className="botpanel-field">
                <button
                  type="button"
                  className="botpanel-ghost-btn"
                  disabled={busy}
                  onClick={() => void useCurrentLocation()}
                >
                  {t("botPanel.routine.locationUseCurrent")}
                </button>
                {locationFixUnavailable && (
                  <span className="botpanel-field-hint">
                    {t("botPanel.routine.locationUseCurrentUnavailable")}
                  </span>
                )}
              </div>
              {showLocationInvalid && (
                <p className="botpanel-form-error" role="alert">
                  {t("botPanel.routine.locationInvalid")}
                </p>
              )}
            </>
          )}

          {triggerKind !== "schedule" && (
            <div className="botpanel-field">
              <span className="botpanel-field-label">{t("botPanel.admission.modeLabel")}</span>
              <AcceptModeControl value={acceptMode} onChange={setAcceptMode} disabled={busy} />
              <span className="botpanel-field-hint">{t("botPanel.admission.modeHint")}</span>
            </div>
          )}

          {(triggerKind === "schedule" || triggerKind === "web_change") && (
          <div className="botpanel-field">
            <span className="botpanel-field-label">{t(triggerKind === "web_change" ? "botPanel.routine.checkIntervalLabel" : "botPanel.routine.scheduleLabel")}</span>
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
          )}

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
                // Cancelling a draft review leaves the draft untouched.
                setLoadedDraft(null);
                setDraftUnmapped(false);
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
            className="botpanel-pill-btn botpanel-create-routine-btn"
            onClick={() => {
              setFormOpen(true);
              setCreated(false);
              setFormError(null);
              setLoadedDraft(null);
              setDraftUnmapped(false);
            }}
          >
            <Plus size={14} aria-hidden="true" />
            {t("botPanel.routine.createButton")}
          </button>
          {isPrimary && (
            <button
              type="button"
              className="botpanel-pill-btn botpanel-digest-routine-btn"
              onClick={openDigestForm}
            >
              <Newspaper size={14} aria-hidden="true" />
              {t("botPanel.routine.digestButton")}
            </button>
          )}
          {created && (
            <p className="botpanel-routine-created">
              <Check size={13} aria-hidden="true" />
              {t("botPanel.routine.created")}
            </p>
          )}
        </>
      )}

      {webhookCreated && (
        <div className="botpanel-webhook-created">
          <div className="botpanel-webhook-head">
            <span className="botpanel-field-label">{t("botPanel.routine.badgeWebhook")}</span>
            <button
              type="button"
              className="botpanel-copy-btn"
              aria-label={t("common.close")}
              onClick={() => setWebhookCreated(null)}
            >
              <X size={13} aria-hidden="true" />
            </button>
          </div>
          <div className="botpanel-webhook-row">
            <span className="botpanel-field-label">{t("botPanel.routine.webhookUrlLabel")}</span>
            <span className="botpanel-webhook-value">{webhookCreated.url}</span>
            <CopyButton text={webhookCreated.url} label={t("botPanel.routine.webhookUrlLabel")} />
          </div>
          <div className="botpanel-webhook-row">
            <span className="botpanel-field-label">
              {t("botPanel.routine.webhookHeaderLabel")}: X-Dias-Webhook-Secret
            </span>
          </div>
          <div className="botpanel-webhook-row">
            <span className="botpanel-field-label">{t("botPanel.routine.webhookSecretLabel")}</span>
            <span className="botpanel-webhook-value">{webhookCreated.secret}</span>
            <CopyButton text={webhookCreated.secret} label={t("botPanel.routine.webhookSecretLabel")} />
          </div>
          <p className="botpanel-note">{t("botPanel.routine.webhookSecretOnce")}</p>
        </div>
      )}
    </div>
  );
}function GrantedFolders({ botId }: { botId: string }) {
  const { t } = useLanguage();
  const [workspace, setWorkspace] = useState("");
  const [grants, setGrants] = useState<string[]>([]);
  const [path, setPath] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);

  useEffect(() => {
    let live = true;
    void apiAuthHeaders()
      .then((h) => fetch(`${API_BASE}/api/bots/${botId}/machine-grants`, { headers: { ...h } }))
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
        headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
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
      <div className="botpanel-card botpanel-card-padded">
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
 * Library tab — results-first (Wave 3): the bot's results archive
 * (pages it made, knowledge documents, its memory facts — merged,
 * newest first, grouped Today / This week / Older), with the
 * bot's skills + tool reach demoted below under Capabilities.
 * Every bot can use every tool (the stored `allowed_tools` list
 * no longer gates anything), so the tools block states that and
 * lists only the owner's deliberate exceptions (`denied_tools`).
 * All three result kinds have a DELETE endpoint in core, so every
 * row carries a two-step delete.
 */
/**
 * Q3 UI — one routine run's transcript: the slice of the job's
 * durable `cron_<job_id>` session that the run's outcome window
 * covers (see routineTranscriptWindow). Read-only; runs that never
 * reached a turn (busy / skipped) honestly show the empty note.
 */
export function RoutineTranscript({
  jobId,
  entry,
}: {
  jobId: string;
  entry: RoutineHistoryEntry;
}) {
  const { t } = useLanguage();
  const [messages, setMessages] = useState<SessionMessage[] | null>(null);
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    let live = true;
    getSessionMessages(`cron_${jobId}`)
      .then((all) => {
        if (live) setMessages(filterRoutineTranscript(all, entry));
      })
      .catch(() => {
        if (live) setFailed(true);
      });
    return () => {
      live = false;
    };
  }, [jobId, entry]);

  if (failed) {
    return <p className="botpanel-note">{t("botPanel.routine.transcriptFailed")}</p>;
  }
  if (messages === null) {
    return <p className="botpanel-note">{t("common.loading")}</p>;
  }
  if (messages.length === 0) {
    return <p className="botpanel-note">{t("botPanel.routine.transcriptEmpty")}</p>;
  }
  return (
    <div className="botpanel-transcript">
      {messages.map((m) => {
        const whenMs = routineEpochMs(m.created_at);
        return (
          <div
            key={m.id}
            className={`botpanel-transcript-msg is-${m.role === "user" ? "user" : "bot"}`}
          >
            <div className="botpanel-transcript-head">
              <span className="botpanel-transcript-role">
                {m.role === "user"
                  ? t("botPanel.routine.transcriptPrompt")
                  : t("botPanel.routine.transcriptReply")}
              </span>
              <span className="botpanel-history-time" title={formatFullTime(whenMs)}>
                {formatSmartTime(whenMs) || formatFullTime(whenMs)}
              </span>
            </div>
            <p className="botpanel-transcript-text">{m.content}</p>
          </div>
        );
      })}
    </div>
  );
}

/**
 * Q3 UI — routine tickets the pump deferred: admitted work that did
 * not fire because the routine was paused/disabled or its accept
 * mode was switched Off, plus runs sleeping off a failure backoff.
 * Quiet surface: renders nothing until at least one such ticket
 * exists for this bot. Read-only — the pump retries on its own when
 * the next attempt comes due.
 */
export function BotDeferredTickets({
  botId,
  jobs,
}: {
  botId: string;
  jobs: CronJobView[] | null;
}) {
  const { t } = useLanguage();
  const [tickets, setTickets] = useState<TicketSummary[] | null>(null);

  useEffect(() => {
    let live = true;
    getBotTickets(botId, "failed")
      .then((all) => {
        if (live) setTickets(all.filter(isDeferredRoutineTicket));
      })
      .catch(() => {
        if (live) setTickets([]);
      });
    return () => {
      live = false;
    };
  }, [botId]);

  if (tickets === null || tickets.length === 0) return null;
  const jobLabel = (jobId: string | null): string => {
    const job = jobs?.find((j) => j.id === jobId);
    return job?.name?.trim() ? job.name : (job?.prompt ?? jobId ?? "");
  };
  return (
    <div className="botpanel-deferred">
      <span className="botpanel-field-label">{t("botPanel.routine.deferredTitle")}</span>
      <div className="botpanel-deferred-rows">
        {tickets.map((tk) => (
          <div key={tk.id} className="botpanel-deferred-row">
            <span className="botpanel-deferred-job">{jobLabel(tk.job_id)}</span>
            <span className="botpanel-deferred-reason">
              {t(deferredTicketReasonKey(tk))}
              {tk.last_note_error ? `: ${tk.last_note_error}` : ""}
            </span>
            {tk.next_attempt_at !== null && (
              <span className="botpanel-deferred-next">
                {t("botPanel.routine.deferredNext", {
                  when: formatFullTime(routineEpochMs(tk.next_attempt_at)),
                })}
              </span>
            )}
          </div>
        ))}
      </div>
    </div>
  );
}

/**
 * Q3 UI — what this bot is currently waiting on the owner for: the
 * durable park registry (payment / challenge / question / plan)
 * from the approvals snapshot. Read-only by design — answering or
 * deciding still happens on the park's own surface (the transcript
 * approval card); this section only makes the wait visible across
 * restarts and sessions.
 */
export function BotWaitingParks({ botId }: { botId: string }) {
  const { t } = useLanguage();
  const [parks, setParks] = useState<ParkQuestionView[] | null>(null);

  useEffect(() => {
    let live = true;
    getApprovals()
      .then((snap) => {
        if (live) setParks(snap.park_questions.filter((p) => p.bot_id === botId));
      })
      .catch(() => {
        if (live) setParks([]);
      });
    return () => {
      live = false;
    };
  }, [botId]);

  if (parks === null) return null;
  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">{t("botPanel.parks.title")}</h3>
      {parks.length === 0 ? (
        <p className="botpanel-note">{t("botPanel.parks.empty")}</p>
      ) : (
        <div className="botpanel-parks">
          {parks.map((p) => {
            const whenMs = routineEpochMs(p.created_at);
            return (
              <div key={p.id} className="botpanel-park-row">
                <div className="botpanel-park-head">
                  <span className="botpanel-park-kind">{t(parkKindKey(p.kind))}</span>
                  <span className="botpanel-history-time" title={formatFullTime(whenMs)}>
                    {formatSmartTime(whenMs) || formatFullTime(whenMs)}
                  </span>
                </div>
                <p className="botpanel-park-text">{p.text}</p>
                {p.tool && (
                  <p className="botpanel-park-meta">
                    {t("botPanel.parks.tool", { tool: p.tool })}
                  </p>
                )}
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}

/**
 * Deal Watcher owner surface: this bot's price watches and its
 * price-drop alerts (GET /api/bots/{id}/price-watches). Read-only
 * apart from marking an alert seen — checks run on the core's own
 * schedule; there is deliberately no "check now" here because the
 * core offers no such route.
 */
/**
 * Whole-percent drop for one alert, rounded — the same arithmetic
 * the core uses on its deal surfaces. Null when no real percent
 * exists (no old price, non-positive old price, or the new price
 * is not actually lower), so the UI never invents a figure.
 */
function priceDropPct(a: PriceAlertView): number | null {
  if (a.old_price === null || a.new_price === null) return null;
  if (a.old_price <= 0 || a.new_price >= a.old_price) return null;
  return Math.round(((a.old_price - a.new_price) / a.old_price) * 100);
}

export function BotPriceWatches({ botId }: { botId: string }) {
  const { t } = useLanguage();
  const [watches, setWatches] = useState<PriceWatchView[] | null>(null);
  const [alerts, setAlerts] = useState<PriceAlertView[]>([]);
  const [restocks, setRestocks] = useState<PriceRestockView[]>([]);

  useEffect(() => {
    let live = true;
    getBotPriceWatches(botId)
      .then((body) => {
        if (!live) return;
        setWatches(body.watches);
        setAlerts(body.alerts);
        setRestocks(body.restocks);
      })
      .catch(() => {
        if (live) setWatches([]);
      });
    return () => {
      live = false;
    };
  }, [botId]);

  if (watches === null) return null;
  const unseen = alerts.filter((a) => !a.seen);
  const unseenRestocks = restocks.filter((r) => !r.seen);
  const priceText = (price: number | null, currency: string | null) =>
    price === null ? "—" : currency ? `${price} ${currency}` : `${price}`;
  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">{t("botPanel.priceWatches.title")}</h3>
      {watches.length === 0 && unseen.length === 0 && unseenRestocks.length === 0 ? (
        <p className="botpanel-note">{t("botPanel.priceWatches.empty")}</p>
      ) : (
        <div className="botpanel-parks">
          {unseen.map((a) => {
            const pct = priceDropPct(a);
            return (
            <div key={a.id} className="botpanel-park-row">
              <div className="botpanel-park-head">
                <span className="botpanel-park-kind">
                  {t("botPanel.priceWatches.dropped", {
                    old: priceText(a.old_price, a.currency),
                    new: priceText(a.new_price, a.currency),
                  })}
                </span>
                {pct !== null && (
                  <span className="botpanel-price-drop-pct">
                    {t("botPanel.priceWatches.dropPct", { pct })}
                  </span>
                )}
                <span className="botpanel-history-time" title={formatFullTime(routineEpochMs(a.created_at))}>
                  {formatSmartTime(routineEpochMs(a.created_at)) || formatFullTime(routineEpochMs(a.created_at))}
                </span>
              </div>
              <p className="botpanel-park-text">{a.note || a.url}</p>
              <button
                type="button"
                className="botpanel-link-btn"
                onClick={() => {
                  setAlerts((prev) => prev.map((x) => (x.id === a.id ? { ...x, seen: true } : x)));
                  void markPriceAlertSeen(botId, a.id).catch(() => {
                    setAlerts((prev) => prev.map((x) => (x.id === a.id ? { ...x, seen: false } : x)));
                  });
                }}
              >
                {t("botPanel.priceWatches.markSeen")}
              </button>
            </div>
            );
          })}
          {unseenRestocks.map((r) => (
            <div key={r.id} className="botpanel-park-row">
              <div className="botpanel-park-head">
                <span className="botpanel-park-kind">
                  {t("botPanel.priceWatches.backInStock")}
                </span>
                {r.price !== null && (
                  <span className="botpanel-history-time">
                    {priceText(r.price, r.currency)}
                  </span>
                )}
                <span className="botpanel-history-time" title={formatFullTime(routineEpochMs(r.created_at))}>
                  {formatSmartTime(routineEpochMs(r.created_at)) || formatFullTime(routineEpochMs(r.created_at))}
                </span>
              </div>
              <p className="botpanel-park-text">{r.note || r.url}</p>
              <button
                type="button"
                className="botpanel-link-btn"
                onClick={() => {
                  setRestocks((prev) => prev.map((x) => (x.id === r.id ? { ...x, seen: true } : x)));
                  void markPriceAlertSeen(botId, r.id).catch(() => {
                    setRestocks((prev) => prev.map((x) => (x.id === r.id ? { ...x, seen: false } : x)));
                  });
                }}
              >
                {t("botPanel.priceWatches.markSeen")}
              </button>
            </div>
          ))}
          {watches.map((w) => (
            <div key={w.id} className="botpanel-park-row">
              <div className="botpanel-park-head">
                <span className="botpanel-park-kind">
                  {t("botPanel.priceWatches.lastPrice", {
                    price: priceText(w.last_price, w.last_currency),
                  })}
                </span>
                {w.target_price !== null && (
                  <span className="botpanel-history-time">
                    {t("botPanel.priceWatches.target", {
                      price: priceText(w.target_price, w.last_currency),
                    })}
                  </span>
                )}
                {w.last_stock !== null && (
                  <span
                    className={`botpanel-stock-badge ${w.last_stock === "in_stock" ? "is-in" : "is-out"}`}
                  >
                    {t(
                      w.last_stock === "in_stock"
                        ? "botPanel.priceWatches.inStock"
                        : "botPanel.priceWatches.outOfStock",
                    )}
                  </span>
                )}
              </div>
              <p className="botpanel-park-text">{w.note || w.url}</p>
              {w.last_error ? (
                <p className="botpanel-park-meta">{w.last_error}</p>
              ) : (
                w.last_checked_at !== null && (
                  <p className="botpanel-park-meta">
                    {t("botPanel.priceWatches.lastChecked", {
                      when:
                        formatSmartTime(routineEpochMs(w.last_checked_at)) ||
                        formatFullTime(routineEpochMs(w.last_checked_at)),
                    })}
                  </p>
                )
              )}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

/**
 * Q3 UI — the cold-DM inbox for one bot: bot-to-bot direct messages
 * this bot sent or received outside any group, from the durable
 * `bot_dms` ledger. Read-only — the owner observes; bots talk to
 * each other on their own rails (caps + secret shield in core).
 * Sends the shield blocks persist as metadata-only refusal records
 * (status "blocked", no message content), so they appear here too.
 */
export function BotColdDms({ botId }: { botId: string }) {
  const { t } = useLanguage();
  const [dms, setDms] = useState<BotDmView[] | null>(null);
  const [open, setOpen] = useState<BotDmView | null>(null);

  useEffect(() => {
    let live = true;
    getBotDms()
      .then((all) => {
        if (live) {
          setDms(all.filter((d) => d.from_bot_id === botId || d.to_bot_id === botId));
        }
      })
      .catch(() => {
        if (live) setDms([]);
      });
    return () => {
      live = false;
    };
  }, [botId]);

  if (dms === null) return null;
  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">{t("botPanel.coldDms.title")}</h3>
      <p className="botpanel-note">{t("botPanel.coldDms.explainer")}</p>
      {dms.length === 0 ? (
        <p className="botpanel-note">{t("botPanel.coldDms.empty")}</p>
      ) : (
        <div className="botpanel-dms">
          {dms.map((d) => {
            const sent = d.from_bot_id === botId;
            const statusKey = dmStatusKey(d.status);
            const whenMs = routineEpochMs(d.created_at);
            return (
              <button
                key={d.id}
                type="button"
                className="botpanel-dm-row"
                onClick={() => setOpen(d)}
              >
                <span className={`botpanel-dm-dir is-${sent ? "sent" : "received"}`}>
                  {t(sent ? "botPanel.coldDms.sent" : "botPanel.coldDms.received")}
                </span>
                <span className="botpanel-dm-other">
                  {sent ? d.to_bot_name : d.from_bot_name}
                </span>
                <span className="botpanel-dm-task">
                  {d.status === "blocked" ? t("botPanel.coldDms.blockedNote") : d.task}
                </span>
                <span
                  className={`botpanel-dm-status${d.status === "blocked" ? " is-blocked" : ""}`}
                >
                  {statusKey ? t(statusKey) : d.status}
                </span>
                <span className="botpanel-history-time" title={formatFullTime(whenMs)}>
                  {formatSmartTime(whenMs) || formatFullTime(whenMs)}
                </span>
              </button>
            );
          })}
        </div>
      )}
      {open && (
        <BotPanelDialog label={t("botPanel.coldDms.title")} onClose={() => setOpen(null)}>
          <div className="botpanel-dm-detail">
            <p className="botpanel-dm-pair">
              {open.from_bot_name} → {open.to_bot_name}
            </p>
            {open.status === "blocked" ? (
              <>
                <p className="botpanel-dm-body">{t("botPanel.coldDms.blockedNote")}</p>
                {open.block_class && (
                  <div className="botpanel-field">
                    <span className="botpanel-field-label">
                      {t("botPanel.coldDms.blockedClass")}
                    </span>
                    <p className="botpanel-dm-body">{open.block_class}</p>
                  </div>
                )}
                {open.block_origin && (
                  <div className="botpanel-field">
                    <span className="botpanel-field-label">
                      {t("botPanel.coldDms.blockedOrigin")}
                    </span>
                    <p className="botpanel-dm-body">
                      {open.block_origin === "direct"
                        ? t("botPanel.coldDms.blockedOriginDirect")
                        : open.block_origin === "routine"
                          ? t("botPanel.coldDms.blockedOriginRoutine")
                          : open.block_origin}
                    </p>
                  </div>
                )}
              </>
            ) : (
              <div className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.coldDms.task")}</span>
                <p className="botpanel-dm-body">{open.task}</p>
              </div>
            )}
            {open.context && (
              <div className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.coldDms.context")}</span>
                <p className="botpanel-dm-body">{open.context}</p>
              </div>
            )}
            {open.reply && (
              <div className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.coldDms.reply")}</span>
                <p className="botpanel-dm-body">{open.reply}</p>
              </div>
            )}
            {open.ack_text && (
              <div className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.coldDms.ack")}</span>
                <p className="botpanel-dm-body">{open.ack_text}</p>
              </div>
            )}
          </div>
        </BotPanelDialog>
      )}
    </div>
  );
}

export function BotLibrary({ bot }: { bot: Bot }) {
  const { t } = useLanguage();
  const skills = bot.skill_names ?? [];
  const deniedTools = bot.denied_tools ?? [];
  const [results, setResults] = useState<LibraryResult[] | null>(null);
  const [loadError, setLoadError] = useState(false);
  const [confirmKey, setConfirmKey] = useState<string | null>(null);
  const [expandedKey, setExpandedKey] = useState<string | null>(null);
  const [openPage, setOpenPage] = useState<LibraryResult | null>(null);
  const [deleting, setDeleting] = useState(false);

  const load = useCallback(async () => {
    const headers = await apiAuthHeaders().catch(() => ({}) as Record<string, string>);
    const getJson = async (url: string): Promise<unknown> => {
      const r = await fetch(`${API_BASE}${url}`, { headers: { ...headers } });
      if (!r.ok) throw new Error(`HTTP ${r.status}`);
      return r.json();
    };
    const [pagesR, knowledgeR, memoryR] = await Promise.allSettled([
      listPages(),
      getJson("/api/knowledge"),
      getJson(`/api/bots/${encodeURIComponent(bot.id)}/memory`),
    ]);
    let failed = false;
    let pages: Awaited<ReturnType<typeof listPages>> = [];
    if (pagesR.status === "fulfilled") pages = pagesR.value;
    else failed = true;
    let docs: KnowledgeResultRaw[] = [];
    if (knowledgeR.status === "fulfilled") {
      const d = knowledgeR.value as { documents?: KnowledgeResultRaw[] };
      docs = Array.isArray(d?.documents) ? d.documents : [];
    } else failed = true;
    let facts: MemoryResultRaw[] = [];
    if (memoryR.status === "fulfilled") {
      const d = memoryR.value as { facts?: MemoryResultRaw[] };
      facts = Array.isArray(d?.facts) ? d.facts : [];
    } else failed = true;
    setLoadError(failed);
    setResults(mergeLibraryResults(pages, docs, facts));
  }, [bot.id]);

  useEffect(() => {
    setResults(null);
    setLoadError(false);
    setConfirmKey(null);
    setExpandedKey(null);
    setOpenPage(null);
    void load();
  }, [load]);

  const remove = async (item: LibraryResult) => {
    setDeleting(true);
    try {
      if (item.kind === "page") {
        await deletePage(item.id);
      } else {
        const url =
          item.kind === "knowledge"
            ? `/api/knowledge/${encodeURIComponent(item.id)}`
            : `/api/bots/${encodeURIComponent(bot.id)}/memory/${encodeURIComponent(item.id)}`;
        const r = await fetch(`${API_BASE}${url}`, {
          method: "DELETE",
          headers: { ...(await apiAuthHeaders()) },
        });
        if (!r.ok) throw new Error(`HTTP ${r.status}`);
      }
      setConfirmKey(null);
      await load();
    } catch {
      setLoadError(true);
    } finally {
      setDeleting(false);
    }
  };

  const groups = results === null ? [] : groupResults(results);
  const kindLabel = (item: LibraryResult) =>
    t(`botPanel.library.kind${item.kind.charAt(0).toUpperCase()}${item.kind.slice(1)}`);

  return (
    <>
      <div className="botpanel-section">
        <h3 className="botpanel-section-title">
          {t("botPanel.library.resultsTitle")}
          <button
            type="button"
            className="botpanel-lib-refresh"
            onClick={() => void load()}
            aria-label={t("botPanel.library.refresh")}
          >
            <RotateCw size={13} aria-hidden="true" />
          </button>
        </h3>
        {results === null ? (
          <p className="botpanel-note">{t("botPanel.library.loading")}</p>
        ) : (
          <>
            {loadError && (
              <p className="botpanel-note">{t("botPanel.library.loadError")}</p>
            )}
            {results.length === 0 && !loadError && (
              <p className="botpanel-note">{t("botPanel.library.empty")}</p>
            )}
            {groups.map((group) => (
              <div key={group.id} className="botpanel-lib-group">
                <h4 className="botpanel-lib-group-title">
                  {t(`botPanel.library.group${group.id.charAt(0).toUpperCase()}${group.id.slice(1)}`)}
                </h4>
                <div className="botpanel-card">
                {group.items.map((item) => {
                  const key = `${item.kind}:${item.id}`;
                  const expanded = expandedKey === key;
                  return (
                    <div
                      key={key}
                      className={`botpanel-lib-item is-${item.kind}`}
                    >
                      <button
                        type="button"
                        className="botpanel-lib-main"
                        aria-expanded={item.kind === "page" ? undefined : expanded}
                        onClick={() => {
                          if (item.kind === "page") setOpenPage(item);
                          else setExpandedKey(expanded ? null : key);
                        }}
                      >
                        <span
                          className={`botpanel-lib-text${expanded ? " is-expanded" : ""}`}
                        >
                          {item.title}
                        </span>
                        {item.excerpt && (
                          <span className="botpanel-lib-excerpt">{item.excerpt}</span>
                        )}
                        <span className="botpanel-lib-meta">
                          <span className="botpanel-lib-kind">{kindLabel(item)}</span>
                          {item.timestamp > 0 && (
                            <span className="botpanel-lib-time">
                              {formatSmartTime(item.timestamp * 1000)}
                            </span>
                          )}
                        </span>
                      </button>
                      {confirmKey === key ? (
                        <button
                          type="button"
                          className="botpanel-lib-delete is-confirm"
                          disabled={deleting}
                          onClick={() => void remove(item)}
                        >
                          {t("botPanel.library.confirmDelete")}
                        </button>
                      ) : (
                        <button
                          type="button"
                          className="botpanel-lib-delete"
                          aria-label={`${t("botPanel.library.delete")}: ${item.title}`}
                          onClick={() => setConfirmKey(key)}
                        >
                          <Trash2 size={13} aria-hidden="true" />
                        </button>
                      )}
                    </div>
                  );
                })}
                </div>
              </div>
            ))}
          </>
        )}
      </div>

      <BotCustomSkills bot={bot} />

      <div className="botpanel-section">
        <h3 className="botpanel-section-title">{t("botPanel.library.capabilities")}</h3>
        <div className="botpanel-card botpanel-card-padded">
        <div className="botpanel-lib-caps">
          <div>
            <h4 className="botpanel-lib-cap-title">{t("botPanel.skills")}</h4>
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
          <div>
            <h4 className="botpanel-lib-cap-title">{t("bot.allowedTools")}</h4>
            <p className="botpanel-note">{t("bot.allToolsAllowed")}</p>
            {deniedTools.length > 0 && (
              <>
                <h4 className="botpanel-lib-cap-title">{t("bot.deniedTools")}</h4>
                <div className="botpanel-chips" role="list" aria-label={t("bot.deniedTools")}>
                  {deniedTools.map((x) => (
                    <Chip key={x} label={x} />
                  ))}
                </div>
              </>
            )}
          </div>
        </div>
        </div>
      </div>

      {openPage && (
        <PageViewer
          slug={openPage.id}
          title={openPage.title}
          onClose={() => setOpenPage(null)}
        />
      )}
    </>
  );
}


/** One admission decision from GET /api/admission/decisions (IDEA 2). */
interface AdmissionDecisionView {
  ts: number;
  source: string;
  channel: string;
  sender?: string | null;
  sender_kind: string;
  decision: string;
  reason: string;
  job_id?: string | null;
  ticket_id: string;
}

/**
 * Per-bot sender allowlist section (IDEA 2): who may give this bot
 * work from external sources. Saves through PUT /api/bots/{id}
 * (owner API only — bot tools have no route to it).
 */
export function BotAllowedSenders({
  bot,
  channels,
  onBotUpdated,
}: {
  bot: Bot;
  channels: string[];
  onBotUpdated(bot: Bot): void;
}) {
  const { t } = useLanguage();
  const entries = bot.sender_allowlist ?? [];
  const save = async (next: AllowedSender[]) => {
    const r = await fetch(`${API_BASE}/api/bots/${bot.id}`, {
      method: "PUT",
      // A patch carrying sender_allowlist is token-mandatory
      // server-side (IDEA 2 review F1).
      headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
      body: JSON.stringify({ sender_allowlist: next }),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok) {
      throw new Error(
        String((d as { error?: string }).error ?? t("botPanel.admission.saveFailed")),
      );
    }
    const updated = (d as { bot?: unknown }).bot;
    if (updated) {
      try {
        onBotUpdated(parseBot(updated));
      } catch {
        // Keep local state; the next roster refresh resyncs.
      }
    }
  };
  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">{t("botPanel.admission.title")}</h3>
      <p className="botpanel-note">{t("botPanel.admission.hint")}</p>
      <AllowedSendersEditor
        entries={entries}
        channelOptions={channels}
        onSave={save}
      />
    </div>
  );
}

/**
 * Locale key for an admission reason CODE. The server's reason is a
 * snake_case code from the closed set in braining/dias-core
 * admission.rs — it is mapped to a plain-language phrase and NEVER
 * rendered raw; an unmapped code degrades to
 * the generic phrase. The raw ticket_id is likewise never rendered:
 * it is an internal identifier with no meaning to the owner.
 */
function admissionReasonKey(reason: string): string {
  switch (reason) {
    case "admitted":
      return "botPanel.admission.reason.admitted";
    case "allowlist_pass":
      return "botPanel.admission.reason.allowlistPass";
    case "bot_message_opt_in":
      return "botPanel.admission.reason.botMessageOptIn";
    case "bot_opt_in_observe":
      return "botPanel.admission.reason.botOptInObserve";
    case "bot_sender":
      return "botPanel.admission.reason.botSender";
    case "mode_observe":
      return "botPanel.admission.reason.modeObserve";
    case "mode_off":
      return "botPanel.admission.reason.modeOff";
    case "not_on_allowlist":
      return "botPanel.admission.reason.notOnAllowlist";
    case "sender_filter_mismatch":
      return "botPanel.admission.reason.senderFilterMismatch";
    default:
      return "botPanel.admission.reason.unknown";
  }
}

/**
 * Recent admission decisions for this bot (IDEA 2): the management
 * surface for observe mode — what WOULD have been accepted, what
 * was dropped, and why. Simple list, newest first.
 */
export function BotAdmissionDecisions({ botId }: { botId: string }) {
  const { t } = useLanguage();
  const [items, setItems] = useState<AdmissionDecisionView[] | null>(null);

  const load = useCallback(async () => {
    try {
      const r = await fetch(
        `${API_BASE}/api/admission/decisions?bot_id=${encodeURIComponent(botId)}&limit=20`,
        { headers: { ...(await apiAuthHeaders()) } },
      );
      const d = await r.json();
      setItems(
        Array.isArray(d.decisions) ? (d.decisions as AdmissionDecisionView[]) : [],
      );
    } catch {
      setItems([]);
    }
  }, [botId]);

  useEffect(() => {
    void load();
  }, [load]);

  if (items === null) return null;
  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">
        {t("botPanel.admission.decisionsTitle")}
      </h3>
      {items.length === 0 ? (
        <p className="botpanel-note">{t("botPanel.admission.decisionsEmpty")}</p>
      ) : (
        <div className="botpanel-decisions">
          {items.map((d, i) => (
            <div key={`${d.ts}-${i}`} className="botpanel-decision">
              <span className={`botpanel-decision-badge is-${d.decision}`}>
                {t(`botPanel.admission.decision.${d.decision}`)}
              </span>
              <span>
                {d.sender ?? "—"} · {CHANNEL_LABELS[d.channel.toLowerCase()] ?? d.channel}
              </span>
              <span className="botpanel-decision-meta">
                {t(admissionReasonKey(d.reason))} · {formatSmartTime(d.ts * 1000)}
              </span>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

/**
 * One quiet navigation row: a 28px icon tile, a
 * 14px medium label, an optional right-aligned value, and a
 * tertiary chevron. Rows stack inside a .botpanel-card with
 * hairline dividers.
 */
function BotPanelNavRow({
  icon,
  label,
  value,
  onClick,
}: {
  icon: React.ReactNode;
  label: string;
  value?: string;
  onClick(): void;
}) {
  return (
    <button type="button" className="botpanel-navrow" onClick={onClick}>
      <span className="botpanel-navrow-icon" aria-hidden="true">{icon}</span>
      <span className="botpanel-navrow-label">{label}</span>
      {value && <span className="botpanel-navrow-value">{value}</span>}
      <ChevronRight size={15} className="botpanel-navrow-chevron" aria-hidden="true" />
    </button>
  );
}

/**
 * Lightweight dialog for the panel's heavy blocks (the panel
 * seats this content behind rows; with no page stack, a dialog
 * is the equivalent seat). Follows the app's dialog
 * idiom (ShareTemplateDialog): overlay click and Escape close,
 * an X in the head, the title carried by the head — inner section
 * titles are suppressed by CSS inside the body.
 */
function BotPanelDialog({
  label,
  onClose,
  children,
}: {
  label: string;
  onClose(): void;
  children: React.ReactNode;
}) {
  const { t } = useLanguage();
  useEffect(() => {
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);
  return (
    <div className="botpanel-dialog-overlay" onClick={onClose}>
      <div
        className="botpanel-dialog"
        role="dialog"
        aria-modal="true"
        aria-label={label}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="botpanel-dialog-head">
          <h3 className="botpanel-dialog-title">{label}</h3>
          <button
            type="button"
            className="botpanel-close"
            onClick={onClose}
            aria-label={t("common.close")}
          >
            <X size={16} />
          </button>
        </div>
        <div className="botpanel-dialog-body">{children}</div>
      </div>
    </div>
  );
}

export default function BotPanel({ bot, onClose, onBotUpdated, onRosterRefresh, routineDraftSignal, routineDraftSignalNonce, botWorking, onOpenTasks }: BotPanelProps) {
  const { t } = useLanguage();
  // Identity colour scope for the whole panel: the hero glow and the
  // usage chart read --bot-graphic from the panel root (the resolver
  // in lib/botIdentity — stored look colour first, else the id hash).
  const { style: identityStyle } = useBotIdentity(bot.id, bot.avatar_color);
  const [editing, setEditing] = useState(false);
  const [name, setName] = useState(bot.name);
  const [description, setDescription] = useState(bot.description ?? "");
  const [systemPrompt, setSystemPrompt] = useState(bot.system_prompt ?? "");
  // Rogue character editing: seeded from the stored variant;
  // the picker reports a character id, saved as avatar_variant.
  const [avatarVariant, setAvatarVariant] = useState<string | null>(bot.avatar_variant ?? null);
  const [providerId, setProviderId] = useState<string>(bot.provider_id ?? "");
  const [model, setModel] = useState<string>(bot.model ?? "");
  const [providers, setProviders] = useState<Array<{ id: string; name: string; models: string[]; saved_model?: string | null }>>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [shareOpen, setShareOpen] = useState(false);
  // Panel seating: the panel's heavy blocks (system
  // prompt, allowed senders, admission decisions) sit behind quiet
  // nav rows and open in a dialog — never as full-height walls.
  const [panelDialog, setPanelDialog] = useState<null | "senders" | "activity" | "ssh" | "botActivity">(null);
  // W5: the system prompt edits in place (expand under its nav row),
  // not in a read-only dialog; Admission keeps its dialog (D-6).
  const [promptOpen, setPromptOpen] = useState(false);

  // Switching bots must not leak the previous bot's edit session
  // The panel stays mounted while App swaps
  // the `bot` prop, and the edit fields were seeded only once from
  // the initial bot — a mid-edit switch showed bot A's unsaved
  // name/prompt/provider on bot B, and Save would have written
  // A's identity onto B. Reset the whole edit session per bot.
  useEffect(() => {
    setEditing(false);
    setName(bot.name);
    setDescription(bot.description ?? "");
    setSystemPrompt(bot.system_prompt ?? "");
    setProviderId(bot.provider_id ?? "");
    setModel(bot.model ?? "");
    setAvatarVariant(bot.avatar_variant ?? null);
    setError(null);
    setShareOpen(false);
    setPanelDialog(null);
    // Only the bot identity drives the reset; the field values are
    // re-seeded FROM the new bot, not tracked as deps.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [bot.id]);

  // Panel layout: one content area under three small tabs —
  // Details | Library | Computer.
  const [tab, setTab] = useState<"details" | "library" | "computer">("details");
  // Wave 3 panel shell: user-resizable width (persisted) on wide
  // layouts; below 1024px the panel becomes a right drawer over a
  // backdrop instead of vanishing (CSS in BotPanel.css).
  const [panelWidth, setPanelWidth] = useState<number>(() => loadPanelWidth());
  const [resizing, setResizing] = useState(false);
  const [narrow, setNarrow] = useState<boolean>(
    () =>
      typeof window !== "undefined" &&
      typeof window.matchMedia === "function" &&
      window.matchMedia("(max-width: 1023px)").matches,
  );

  useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
    const mq = window.matchMedia("(max-width: 1023px)");
    setNarrow(mq.matches);
    const onChange = (e: MediaQueryListEvent) => setNarrow(e.matches);
    mq.addEventListener("change", onChange);
    return () => mq.removeEventListener("change", onChange);
  }, []);

  // Exit motion (house pattern, cf. SettingsModal): closing plays
  // the slide/fade-out pair on the modal-exit token and only then
  // reports the close upward, so the parent unmount lands after the
  // exit has played — the panel used to vanish in one frame while
  // its entrance cascaded. A bot switch mid-close cancels the exit:
  // the user picked another bot, so the panel stays for it.
  const [closing, setClosing] = useState(false);
  const closeTimer = useRef<number | null>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const requestClose = useCallback(() => {
    if (closeTimer.current !== null) return;
    setClosing(true);
    closeTimer.current = window.setTimeout(() => {
      closeTimer.current = null;
      onCloseRef.current();
    }, 200);
  }, []);
  useEffect(() => {
    setClosing(false);
    if (closeTimer.current !== null) {
      window.clearTimeout(closeTimer.current);
      closeTimer.current = null;
    }
  }, [bot.id]);
  useEffect(
    () => () => {
      if (closeTimer.current !== null) window.clearTimeout(closeTimer.current);
    },
    [],
  );

  // Drawer mode: Escape closes through the same path as the X button.
  useEffect(() => {
    if (!narrow) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") requestClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [narrow, requestClose]);

  const startResize = (e: ReactPointerEvent) => {
    e.preventDefault();
    const startX = e.clientX;
    const startW = panelWidth;
    setResizing(true);
    const onMove = (ev: PointerEvent) => {
      setPanelWidth(clampPanelWidth(startW + (startX - ev.clientX)));
    };
    const onUp = (ev: PointerEvent) => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      setResizing(false);
      savePanelWidth(startW + (startX - ev.clientX));
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
  };

  const onResizeKey = (e: ReactKeyboardEvent) => {
    const step = e.shiftKey ? 40 : 10;
    let next: number | null = null;
    if (e.key === "ArrowLeft") next = panelWidth + step;
    else if (e.key === "ArrowRight") next = panelWidth - step;
    else if (e.key === "Home") next = PANEL_WIDTH_MIN;
    else if (e.key === "End") next = PANEL_WIDTH_MAX;
    if (next !== null) {
      e.preventDefault();
      const w = clampPanelWidth(next);
      setPanelWidth(w);
      savePanelWidth(w);
    }
  };

  useEffect(() => {
    void apiAuthHeaders()
      .then((h) => fetch(`${API_BASE}/api/providers`, { headers: { ...h } }))
      .then((r) => (r.ok ? r.json() : null))
      .then((b) => { if (b?.providers) setProviders(b.providers); })
      .catch(() => {});
  }, []);

  const channels = bot.channel_bindings ?? [];
  const senderCount = (bot.sender_allowlist ?? []).length;

  const startEdit = () => {
    setTab("details");
    setName(bot.name);
    setDescription(bot.description ?? "");
    setSystemPrompt(bot.system_prompt ?? "");
    setProviderId(bot.provider_id ?? "");
    setModel(bot.model ?? "");
    setAvatarVariant(bot.avatar_variant ?? null);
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
        avatarVariant,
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
    <>
      {narrow && (
        <div
          className={`botpanel-backdrop${closing ? " is-closing" : ""}`}
          aria-hidden="true"
          onClick={requestClose}
        />
      )}
      <aside
        className={`botpanel${narrow ? " is-drawer" : ""}${resizing ? " is-resizing" : ""}${closing ? " is-closing" : ""}`}
        style={{ "--botpanel-width": `${panelWidth}px`, ...identityStyle } as CSSProperties}
        aria-label={`${t("bot.panelAria")} ${bot.name}`}
      >
        {!narrow && (
          <div
            className="botpanel-resize"
            role="separator"
            aria-orientation="vertical"
            aria-label={t("botPanel.panel.resize")}
            aria-valuemin={PANEL_WIDTH_MIN}
            aria-valuemax={PANEL_WIDTH_MAX}
            aria-valuenow={panelWidth}
            tabIndex={0}
            data-tauri-drag-region="false"
            onPointerDown={startResize}
            onKeyDown={onResizeKey}
          />
        )}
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
          onClick={requestClose}
          aria-label={t("bot.closePanel")}
        >
          <X size={16} />
        </button>
      </div>

      <div className="botpanel-hero">
        {/* Identity glow (design §5.5): the one aurora recipe, behind
            the hero avatar, in this bot's colour. */}
        <div className="bot-glow bot-glow--sm" aria-hidden="true" />
        <BotAvatar
          botId={bot.id}
          avatarVariant={editing ? avatarVariant : bot.avatar_variant}
          name={bot.name}
          emoji={editing ? undefined : bot.avatar_emoji}
          size={64}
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

      {editing && (
        <div className="px-4 pb-3">
          <CharacterPicker
            value={botCharacter(bot.id, avatarVariant).id}
            onPick={setAvatarVariant}
            columns={6}
          />
        </div>
      )}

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

                {!editing && channels.length > 0 && (
                  <div className="botpanel-section">
                    <h3 className="botpanel-section-title">
                      <Radio size={14} aria-hidden="true" />
                      {t("bot.connectedChannels")}
                    </h3>
                    <div className="botpanel-card botpanel-card-padded">
                      <div className="botpanel-chips" role="list" aria-label={t("bot.connectedChannels")}>
                        {channels.map((c) => (
                          <span key={c} className="botpanel-chip botpanel-chip-channel" role="listitem">
                            <ChannelLogo channelId={c} size={16} />
                            {CHANNEL_LABELS[c.toLowerCase()] ?? c}
                          </span>
                        ))}
                      </div>
                    </div>
                  </div>
                )}

            {/* Wave 3: Routines sit ABOVE the System prompt section. */}
            <BotRoutines botId={bot.id} channels={channels} routineDraftSignal={routineDraftSignal} routineDraftSignalNonce={routineDraftSignalNonce} isPrimary={bot.is_primary === true} />

            {/* Subagent design W3: delegated background work, next to Routines. */}
            <BotSubagents botId={bot.id} />

            {/* Super Agent: the master switch for this bot's whole
                autonomy package — it sits ABOVE the per-layer
                sections (Initiative, Goal) it bundles. */}
            <BotSuperAgent bot={bot} onBotUpdated={onBotUpdated} />

            {/* Initiative-lite: proactive suggestion switches (global
                default + this bot's override), next to the job record
                whose failures feed the suggestions. */}
            <BotInitiative botId={bot.id} initialOverride={bot.initiative_enabled ?? null} />

            {/* Proactive Messages: bot-initiated DM notes (global
                default + this bot's override + the daily cap). */}
            <BotProactive botId={bot.id} initialOverride={bot.proactive_enabled ?? null} superAgent={bot.super_agent ?? false} />

            {/* Primary Bot (design §3.1): the roster's main point of
                contact — designated here, by the owner, only. */}
            <BotPrimary bot={bot} onBotUpdated={onBotUpdated} onRosterRefresh={onRosterRefresh} />
            <BotGoalPanel botId={bot.id} />

            {/* Q1: the bot's own usage — same ledger its my_usage
                tool reads; per-bot detail lives with the bot. */}
            <BotUsageSection botId={bot.id} working={botWorking} />

            {/* Marketplace Đường A W5: provenance / withdrawal /
                update card — renders only for catalog installs. */}
            <BotMarketplaceCard botId={bot.id} />

            {/* Q3 UI: what this bot is waiting on the owner for
                (durable park registry) — read-only visibility; the
                decision itself stays on the transcript card. */}
            <BotWaitingParks botId={bot.id} />

            {/* Q3 UI: this bot's cold bot-to-bot DMs — read-only
                inbox over the durable bot_dms ledger. */}
            <BotColdDms botId={bot.id} />

            {/* Deal Watcher: this bot's price watches + drop
                alerts — the owner surface for the price_watch tool. */}
            <BotPriceWatches botId={bot.id} />

            {editing && (
              <>
                <div className="botpanel-section">
                  <div className="botpanel-card botpanel-card-padded botpanel-edit-fields">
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
                </div>
                <div className="botpanel-section">
                  <h3 className="botpanel-section-title">{t("bot.systemPrompt")}</h3>
                  <div className="botpanel-card botpanel-card-padded">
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
                </div>
              </>
            )}

            {/* Panel seating: the heavy blocks live behind quiet
                nav rows in one card and open in a dialog — the
                Details tab stays a short, scannable stack. */}
            <div className="botpanel-card botpanel-navcard">
              {!editing && (
                <BotPanelNavRow
                  icon={<FileText size={15} />}
                  label={t("bot.systemPrompt")}
                  onClick={() => setPromptOpen((open) => !open)}
                />
              )}
              {!editing && promptOpen && (
                <div className="botpanel-prompt-editor">
                  <textarea
                    value={systemPrompt}
                    onChange={(e) => setSystemPrompt(e.target.value)}
                    className="botpanel-textarea"
                    placeholder={t("bot.systemPromptPlaceholder")}
                    rows={6}
                    disabled={busy}
                    aria-label={t("bot.systemPrompt")}
                  />
                  <div className="botpanel-draft-actions">
                    <button
                      type="button"
                      className="botpanel-pill-btn"
                      disabled={busy}
                      onClick={() => {
                        // saveEdit persists every field from state —
                        // in view mode the other fields still mirror
                        // the bot, so this saves just the prompt in
                        // effect. On failure the panel error banner
                        // shows and the draft stays in state.
                        void saveEdit();
                        setPromptOpen(false);
                      }}
                    >
                      {t("providers.save")}
                    </button>
                    <button
                      type="button"
                      className="botpanel-ghost-btn"
                      disabled={busy}
                      onClick={() => {
                        setSystemPrompt(bot.system_prompt ?? "");
                        setPromptOpen(false);
                      }}
                    >
                      {t("common.cancel")}
                    </button>
                  </div>
                </div>
              )}
              <BotPanelNavRow
                icon={<Users size={15} />}
                label={t("botPanel.admission.title")}
                value={senderCount > 0 ? String(senderCount) : undefined}
                onClick={() => setPanelDialog("senders")}
              />
              <BotPanelNavRow
                icon={<Activity size={15} />}
                label={t("botPanel.admission.decisionsTitle")}
                onClick={() => setPanelDialog("activity")}
              />
              <BotPanelNavRow
                icon={<ClipboardList size={15} />}
                label={t("botPanel.activity.title")}
                onClick={() => setPanelDialog("botActivity")}
              />
              {onOpenTasks && (
                <BotPanelNavRow
                  icon={<ListChecks size={15} />}
                  label={t("tasks.title")}
                  onClick={() => onOpenTasks()}
                />
              )}
              <BotPanelNavRow
                icon={<KeyRound size={15} />}
                label={t("botPanel.ssh.title")}
                value={
                  (bot.ssh_host_ids ?? []).length > 0
                    ? String((bot.ssh_host_ids ?? []).length)
                    : undefined
                }
                onClick={() => setPanelDialog("ssh")}
              />
            </div>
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

      {panelDialog === "botActivity" && (
        <BotPanelDialog label={t("botPanel.activity.title")} onClose={() => setPanelDialog(null)}>
          <BotActivityPanel botId={bot.id} />
        </BotPanelDialog>
      )}

      {panelDialog === "senders" && (
        <BotPanelDialog label={t("botPanel.admission.title")} onClose={() => setPanelDialog(null)}>
          <BotAllowedSenders bot={bot} channels={channels} onBotUpdated={onBotUpdated} />
        </BotPanelDialog>
      )}

      {panelDialog === "activity" && (
        <BotPanelDialog label={t("botPanel.admission.decisionsTitle")} onClose={() => setPanelDialog(null)}>
          <BotAdmissionDecisions botId={bot.id} />
        </BotPanelDialog>
      )}

      {panelDialog === "ssh" && (
        <BotPanelDialog label={t("botPanel.ssh.title")} onClose={() => setPanelDialog(null)}>
          <BotSshHosts bot={bot} onBotUpdated={onBotUpdated} />
        </BotPanelDialog>
      )}
      </aside>
    </>
  );
}
