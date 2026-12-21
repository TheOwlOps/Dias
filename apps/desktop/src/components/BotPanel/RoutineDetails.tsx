import { useLanguage } from "../../lib/language";
import { useEffect, useState } from "react";
import { Check, ArrowLeft, Trash2 } from "lucide-react";
import { API_BASE, apiAuthHeaders, type SessionMessage, getSessionMessages } from "../../lib/api";
import { AcceptModeControl, CopyButton } from "./RoutineControls";
import {
  type AcceptMode,
  type CronJobView,
  type RoutineHistoryEntry,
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
import { formatFullTime, formatSmartTime } from "../../lib/formatTime";
import { BotPanelDialog } from "./Dialog";

export function RoutineDetails({ botId, job, needsYouIds, load, later, onBack }: {
  botId: string;
  job: CronJobView;
  needsYouIds: ReadonlySet<string>;
  load: () => Promise<void>;
  later: (ms: number, fn: () => void) => void;
  onBack: () => void;
}) {
  const { t } = useLanguage();
  const [editName, setEditName] = useState(job.name ?? "");
  const [editPrompt, setEditPrompt] = useState(job.prompt);
  const [editDeliver, setEditDeliver] = useState(job.deliver_to ?? "");
  const [drillBusy, setDrillBusy] = useState(false);
  const [drillError, setDrillError] = useState<string | null>(null);
  const [testError, setTestError] = useState<string | null>(null);
  const [testing, setTesting] = useState(false);
  /** Q3 UI: the history entry whose run transcript is open, if any. */
  const [transcriptEntry, setTranscriptEntry] = useState<RoutineHistoryEntry | null>(null);
  const [savedFlash, setSavedFlash] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);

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
      onBack();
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
        onClick={onBack}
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
