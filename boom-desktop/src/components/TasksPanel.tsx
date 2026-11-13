/**
 * TasksPanel — one read-only view over all background work:
 * subagent jobs, MCP tasks, routines, shell background jobs and
 * meeting watches (GET /api/tasks). Grok Bot surfaces its cloud
 * agents as conversations + a Tasks pane; Boom's equivalent is this
 * dialog: delegation you can SEE, refreshed while open.
 *
 * Read-only on purpose — cancelling/pausing stays with the surface
 * that owns the work (chat tools, the bot's Routines panel).
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { RefreshCw, X } from "lucide-react";
import { useLanguage } from "../lib/language";
import { getTasks, type TaskEntry } from "../lib/api";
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
};

export function TasksPanel({ onClose, bots }: Props) {
  const { t } = useLanguage();
  const [tasks, setTasks] = useState<TaskEntry[] | null>(null);
  const [error, setError] = useState<string | null>(null);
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
          {tasks?.map((task) => (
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
                <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--muted)]">
                  {task.status}
                </span>
              </div>
              <span className="text-xs text-[var(--muted)]">
                {botName(task.bot_id) && <>{botName(task.bot_id)} · </>}
                {task.started_at > 0 && new Date(task.started_at * 1000).toLocaleString()}
              </span>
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
