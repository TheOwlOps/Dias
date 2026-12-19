import {
  type TicketSummary,
  type BotSubagentJob,
  getBotSubagentJobs,
  getBotTickets,
  type ParkQuestionView,
  getApprovals,
  type PriceAlertView,
  type PriceWatchView,
  type PriceRestockView,
  getBotPriceWatches,
  markPriceAlertSeen,
  type BotDmView,
  getBotDms,
} from "../../lib/api";
import { useLanguage } from "../../lib/language";
import { useState, useCallback, useEffect } from "react";
import { Users } from "lucide-react";
import { type CronJobView, routineEpochMs } from "./routineModel";
import { formatFullTime, formatSmartTime } from "../../lib/formatTime";
import { BotPanelDialog } from "./Dialog";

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
