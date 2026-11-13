/**
 * BotActivityPanel — per-bot Activity (MausBot census W5, decision
 * D-5): what this bot is waiting on and what it has been running,
 * inside the bot's own panel.
 *
 * Two real sources only, both filtered to this bot:
 *   - Pending approvals (GET /api/approvals) — under the payments-only
 *     policy these are parked payments and owner questions; Allow
 *     once / Deny decide in place through the same API the chat
 *     approval cards use.
 *   - Background work (GET /api/tasks): subagent jobs, MCP tasks,
 *     routines, shell jobs and meeting watches for this bot.
 *
 * Interactive tool calls already live in the chat transcript, so they
 * are not re-listed here; when neither source has anything for this
 * bot, the panel says so plainly instead of padding the list.
 */
import { useCallback, useEffect, useState } from "react";
import { useLanguage } from "../lib/language";
import {
  decideApproval,
  getApprovals,
  getTasks,
  type ApprovalPending,
  type TaskEntry,
} from "../lib/api";
import { formatSmartTime } from "../lib/formatTime";

const KIND_KEYS: Record<string, string> = {
  subagent: "tasks.kindSubagent",
  mcp_task: "tasks.kindMcpTask",
  routine: "tasks.kindRoutine",
  shell: "tasks.kindShell",
  meeting: "tasks.kindMeeting",
};

/** Parked payments first (they expire), then newest first. */
function sortApprovals(list: ApprovalPending[]): ApprovalPending[] {
  return [...list].sort((a, b) => {
    const ap = a.payment ? 0 : 1;
    const bp = b.payment ? 0 : 1;
    if (ap !== bp) return ap - bp;
    return b.created_at - a.created_at;
  });
}

export function BotActivityPanel({ botId }: { botId: string }) {
  const { t } = useLanguage();
  const [approvals, setApprovals] = useState<ApprovalPending[] | null>(null);
  const [tasks, setTasks] = useState<TaskEntry[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [deciding, setDeciding] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      const [snap, allTasks] = await Promise.all([getApprovals(), getTasks()]);
      setApprovals(sortApprovals(snap.pending.filter((p) => p.bot_id === botId)));
      setTasks(
        allTasks
          .filter((task) => task.bot_id === botId)
          .sort((a, b) => b.updated_at - a.updated_at),
      );
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setApprovals((prev) => prev ?? []);
      setTasks((prev) => prev ?? []);
    }
  }, [botId]);

  useEffect(() => {
    void load();
    const id = setInterval(() => void load(), 10_000);
    return () => clearInterval(id);
  }, [load]);

  const decide = async (id: string, decision: "allow_once" | "deny") => {
    setDeciding(id);
    try {
      await decideApproval(id, decision);
    } catch {
      // Expired or already resolved elsewhere — the reload below
      // shows the true state; surface the localized note meanwhile.
      setError(t("approvals.decideFailed"));
    } finally {
      setDeciding(null);
      void load();
    }
  };

  if (approvals === null || tasks === null) return null;

  const empty = approvals.length === 0 && tasks.length === 0;

  return (
    <div className="botpanel-activity">
      {error && (
        <p className="botpanel-note" role="alert">
          {error}
        </p>
      )}
      {empty && !error && (
        <p className="botpanel-note">{t("botPanel.activity.empty")}</p>
      )}

      {approvals.length > 0 && (
        <div className="botpanel-section">
          <h3 className="botpanel-section-title">
            {t("botPanel.activity.waitingTitle")}
          </h3>
          <div className="botpanel-activity-list">
            {approvals.map((p) => {
              const headline = p.payment
                ? [p.payment.amount, p.payment.currency]
                    .filter(Boolean)
                    .join(" ") || p.tool
                : p.tool;
              const sub = p.summary ?? p.payment?.description ?? null;
              return (
                <div key={p.id} className="botpanel-activity-row">
                  <div className="botpanel-activity-main">
                    <span className="botpanel-activity-headline">{headline}</span>
                    {sub && <span className="botpanel-activity-sub">{sub}</span>}
                    <span className="botpanel-activity-meta">
                      {p.tool} · {formatSmartTime(p.created_at * 1000)}
                    </span>
                  </div>
                  <div className="botpanel-activity-actions">
                    <button
                      type="button"
                      className="botpanel-pill-btn"
                      disabled={deciding !== null}
                      onClick={() => void decide(p.id, "allow_once")}
                    >
                      {t("approvals.allowOnce")}
                    </button>
                    <button
                      type="button"
                      className="botpanel-ghost-btn"
                      disabled={deciding !== null}
                      onClick={() => void decide(p.id, "deny")}
                    >
                      {t("approvals.deny")}
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      )}

      {tasks.length > 0 && (
        <div className="botpanel-section">
          <h3 className="botpanel-section-title">
            {t("botPanel.activity.workTitle")}
          </h3>
          <div className="botpanel-activity-list">
            {tasks.map((task) => (
              <div key={`${task.kind}:${task.id}`} className="botpanel-activity-row">
                <div className="botpanel-activity-main">
                  <span className="botpanel-activity-headline">{task.title}</span>
                  <span className="botpanel-activity-meta">
                    {KIND_KEYS[task.kind] ? t(KIND_KEYS[task.kind]) : task.kind}
                    {" · "}
                    {task.status}
                    {task.updated_at > 0 &&
                      ` · ${formatSmartTime(task.updated_at * 1000)}`}
                  </span>
                </div>
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  );
}
