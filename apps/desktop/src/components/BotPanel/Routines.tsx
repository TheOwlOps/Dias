import { useLanguage } from "../../lib/language";
import { memo, useState, useRef, useEffect, useCallback } from "react";
import { Clock } from "lucide-react";
import { API_BASE, apiAuthHeaders } from "../../lib/api";
import { formatSmartTime } from "../../lib/formatTime";
import {
  type CronJobView,
  type RoutineDraft,
  routineWebhookUrl,
  routineDisplayState,
  routineTriggerSummary,
  routineRateLimitText,
  scheduleText,
  formatNextRun,
  routineEpochMs,
} from "./routineModel";
import { BotDeferredTickets } from "./Activity";
import { CopyButton } from "./RoutineControls";
import { RoutineDetails } from "./RoutineDetails";
import { RoutineForm, useRoutineEditor } from "./RoutineForm";

export { AcceptModeControl } from "./RoutineControls";
export { RoutineTranscript } from "./RoutineDetails";

type BotRoutinesProps = {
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
};

export function BotRoutines(props: BotRoutinesProps) {
  // Never carry in-flight responses, form values or webhook secrets across bots.
  return <RoutinePanel key={props.botId} {...props} />;
}

function RoutinePanel({
  botId,
  channels,
  routineDraftSignal,
  routineDraftSignalNonce,
  isPrimary,
}: BotRoutinesProps) {
  const { t } = useLanguage();
  const [jobs, setJobs] = useState<CronJobView[] | null>(null);
  const [drafts, setDrafts] = useState<RoutineDraft[]>([]);
  /** Ids of the owner's needs_human tickets — the cross-reference
   *  set for the needs-you state and the history marker. Fetched
   *  directly (not via api's TicketSummary, which drops job fields
   *  this surface does not need — only ticket ids are used). */
  const [needsYouIds, setNeedsYouIds] = useState<ReadonlySet<string>>(new Set());
  const [selectedJobId, setSelectedJobId] = useState<string | null>(null);
  const openedSignalRef = useRef<string | null>(null);
  const mountedRef = useRef(true);
  const timersRef = useRef(new Set<ReturnType<typeof setTimeout>>());

  useEffect(() => {
    mountedRef.current = true;
    const timers = timersRef.current;
    return () => {
      mountedRef.current = false;
      for (const id of timers) clearTimeout(id);
      timers.clear();
    };
  }, []);

  const later = useCallback((ms: number, fn: () => void) => {
    if (!mountedRef.current) return;
    const id = setTimeout(() => {
      timersRef.current.delete(id);
      if (mountedRef.current) fn();
    }, ms);
    timersRef.current.add(id);
  }, []);

  const load = useCallback(async () => {
    if (!mountedRef.current) return;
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
    if (!mountedRef.current) return;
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
    if (!mountedRef.current) return;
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

  const editor = useRoutineEditor(botId, channels, load);
  const { openDraftReview, discardDraft } = editor;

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
      setSelectedJobId(null);
      openDraftReview(draft);
    }
  }, [routineDraftSignal, routineDraftSignalNonce, drafts, openDraftReview]);

  if (!jobs) return null;
  const selectedJob = jobs.find((job) => job.id === selectedJobId);
  if (selectedJob) {
    return (
      <RoutineDetails
        key={selectedJob.id}
        botId={botId}
        job={selectedJob}
        needsYouIds={needsYouIds}
        load={load}
        later={later}
        onBack={() => setSelectedJobId(null)}
      />
    );
  }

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

      <RoutineList botId={botId} jobs={jobs} needsYouIds={needsYouIds} onSelect={setSelectedJobId} />
      <RoutineForm editor={editor} channels={channels} isPrimary={isPrimary} />
    </div>
  );
}

// Typing in the create form must not redraw every scheduled job.
const RoutineList = memo(function RoutineList({ botId, jobs, needsYouIds, onSelect }: {
  botId: string;
  jobs: CronJobView[];
  needsYouIds: ReadonlySet<string>;
  onSelect: (id: string) => void;
}) {
  const { t } = useLanguage();
  return (
    <>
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
                  onClick={() => onSelect(job.id)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" || e.key === " ") {
                      e.preventDefault();
                      onSelect(job.id);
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
    </>
  );
});
