import { useLanguage } from "../../lib/language";
import { useState, useRef, useEffect, useCallback } from "react";
import { Check, Copy, ArrowLeft, Trash2, Clock, Plus, Newspaper, X } from "lucide-react";
import {
  type AcceptMode,
  type CronJobView,
  type RoutineDraft,
  type RoutinePreset,
  type RoutineTriggerKind,
  type LocationOn,
  type RoutineHistoryEntry,
  routineDraftToForm,
  isValidLocationTrigger,
  buildRoutineCreateBody,
  routineWebhookUrl,
  routineDisplayState,
  routineTriggerSummary,
  routineRateLimitText,
  scheduleText,
  formatNextRun,
  routineHistorySourceLabel,
  routineEpochMs,
  filterRoutineTranscript,
} from "./routineModel";
import { API_BASE, apiAuthHeaders, getOsLocation, type SessionMessage, getSessionMessages } from "../../lib/api";
import { formatFullTime, formatSmartTime } from "../../lib/formatTime";
import { BotPanelDialog } from "./Dialog";
import { BotDeferredTickets } from "./Activity";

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
