/**
 * Turn revalidation for conversation views (ChatView / GroupChatView).
 *
 * A view's local `sending` flag only knows about turns IT started.
 * A turn for the same conversation can also be started elsewhere —
 * the user sent in another session and switched back mid-flight, a
 * channel message arrived, a cron fired — and before this module the
 * view had no way to learn about it: it rendered an idle composer
 * over a busy conversation, a probe send hit the server's 429, and a
 * reply that landed while the user watched never rendered.
 *
 * `TurnRevalidator` is the view's server-truth loop:
 * - On start (view/session entry) and every `statusIntervalMs` while
 *   the view stays open, it asks GET /api/turns/status whether a turn
 *   is running for the displayed conversation.
 * - `running` → the view enters its remote-busy presentation
 *   (composer disabled, stop button wired to the cancel endpoint).
 * - While busy, it refetches the conversation's messages every
 *   `messagesIntervalMs` so a reply persisted by the remote turn
 *   renders in place when it lands. Refetches are skipped while a
 *   locally-started turn is active — that turn's own stream drives
 *   the UI and a history replace would wipe its live bubble.
 * - When the status flips back to not-running, busy clears and one
 *   final refetch runs, so the settled transcript is exact.
 *
 * One revalidator serves exactly one displayed conversation: views
 * create it on session entry and `stop()` it on switch/unmount, so
 * stale completions can never mutate a different conversation.
 */

export const TURN_STATUS_POLL_MS = 4_000;
export const BUSY_MESSAGES_POLL_MS = 2_500;

export interface TurnRevalidatorOptions {
  /** True when a turn is running for the displayed conversation. */
  fetchStatus: () => Promise<boolean>;
  /** Reload the displayed conversation's messages from the server. */
  refetchMessages: () => Promise<void>;
  /** Called on every busy transition (remote-busy presentation). */
  onBusyChange: (busy: boolean) => void;
  /**
   * True while a turn started by THIS view is in flight for the
   * displayed conversation. Message refetches are skipped then.
   */
  isLocalTurnActive?: () => boolean;
  statusIntervalMs?: number;
  messagesIntervalMs?: number;
}

export class TurnRevalidator {
  private busy = false;
  private stopped = false;
  private statusTimer: ReturnType<typeof setInterval> | null = null;
  private messagesTimer: ReturnType<typeof setInterval> | null = null;

  constructor(private readonly opts: TurnRevalidatorOptions) {}

  get isBusy(): boolean {
    return this.busy;
  }

  private get statusMs(): number {
    return this.opts.statusIntervalMs ?? TURN_STATUS_POLL_MS;
  }

  private get messagesMs(): number {
    return this.opts.messagesIntervalMs ?? BUSY_MESSAGES_POLL_MS;
  }

  /** Begin polling: an immediate status check, then the light interval. */
  start(): void {
    if (this.statusTimer !== null || this.stopped) return;
    void this.checkNow();
    this.statusTimer = setInterval(() => void this.checkNow(), this.statusMs);
  }

  /** Stop all polling. In-flight checks land as no-ops after this. */
  stop(): void {
    this.stopped = true;
    if (this.statusTimer !== null) {
      clearInterval(this.statusTimer);
      this.statusTimer = null;
    }
    this.stopMessagesTimer();
  }

  /**
   * One status check with its transitions: entering busy starts the
   * message poll; leaving busy stops it and runs the final refetch.
   * A failed status fetch keeps the current state — the next tick
   * retries; a transient blip must not flicker the composer.
   */
  async checkNow(): Promise<void> {
    if (this.stopped) return;
    let running: boolean;
    try {
      running = await this.opts.fetchStatus();
    } catch {
      return;
    }
    if (this.stopped) return;
    if (running && !this.busy) {
      this.busy = true;
      this.opts.onBusyChange(true);
      this.startMessagesTimer();
    } else if (!running && this.busy) {
      this.busy = false;
      this.opts.onBusyChange(false);
      this.stopMessagesTimer();
      if (!this.opts.isLocalTurnActive?.()) {
        try {
          await this.opts.refetchMessages();
        } catch {
          /* the view's own error handling covers refetch failures */
        }
      }
    }
  }

  private startMessagesTimer(): void {
    if (this.messagesTimer !== null) return;
    this.messagesTimer = setInterval(() => void this.pollMessages(), this.messagesMs);
  }

  private stopMessagesTimer(): void {
    if (this.messagesTimer !== null) {
      clearInterval(this.messagesTimer);
      this.messagesTimer = null;
    }
  }

  private async pollMessages(): Promise<void> {
    if (this.stopped || !this.busy) return;
    // A locally-started turn renders through its own stream; a
    // history replace here would wipe its live bubble.
    if (this.opts.isLocalTurnActive?.()) return;
    try {
      await this.opts.refetchMessages();
    } catch {
      /* best-effort: the next tick (or the final refetch) retries */
    }
  }
}

/**
 * Reconcile a polled history into the currently displayed list:
 * the polled rows win (ids, order, text), except a local row whose
 * (role, text) matches a polled row AND carries live-turn metadata
 * (thoughts / plan) keeps its object — adopting the server id — so a
 * just-settled local reply does not lose its Thoughts/plan when the
 * final refetch lands. Returns `prev` unchanged when nothing
 * actually differs, so callers can use it directly in a state
 * setter without re-render churn.
 */
export function reconcilePolledMessages<
  T extends { id: string; role: string; text: string; thoughts?: unknown; plan?: unknown },
>(prev: T[], polled: T[]): T[] {
  const merged = polled.map((row) => {
    const local = prev.find(
      (m) => m.role === row.role && m.text === row.text && (m.thoughts || m.plan),
    );
    return local ? { ...local, id: row.id } : row;
  });
  const unchanged =
    merged.length === prev.length &&
    merged.every((m, i) => m.id === prev[i].id && m.text === prev[i].text);
  return unchanged ? prev : merged;
}
