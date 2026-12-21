import { type SessionMessage, API_BASE } from "../../lib/api";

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

export function emptyRoutineForm(): RoutineDraftFormState {
  return {
    name: "",
    prompt: "",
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
}

/**
 * Invert `buildRoutineCreateBody` for a chat draft: map the draft's
 * schedule/trigger JSON back onto the form's preset model. Anything
 * unrecognized leaves that part at the form defaults and flags
 * `unmapped`. Exported for tests.
 */
export function routineDraftToForm(draft: RoutineDraft): RoutineDraftFormState {
  const out = emptyRoutineForm();
  out.name = draft.name ?? "";
  out.prompt = draft.prompt ?? "";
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
export function formatNextRun(epochSec: number): string {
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

export function scheduleText(job: CronJobView, t: TranslateFn): string {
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

export type RoutinePreset = "daily" | "weekdays" | "weekly" | "every";
