/**
 * Approval decision surfaces — payments-only policy (owner
 * directive 2026-11-07). Tool calls execute automatically; the ONLY
 * pending that can still park a turn is a Payment (money movement /
 * purchase commitment), so the ONLY card is the payment card:
 * exactly TWO buttons (Allow once / Deny) — there is no remember
 * affordance anywhere anymore, no saved-approvals section, and no
 * Auto Review row/editor on the chat face (Auto Review now scopes
 * to payment decisions in core; its annotation still renders on
 * the payment card it belongs to).
 *
 * Pieces:
 * - `useApprovalsSurface(botId, rosterBotIds)` — the polling data
 *   hook (2s cadence): GET /api/approvals + GET
 *   /api/tickets?state=needs_human, scoped to ONE bot's DM: this
 *   bot's pendings/tickets PLUS the orphan bucket
 *   (lib/approvalPlacement.ts `pendingVisibleInDm` — bot_id null
 *   legacy, bot_id "main" from bot-less main-chat turns, and ids no
 *   longer in the roster, i.e. deleted bots; review F1). Orphans
 *   render at the end of whichever DM is open, while another
 *   EXISTING bot's pendings stay scoped to that bot's own DM.
 *   Decisions are server-side by pending id, so the card's
 *   placement never affects which parked turn resumes.
 * - `ApprovalPendingCardView` / `NeedsHumanTicketCardView` — one
 *   card each, rendered by ChatView at the position `placePendings`
 *   derives (lib/approvalPlacement.ts): anchored after the user
 *   message that opened the turn, or in-flow at the transcript end
 *   for channel-/routine-/ticket-born pendings.
 * - `ApprovalQuestionCardView` — a parked OWNER QUESTION (MRTR,
 *   MCP dual-era Wave 3): a tool asked its owner for more input
 *   mid-call and the call is waiting on the answer. Questions ride
 *   the same snapshot (`questions` key), the same poll and the
 *   same placement as pendings, but a question is NOT an approval:
 *   the card shows the server's prompt lines + one answer field
 *   per input request and submits the owner's answers
 *   (POST /api/approvals/answer); declining fails the waiting
 *   call and approves nothing. Its labels are its own (Answer /
 *   Decline to answer) — no Allow/Deny, no payment accent.
 * - `ApprovalSettledCardView` — the receipt of a decision already
 *   made (Q11): a settled record renders like the payment card,
 *   closed by its final-state badge. An EXPIRED record inside its
 *   late window still offers Allow once / Deny — deciding it posts
 *   to the same decide route and the server opens a continuation
 *   turn, whose progress the card then reports.
 * - `ApprovalPendingStack` — a bucket of ≥2 pendings collapsed to
 *   one header row (Q18: count + summed total when every pending
 *   shares one currency), expanding to the ordinary cards.
 * - `ApprovalsEndArea` — only the failure note (when a decision
 *   could not be recorded) at the end of the transcript; it renders
 *   nothing at rest.
 *
 * Card invariants:
 * - The payment card shows the server-provided structured payment
 *   facts (`payment`: amount / currency / description) with the
 *   humanized summary as fallback text, and exactly Allow once /
 *   Deny. The raw tool name never renders on it (payment-card
 *   polish, 2026-11-08). Auto Review's annotation (`review`) may
 *   render on it; broker floors and the secret shield are untouched
 *   by anything here.
 * - Bot attribution: the raw `bot_id` is NEVER rendered on pending
 *   cards — only a host-resolved display NAME (`botNames`).
 *   Needs-human tickets are the one exception the design keeps:
 *   when no name resolves, the ticket shows a generic unknown-bot
 *   label (the owner's own work item, served by their own API).
 *
 * A pending/ticket seen for the first time fires the existing
 * completion notification helper (`notifyTaskComplete`,
 * preference-gated in lib/notifications.ts) with app-authored
 * "waiting" text. Decide/action failures surface as a small inline
 * note in the end area and trigger a refresh, so a stale card
 * disappears instead of going dead.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import {
  Check,
  ChevronDown,
  ChevronUp,
  Clock,
  HelpCircle,
  History,
  ListChecks,
  ShieldAlert,
  TriangleAlert,
  Wallet,
  X,
} from "lucide-react";
import { useLanguage } from "../lib/language";
import {
  answerApprovalQuestion,
  ApprovalRequestError,
  decideApproval,
  decidePlanApproval,
  denyApprovalQuestion,
  discardTicket,
  getApprovals,
  getNeedsHumanTickets,
  requeueTicket,
  type ApprovalDecision,
  type ApprovalPending,
  type ApprovalQuestion,
  type ApprovalQuestionField,
  type ApprovalReview,
  type ApprovalSettled,
  type PlanApprovalDecision,
  type TicketSummary,
} from "../lib/api";
import { pendingVisibleInDm } from "../lib/approvalPlacement";
import { summarizeHiddenChars } from "../lib/hiddenChars";
import { notifyTaskComplete } from "../lib/notifications";

const POLL_MS = 2000;

export interface ApprovalsSurface {
  pending: ApprovalPending[];
  questions: ApprovalQuestion[];
  /** Settled approvals (Q11/Q18): decided/expired receipts that
   *  stay in the transcript; expired ones may still take a late
   *  decision inside their late window. */
  settled: ApprovalSettled[];
  tickets: TicketSummary[];
  notice: string | null;
  busyId: string | null;
  decide: (p: ApprovalPending, decision: ApprovalDecision) => Promise<void>;
  /** Late decision on an expired settled record (same decide
   *  route; the server opens the continuation turn). */
  decideSettled: (s: ApprovalSettled, decision: ApprovalDecision) => Promise<void>;
  /** P3: decide a parked plan (approve / edit with steps / decline). */
  decidePlan: (
    p: ApprovalPending,
    decision: PlanApprovalDecision,
    steps?: string[],
  ) => Promise<void>;
  answerQuestion: (
    q: ApprovalQuestion,
    inputResponses: Record<string, { answer: unknown }>,
  ) => Promise<void>;
  declineQuestion: (q: ApprovalQuestion) => Promise<void>;
  actOnTicket: (tk: TicketSummary, action: "requeue" | "discard") => Promise<void>;
}

/**
 * Poll approvals + needs-human tickets, scoped to one bot's DM.
 * Visible in this DM: pendings/tickets of `botId`, plus the orphan
 * bucket (bot_id null / "main" / not in `rosterBotIds` — see
 * `pendingVisibleInDm`). `rosterBotIds` omitted/null = roster not
 * known yet: only the definitional orphans (null / "main") join
 * this bot's own rows until it lands. `botId === null` (no bot
 * selected) surfaces the orphan bucket on its own.
 */
export function useApprovalsSurface(
  botId: string | null,
  rosterBotIds?: readonly string[] | null,
): ApprovalsSurface {
  const { t } = useLanguage();
  const [allPending, setAllPending] = useState<ApprovalPending[]>([]);
  const [allSettled, setAllSettled] = useState<ApprovalSettled[]>([]);
  const [allQuestions, setAllQuestions] = useState<ApprovalQuestion[]>([]);
  const [allTickets, setAllTickets] = useState<TicketSummary[]>([]);
  const [notice, setNotice] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  /** Ids already notified about — a pending notifies once, not per poll. */
  const seenRef = useRef<Set<string>>(new Set());
  /** Latest translations for the poll loop (avoids re-arming the interval on locale change). */
  const tRef = useRef(t);
  tRef.current = t;
  /** Latest bot scope for the poll loop (filtering + notifications). */
  const botRef = useRef<string | null>(botId);
  botRef.current = botId;
  /** Latest roster for the poll loop's orphan test (null = unknown). */
  const rosterRef = useRef<ReadonlySet<string> | null>(
    rosterBotIds ? new Set(rosterBotIds) : null,
  );
  rosterRef.current = rosterBotIds ? new Set(rosterBotIds) : null;

  const refresh = useCallback(async () => {
    // Pause while the tab is hidden (the pattern BotAvatar uses).
    if (typeof document !== "undefined" && document.hidden) return;
    const forBot = botRef.current;
    const roster = rosterRef.current;
    try {
      const snap = await getApprovals();
      for (const p of snap.pending) {
        if (!pendingVisibleInDm(p.bot_id, forBot, roster)) continue;
        if (!seenRef.current.has(p.id)) {
          seenRef.current.add(p.id);
          notifyTaskComplete(
            tRef.current("approvals.title"),
            tRef.current("approvals.waitingNotification"),
          );
        }
      }
      setAllPending(snap.pending);
      // Settled receipts ride the same snapshot under their own
      // additive key (an older server simply never sends it).
      // They never notify: a receipt is history, not a wait.
      setAllSettled(snap.settled ?? []);
      // Owner questions ride the same snapshot under their own key
      // (additive — an older server simply never sends it).
      for (const q of snap.questions) {
        if (!pendingVisibleInDm(q.bot_id, forBot, roster)) continue;
        const key = `question:${q.id}`;
        if (!seenRef.current.has(key)) {
          seenRef.current.add(key);
          notifyTaskComplete(
            tRef.current("approvals.questionTitle"),
            tRef.current("approvals.questionNotification"),
          );
        }
      }
      setAllQuestions(snap.questions);
    } catch {
      /* server not up yet — the next poll retries */
    }
    // Needs-human tickets (IDEA 1): durable channel/routine work
    // that exhausted its retries or hit a non-retryable wall. This
    // is the same needs-attention surface — no new Settings section.
    // Fetched independently so an approvals failure never hides
    // tickets (and vice versa).
    try {
      const needs = await getNeedsHumanTickets();
      for (const tk of needs) {
        if (!pendingVisibleInDm(tk.bot_id, forBot, roster)) continue;
        const key = `ticket:${tk.id}`;
        if (!seenRef.current.has(key)) {
          seenRef.current.add(key);
          notifyTaskComplete(
            tRef.current("approvals.needsHumanTitle"),
            tRef.current("approvals.needsHumanNotification"),
          );
        }
      }
      setAllTickets(needs);
    } catch {
      /* tickets route unavailable (older server) — approvals still work */
    }
  }, []);

  useEffect(() => {
    void refresh();
    const iv = window.setInterval(() => void refresh(), POLL_MS);
    return () => window.clearInterval(iv);
  }, [refresh]);

  // A bot switch re-scopes immediately (the poll would lag up to 2s);
  // rendering below also filters by the CURRENT botId, so the
  // previous bot's rows never flash under the new transcript.
  useEffect(() => {
    void refresh();
  }, [botId, refresh]);

  const decide = useCallback(
    async (p: ApprovalPending, decision: ApprovalDecision) => {
      setBusyId(p.id);
      try {
        await decideApproval(p.id, decision);
        setNotice(null);
      } catch {
        // 404 (expired/already resolved) or the server's
        // remember-rejection: say so, then refresh so the stale
        // pending disappears rather than leaving a dead button.
        setNotice(t("approvals.decideFailed"));
      } finally {
        setBusyId(null);
        void refresh();
      }
    },
    [refresh, t],
  );

  const decideSettled = useCallback(
    async (s: ApprovalSettled, decision: ApprovalDecision) => {
      setBusyId(s.id);
      try {
        await decideApproval(s.id, decision);
        setNotice(null);
      } catch (err) {
        // Late-window races get their own honest notes: 410 = the
        // late window closed between render and click, 409 = the
        // record was already decided (e.g. from another surface).
        // Anything else keeps the generic decide-failure note.
        const status = err instanceof ApprovalRequestError ? err.status : null;
        if (status === 410) setNotice(t("approvals.tooLate"));
        else if (status === 409) setNotice(t("approvals.alreadyDecided"));
        else setNotice(t("approvals.decideFailed"));
      } finally {
        setBusyId(null);
        void refresh();
      }
    },
    [refresh, t],
  );

  const decidePlan = useCallback(
    async (p: ApprovalPending, decision: PlanApprovalDecision, steps?: string[]) => {
      setBusyId(p.id);
      try {
        await decidePlanApproval(p.id, decision, steps);
        setNotice(null);
      } catch {
        // 404 (expired/already decided): same stale-card
        // discipline as the payment decide above.
        setNotice(t("approvals.decideFailed"));
      } finally {
        setBusyId(null);
        void refresh();
      }
    },
    [refresh, t],
  );

  const answerQuestion = useCallback(
    async (
      q: ApprovalQuestion,
      inputResponses: Record<string, { answer: unknown }>,
    ) => {
      setBusyId(q.id);
      try {
        await answerApprovalQuestion(q.id, inputResponses);
        setNotice(null);
      } catch {
        // 404 (expired/already resolved): say so, then refresh so
        // the stale card disappears instead of going dead.
        setNotice(t("approvals.answerFailed"));
      } finally {
        setBusyId(null);
        void refresh();
      }
    },
    [refresh, t],
  );

  const declineQuestion = useCallback(
    async (q: ApprovalQuestion) => {
      setBusyId(q.id);
      try {
        await denyApprovalQuestion(q.id);
        setNotice(null);
      } catch {
        setNotice(t("approvals.answerFailed"));
      } finally {
        setBusyId(null);
        void refresh();
      }
    },
    [refresh, t],
  );

  const actOnTicket = useCallback(
    async (tk: TicketSummary, action: "requeue" | "discard") => {
      setBusyId(tk.id);
      try {
        if (action === "requeue") await requeueTicket(tk.id);
        else await discardTicket(tk.id);
        setNotice(null);
      } catch {
        setNotice(t("approvals.ticketActionFailed"));
      } finally {
        setBusyId(null);
        void refresh();
      }
    },
    [refresh, t],
  );

  const rosterSet = rosterBotIds ? new Set(rosterBotIds) : null;
  const pending = allPending.filter((p) =>
    pendingVisibleInDm(p.bot_id, botId, rosterSet),
  );
  const settled = allSettled.filter((s) =>
    pendingVisibleInDm(s.bot_id, botId, rosterSet),
  );
  const questions = allQuestions.filter((q) =>
    pendingVisibleInDm(q.bot_id, botId, rosterSet),
  );
  const tickets = allTickets.filter((tk) =>
    pendingVisibleInDm(tk.bot_id, botId, rosterSet),
  );
  return {
    pending,
    questions,
    settled,
    tickets,
    notice,
    busyId,
    decide,
    decideSettled,
    decidePlan,
    answerQuestion,
    declineQuestion,
    actOnTicket,
  };
}

/** "Bot: <name>" for a pending/grant, or null when the bot's display
 *  name is not resolvable from the host view's data. The raw id is
 *  never used as a fallback label here. */
function useBotLabel(botNames?: ReadonlyMap<string, string>) {
  const { t } = useLanguage();
  return (botId: string | null | undefined): string | null => {
    const name = botId ? botNames?.get(botId) : undefined;
    return name ? t("approvals.botLabel", { bot: name }) : null;
  };
}

function ReviewNote({ review }: { review: ApprovalReview | null }) {
  const { t } = useLanguage();
  if (!review) return null;
  if (review.status === "unavailable") {
    return (
      <div className="approval-prompt-review">
        {t("approvals.reviewLabel")}: {t("approvals.reviewUnavailable")}
      </div>
    );
  }
  const verdictKey =
    review.verdict === "allow"
      ? "approvals.reviewAllow"
      : review.verdict === "deny"
        ? "approvals.reviewDeny"
        : "approvals.reviewAsk";
  return (
    <div className="approval-prompt-review">
      {t("approvals.reviewLabel")}: {t(verdictKey)}
      {review.reason ? ` — ${review.reason}` : ""}
      {review.rules.map((r) => (
        <div key={r} className="approval-prompt-review-rule">
          {r}
        </div>
      ))}
    </div>
  );
}

/**
 * Group an amount string for display ("2500" → "2,500"). Grouping
 * ONLY, done on the string itself: the value is never parsed to a
 * number, so its exact digits survive — no rounding, no rescaling,
 * no lost trailing zeros ("2500.50" stays "2,500.50"; the core
 * serves the call's own amount verbatim). Anything that is not a
 * plain numeric literal renders exactly as served.
 */
export function formatPaymentAmount(amount: string): string {
  if (!/^-?\d+(\.\d+)?$/.test(amount)) return amount;
  const negative = amount.startsWith("-");
  const body = negative ? amount.slice(1) : amount;
  const dot = body.indexOf(".");
  const int = dot === -1 ? body : body.slice(0, dot);
  const frac = dot === -1 ? "" : body.slice(dot);
  const grouped = int.replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  return `${negative ? "-" : ""}${grouped}${frac}`;
}

/**
 * The payment card layout (Apple pass, 2026-12; simplify pass,
 * 2026-12): ONE quiet row on the grouped-list axis — a small
 * status icon, the "Payment" title + bot label and the plain
 * description (the core-extracted description, else the humanized
 * summary — never a raw tool identifier; full text on the title
 * tooltip) sharing one baseline-clipped line, the amount with its
 * currency trailing, the expiry as muted meta text (amber only
 * when urgent), then Allow once as the row's single solid accent
 * and Deny as a plain red text button. The surface itself stays
 * neutral like a settled receipt — color lives only in the status
 * icon, the urgent expiry text and the two decision labels. The
 * waiting hint stays in the DOM for assistive tech but is visually
 * hidden (HIG: don't explain the buttons); a review note or
 * hidden-chars warning wraps to its own line below. Inside a
 * pending stack the card renders as a hairline-separated row of
 * the stack's single grouped surface. When the core extracted
 * nothing, the card degrades to the humanized one-liner with no
 * amount block.
 */
function PaymentPendingCard({
  pending: p,
  botLabel,
  busy,
  onDecide,
  nowSecs,
  inStack = false,
}: {
  pending: ApprovalPending;
  botLabel: string | null;
  busy: boolean;
  onDecide: (p: ApprovalPending, decision: ApprovalDecision) => void;
  nowSecs: number;
  /** Rendered inside an expanded pending stack: the stack container
   * carries the grouped-list chrome, so the card drops its own
   * surface and becomes a hairline-separated row. */
  inStack?: boolean;
}) {
  const { t } = useLanguage();
  const pay = p.payment;
  const description = pay?.description ?? p.summary;
  return (
    <div
      className={`approval-prompt-card approval-prompt-card--payment${
        inStack ? " approval-prompt-card--row" : ""
      }`}
      role="alert"
      data-kind="broker"
    >
      <div className="approval-prompt-toprow">
        <span className="approval-prompt-paychip" aria-hidden="true">
          <Wallet size={14} />
        </span>
        <div className="approval-prompt-titles">
          <div className="approval-prompt-head">
            <span className="approval-prompt-title">{t("approvals.paymentTitle")}</span>
            {botLabel !== null && (
              <span className="approval-prompt-bot">{botLabel}</span>
            )}
          </div>
          {description && (
            <div className="approval-prompt-desc" title={description}>
              {description}
            </div>
          )}
        </div>
        {pay?.amount && (
          <div className="approval-prompt-amount">
            {formatPaymentAmount(pay.amount)}
            {pay.currency && (
              <span className="approval-prompt-currency">{pay.currency}</span>
            )}
          </div>
        )}
      </div>
      {description && <HiddenCharsNote text={description} />}
      <ReviewNote review={p.review} />
      <div className="approval-prompt-foot">
        <span className="approval-prompt-hint-inline">
          {t("approvals.promptHint")}
        </span>
        <span
          className={`approval-prompt-expchip${
            p.expires_at - nowSecs <= 120
              ? " approval-prompt-expchip--urgent"
              : ""
          }`}
        >
          <ExpiryLabel expiresAt={p.expires_at} nowSecs={nowSecs} />
        </span>
        <div className="approval-prompt-actions">
          <button
            type="button"
            className="approval-prompt-allow"
            disabled={busy}
            onClick={() => onDecide(p, "allow_once")}
          >
            {t("approvals.allowOnce")}
          </button>
          <button
            type="button"
            className="approval-prompt-deny"
            disabled={busy}
            onClick={() => onDecide(p, "deny")}
          >
            {t("approvals.deny")}
          </button>
        </div>
      </div>
    </div>
  );
}

/**
 * Raw per-field form state of a question card: request key →
 * field name → raw string. Enum fields store the chosen option's
 * INDEX ("" = unchosen), booleans "true"/"false", numbers the raw
 * input text, text the string itself. A schema-less (free-form)
 * request stores its text under the empty field name "".
 */
export type QuestionFormValues = Record<string, Record<string, string>>;

function convertFieldValue(field: ApprovalQuestionField, raw: string): unknown {
  switch (field.kind) {
    case "enum": {
      if (raw === "") return undefined;
      const idx = Number(raw);
      return field.options && Number.isInteger(idx) && field.options[idx]
        ? field.options[idx].value
        : undefined;
    }
    case "boolean":
      return raw === "true" ? true : raw === "false" ? false : undefined;
    case "number": {
      if (raw.trim() === "") return undefined;
      const n = Number(raw);
      return Number.isFinite(n) ? n : undefined;
    }
    case "text":
      return raw;
  }
}

function fieldIsSet(field: ApprovalQuestionField, raw: string): boolean {
  if (field.kind === "text") return raw.trim() !== "";
  return convertFieldValue(field, raw) !== undefined;
}

/**
 * Build the `input_responses` value for POST /api/approvals/answer
 * from the card's form state. Per request key the owner answers
 * `{answer: <value>}` — the exact convention the core's question
 * store round-trips (server/approvals.rs tests pin
 * `{"color": {"answer": "blue"}}`). Value rules:
 * - a schema-less request answers its free text;
 * - a single-property schema answers that property's value
 *   directly (an enum choice answers the option's own JSON value);
 * - a multi-property schema answers an object of the properties
 *   the owner actually filled (unset optional properties are
 *   omitted, as in a form submission).
 * A single optional property left unset omits the request key.
 */
export function buildInputResponses(
  q: ApprovalQuestion,
  values: QuestionFormValues,
): Record<string, { answer: unknown }> {
  const out: Record<string, { answer: unknown }> = {};
  for (const req of q.requests) {
    const rv = values[req.key] ?? {};
    if (req.fields === null) {
      out[req.key] = { answer: rv[""] ?? "" };
      continue;
    }
    if (req.fields.length === 1) {
      const f = req.fields[0];
      const v = convertFieldValue(f, rv[f.name] ?? "");
      if (v !== undefined) out[req.key] = { answer: v };
      continue;
    }
    const content: Record<string, unknown> = {};
    for (const f of req.fields) {
      const raw = rv[f.name] ?? "";
      if (!fieldIsSet(f, raw)) continue;
      const v = convertFieldValue(f, raw);
      if (v !== undefined) content[f.name] = v;
    }
    out[req.key] = { answer: content };
  }
  return out;
}

/**
 * Whether the card's Answer button may submit: every request must
 * be answerable — a free-form request needs its text (URL-mode
 * requests are the exception: the step happens at the URL, so a
 * note is optional), and every REQUIRED schema property must be
 * set. A question with no parseable requests cannot be answered
 * at all (it can only be declined).
 */
export function questionAnswerComplete(
  q: ApprovalQuestion,
  values: QuestionFormValues,
): boolean {
  if (q.requests.length === 0) return false;
  for (const req of q.requests) {
    const rv = values[req.key] ?? {};
    if (req.fields === null) {
      if (req.url !== null) continue;
      if ((rv[""] ?? "").trim() === "") return false;
      continue;
    }
    for (const f of req.fields) {
      if (f.required && !fieldIsSet(f, rv[f.name] ?? "")) return false;
    }
  }
  return true;
}

/**
 * Quiet warning shown when model-influenced card text contains
 * invisible Unicode (zero-width / bidi / format characters): the
 * text itself renders exactly as provided — this note only tells
 * the owner it is worth a second look before approving.
 */
export function HiddenCharsNote({ text }: { text: string }) {
  const { t } = useLanguage();
  const summary = summarizeHiddenChars(text);
  if (!summary) return null;
  const kinds: string[] = [];
  if (summary.zeroWidth > 0) kinds.push(t("approvals.hiddenKindZeroWidth"));
  if (summary.bidi > 0) kinds.push(t("approvals.hiddenKindBidi"));
  if (summary.format > 0) kinds.push(t("approvals.hiddenKindFormat"));
  return (
    <div className="approval-prompt-hiddenwarn" role="note">
      <TriangleAlert size={13} aria-hidden="true" />
      <span>
        {t("approvals.hiddenCharsWarning", {
          count: summary.count,
          kinds: kinds.join(", "),
        })}
      </span>
    </div>
  );
}

function QuestionFieldRow({
  field: f,
  value,
  onChange,
}: {
  field: ApprovalQuestionField;
  value: string;
  onChange: (value: string) => void;
}) {
  const { t } = useLanguage();
  if (f.kind === "enum" && f.options) {
    return (
      <div className="approval-prompt-qfield">
        <span className="approval-prompt-qlabel">{f.label}</span>
        <div className="approval-prompt-qopts" role="group" aria-label={f.label}>
          {f.options.map((opt, i) => (
            <button
              key={i}
              type="button"
              className={`approval-prompt-qopt${
                value === String(i) ? " approval-prompt-qopt--selected" : ""
              }`}
              aria-pressed={value === String(i)}
              onClick={() => onChange(String(i))}
            >
              {opt.label}
            </button>
          ))}
        </div>
      </div>
    );
  }
  if (f.kind === "boolean") {
    return (
      <div className="approval-prompt-qfield">
        <span className="approval-prompt-qlabel">{f.label}</span>
        <div className="approval-prompt-qopts" role="group" aria-label={f.label}>
          {(
            [
              ["true", t("approvals.answerYes")],
              ["false", t("approvals.answerNo")],
            ] as const
          ).map(([v, label]) => (
            <button
              key={v}
              type="button"
              className={`approval-prompt-qopt${
                value === v ? " approval-prompt-qopt--selected" : ""
              }`}
              aria-pressed={value === v}
              onClick={() => onChange(v)}
            >
              {label}
            </button>
          ))}
        </div>
      </div>
    );
  }
  return (
    <label className="approval-prompt-qfield">
      <span className="approval-prompt-qlabel">{f.label}</span>
      <input
        className="approval-prompt-qinput"
        type={f.kind === "number" ? "number" : "text"}
        value={value}
        placeholder={f.description ?? undefined}
        onChange={(e) => onChange(e.target.value)}
      />
    </label>
  );
}

/**
 * The owner-question card (MRTR): the server's prompt lines, the
 * asking tool, and one answer affordance per input request —
 * choice chips for enumerated schema properties, text/number
 * inputs otherwise, one free-text box for a schema-less request.
 * Answer sends the answers back so the parked call retries;
 * Decline fails the call. Neither is an approval: the buttons are
 * labelled Answer / Decline to answer and the card carries no
 * payment accent and no Allow/Deny wording.
 */
export function ApprovalQuestionCardView({
  question: q,
  botNames,
  busy,
  onAnswer,
  onDecline,
}: {
  question: ApprovalQuestion;
  botNames?: ReadonlyMap<string, string>;
  busy: boolean;
  onAnswer: (
    q: ApprovalQuestion,
    inputResponses: Record<string, { answer: unknown }>,
  ) => void;
  onDecline: (q: ApprovalQuestion) => void;
}) {
  const { t } = useLanguage();
  const botLabel = useBotLabel(botNames);
  const nowSecs = Math.floor(Date.now() / 1000);
  const [values, setValues] = useState<QuestionFormValues>({});
  const setField = (reqKey: string, field: string, value: string) =>
    setValues((prev) => ({
      ...prev,
      [reqKey]: { ...(prev[reqKey] ?? {}), [field]: value },
    }));
  const complete = questionAnswerComplete(q, values);
  return (
    <div
      className="approval-prompt-card approval-prompt-card--question"
      role="alert"
      data-kind="question"
    >
      <div className="approval-prompt-main">
        <div className="approval-prompt-head">
          <span className="approval-prompt-qchip" aria-hidden="true">
            <HelpCircle size={15} />
          </span>
          <span className="approval-prompt-title">{t("approvals.questionTitle")}</span>
          {botLabel(q.bot_id) !== null && (
            <span className="approval-prompt-bot">{botLabel(q.bot_id)}</span>
          )}
        </div>
        {q.tool !== "" && (
          <div className="approval-prompt-qtool">
            {t("approvals.questionTool", { tool: q.tool })}
          </div>
        )}
        <div className="approval-prompt-hint">{t("approvals.questionHint")}</div>
        <HiddenCharsNote
          text={[...q.messages, ...q.requests.map((r) => r.message ?? "")].join("\n")}
        />
        {q.requests.length === 0 ? (
          // No parseable input requests (a broken server payload):
          // the prompt lines still show, but there is nothing
          // structured to answer — the card offers Decline only.
          q.messages.map((m, i) => (
            <div key={i} className="approval-prompt-qmsg">
              {m}
            </div>
          ))
        ) : (
          q.requests.map((req) => (
            <div key={req.key} className="approval-prompt-qreq">
              {/* The request's own prompt line: params.message,
                  else the request key — the same fallback the core
                  applies when it extracts `messages`. */}
              <div className="approval-prompt-qmsg">{req.message ?? req.key}</div>
              {req.url !== null && (
                <div className="approval-prompt-qurl">{req.url}</div>
              )}
              {req.fields === null ? (
                <textarea
                  className="approval-prompt-qtext"
                  rows={2}
                  value={values[req.key]?.[""] ?? ""}
                  placeholder={t("approvals.questionPlaceholder")}
                  aria-label={req.message ?? req.key}
                  onChange={(e) => setField(req.key, "", e.target.value)}
                />
              ) : (
                req.fields.map((f) => (
                  <QuestionFieldRow
                    key={f.name}
                    field={f}
                    value={values[req.key]?.[f.name] ?? ""}
                    onChange={(v) => setField(req.key, f.name, v)}
                  />
                ))
              )}
            </div>
          ))
        )}
        <div className="approval-prompt-foot">
          <span className="approval-prompt-expchip">
            <ExpiryLabel expiresAt={q.expires_at} nowSecs={nowSecs} />
          </span>
        </div>
      </div>
      <div className="approval-prompt-actions">
        {q.requests.length > 0 && (
          <button
            type="button"
            className="approval-prompt-allow"
            disabled={busy || !complete}
            onClick={() => onAnswer(q, buildInputResponses(q, values))}
          >
            {t("approvals.answerSubmit")}
          </button>
        )}
        <button
          type="button"
          className="approval-prompt-deny"
          disabled={busy}
          onClick={() => onDecline(q)}
        >
          {t("approvals.answerDecline")}
        </button>
      </div>
    </div>
  );
}

/**
 * The plan-approval card (P3, opt-in per bot, default OFF): a bot
 * with the gate enabled published a multi-step plan and its turn
 * is parked until the owner decides. The steps render verbatim;
 * Approve executes them, Edit opens one textarea per step and
 * executes the owner's replacement list, Decline ends the turn
 * with nothing executed. This is NOT a payment and not a broker
 * decision — its buttons are Approve / Edit / Decline, and the
 * payments-only policy is untouched by its existence.
 */
function PlanGatePendingCard({
  pending: p,
  botLabel,
  busy,
  onDecidePlan,
  nowSecs,
}: {
  pending: ApprovalPending;
  botLabel: string | null;
  busy: boolean;
  onDecidePlan: (
    p: ApprovalPending,
    decision: PlanApprovalDecision,
    steps?: string[],
  ) => void;
  nowSecs: number;
}) {
  const { t } = useLanguage();
  const steps = p.plan_steps ?? [];
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState<string[]>(steps);
  const setStep = (i: number, value: string) =>
    setDraft((prev) => prev.map((s, j) => (j === i ? value : s)));
  const editedSteps = draft.map((s) => s.trim()).filter((s) => s !== "");
  return (
    <div
      className="approval-prompt-card approval-prompt-card--plan"
      role="alert"
      data-kind="plan-gate"
    >
      <div className="approval-prompt-main">
        <div className="approval-prompt-head">
          <span className="approval-prompt-paychip" aria-hidden="true">
            <ListChecks size={15} />
          </span>
          <span className="approval-prompt-title">{t("approvals.planGateTitle")}</span>
          {botLabel !== null && (
            <span className="approval-prompt-bot">{botLabel}</span>
          )}
        </div>
        <div className="approval-prompt-desc">{t("approvals.planGateHint")}</div>
        {editing ? (
          <div className="approval-prompt-plansteps">
            {draft.map((s, i) => (
              <textarea
                key={i}
                className="approval-prompt-qtext"
                rows={2}
                value={s}
                aria-label={t("approvals.planGateStep", { n: i + 1 })}
                onChange={(e) => setStep(i, e.target.value)}
              />
            ))}
          </div>
        ) : (
          <ol className="approval-prompt-plansteps">
            {steps.map((s, i) => (
              <li key={i}>{s}</li>
            ))}
          </ol>
        )}
        <div className="approval-prompt-foot">
          <span className="approval-prompt-expchip">
            <ExpiryLabel expiresAt={p.expires_at} nowSecs={nowSecs} />
          </span>
        </div>
      </div>
      <div className="approval-prompt-actions">
        {editing ? (
          <>
            <button
              type="button"
              className="approval-prompt-allow"
              disabled={busy || editedSteps.length === 0}
              onClick={() => onDecidePlan(p, "edit", editedSteps)}
            >
              {t("approvals.planGateSaveApprove")}
            </button>
            <button
              type="button"
              className="approval-prompt-deny"
              disabled={busy}
              onClick={() => setEditing(false)}
            >
              {t("approvals.planGateBack")}
            </button>
          </>
        ) : (
          <>
            <button
              type="button"
              className="approval-prompt-allow"
              disabled={busy}
              onClick={() => onDecidePlan(p, "approve")}
            >
              {t("approvals.planGateApprove")}
            </button>
            <button
              type="button"
              className="approval-prompt-edit"
              disabled={busy}
              onClick={() => {
                setDraft(steps);
                setEditing(true);
              }}
            >
              {t("approvals.planGateEdit")}
            </button>
            <button
              type="button"
              className="approval-prompt-deny"
              disabled={busy}
              onClick={() => onDecidePlan(p, "decline")}
            >
              {t("approvals.planGateDecline")}
            </button>
          </>
        )}
      </div>
    </div>
  );
}

/**
 * The payment pending card — the only approval card left under the
 * payments-only policy: Allow once / Deny, no remember button.
 * Payment pendings render the dedicated payment layout; plan
 * pendings (P3) render the plan-approval card when the host wires
 * `onDecidePlan`; any other (legacy) pending keeps the generic
 * broker card below.
 */
export function ApprovalPendingCardView({
  pending: p,
  botNames,
  busy,
  onDecide,
  onDecidePlan,
  inStack = false,
}: {
  pending: ApprovalPending;
  botNames?: ReadonlyMap<string, string>;
  busy: boolean;
  onDecide: (p: ApprovalPending, decision: ApprovalDecision) => void;
  onDecidePlan?: (
    p: ApprovalPending,
    decision: PlanApprovalDecision,
    steps?: string[],
  ) => void;
  /** Forwarded to the payment card: render as a grouped-list row
   * of the enclosing pending stack instead of a standalone card. */
  inStack?: boolean;
}) {
  const { t } = useLanguage();
  const botLabel = useBotLabel(botNames);
  const nowSecs = Math.floor(Date.now() / 1000);
  if (p.class === "plan_gate" && onDecidePlan) {
    return (
      <PlanGatePendingCard
        pending={p}
        botLabel={botLabel(p.bot_id)}
        busy={busy}
        onDecidePlan={onDecidePlan}
        nowSecs={nowSecs}
      />
    );
  }
  if (brokerActionKey(p) === "approvals.actionPayment") {
    return (
      <PaymentPendingCard
        pending={p}
        botLabel={botLabel(p.bot_id)}
        busy={busy}
        onDecide={onDecide}
        nowSecs={nowSecs}
        inStack={inStack}
      />
    );
  }
  return (
    <div className="approval-prompt-card" role="alert" data-kind="broker">
      <ShieldAlert size={15} className="approval-prompt-icon" />
      <div className="approval-prompt-body">
        <div className="approval-prompt-head">
          {/* Title = plain-language action phrase from the pending's
              broker class (brokerActionKey) — the raw tool name is
              demoted to this tooltip, the details spot the card
              already had. */}
          <span
            className="approval-prompt-title"
            title={`${t("approvals.brokerTitle")} · ${p.tool}`}
          >
            {t(brokerActionKey(p))}
          </span>
          {botLabel(p.bot_id) !== null && (
            <span className="approval-prompt-bot">{botLabel(p.bot_id)}</span>
          )}
          <span className="approval-prompt-exp">
            <ExpiryLabel expiresAt={p.expires_at} nowSecs={nowSecs} />
          </span>
        </div>
        <div className="approval-prompt-hint">{t("approvals.promptHint")}</div>
        {/* Server-provided summary, plain text only. */}
        {p.summary && (
          <div className="approval-prompt-args" title={p.summary}>
            {p.summary}
          </div>
        )}
        {p.summary && <HiddenCharsNote text={p.summary} />}
        <ReviewNote review={p.review} />
      </div>
      <div className="approval-prompt-actions">
        <button
          type="button"
          className="approval-prompt-allow"
          disabled={busy}
          onClick={() => onDecide(p, "allow_once")}
        >
          {t("approvals.allowOnce")}
        </button>
        <button
          type="button"
          className="approval-prompt-deny"
          disabled={busy}
          onClick={() => onDecide(p, "deny")}
        >
          {t("approvals.deny")}
        </button>
      </div>
    </div>
  );
}

/**
 * The settled receipt card (Q11/Q18): the same payment layout as
 * the pending card — payment facts + summary + bot NAME, never the
 * raw bot_id and never a raw tool name on a payment — closed out by
 * a final status line instead of decision buttons:
 * - approved / denied → the decision badge;
 * - expired → the expired badge; while the late window is open the
 *   card offers Allow once / Deny again (a late decision posts to
 *   the same decide route and the server opens a continuation
 *   turn); once a late decision exists, its badge replaces the
 *   buttons and the continuation's progress renders under it.
 * A settled card is a receipt, not an alert — no role="alert".
 */
export function ApprovalSettledCardView({
  settled: s,
  botNames,
  busy,
  onDecide,
}: {
  settled: ApprovalSettled;
  botNames?: ReadonlyMap<string, string>;
  busy: boolean;
  onDecide: (s: ApprovalSettled, decision: ApprovalDecision) => void;
}) {
  const { t } = useLanguage();
  const botLabel = useBotLabel(botNames);
  const pay = s.payment;
  const description = pay?.description ?? s.summary;
  const isPayment = s.class === "payment" || pay !== null;
  const lateDecidable =
    s.state === "expired" && s.late_decision === null && s.late_decidable;
  const continuationKey =
    s.continuation === null
      ? null
      : s.continuation.state === "queued" || s.continuation.state === "running"
        ? "approvals.continuationPending"
        : s.continuation.state === "done"
          ? "approvals.continuationDone"
          : s.continuation.state === "failed"
            ? "approvals.continuationFailed"
            : "approvals.continuationSkipped";
  return (
    <div
      className="approval-prompt-card approval-prompt-card--payment approval-prompt-card--settled"
      data-kind="settled"
    >
      <div className="approval-prompt-toprow">
        <span className="approval-prompt-paychip" aria-hidden="true">
          {isPayment ? <Wallet size={14} /> : <ShieldAlert size={14} />}
        </span>
        <div className="approval-prompt-titles">
          <div className="approval-prompt-head">
            <span className="approval-prompt-title">
              {isPayment ? t("approvals.paymentTitle") : t("approvals.brokerTitle")}
            </span>
            {botLabel(s.bot_id) !== null && (
              <span className="approval-prompt-bot">{botLabel(s.bot_id)}</span>
            )}
          </div>
          {description && (
            <div className="approval-prompt-desc" title={description}>
              {description}
            </div>
          )}
        </div>
        {pay?.amount && (
          <div className="approval-prompt-amount">
            {formatPaymentAmount(pay.amount)}
            {pay.currency && (
              <span className="approval-prompt-currency">{pay.currency}</span>
            )}
          </div>
        )}
      </div>
      <div className="approval-prompt-main">
        {description && <HiddenCharsNote text={description} />}
        <ReviewNote review={s.review} />
        <div className="approval-prompt-foot">
          {s.state === "approved" && (
            <span className="approval-prompt-badge approval-prompt-badge--approved">
              <Check size={12} aria-hidden="true" />
              {t("approvals.settledApproved")}
            </span>
          )}
          {s.state === "denied" && (
            <span className="approval-prompt-badge approval-prompt-badge--denied">
              <X size={12} aria-hidden="true" />
              {t("approvals.settledDenied")}
            </span>
          )}
          {s.state === "expired" && s.late_decision !== null && (
            <span
              className={`approval-prompt-badge approval-prompt-badge--late ${
                s.late_decision === "allow"
                  ? "approval-prompt-badge--late-allow"
                  : "approval-prompt-badge--late-deny"
              }`}
            >
              <History size={12} aria-hidden="true" />
              {t(
                s.late_decision === "allow"
                  ? "approvals.lateApproved"
                  : "approvals.lateDenied",
              )}
            </span>
          )}
          {s.state === "expired" && s.late_decision === null && (
            <span className="approval-prompt-badge approval-prompt-badge--expired">
              <Clock size={12} aria-hidden="true" />
              {t("approvals.settledExpired")}
            </span>
          )}
          {continuationKey !== null && (
            <span className="approval-prompt-continuation">
              {t(continuationKey)}
            </span>
          )}
        </div>
        {lateDecidable && (
          <div className="approval-prompt-hint">{t("approvals.lateHint")}</div>
        )}
      </div>
      {lateDecidable && (
        <div className="approval-prompt-actions">
          <button
            type="button"
            className="approval-prompt-allow"
            disabled={busy}
            onClick={() => onDecide(s, "allow_once")}
          >
            {t("approvals.allowOnce")}
          </button>
          <button
            type="button"
            className="approval-prompt-deny"
            disabled={busy}
            onClick={() => onDecide(s, "deny")}
          >
            {t("approvals.deny")}
          </button>
        </div>
      )}
    </div>
  );
}

/**
 * Exact decimal addition of amount strings for the stack total.
 * Amounts are summed as scaled BigInts — never parsed to floats —
 * so the total keeps the calls' exact digits (the same
 * never-rescale rule `formatPaymentAmount` documents). Returns
 * null when any amount is not a plain numeric literal.
 */
export function sumPaymentAmounts(amounts: readonly string[]): string | null {
  let scale = 0;
  const parts: { neg: boolean; digits: bigint; fracLen: number }[] = [];
  for (const a of amounts) {
    if (!/^-?\d+(\.\d+)?$/.test(a)) return null;
    const neg = a.startsWith("-");
    const body = neg ? a.slice(1) : a;
    const dot = body.indexOf(".");
    const int = dot === -1 ? body : body.slice(0, dot);
    const frac = dot === -1 ? "" : body.slice(dot + 1);
    parts.push({ neg, digits: BigInt(int + frac), fracLen: frac.length });
    if (frac.length > scale) scale = frac.length;
  }
  let total = 0n;
  for (const p of parts) {
    const v = p.digits * 10n ** BigInt(scale - p.fracLen);
    total += p.neg ? -v : v;
  }
  const neg = total < 0n;
  const abs = (neg ? -total : total).toString().padStart(scale + 1, "0");
  const intPart = scale === 0 ? abs : abs.slice(0, abs.length - scale);
  const fracPart = scale === 0 ? "" : abs.slice(abs.length - scale);
  return `${neg ? "-" : ""}${intPart}${fracPart ? `.${fracPart}` : ""}`;
}

/**
 * A collapsed stack of ≥2 pendings sharing one transcript bucket
 * (Q18): one header row — icon, count title, the summed total when
 * EVERY pending carries an amount in ONE shared currency, and a
 * chevron toggle — expanding to the per-pending cards. When every
 * pending is a payment, the stack is ONE grouped surface (Apple's
 * inset grouped list): the container carries the material and the
 * cards become hairline-separated rows inside it.
 * Decisions stay per-card and server-side by id; the expanded
 * state lives in this component, and hosts key it by bucket (not
 * by the id list) so deciding one card never collapses the rest.
 */
export function ApprovalPendingStack({
  pendings,
  botNames,
  busyId,
  onDecide,
  onDecidePlan,
}: {
  pendings: ApprovalPending[];
  botNames?: ReadonlyMap<string, string>;
  busyId: string | null;
  onDecide: (p: ApprovalPending, decision: ApprovalDecision) => void;
  onDecidePlan?: (
    p: ApprovalPending,
    decision: PlanApprovalDecision,
    steps?: string[],
  ) => void;
}) {
  const { t } = useLanguage();
  const [expanded, setExpanded] = useState(false);
  const amounts = pendings.map((p) => p.payment?.amount ?? null);
  const currencies = new Set(pendings.map((p) => p.payment?.currency ?? null));
  const total =
    amounts.every((a): a is string => a !== null) && currencies.size === 1
      ? sumPaymentAmounts(amounts as string[])
      : null;
  const totalCurrency = total !== null ? (pendings[0].payment?.currency ?? null) : null;
  const allPayment = pendings.every(
    (p) => p.class === "payment" || p.payment !== null,
  );
  return (
    <div
      className={`approval-prompt-stack${
        allPayment ? " approval-prompt-stack--grouped" : ""
      }`}
    >
      <button
        type="button"
        className="approval-prompt-stack-head"
        aria-expanded={expanded}
        aria-label={t(expanded ? "approvals.stackCollapse" : "approvals.stackExpand")}
        onClick={() => setExpanded((v) => !v)}
      >
        <span className="approval-prompt-paychip" aria-hidden="true">
          {allPayment ? <Wallet size={15} /> : <ShieldAlert size={15} />}
        </span>
        <span className="approval-prompt-stack-title">
          {t("approvals.stackTitle", { count: pendings.length })}
        </span>
        {total !== null && (
          <span className="approval-prompt-stack-total">
            {formatPaymentAmount(total)}
            {totalCurrency && (
              <span className="approval-prompt-currency">{totalCurrency}</span>
            )}
          </span>
        )}
        <span className="approval-prompt-stack-chevron" aria-hidden="true">
          {expanded ? <ChevronUp size={15} /> : <ChevronDown size={15} />}
        </span>
      </button>
      {expanded &&
        pendings.map((p) => (
          <ApprovalPendingCardView
            key={p.id}
            pending={p}
            botNames={botNames}
            busy={busyId === p.id}
            onDecide={onDecide}
            onDecidePlan={onDecidePlan}
            inStack={allPayment}
          />
        ))}
    </div>
  );
}

/** One needs-human ticket as an in-transcript card. */
export function NeedsHumanTicketCardView({
  ticket: tk,
  botNames,
  busy,
  onAction,
}: {
  ticket: TicketSummary;
  botNames?: ReadonlyMap<string, string>;
  busy: boolean;
  onAction: (tk: TicketSummary, action: "requeue" | "discard") => void;
}) {
  const { t } = useLanguage();
  const botLabel = useBotLabel(botNames);
  return (
    <div className="approval-prompt-card approval-prompt-ticket" role="alert" data-kind="needs-human">
      <TriangleAlert size={15} className="approval-prompt-icon" />
      <div className="approval-prompt-body">
        <div className="approval-prompt-head">
          <span className="approval-prompt-title">
            {t("approvals.needsHumanTitle")} ·{" "}
            <span className="approval-prompt-tool">{ticketKindLabel(t, tk.kind)}</span>
          </span>
          {/* The bot line shows a resolved display name when the
              host view knows it; otherwise a generic unknown-bot
              label. The raw bot_id is NEVER rendered (same rule as
              the pending cards above): it is an internal identifier,
              not a name the human can act on. */}
          <span className="approval-prompt-bot">
            {botLabel(tk.bot_id) ?? t("approvals.ticketBotUnknown")}
          </span>
          <span className="approval-prompt-exp">
            {t("approvals.ticketAge", {
              date: new Date(tk.created_at * 1000).toLocaleString(),
            })}
          </span>
        </div>
        <div className="approval-prompt-hint">{t("approvals.needsHumanHint")}</div>
        {ticketReasonText(t, tk) && (
          <div className="approval-prompt-args" title={ticketReasonText(t, tk) ?? ""}>
            {t("approvals.ticketReason", { reason: ticketReasonText(t, tk) ?? "" })}
          </div>
        )}
        {tk.channel && (
          <div className="approval-prompt-review">
            {t("approvals.ticketChannel", { channel: tk.channel })}
          </div>
        )}
      </div>
      <div className="approval-prompt-actions">
        <button
          type="button"
          className="approval-prompt-allow"
          disabled={busy}
          onClick={() => onAction(tk, "requeue")}
        >
          {t("approvals.ticketRequeue")}
        </button>
        <button
          type="button"
          className="approval-prompt-deny"
          disabled={busy}
          onClick={() => onAction(tk, "discard")}
        >
          {t("approvals.ticketDiscard")}
        </button>
      </div>
    </div>
  );
}

/**
 * The approvals area at the end of the DM transcript under the
 * payments-only policy: ONLY the failure note (when a decision
 * could not be recorded). No saved-approvals section, no Auto
 * Review row — at rest this renders nothing at all.
 */
export function ApprovalsEndArea({ notice }: { notice: string | null }) {
  if (notice === null) return null;
  return (
    <div className="approval-prompt approval-prompt--flow approvals-end-area">
      <div className="approval-prompt-note" role="status">
        {notice}
      </div>
    </div>
  );
}

/**
 * Plain-language action phrase (locale key) for a broker pending,
 * derived from the broker's OWN class taxonomy — the `BrokerClass`
 * values core puts on the pending (`braining/dias-core/src/server/
 * approvals.rs`, `BrokerClass::as_str`). The card title speaks this
 * phrase, never the raw tool name; the tool name survives only in
 * the title tooltip that already existed.
 *
 * Legacy pendings can carry `class: null`; for those, mirror the
 * name-only classification core itself performs (`classify_by_name`
 * + `is_outbound_send` in the same file) so the phrase still comes
 * from the existing taxonomy, not a parallel one. File tools are
 * deliberately absent from the fallback: core classifies them by
 * resolved target, not by name, so a name-only guess could lie —
 * they fall through to the generic `approvals.brokerTitle`.
 */
const SHELL_TOOLS = ["shell_run", "shell_bg", "process_kill"];
const SKILL_INSTALL_TOOLS = [
  "install_skill",
  "install_skill_pack",
  "approve_skill",
  "approve_all_staged_skills",
  "reject_skill",
];
const OUTBOUND_SEND_EXACT = [
  "email_send",
  "gmail_send",
  "social_post",
  "http_post",
  "telegram_send_photo",
  "telegram_send_document",
  "telegram_send_sticker",
  "discord_send_embed",
  "messenger_send_image",
  "messenger_send_quick_replies",
  "messenger_send_buttons",
  "slack_send_blocks",
];
const CHANNEL_SEND_FAMILIES = [
  "telegram",
  "discord",
  "messenger",
  "slack",
  "line",
  "zalo",
  "whatsapp",
];

function isOutboundSendTool(tool: string): boolean {
  if (OUTBOUND_SEND_EXACT.includes(tool)) return true;
  for (const fam of CHANNEL_SEND_FAMILIES) {
    const rest = tool.startsWith(`${fam}_`) ? tool.slice(fam.length + 1) : null;
    if (
      rest !== null &&
      ["send", "post", "publish"].some(
        (verb) => rest === verb || rest.startsWith(`${verb}_`),
      )
    )
      return true;
  }
  return false;
}

export function brokerActionKey(p: ApprovalPending): string {
  switch (p.class) {
    case "payment":
      return "approvals.actionPayment";
    case "shell":
      return "approvals.actionShell";
    case "file_write":
      return "approvals.actionFileWrite";
    case "file_outside_workspace":
      return "approvals.actionFileOutside";
    case "outbound_send":
      return "approvals.actionOutboundSend";
    case "skill_install":
      return "approvals.actionSkillInstall";
    case "credential_fill":
      return "approvals.actionCredentialFill";
    case "browser_action":
      return "approvals.actionBrowserAction";
  }
  if (isPaymentToolName(p.tool)) return "approvals.actionPayment";
  if (SHELL_TOOLS.includes(p.tool)) return "approvals.actionShell";
  if (SKILL_INSTALL_TOOLS.includes(p.tool)) return "approvals.actionSkillInstall";
  if (p.tool === "browser_fill_saved_login") return "approvals.actionCredentialFill";
  if (isOutboundSendTool(p.tool)) return "approvals.actionOutboundSend";
  return "approvals.brokerTitle";
}

/**
 * Token-boundary payment-name mirror for the class-null fallback
 * (legacy pendings + the status whisper's name-only lookups). This
 * mirrors core's `is_payment_tool_name` tier-1 surface (money token,
 * place/create/submit + order pair, payment + mutation verb) so a
 * payment tool still titles correctly when no class rides along;
 * core's connector routing (stripe/paypal first token + verb) rides
 * the same check. Substring traps stay out: `payload` ≠ `pay`.
 */
const PAYMENT_NAME_TOKENS = new Set([
  "charge", "charges", "refund", "refunds", "payout", "payouts",
  "transfer", "transfers", "withdraw", "withdraws", "withdrawal",
  "withdrawals", "purchase", "purchases", "checkout", "pay", "repay",
  "subscribe", "subscription", "subscriptions",
]);
const PAYMENT_MUTATION_VERBS = new Set([
  "create", "make", "send", "process", "capture", "authorize",
  "initiate", "submit", "take", "issue", "finalize", "complete",
  "cancel", "update", "delete", "void",
]);

function isPaymentToolName(tool: string): boolean {
  const tokens = tool
    .toLowerCase()
    .split(/[^a-z0-9]+/)
    .filter((x) => x.length > 0);
  if (tokens.length === 0) return false;
  const hasVerb = tokens.some((x) => PAYMENT_MUTATION_VERBS.has(x));
  for (let i = 0; i < tokens.length; i++) {
    if (PAYMENT_NAME_TOKENS.has(tokens[i])) return true;
    if (
      (tokens[i] === "place" || tokens[i] === "create" || tokens[i] === "submit") &&
      (tokens[i + 1] === "order" || tokens[i + 1] === "orders")
    ) {
      return true;
    }
  }
  if ((tokens.includes("payment") || tokens.includes("payments")) && hasVerb) {
    return true;
  }
  const routed =
    tokens[0] === "stripe" ||
    tokens[0] === "paypal" ||
    (tokens[0] === "mcp" && (tokens[1] === "stripe" || tokens[1] === "paypal"));
  return routed && hasVerb;
}

/** Locale label for a ticket kind (server snake_case → approvals key). */
function ticketKindLabel(
  t: (key: string, params?: Record<string, string | number>) => string,
  kind: string,
): string {
  switch (kind) {
    case "channel_message":
      return t("approvals.ticketKindChannelMessage");
    case "routine_schedule":
      return t("approvals.ticketKindRoutineSchedule");
    case "routine_channel":
      return t("approvals.ticketKindRoutineChannel");
    case "routine_webhook":
      return t("approvals.ticketKindRoutineWebhook");
    default:
      return t("approvals.ticketKindOther");
  }
}

/**
 * Plain-language reason for a needs-human ticket. The server's
 * `blocked_reason` is a snake_case CODE (see the writers in
 * braining/dias-core: tickets.rs, cron.rs, channel_runner.rs) — it is
 * mapped through the locale table and NEVER rendered raw; an
 * unmapped code degrades to the generic phrase rather than leaking
 * the code. Only when no code is present does the free-text
 * `last_error` (a human-readable error message, e.g. a provider
 * failure) render, verbatim.
 */
function ticketReasonText(
  t: (key: string, params?: Record<string, string | number>) => string,
  tk: TicketSummary,
): string | null {
  if (tk.reason) {
    switch (tk.reason) {
      case "turn_failed_exhausted":
        return t("approvals.ticketReasonTurnFailed");
      case "busy_exhausted":
        return t("approvals.ticketReasonBusy");
      case "bot_missing":
        return t("approvals.ticketReasonBotMissing");
      case "not_configured":
        return t("approvals.ticketReasonNotConfigured");
      case "watchdog_cut":
        return t("approvals.ticketReasonWatchdogCut");
      case "job_missing":
        return t("approvals.ticketReasonJobMissing");
      case "delivery_failed":
        return t("approvals.ticketReasonDeliveryFailed");
      case "delivery_unconfirmed":
        return t("approvals.ticketReasonDeliveryUnconfirmed");
      case "awaiting_approval":
        return t("approvals.ticketReasonAwaitingApproval");
      case "payload_missing":
        return t("approvals.ticketReasonPayloadMissing");
      case "binding_missing":
        return t("approvals.ticketReasonBindingMissing");
      case "binding_changed":
        return t("approvals.ticketReasonBindingChanged");
      default:
        return t("approvals.ticketReasonUnknown");
    }
  }
  return tk.last_error ?? null;
}

function ExpiryLabel({ expiresAt, nowSecs }: { expiresAt: number; nowSecs: number }) {
  const { t } = useLanguage();
  const remaining = expiresAt - nowSecs;
  if (remaining <= 0) return <>{t("approvals.expired")}</>;
  return <>{t("approvals.expiresIn", { n: Math.max(1, Math.ceil(remaining / 60)) })}</>;
}
