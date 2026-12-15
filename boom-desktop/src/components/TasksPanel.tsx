/**
 * TasksPanel — one read-only view over all background work:
 * subagent jobs, MCP tasks, routines, shell background jobs and
 * meeting watches (GET /api/tasks). This dialog is the one
 * place delegation is visible: every background job, refreshed
 * while open.
 *
 * Read-only on purpose — cancelling/pausing stays with the surface
 * that owns the work (chat tools, the bot's Routines panel).
 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Play, RefreshCw, X } from "lucide-react";
import { useLanguage } from "../lib/language";
import { getTasks, resumeLongRun, type TaskEntry } from "../lib/api";
import {
  TASK_BUCKET_KEYS,
  TASK_BUCKET_ORDER,
  taskStatusView,
  type TaskBucket,
} from "../lib/taskStatus";
import type { Bot } from "../lib/types";

interface Props {
  onClose: () => void;
  bots: Bot[];
}

const KIND_KEYS: Record<string, string> = {
  subagent: "tasks.kindSubagent",
  mcp_task: "tasks.kindMcpTask",
  routine: "tasks.kindRoutine",
  shell: "tasks.kindShell",
  meeting: "tasks.kindMeeting",
  goal_run: "tasks.kindGoalRun",
  long_run: "tasks.kindLongRun",
  external_agent: "tasks.kindExternalAgent",
};

export function TasksPanel({ onClose, bots }: Props) {
  const { t } = useLanguage();
  const [tasks, setTasks] = useState<TaskEntry[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [resumingId, setResumingId] = useState<string | null>(null);
  // Exit motion (house pattern, cf. ConnectionsDialog): play the
  // fade/pop-out pair first, then report the close upward.
  const [closing, setClosing] = useState(false);
  const closeTimer = useRef<number | null>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const requestClose = useCallback(() => {
    if (closing) return;
    setClosing(true);
    closeTimer.current = window.setTimeout(() => onCloseRef.current(), 140);
  }, [closing]);
  useEffect(
    () => () => {
      if (closeTimer.current !== null) window.clearTimeout(closeTimer.current);
    },
    [],
  );

  const load = useCallback(async () => {
    try {
      setTasks(await getTasks());
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    void load();
    const id = setInterval(() => void load(), 10_000);
    return () => clearInterval(id);
  }, [load]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") requestClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [requestClose]);

  const botName = (id: string | null) =>
    id ? (bots.find((b) => b.id === id)?.name ?? id) : null;

  // Board-lite grouping: Working / Waiting / Done / Failed / Other,
  // in that order; empty buckets are not rendered.
  const grouped = useMemo(() => {
    const byBucket = new Map<TaskBucket, TaskEntry[]>();
    for (const task of tasks ?? []) {
      const bucket = taskStatusView(task.status).bucket;
      const list = byBucket.get(bucket) ?? [];
      list.push(task);
      byBucket.set(bucket, list);
    }
    return TASK_BUCKET_ORDER.filter((b) => (byBucket.get(b)?.length ?? 0) > 0).map(
      (b) => ({ bucket: b, items: byBucket.get(b) ?? [] }),
    );
  }, [tasks]);

  return (
    <div
      className={`fixed inset-0 z-50 flex items-stretch justify-center bg-black/60 p-4 sm:items-center ${closing ? "fade-out" : "fade-in"}`}
      role="dialog"
      aria-modal="true"
      aria-label={t("tasks.title")}
      onClick={requestClose}
    >
      <div
        className={`flex max-h-[min(760px,92vh)] w-full max-w-[780px] flex-col overflow-hidden rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--surface)] shadow-2xl ${closing ? "dialog-pop-out" : "dialog-pop-in"}`}
        onClick={(e) => e.stopPropagation()}
      >
        <header className="flex items-center gap-2.5 px-7 pt-6 pb-4">
          <h2 className="flex-1 text-base font-semibold text-[var(--text)]">{t("tasks.title")}</h2>
          <button
            type="button"
            onClick={() => void load()}
            className="inline-flex items-center gap-1 rounded-full border border-[var(--border)] px-3 py-1 text-[13px] font-medium text-[var(--text)] transition hover:bg-[var(--surface-hover)]"
          >
            <RefreshCw size={14} aria-hidden="true" /> {t("tasks.refresh")}
          </button>
          <button
            type="button"
            onClick={requestClose}
            aria-label={t("common.close")}
            className="rounded-full p-1.5 text-[var(--muted)] transition hover:bg-[var(--surface-hover)]"
          >
            <X size={18} aria-hidden="true" />
          </button>
        </header>

        <div className="flex flex-col gap-2 overflow-y-auto px-7 pb-4">
          {error && <p className="text-[13px] text-[var(--muted)]">{error}</p>}
          {tasks !== null && tasks.length === 0 && !error && (
            <p className="text-[13px] text-[var(--muted)]">{t("tasks.empty")}</p>
          )}
          {grouped.map(({ bucket, items }) => (
            <div key={bucket} className="flex flex-col gap-2">
              <h3 className="mt-2 text-[11px] font-semibold uppercase tracking-wider text-[var(--muted)]">
                {t(TASK_BUCKET_KEYS[bucket])} · {items.length}
              </h3>
              {items.map((task) => {
                const view = taskStatusView(task.status);
                return (
                  <div
                    key={`${task.kind}:${task.id}`}
                    className="flex flex-col gap-1 rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-3.5 text-left"
                  >
                    <div className="flex items-center gap-2">
                      <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--text)]">
                        {KIND_KEYS[task.kind] ? t(KIND_KEYS[task.kind]) : task.kind}
                      </span>
                      <span className="min-w-0 flex-1 truncate text-sm font-medium text-[var(--text)]">
                        {task.title}
                      </span>
                      <span className="flex flex-none items-center gap-1.5 rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--muted)]">
                        <span
                          aria-hidden="true"
                          className="h-1.5 w-1.5 rounded-full"
                          style={{ background: view.dot }}
                        />
                        {view.labelKey ? t(view.labelKey) : task.status}
                      </span>
                    </div>
                    <span className="text-xs text-[var(--muted)]">
                      {botName(task.bot_id) && <>{botName(task.bot_id)} · </>}
                      {task.started_at > 0 && new Date(task.started_at * 1000).toLocaleString()}
                      {task.kind === "long_run" && (task.resume_count ?? 0) > 0 && (
                        <> · {t("tasks.resumedBadge", { count: task.resume_count ?? 0 })}</>
                      )}
                    </span>
                    {task.kind === "long_run" && typeof task.budget_mins === "number" && (
                      <div className="mt-1 flex items-center gap-2">
                        <div className="h-1.5 flex-1 overflow-hidden rounded-full bg-[var(--surface-2)]">
                          <div
                            className="h-full rounded-full bg-[var(--accent)] transition-all"
                            style={{
                              width: `${Math.min(
                                100,
                                Math.round(
                                  ((task.elapsed_work_secs ?? 0) /
                                    Math.max(1, task.budget_mins * 60)) *
                                    100,
                                ),
                              )}%`,
                            }}
                          />
                        </div>
                        <span className="text-[11px] tabular-nums text-[var(--muted)]">
                          {Math.floor((task.elapsed_work_secs ?? 0) / 60)}/{task.budget_mins}m
                        </span>
                        {task.can_resume && (
                          <button
                            type="button"
                            disabled={resumingId === task.id}
                            onClick={async () => {
                              setResumingId(task.id);
                              try {
                                await resumeLongRun(task.id);
                                await load();
                              } catch (e) {
                                setError(e instanceof Error ? e.message : String(e));
                              } finally {
                                setResumingId(null);
                              }
                            }}
                            className="inline-flex items-center gap-1 rounded-full border border-[var(--border)] px-2.5 py-0.5 text-[11px] font-medium text-[var(--text)] hover:bg-[var(--surface-2)] disabled:opacity-50"
                          >
                            <Play size={11} aria-hidden="true" /> {t("tasks.resumeRun")}
                          </button>
                        )}
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          ))}
        </div>

        <footer className="px-7 pb-5 pt-1">
          <p className="text-xs text-[var(--muted)]">{t("tasks.readOnlyNote")}</p>
        </footer>
      </div>
    </div>
  );
}
