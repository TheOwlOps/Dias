import {
  isRecord,
  reqString,
  getJson,
  fetchWithTimeout,
  API_BASE,
  apiAuthHeaders,
  DEFAULT_TIMEOUT_MS,
  readErrorMessage,
} from "./http";

/* ---------------- Approvals: permission broker + consent ---------------- */

/**
 * A pending decision from `GET /api/approvals`. Broker pendings carry
 * the rich fields (bot_id, class, kind, summary — core-authored text,
 * never a raw args dump); legacy gate pendings carry only
 * id/tool/args_digest, normalized here to kind "broker" with a null
 * summary (the card then shows the tool name alone, never the legacy
 * args digest).
 */
export interface ApprovalPending {
  id: string;
  tool: string;
  bot_id: string | null;
  session_id: string | null;
  /** Brokered class ("shell", "outbound_send", …) or null for legacy pendings. */
  class: string | null;
  kind: "broker" | "consent";
  /** Server-provided summary: broker = class summary; consent = bare hostname token. */
  summary: string | null;
  /** Structured payment facts (class "payment" only; null otherwise). */
  payment: ApprovalPaymentDetails | null;
  /** Plan steps awaiting approval (class "plan_gate" only, P3; null otherwise). */
  plan_steps: string[] | null;
  created_at: number;
  expires_at: number;
  review: ApprovalReview | null;
}

/**
 * Structured payment facts the core extracted from the call args
 * (payment-card polish, 2026-11-08). Every field is nullable: the
 * amount is the call's own value verbatim (never rescaled — a
 * connector's minor units stay as given), the currency an ISO-style
 * code, the description one plain line (falling back server-side to
 * the human action phrase, e.g. "Charge a card via Stripe").
 */
export interface ApprovalPaymentDetails {
  amount: string | null;
  currency: string | null;
  description: string | null;
}

export function parseApprovalPayment(v: unknown): ApprovalPaymentDetails | null {
  if (!isRecord(v)) return null;
  const str = (x: unknown): string | null =>
    typeof x === "string" && x.trim() !== "" ? x : null;
  const details: ApprovalPaymentDetails = {
    amount: str(v.amount),
    currency: str(v.currency),
    description: str(v.description),
  };
  return details.amount === null && details.currency === null && details.description === null
    ? null
    : details;
}

export type ApprovalReview =
  | { status: "ok"; verdict: string; reason: string; rules: string[] }
  | { status: "unavailable" };

export function parseApprovalReview(v: unknown): ApprovalReview | null {
  if (!isRecord(v)) return null;
  if (v.status === "unavailable") return { status: "unavailable" };
  if (v.status === "ok") {
    return {
      status: "ok",
      verdict: typeof v.verdict === "string" ? v.verdict : "",
      reason: typeof v.reason === "string" ? v.reason : "",
      rules: Array.isArray(v.rules) ? v.rules.filter((r): r is string => typeof r === "string") : [],
    };
  }
  return null;
}

/**
 * One answerable field of an owner question, parsed from an
 * elicitation `requestedSchema` property. `enum` properties carry
 * their options (the exact JSON value to send back + a display
 * label from `enumNames` when the server provided one).
 */
export interface ApprovalQuestionField {
  /** Schema property name — the response is keyed by it. */
  name: string;
  /** Display label: the schema `title`, else the property name. */
  label: string;
  kind: "enum" | "boolean" | "number" | "text";
  options: { value: unknown; label: string }[] | null;
  required: boolean;
  description: string | null;
}

/**
 * One entry of a question's `input_requests` map (MRTR): an
 * elicitation-style request from the MCP server, keyed by the
 * server-chosen request key. `fields` is null when the request
 * carries no `requestedSchema` — the owner then answers with one
 * free-text value. `url` is set for URL-mode elicitations (the
 * owner completes the step at that address; the answer itself is
 * an optional note).
 */
export interface ApprovalQuestionRequest {
  key: string;
  message: string | null;
  url: string | null;
  fields: ApprovalQuestionField[] | null;
}

/**
 * A parked owner question from the snapshot's additive `questions`
 * key (MRTR, MCP dual-era Wave 3): a tool asked its owner for more
 * input mid-call. NOT an approval — answering sends the owner's
 * input back so the call can retry; declining fails the call.
 * Mirrors `questions_snapshot()` in
 * braining/core/src/server/approvals.rs.
 */
export interface ApprovalQuestion {
  id: string;
  bot_id: string | null;
  session_id: string | null;
  tool: string;
  /** Server-extracted prompt lines (one per request, in key order). */
  messages: string[];
  requests: ApprovalQuestionRequest[];
  created_at: number;
  expires_at: number;
}

function enumOptionLabel(value: unknown): string {
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  if (value === null) return "null";
  return JSON.stringify(value);
}

function parseQuestionField(
  name: string,
  raw: unknown,
  required: boolean,
): ApprovalQuestionField {
  const rec = isRecord(raw) ? raw : {};
  const label =
    typeof rec.title === "string" && rec.title.trim() !== "" ? rec.title : name;
  const description =
    typeof rec.description === "string" && rec.description.trim() !== ""
      ? rec.description
      : null;
  if (Array.isArray(rec.enum) && rec.enum.length > 0) {
    const names = Array.isArray(rec.enumNames) ? rec.enumNames : [];
    return {
      name,
      label,
      kind: "enum",
      required,
      description,
      options: rec.enum.map((value, i) => ({
        value,
        label:
          typeof names[i] === "string" && names[i] !== ""
            ? (names[i] as string)
            : enumOptionLabel(value),
      })),
    };
  }
  const type = typeof rec.type === "string" ? rec.type : "";
  const kind =
    type === "boolean"
      ? ("boolean" as const)
      : type === "number" || type === "integer"
        ? ("number" as const)
        : ("text" as const);
  return { name, label, kind, options: null, required, description };
}

function parseQuestionRequest(key: string, raw: unknown): ApprovalQuestionRequest {
  const rec = isRecord(raw) ? raw : {};
  const params = isRecord(rec.params) ? rec.params : {};
  const message =
    typeof params.message === "string" && params.message !== "" ? params.message : null;
  const url = typeof params.url === "string" && params.url !== "" ? params.url : null;
  let fields: ApprovalQuestionField[] | null = null;
  const schema = isRecord(params.requestedSchema) ? params.requestedSchema : null;
  if (schema && isRecord(schema.properties)) {
    const required = new Set(
      (Array.isArray(schema.required) ? schema.required : []).filter(
        (r): r is string => typeof r === "string",
      ),
    );
    const parsed = Object.entries(schema.properties).map(([name, prop]) =>
      parseQuestionField(name, prop, required.has(name)),
    );
    fields = parsed.length > 0 ? parsed : null;
  }
  return { key, message, url, fields };
}

/**
 * Parse one snapshot question entry. Returns null for a malformed
 * entry — questions are an additive key, so a bad entry is skipped
 * rather than failing the whole approvals snapshot.
 */
export function parseApprovalQuestion(v: unknown): ApprovalQuestion | null {
  if (!isRecord(v)) return null;
  if (typeof v.id !== "string" || v.id === "") return null;
  return {
    id: v.id,
    bot_id: typeof v.bot_id === "string" && v.bot_id !== "" ? v.bot_id : null,
    session_id: typeof v.session_id === "string" ? v.session_id : null,
    tool: typeof v.tool === "string" ? v.tool : "",
    messages: Array.isArray(v.messages)
      ? v.messages.filter((m): m is string => typeof m === "string")
      : [],
    requests: isRecord(v.input_requests)
      ? Object.entries(v.input_requests).map(([key, req]) =>
          parseQuestionRequest(key, req),
        )
      : [],
    created_at: typeof v.created_at === "number" ? v.created_at : 0,
    expires_at: typeof v.expires_at === "number" ? v.expires_at : 0,
  };
}

/** The follow-up turn a LATE decision on an expired settled record
 *  opened server-side (Q11/Q18): a fresh bot turn told what was
 *  parked and what the owner just decided. The late decision itself
 *  executes NOTHING — if the bot re-attempts the work, it goes
 *  through the normal approval path again (a fresh card). The
 *  client only reports the continuation's progress. */
export interface ApprovalContinuation {
  state: "queued" | "running" | "done" | "failed" | "skipped";
  error: string | null;
  finished_at: number | null;
}

/**
 * One SETTLED approval from the snapshot's additive `settled` key
 * (Q11/Q18): a broker pending that already reached its final state —
 * approved/denied by the owner, or expired when its park window ran
 * out. The card stays in the transcript as the decision's receipt.
 * An EXPIRED record can still be decided inside its late window
 * (`late_decidable` until `late_window_ends_at`): deciding it posts
 * to the same decide route, and the server opens a continuation
 * turn (see `continuation`). Mirrors the settled record core serves
 * from `GET /api/approvals` (server/approvals.rs).
 */
export interface ApprovalSettled {
  id: string;
  bot_id: string | null;
  session_id: string | null;
  turn_id: string | null;
  tool: string;
  /** Brokered class ("payment", …) or null for legacy records. */
  class: string | null;
  kind: "broker" | "consent";
  summary: string | null;
  payment: ApprovalPaymentDetails | null;
  review: ApprovalReview | null;
  created_at: number;
  expires_at: number;
  state: "approved" | "denied" | "expired";
  /** How the record settled: the owner decided, the park timed out,
   *  or the owning turn ended first. */
  resolution: "decided" | "timeout" | "turn_end";
  decided_at: number | null;
  /** The owner's late decision on an expired record, once made. */
  late_decision: "allow" | "deny" | null;
  late_decided_at: number | null;
  /** True while an expired record can still take a late decision. */
  late_decidable: boolean;
  late_window_ends_at: number | null;
  continuation: ApprovalContinuation | null;
}

function parseApprovalContinuation(v: unknown): ApprovalContinuation | null {
  if (!isRecord(v)) return null;
  const states = ["queued", "running", "done", "failed", "skipped"];
  if (typeof v.state !== "string" || !states.includes(v.state)) return null;
  return {
    state: v.state as ApprovalContinuation["state"],
    error: typeof v.error === "string" && v.error !== "" ? v.error : null,
    finished_at: typeof v.finished_at === "number" ? v.finished_at : null,
  };
}

/**
 * Parse one snapshot settled entry. Returns null for a malformed
 * entry — `settled` is an additive key, so a bad entry is skipped
 * rather than failing the whole approvals snapshot (the same
 * discipline as parseApprovalQuestion).
 */
export function parseApprovalSettled(v: unknown): ApprovalSettled | null {
  if (!isRecord(v)) return null;
  if (typeof v.id !== "string" || v.id === "") return null;
  if (v.state !== "approved" && v.state !== "denied" && v.state !== "expired") {
    return null;
  }
  const num = (x: unknown): number | null => (typeof x === "number" ? x : null);
  return {
    id: v.id,
    bot_id: typeof v.bot_id === "string" && v.bot_id !== "" ? v.bot_id : null,
    session_id: typeof v.session_id === "string" ? v.session_id : null,
    turn_id: typeof v.turn_id === "string" ? v.turn_id : null,
    tool: typeof v.tool === "string" ? v.tool : "",
    class: typeof v.class === "string" ? v.class : null,
    kind: v.kind === "consent" ? ("consent" as const) : ("broker" as const),
    summary: typeof v.summary === "string" && v.summary !== "" ? v.summary : null,
    payment: parseApprovalPayment(v.payment),
    review: parseApprovalReview(v.review),
    created_at: typeof v.created_at === "number" ? v.created_at : 0,
    expires_at: typeof v.expires_at === "number" ? v.expires_at : 0,
    state: v.state,
    resolution:
      v.resolution === "timeout"
        ? "timeout"
        : v.resolution === "turn_end"
          ? "turn_end"
          : "decided",
    decided_at: num(v.decided_at),
    late_decision:
      v.late_decision === "allow"
        ? "allow"
        : v.late_decision === "deny"
          ? "deny"
          : null,
    late_decided_at: num(v.late_decided_at),
    late_decidable: v.late_decidable === true,
    late_window_ends_at: num(v.late_window_ends_at),
    continuation: parseApprovalContinuation(v.continuation),
  };
}

/**
 * One durable owner-waiting park from the snapshot's `park_questions`
 * key (core `server/park_questions.rs`): a payment approval, a human
 * check (CAPTCHA), a tool question, or a plan gate, still waiting.
 * Display data only — resolving a park happens on its own surface
 * (the transcript approval card), never from this record.
 */
export interface ParkQuestionView {
  id: string;
  /** "payment" | "challenge" | "question" | "plan" (core KIND_*). */
  kind: string;
  bot_id: string;
  session_id: string;
  tool: string;
  text: string;
  created_at: number;
  expires_at: number;
}

export interface ApprovalsSnapshot {
  pending: ApprovalPending[];
  questions: ApprovalQuestion[];
  /** Settled approvals (Q11/Q18 receipts) — additive key; an older
   *  server simply never sends it, so this parses to []. */
  settled: ApprovalSettled[];
  broker_timeout_secs: number | null;
  park_questions: ParkQuestionView[];
}

/**
 * Decisions the desktop can send (payments-only policy, 2026-11-07):
 * a parked payment is allowed once or denied — remembered approvals
 * retired, so there is no `allow_remember` anymore.
 */
export type ApprovalDecision = "allow_once" | "deny";

export function parseApprovalsSnapshot(v: unknown): ApprovalsSnapshot {
  if (!isRecord(v)) throw new Error("malformed response: /api/approvals");
  const pending: ApprovalPending[] = (Array.isArray(v.pending) ? v.pending : [])
    .filter(isRecord)
    .map((p) => ({
      id: reqString(p.id, "approval.id"),
      tool: typeof p.tool === "string" ? p.tool : "",
      bot_id: typeof p.bot_id === "string" && p.bot_id !== "" ? p.bot_id : null,
      session_id: typeof p.session_id === "string" ? p.session_id : null,
      class: typeof p.class === "string" ? p.class : null,
      kind: p.kind === "consent" ? ("consent" as const) : ("broker" as const),
      summary: typeof p.summary === "string" && p.summary !== "" ? p.summary : null,
      payment: parseApprovalPayment(p.payment),
      plan_steps: Array.isArray(p.plan_steps)
        ? p.plan_steps.filter((s): s is string => typeof s === "string")
        : null,
      created_at: typeof p.created_at === "number" ? p.created_at : 0,
      expires_at: typeof p.expires_at === "number" ? p.expires_at : 0,
      review: parseApprovalReview(p.review),
    }));
  const questions: ApprovalQuestion[] = (Array.isArray(v.questions) ? v.questions : [])
    .map(parseApprovalQuestion)
    .filter((q): q is ApprovalQuestion => q !== null);
  const settled: ApprovalSettled[] = (Array.isArray(v.settled) ? v.settled : [])
    .map(parseApprovalSettled)
    .filter((s): s is ApprovalSettled => s !== null);
  const park_questions: ParkQuestionView[] = (Array.isArray(v.park_questions) ? v.park_questions : [])
    .filter(isRecord)
    .map((p) => ({
      id: typeof p.id === "string" ? p.id : "",
      kind: typeof p.kind === "string" ? p.kind : "",
      bot_id: typeof p.bot_id === "string" ? p.bot_id : "",
      session_id: typeof p.session_id === "string" ? p.session_id : "",
      tool: typeof p.tool === "string" ? p.tool : "",
      text: typeof p.text === "string" ? p.text : "",
      created_at: typeof p.created_at === "number" ? p.created_at : 0,
      expires_at: typeof p.expires_at === "number" ? p.expires_at : 0,
    }))
    .filter((p) => p.id !== "" && p.bot_id !== "");
  return {
    pending,
    questions,
    settled,
    broker_timeout_secs: typeof v.broker_timeout_secs === "number" ? v.broker_timeout_secs : null,
    park_questions,
  };
}

/** GET /api/approvals — pendings (legacy + broker) + persisted exact grants. */
export function getApprovals(): Promise<ApprovalsSnapshot> {
  return getJson("/api/approvals", parseApprovalsSnapshot);
}

/**
 * A decide failure with the HTTP status kept: 404 means the request
 * expired or was already resolved. The card surfaces a
 * locale-authored note for these — never a dead button.
 */
export class ApprovalRequestError extends Error {
  readonly status: number;
  constructor(status: number, message: string) {
    super(message);
    this.name = "ApprovalRequestError";
    this.status = status;
  }
}

async function postApproval(path: string, payload: unknown): Promise<void> {
  const res = await fetchWithTimeout(
    `${API_BASE}${path}`,
    {
      method: "POST",
      headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
      body: JSON.stringify(payload),
    },
    DEFAULT_TIMEOUT_MS,
  );
  if (!res.ok) {
    throw new ApprovalRequestError(res.status, await readErrorMessage(res));
  }
}

/**
 * POST /api/approvals/decide `{id, decision}` — resolve one parked
 * payment (allow once / deny).
 */
export function decideApproval(id: string, decision: ApprovalDecision): Promise<void> {
  return postApproval("/api/approvals/decide", { id, decision });
}

/** Decisions for a parked plan (P3 plan-approval gate). */
export type PlanApprovalDecision = "approve" | "edit" | "decline";

/**
 * POST /api/approvals/decide for a plan pending (class
 * "plan_gate"): approve executes the published plan, decline
 * stops the turn without executing, edit replaces the steps with
 * the owner's list and executes that. 404 when the plan expired
 * or was already decided.
 */
export function decidePlanApproval(
  id: string,
  decision: PlanApprovalDecision,
  steps?: string[],
): Promise<void> {
  return postApproval("/api/approvals/decide", {
    id,
    decision,
    ...(decision === "edit" ? { steps: steps ?? [] } : {}),
  });
}

/**
 * POST /api/approvals/answer `{id, input_responses}` — answer a
 * parked owner question (MRTR): the responses value is handed to
 * the waiting call verbatim and the original call retries with it.
 * Per request key the owner answers `{answer: <value>}` — the
 * convention the core's question store round-trips (see
 * server/approvals.rs tests). 404 when the question expired or was
 * already resolved.
 */
export function answerApprovalQuestion(id: string, inputResponses: unknown): Promise<void> {
  return postApproval("/api/approvals/answer", { id, input_responses: inputResponses });
}

/**
 * POST /api/approvals/answer `{id, deny: true}` — decline to answer
 * a parked question. Declining fails the waiting call; it approves
 * nothing (a question is not an approval).
 */
export function denyApprovalQuestion(id: string): Promise<void> {
  return postApproval("/api/approvals/answer", { id, deny: true });
}
