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
 *
 * Concurrency rules (bughunt 2026-10-29, batch A):
 * - Status answers are applied in ISSUE order: every check carries a
 *   sequence number and an answer older than the newest applied one
 *   is discarded, so a slow `running: true` can never resurrect busy
 *   after a fresher `false` already cleared it.
 * - The busy flag lives ONLY here. A view that learns out-of-band
 *   that a turn is running (its send was refused with 429) reports it
 *   through `noteExternalBusy()` instead of setting its own flag —
 *   a flag the revalidator does not own can never be cleared by it,
 *   which is how a 429 used to wedge the composer busy forever.
 * - Message refetches are serialized through a single-flight loop:
 *   the busy poll and the final refetch never run concurrently, and
 *   a refetch requested while another is in flight re-runs after it
 *   with fresh data, so a stale snapshot can never land last and
 *   erase the just-arrived reply.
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
  /** Monotonic id of the most recently ISSUED status check. */
  private issuedSeq = 0;
  /** Sequence of the newest status answer APPLIED so far. */
  private appliedSeq = 0;
  /** Single-flight refetch loop (see `runRefetch`). */
  private refetchLoop: Promise<void> | null = null;
  private refetchAgain = false;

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
   * Report an out-of-band busy signal — the view's send was refused
   * with 429 "agent busy", so a turn IS running for this conversation
   * even though no status check has observed it yet. The revalidator
   * takes ownership of the busy flag (entering busy + starting the
   * message poll if it was idle) and immediately reconciles against
   * the server: if the turn already ended, busy clears again at once
   * instead of sticking until some unrelated transition. Resolves
   * when that reconciling check has landed.
   */
  async noteExternalBusy(): Promise<void> {
    if (this.stopped) return;
    if (!this.busy) {
      this.busy = true;
      this.opts.onBusyChange(true);
      this.startMessagesTimer();
    }
    await this.checkNow();
  }

  /**
   * One status check with its transitions: entering busy starts the
   * message poll; leaving busy stops it and runs the final refetch.
   * A failed status fetch keeps the current state — the next tick
   * retries; a transient blip must not flicker the composer. Answers
   * are applied in issue order: a late answer from an older check is
   * discarded when a newer check's answer already landed.
   */
  async checkNow(): Promise<void> {
    if (this.stopped) return;
    const seq = ++this.issuedSeq;
    let running: boolean;
    try {
      running = await this.opts.fetchStatus();
    } catch {
      return;
    }
    if (this.stopped) return;
    if (seq <= this.appliedSeq) return; // stale: a fresher answer won
    this.appliedSeq = seq;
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
          await this.runRefetch();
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
      await this.runRefetch();
    } catch {
      /* best-effort: the next tick (or the final refetch) retries */
    }
  }

  /**
   * Run `refetchMessages` single-flight: never two in flight. A call
   * made while one is running arms exactly one follow-up run, which
   * fetches FRESH data after the current one settles — callers that
   * await this (the final refetch on busy-clear) therefore settle
   * only once the transcript reflects the latest fetch, and no older
   * snapshot can overwrite a newer one by landing last.
   */
  private runRefetch(): Promise<void> {
    this.refetchAgain = true;
    if (this.refetchLoop === null) {
      this.refetchLoop = (async () => {
        try {
          while (this.refetchAgain && !this.stopped) {
            this.refetchAgain = false;
            try {
              await this.opts.refetchMessages();
            } catch {
              /* callers treat refetch as best-effort */
            }
          }
        } finally {
          this.refetchLoop = null;
        }
      })();
    }
    return this.refetchLoop;
  }
}

/**
 * Trailing marker the chat route appends to a persisted user message
 * that carried images (`stored_prompt` in chat.rs). Local user rows
 * keep the bare prompt text, so reconcile must treat the two
 * spellings as the same row.
 */
const IMAGE_SUFFIX = " [📷]";

function matchText(role: string, text: string): string {
  if (role === "user" && text.endsWith(IMAGE_SUFFIX)) {
    return text.slice(0, -IMAGE_SUFFIX.length);
  }
  return text;
}

/**
 * Insert preserved local-only rows into the polled list at the
 * position they held relative to the matched rows: a preserved row
 * lands after exactly the polled rows whose prev-index anchor is
 * smaller than its own. `anchorOfPolled[i]` is the index into `prev`
 * that polled row `i` matched (or -1 when it matched nothing).
 */
function splicePreserved<T>(
  merged: T[],
  anchorOfPolled: number[],
  preserved: Array<{ row: T; prevIdx: number }>,
): T[] {
  if (preserved.length === 0) return merged;
  const out = [...merged];
  for (const { row, prevIdx } of preserved) {
    let at = 0;
    for (let i = 0; i < anchorOfPolled.length; i++) {
      if (anchorOfPolled[i] >= 0 && anchorOfPolled[i] < prevIdx) at = i + 1;
    }
    out.splice(at, 0, row);
    anchorOfPolled.splice(at, 0, prevIdx);
  }
  return out;
}

/**
 * Reconcile a polled history into the currently displayed DM list:
 * the polled rows win (ids, order, text), with two protections for
 * local-only state the server never stored:
 *
 * - Borrowing: a polled row matched to a local row carrying live-turn
 *   metadata (thoughts / plan) or attachments (images) keeps the
 *   local object — adopting the server id — so a just-settled reply
 *   does not lose its Thoughts/plan and a user's photo does not lose
 *   its images (the server persists only the bare text plus the
 *   " [📷]" marker). Matching is by id first, then POSITIONALLY by
 *   (role, text) occurrence: the n-th polled "Done!" pairs with the
 *   n-th local "Done!", so identical replies from different turns
 *   never steal each other's thoughts. A row that cannot be matched
 *   unambiguously borrows nothing.
 * - Preservation: a local row the poll does not contain at all and
 *   that exists only client-side — an interrupted partial stamped
 *   `incomplete`, or a user row still carrying its images — survives
 *   in place instead of vanishing. Per the P2.3 design the streamed
 *   partial is the ONLY surviving record of an interrupted reply.
 *
 * Returns `prev` unchanged when nothing actually differs, so callers
 * can use it directly in a state setter without re-render churn.
 */
export function reconcilePolledMessages<
  T extends {
    id: string;
    role: string;
    text: string;
    thoughts?: unknown;
    plan?: unknown;
    images?: unknown;
    incomplete?: unknown;
  },
>(prev: T[], polled: T[]): T[] {
  // Occurrence keys over prev: id lookup plus the ordinal of each
  // (role, normalized-text) pair, consumed in order by polled rows.
  const prevIdxById = new Map<string, number>();
  const prevIdxByOccurrence = new Map<string, number>();
  {
    const seen = new Map<string, number>();
    prev.forEach((m, i) => {
      if (!prevIdxById.has(m.id)) prevIdxById.set(m.id, i);
      const base = `${m.role} ${matchText(m.role, m.text)}`;
      const n = seen.get(base) ?? 0;
      seen.set(base, n + 1);
      prevIdxByOccurrence.set(`${base} ${n}`, i);
    });
  }
  const matchedPrev = new Set<number>();
  const anchorOfPolled: number[] = [];
  const seenPolled = new Map<string, number>();
  const merged = polled.map((row) => {
    let prevIdx = -1;
    const byId = prevIdxById.get(row.id);
    if (byId !== undefined && !matchedPrev.has(byId)) {
      prevIdx = byId;
    } else {
      const base = `${row.role} ${matchText(row.role, row.text)}`;
      const n = seenPolled.get(base) ?? 0;
      seenPolled.set(base, n + 1);
      const byOcc = prevIdxByOccurrence.get(`${base} ${n}`);
      if (byOcc !== undefined && !matchedPrev.has(byOcc)) prevIdx = byOcc;
    }
    anchorOfPolled.push(prevIdx);
    if (prevIdx < 0) return row;
    matchedPrev.add(prevIdx);
    const local = prev[prevIdx];
    return local.thoughts || local.plan || local.images
      ? { ...local, id: row.id }
      : row;
  });
  // Local-only rows that must survive: interrupted partials (never
  // persisted by design) and user rows still carrying their images.
  const preserved: Array<{ row: T; prevIdx: number }> = [];
  prev.forEach((m, i) => {
    if (matchedPrev.has(i)) return;
    if (m.incomplete || (m.images && !(Array.isArray(m.images) && m.images.length === 0))) {
      preserved.push({ row: m, prevIdx: i });
    }
  });
  const out = splicePreserved(merged, anchorOfPolled, preserved);
  const unchanged =
    out.length === prev.length &&
    out.every(
      (m, i) =>
        m.id === prev[i].id &&
        m.text === prev[i].text &&
        m.thoughts === prev[i].thoughts &&
        m.plan === prev[i].plan &&
        m.images === prev[i].images &&
        m.incomplete === prev[i].incomplete,
    );
  return unchanged ? prev : out;
}

/**
 * Reconcile a polled group detail into the displayed group list —
 * the group counterpart of {@link reconcilePolledMessages}. The
 * polled (server) rows win by id, but entries that exist ONLY on the
 * client survive in place:
 * - stopped/errored partials (`stopped` — P2.3: the streamed partial
 *   is the only record of an interrupted bot reply; the backend
 *   filters cancelled entries out of its results, so they are never
 *   in the polled list);
 * - slash-command / system entries (`bot_id: "system"`, `sys-` ids)
 *   produced locally by the composer;
 * - bot-to-bot DM handoff cards (`bot_id: "__dm__"`), which render a
 *   DM record and are not group messages on the server.
 * Returns `prev` unchanged when nothing actually differs.
 */
export function reconcileGroupMessages<
  T extends { id: string; bot_id: string; text: string; stopped?: unknown },
>(prev: T[], polled: T[]): T[] {
  const polledIds = new Set(polled.map((m) => m.id));
  const prevIdxById = new Map<string, number>();
  prev.forEach((m, i) => {
    if (!prevIdxById.has(m.id)) prevIdxById.set(m.id, i);
  });
  const anchorOfPolled = polled.map((row) => prevIdxById.get(row.id) ?? -1);
  const preserved: Array<{ row: T; prevIdx: number }> = [];
  prev.forEach((m, i) => {
    if (polledIds.has(m.id)) return;
    if (m.stopped || m.bot_id === "system" || m.bot_id === "__dm__" || m.id.startsWith("sys-")) {
      preserved.push({ row: m, prevIdx: i });
    }
  });
  const out = splicePreserved([...polled], anchorOfPolled, preserved);
  const unchanged =
    out.length === prev.length &&
    out.every((m, i) => m.id === prev[i].id && m.text === prev[i].text);
  return unchanged ? prev : out;
}
