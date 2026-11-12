/**
 * Boom toast notifications — thin wrapper over Sonner's `toast` with the
 * P3.2 duration policy baked in (backlog: implementation-backlog.md P3.2).
 *
 * Sonner's flat 4000ms default does not scale with content, so every Boom
 * toast goes through here:
 *   success 3000 · info 4000 · warning 6000 · error 8000 ·
 *   error with an action (Retry/Undo) 10000 · promise: loading Infinity,
 *   settle success 4000 / error 8000. Infinity is otherwise reserved for
 *   toasts where dismissing early could lose data.
 *
 * The <Toaster> itself is mounted once in App.tsx; styling lives in
 * src/styles/toast.css (Boom tokens, no richColors).
 */
import { toast } from "sonner";

/** Duration policy (ms) — exported so tests can pin the exact numbers. */
export const TOAST_DURATIONS = {
  success: 3000,
  info: 4000,
  warning: 6000,
  error: 8000,
  errorWithAction: 10000,
  promiseLoading: Infinity,
  promiseSuccess: 4000,
  promiseError: 8000,
} as const;

export interface NotifyOptions {
  description?: string;
}

/** Sonner toast id (string with a phantom brand) or a numeric id. */
export type NotifyId = string | number;

function success(message: string, opts?: NotifyOptions): NotifyId {
  return toast.success(message, {
    duration: TOAST_DURATIONS.success,
    description: opts?.description,
  });
}

function info(message: string, opts?: NotifyOptions): NotifyId {
  return toast.info(message, {
    duration: TOAST_DURATIONS.info,
    description: opts?.description,
  });
}

function warning(message: string, opts?: NotifyOptions): NotifyId {
  return toast.warning(message, {
    duration: TOAST_DURATIONS.warning,
    description: opts?.description,
  });
}

function error(message: string, opts?: NotifyOptions): NotifyId {
  return toast.error(message, {
    duration: TOAST_DURATIONS.error,
    description: opts?.description,
  });
}

export interface ErrorAction {
  label: string;
  onClick: () => void;
}

/** Error that needs a decision (Retry / Undo) — lingers longer (10s). */
function errorWithAction(
  message: string,
  action: ErrorAction,
  opts?: NotifyOptions,
): NotifyId {
  return toast.error(message, {
    duration: TOAST_DURATIONS.errorWithAction,
    description: opts?.description,
    action: { label: action.label, onClick: action.onClick },
  });
}

export interface PromiseMessages<T> {
  loading: string;
  success: string | ((data: T) => string);
  error: string | ((err: unknown) => string);
}

/**
 * Track an async operation in place: the loading toast never auto-dismisses
 * (Infinity); when the promise settles the SAME toast flips to success (4s)
 * or error (8s). Sonner's extended-result form carries the per-phase
 * duration into the settled toast.
 */
function promise<T>(p: Promise<T>, messages: PromiseMessages<T>): Promise<T> {
  // Sonner v2's toast.promise returns a handle whose unwrap() yields the
  // original promise (value + rejection preserved) — surface that directly.
  return toast
    .promise(p, {
      loading: messages.loading,
      duration: TOAST_DURATIONS.promiseLoading,
      success: (data: T) => ({
        message:
          typeof messages.success === "function"
            ? messages.success(data)
            : messages.success,
        duration: TOAST_DURATIONS.promiseSuccess,
      }),
      error: (err: unknown) => ({
        message:
          typeof messages.error === "function"
            ? messages.error(err)
            : messages.error,
        duration: TOAST_DURATIONS.promiseError,
      }),
    })
    .unwrap();
}

/** Dismiss one toast by id, or every visible toast when no id is given. */
function dismiss(id?: NotifyId): void {
  toast.dismiss(id);
}

export const notify = {
  success,
  info,
  warning,
  error,
  errorWithAction,
  promise,
  dismiss,
};
