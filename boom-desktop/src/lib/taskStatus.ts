/**
 * Task-status presentation for the Tasks feed — pure helpers,
 * unit-tested in taskStatus.test.ts.
 *
 * Core task sources report free-form status strings (subagent jobs,
 * goal/long runs, routines, shell jobs, meetings). The feed used to
 * render the raw string (`paused_payment`) verbatim. Known statuses
 * get a localized label, a quiet dot tone, and a board bucket;
 * unknown strings fall back to the raw text in the "other" bucket —
 * never hidden, never guessed at.
 */

export type TaskBucket = "working" | "waiting" | "done" | "failed" | "other";

export interface TaskStatusView {
  bucket: TaskBucket;
  /** Locale key under `tasks.` for the label; null → show raw. */
  labelKey: string | null;
  /** Dot tone: a CSS color value (design-token based). */
  dot: string;
}

const WORKING = new Set(["running", "watching", "live", "in_progress", "active"]);
const WAITING = new Set([
  "paused_payment",
  "paused",
  "scheduled",
  "triggered",
  "disabled",
  "pending",
  "queued",
]);
const DONE = new Set(["done", "completed", "complete", "ended", "finished", "succeeded", "success"]);
const FAILED = new Set(["failed", "error", "cancelled", "canceled", "stopped", "denied"]);

const LABEL_KEYS: Record<string, string> = {
  running: "tasks.statusRunning",
  watching: "tasks.statusWatching",
  live: "tasks.statusLive",
  in_progress: "tasks.statusRunning",
  active: "tasks.statusRunning",
  paused_payment: "tasks.statusPausedPayment",
  paused: "tasks.statusPaused",
  scheduled: "tasks.statusScheduled",
  triggered: "tasks.statusTriggered",
  disabled: "tasks.statusDisabled",
  pending: "tasks.statusPending",
  queued: "tasks.statusPending",
  done: "tasks.statusDone",
  completed: "tasks.statusDone",
  complete: "tasks.statusDone",
  ended: "tasks.statusDone",
  finished: "tasks.statusDone",
  succeeded: "tasks.statusDone",
  success: "tasks.statusDone",
  failed: "tasks.statusFailed",
  error: "tasks.statusFailed",
  cancelled: "tasks.statusCancelled",
  canceled: "tasks.statusCancelled",
  stopped: "tasks.statusStopped",
  denied: "tasks.statusDenied",
};

const DOTS: Record<TaskBucket, string> = {
  working: "#34d399",
  waiting: "#fbbf24",
  done: "var(--muted)",
  failed: "#f87171",
  other: "var(--muted)",
};

export function taskStatusView(status: string): TaskStatusView {
  const s = status.trim().toLowerCase();
  const bucket: TaskBucket = WORKING.has(s)
    ? "working"
    : WAITING.has(s)
      ? "waiting"
      : DONE.has(s)
        ? "done"
        : FAILED.has(s)
          ? "failed"
          : "other";
  return { bucket, labelKey: LABEL_KEYS[s] ?? null, dot: DOTS[bucket] };
}

/** Bucket display order for the board-style grouping. */
export const TASK_BUCKET_ORDER: TaskBucket[] = [
  "working",
  "waiting",
  "done",
  "failed",
  "other",
];

export const TASK_BUCKET_KEYS: Record<TaskBucket, string> = {
  working: "tasks.bucketWorking",
  waiting: "tasks.bucketWaiting",
  done: "tasks.bucketDone",
  failed: "tasks.bucketFailed",
  other: "tasks.bucketOther",
};
