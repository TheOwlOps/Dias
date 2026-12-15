/**
 * Tests for the approvals client layer in lib/api.ts.
 *
 * Pins the client against the REAL server shapes in
 * braining/dias-core/src/server/routes/approvals.rs +
 * server/approvals.rs. After the payments-only policy change
 * (payments-only policy):
 * - GET /api/approvals: `{pending, grants, broker_timeout_secs, …}`
 *   where pendings carry {id, tool, bot_id, session_id, class, kind,
 *   summary, created_at, expires_at} — payment pendings also carry
 *   `payment` {amount, currency, description} (payment-card polish,
 *   2026-11-08); the client surfaces pending + timeout only —
 *   remembered grants retired (the server may still send the legacy
 *   `grants` field; the client ignores it);
 * - POST /api/approvals/decide `{id, decision}` with decision ∈
 *   {allow_once, deny} — there is no allow_remember client anymore;
 * - decide failures keep their HTTP status (404 expired) via
 *   ApprovalRequestError.
 * The Auto Review config client is gone with its chat-UI editor;
 * the review ANNOTATION parser on pendings stays (it renders on the
 * payment card).
 */
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  ApprovalRequestError,
  answerApprovalQuestion,
  decideApproval,
  denyApprovalQuestion,
  getApprovals,
  parseApprovalsSnapshot,
} from "./api";

function jsonResponse(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const NOW = 1_800_000_000;

describe("parseApprovalsSnapshot", () => {
  it("parses broker + legacy pendings from the real snapshot shape", () => {
    const snap = parseApprovalsSnapshot({
      enabled: false,
      allow_always: [],
      ask_first: [],
      window_secs: 600,
      broker_timeout_secs: 900,
      pending: [
        {
          id: "brok_1",
          tool: "stripe_create_charge",
          bot_id: "bot-7",
          session_id: "s1",
          class: "payment",
          kind: "broker",
          summary: "stripe_create_charge → cus_123",
          created_at: NOW,
          expires_at: NOW + 900,
        },
        {
          id: "appr_1",
          tool: "shell_run",
          args_digest: "{\"cmd\":\"ls\"} (#1a2b)",
          created_at: NOW,
          expires_at: NOW + 600,
        },
      ],
      // The server snapshot may still carry the legacy grants field;
      // the client must not surface it (surface retired).
      grants: [
        {
          id: "grant_1",
          bot_id: "bot-7",
          tool: "shell_run",
          args_sha256: "ab12",
          summary: "npm test (cwd: /tmp/x)",
          created_at: NOW,
        },
      ],
    });
    expect(snap.broker_timeout_secs).toBe(900);
    expect(snap.pending).toHaveLength(2);
    expect(snap.pending[0]).toMatchObject({
      id: "brok_1",
      kind: "broker",
      bot_id: "bot-7",
      class: "payment",
      summary: "stripe_create_charge → cus_123",
    });
    // Legacy pending: normalized to kind "broker", no summary, and the
    // raw args digest is NOT carried through as a summary.
    expect(snap.pending[1]).toMatchObject({ id: "appr_1", kind: "broker", bot_id: null, summary: null });
    expect(snap.pending[1].summary).toBeNull();
    expect("grants" in snap).toBe(false);
  });

  it("tolerates a snapshot with no pending array", () => {
    const snap = parseApprovalsSnapshot({ enabled: false });
    expect(snap.pending).toEqual([]);
    expect(snap.broker_timeout_secs).toBeNull();
  });

  it("parses the structured payment details; absent or all-empty stays null", () => {
    const snap = parseApprovalsSnapshot({
      pending: [
        {
          id: "brok_rich",
          tool: "mcp_stripe_create_charge",
          bot_id: "bot-7",
          session_id: "s1",
          class: "payment",
          kind: "broker",
          summary: "Charge a card via Stripe — Pro plan (2500 USD)",
          payment: { amount: "2500", currency: "USD", description: "Pro plan" },
          created_at: NOW,
          expires_at: NOW + 900,
        },
        {
          id: "brok_bare",
          tool: "stripe_create_charge",
          class: "payment",
          kind: "broker",
          summary: "Charge a card via Stripe",
          payment: { description: "Charge a card via Stripe" },
          created_at: NOW,
          expires_at: NOW + 900,
        },
        {
          id: "brok_none",
          tool: "shell_run",
          class: "shell",
          kind: "broker",
          summary: "ls",
          created_at: NOW,
          expires_at: NOW + 900,
        },
        {
          id: "brok_junk",
          tool: "stripe_create_charge",
          class: "payment",
          kind: "broker",
          payment: { amount: 2500, currency: "" },
          created_at: NOW,
          expires_at: NOW + 900,
        },
      ],
    });
    expect(snap.pending[0].payment).toEqual({
      amount: "2500",
      currency: "USD",
      description: "Pro plan",
    });
    // Partial details survive (description-only fallback pendings).
    expect(snap.pending[1].payment).toEqual({
      amount: null,
      currency: null,
      description: "Charge a card via Stripe",
    });
    expect(snap.pending[2].payment).toBeNull();
    // Non-string / empty fields normalize away; all-empty → null.
    expect(snap.pending[3].payment).toBeNull();
  });
});

describe("approvals requests", () => {
  it("getApprovals fetches /api/approvals and parses the snapshot", async () => {
    const fetchMock = vi.fn(async (..._args: unknown[]) =>
      jsonResponse(200, { pending: [], broker_timeout_secs: 900 }),
    );
    vi.stubGlobal("fetch", fetchMock);
    const snap = await getApprovals();
    expect(snap.pending).toEqual([]);
    expect(String(fetchMock.mock.calls[0][0])).toContain("/api/approvals");
  });

  it("decideApproval posts {id, decision} to /api/approvals/decide", async () => {
    const fetchMock = vi.fn(async (..._args: unknown[]) => jsonResponse(200, { ok: true, outcome: "granted_once" }));
    vi.stubGlobal("fetch", fetchMock);
    await decideApproval("brok_1", "allow_once");
    const [url, init] = fetchMock.mock.calls[0] as unknown as [string, RequestInit];
    expect(url).toContain("/api/approvals/decide");
    expect(init.method).toBe("POST");
    expect(JSON.parse(String(init.body))).toEqual({ id: "brok_1", decision: "allow_once" });
  });

  it("a 404 decide (expired) rejects with ApprovalRequestError keeping the status", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => jsonResponse(404, { error: "approval request not found or expired" })),
    );
    const err: unknown = await decideApproval("brok_gone", "allow_once").then(
      () => null,
      (e: unknown) => e,
    );
    expect(err).toBeInstanceOf(ApprovalRequestError);
    expect((err as ApprovalRequestError).status).toBe(404);
    expect((err as Error).message).toBe("approval request not found or expired");
  });
});

describe("review annotations", () => {
  it("parses review annotations defensively", () => {
    const snap = parseApprovalsSnapshot({
      pending: [
        { id: "b1", tool: "stripe_create_charge", kind: "broker", created_at: NOW, expires_at: NOW + 900, review: { status: "ok", verdict: "deny", reason: "no charges", rules: ["Never charge"] } },
        { id: "b2", tool: "stripe_create_charge", kind: "broker", created_at: NOW, expires_at: NOW + 900, review: { status: "unavailable" } },
        { id: "b3", tool: "stripe_create_charge", kind: "broker", created_at: NOW, expires_at: NOW + 900, review: "junk" },
        { id: "b4", tool: "stripe_create_charge", kind: "broker", created_at: NOW, expires_at: NOW + 900 },
      ],
    });
    expect(snap.pending[0].review).toEqual({ status: "ok", verdict: "deny", reason: "no charges", rules: ["Never charge"] });
    expect(snap.pending[1].review).toEqual({ status: "unavailable" });
    expect(snap.pending[2].review).toBeNull();
    expect(snap.pending[3].review).toBeNull();
  });
});

describe("tickets client (IDEA 1 needs-human surface)", () => {
  it("parseTicketsList maps the real GET /api/tickets shape", async () => {
    const { parseTicketsList } = await import("./api");
    const out = parseTicketsList({
      ok: true,
      total: 1,
      tickets: [
        {
          id: "tkt_0123456789abcdef",
          kind: "channel_message",
          state: "needs_human",
          bot_id: "bot-7",
          session_id: "chan_telegram_42",
          channel: "telegram",
          chat_id: "42",
          delivery: { status: "none", attempts: 0 },
          attempts: 4,
          last_error: "provider timeout",
          blocked_reason: "turn_failed_exhausted",
          created_at: NOW,
          updated_at: NOW,
          history: [],
        },
      ],
    });
    expect(out).toEqual([
      {
        id: "tkt_0123456789abcdef",
        kind: "channel_message",
        state: "needs_human",
        bot_id: "bot-7",
        reason: "turn_failed_exhausted",
        last_error: "provider timeout",
        channel: "telegram",
        attempts: 4,
        created_at: NOW,
        updated_at: NOW,
        job_id: null,
        next_attempt_at: null,
        last_note: null,
        last_note_error: null,
      },
    ]);
  });

  it("parseTicketsList maps a deferred routine ticket (Q3 UI)", async () => {
    const { parseTicketsList } = await import("./api");
    const out = parseTicketsList({
      ok: true,
      total: 1,
      tickets: [
        {
          id: "tkt_deferred1",
          kind: "routine_webhook",
          state: "failed",
          bot_id: "bot-7",
          session_id: "cron_job-9",
          job_id: "job-9",
          trigger_source: "webhook",
          delivery: { status: "none", attempts: 0 },
          attempts: 1,
          next_attempt_at: NOW + 300,
          created_at: NOW,
          updated_at: NOW,
          history: [
            { at: NOW - 10, note: "intake" },
            { at: NOW, note: "deferred_accept_mode_off" },
          ],
        },
      ],
    });
    expect(out).toEqual([
      {
        id: "tkt_deferred1",
        kind: "routine_webhook",
        state: "failed",
        bot_id: "bot-7",
        reason: null,
        last_error: null,
        channel: null,
        attempts: 1,
        created_at: NOW,
        updated_at: NOW,
        job_id: "job-9",
        next_attempt_at: NOW + 300,
        last_note: "deferred_accept_mode_off",
        last_note_error: null,
      },
    ]);
  });

  it("getBotTickets queries state + bot_id", async () => {
    const { getBotTickets } = await import("./api");
    const fetchMock = vi.fn(async (..._args: unknown[]) =>
      jsonResponse(200, { ok: true, total: 0, tickets: [] }),
    );
    vi.stubGlobal("fetch", fetchMock);
    await getBotTickets("bot-7", "failed");
    const url = String(fetchMock.mock.calls[0][0]);
    expect(url).toContain("/api/tickets?state=failed&bot_id=bot-7");
  });

  it("getNeedsHumanTickets queries state=needs_human; requeue/discard post to the ticket routes", async () => {
    const { getNeedsHumanTickets, requeueTicket, discardTicket } = await import("./api");
    const fetchMock = vi.fn(async (..._args: unknown[]) =>
      jsonResponse(200, { ok: true, total: 0, tickets: [] }),
    );
    vi.stubGlobal("fetch", fetchMock);
    await getNeedsHumanTickets();
    expect(String(fetchMock.mock.calls[0][0])).toContain("/api/tickets?state=needs_human");
    await requeueTicket("tkt_abc");
    expect(String(fetchMock.mock.calls[1][0])).toContain("/api/tickets/tkt_abc/requeue");
    expect((fetchMock.mock.calls[1][1] as RequestInit).method).toBe("POST");
    await discardTicket("tkt_abc");
    expect(String(fetchMock.mock.calls[2][0])).toContain("/api/tickets/tkt_abc/discard");
  });
});

describe("park questions in the approvals snapshot (Q3 UI)", () => {
  it("parseApprovalsSnapshot maps the park_questions key", () => {
    const snap = parseApprovalsSnapshot({
      pending: [],
      park_questions: [
        {
          id: "pq_1",
          kind: "payment",
          bot_id: "bot-7",
          session_id: "botmsg_bot-7",
          tool: "stripe_charge",
          text: "Charge a card via Stripe — Pro plan (2500 USD)",
          created_at: NOW,
          expires_at: NOW + 900,
        },
        { id: "pq_broken" },
      ],
    });
    expect(snap.park_questions).toEqual([
      {
        id: "pq_1",
        kind: "payment",
        bot_id: "bot-7",
        session_id: "botmsg_bot-7",
        tool: "stripe_charge",
        text: "Charge a card via Stripe — Pro plan (2500 USD)",
        created_at: NOW,
        expires_at: NOW + 900,
      },
    ]);
  });

  it("park_questions defaults to [] when the key is absent (older core)", () => {
    expect(parseApprovalsSnapshot({ pending: [] }).park_questions).toEqual([]);
  });
});

describe("settled records in the approvals snapshot (Q11/Q18)", () => {
  it("parseApprovalsSnapshot maps the settled key, late window + continuation included", () => {
    const snap = parseApprovalsSnapshot({
      pending: [],
      settled: [
        {
          id: "brok_done",
          bot_id: "bot-7",
          session_id: "botmsg_bot-7",
          turn_id: "turn_1",
          tool: "stripe_create_charge",
          class: "payment",
          kind: "broker",
          summary: "Charge a card via Stripe — Pro plan (2500 USD)",
          payment: { amount: "2500", currency: "USD", description: "Pro plan" },
          review: null,
          created_at: NOW,
          expires_at: NOW + 900,
          state: "approved",
          resolution: "decided",
          decided_at: NOW + 60,
          late_decision: null,
          late_decided_at: null,
          late_decidable: false,
          late_window_ends_at: null,
          continuation: null,
        },
        {
          id: "brok_late",
          bot_id: "bot-7",
          session_id: "botmsg_bot-7",
          turn_id: null,
          tool: "stripe_create_charge",
          class: "payment",
          kind: "broker",
          summary: "Charge a card via Stripe",
          payment: null,
          review: null,
          created_at: NOW,
          expires_at: NOW + 900,
          state: "expired",
          resolution: "timeout",
          decided_at: null,
          late_decision: "deny",
          late_decided_at: NOW + 1200,
          late_decidable: false,
          late_window_ends_at: NOW + 3600,
          continuation: { state: "done", error: null, finished_at: NOW + 1500 },
        },
      ],
    });
    expect(snap.settled).toHaveLength(2);
    expect(snap.settled[0]).toMatchObject({
      id: "brok_done",
      state: "approved",
      resolution: "decided",
      decided_at: NOW + 60,
      late_decision: null,
      late_decidable: false,
      continuation: null,
    });
    expect(snap.settled[0].payment).toEqual({
      amount: "2500",
      currency: "USD",
      description: "Pro plan",
    });
    expect(snap.settled[1]).toMatchObject({
      id: "brok_late",
      state: "expired",
      resolution: "timeout",
      late_decision: "deny",
      late_decidable: false,
    });
    expect(snap.settled[1].continuation).toEqual({
      state: "done",
      error: null,
      finished_at: NOW + 1500,
    });
  });

  it("malformed settled entries are skipped, not fatal; absent key defaults to []", () => {
    const snap = parseApprovalsSnapshot({
      pending: [],
      settled: [
        { id: "brok_ok", state: "denied" },
        { state: "approved" },
        { id: "brok_bad_state", state: "pending" },
        "junk",
        null,
      ],
    });
    expect(snap.settled.map((s) => s.id)).toEqual(["brok_ok"]);
    expect(snap.settled[0]).toMatchObject({
      state: "denied",
      resolution: "decided",
      late_decidable: false,
      continuation: null,
    });
    expect(parseApprovalsSnapshot({ pending: [] }).settled).toEqual([]);
  });
});

describe("bot-dms client (Q3 UI cold-DM inbox)", () => {
  it("parseBotDms maps the real GET /api/bot-dms shape", async () => {
    const { parseBotDms } = await import("./api");
    const out = parseBotDms({
      ok: true,
      dms: [
        {
          id: "dm_1",
          group_id: null,
          from_bot_id: "bot-1",
          from_bot_name: "Alpha",
          to_bot_id: "bot-2",
          to_bot_name: "Beta",
          task: "Check the deploy status",
          context: "Owner asked for a summary",
          reply: "Deploy is green",
          status: "replied",
          depth: 0,
          reply_to_msg_id: null,
          created_at: NOW,
          ack_text: "On it",
        },
        { id: "" },
      ],
    });
    expect(out).toEqual([
      {
        id: "dm_1",
        from_bot_id: "bot-1",
        from_bot_name: "Alpha",
        to_bot_id: "bot-2",
        to_bot_name: "Beta",
        task: "Check the deploy status",
        context: "Owner asked for a summary",
        reply: "Deploy is green",
        status: "replied",
        created_at: NOW,
        ack_text: "On it",
        block_class: null,
        block_origin: null,
      },
    ]);
  });

  it("parseBotDms maps a blocked refusal record (metadata-only) and coerces non-string block fields to null", async () => {
    const { parseBotDms } = await import("./api");
    const out = parseBotDms({
      ok: true,
      dms: [
        {
          id: "dm_blocked",
          from_bot_id: "bot-1",
          from_bot_name: "Alpha",
          to_bot_id: "bot-2",
          to_bot_name: "Beta",
          task: "",
          context: "",
          reply: null,
          status: "blocked",
          created_at: NOW,
          ack_text: null,
          block_class: "provider_key",
          block_origin: "routine",
        },
        {
          id: "dm_blocked_bad",
          from_bot_id: "bot-1",
          from_bot_name: "Alpha",
          to_bot_id: "bot-2",
          to_bot_name: "Beta",
          task: "",
          context: "",
          reply: null,
          status: "blocked",
          created_at: NOW,
          ack_text: null,
          block_class: 42,
          block_origin: { odd: true },
        },
      ],
    });
    expect(out[0]).toMatchObject({
      id: "dm_blocked",
      status: "blocked",
      task: "",
      reply: null,
      block_class: "provider_key",
      block_origin: "routine",
    });
    expect(out[1].block_class).toBeNull();
    expect(out[1].block_origin).toBeNull();
  });

  it("getBotDms queries /api/bot-dms", async () => {
    const { getBotDms } = await import("./api");
    const fetchMock = vi.fn(async (..._args: unknown[]) =>
      jsonResponse(200, { ok: true, dms: [] }),
    );
    vi.stubGlobal("fetch", fetchMock);
    await getBotDms();
    expect(String(fetchMock.mock.calls[0][0])).toContain("/api/bot-dms");
  });
});

describe("owner questions client (MRTR, MCP dual-era Wave 3)", () => {
  // The exact shape questions_snapshot() serves: one request is an
  // elicitation with a requestedSchema carrying an enumerated
  // property (enum + enumNames), the other is a schema-less
  // free-form request.
  const QUESTION = {
    id: "ques_1700000000_1",
    kind: "question",
    bot_id: "main",
    session_id: "default",
    tool: "mcp_design_ask",
    messages: ["Which color?", "Anything else?"],
    input_requests: {
      color: {
        method: "elicitation/create",
        params: {
          message: "Which color?",
          requestedSchema: {
            type: "object",
            properties: {
              choice: {
                type: "string",
                title: "Color",
                enum: ["blue", "red"],
                enumNames: ["Ocean blue", "Sunset red"],
              },
            },
            required: ["choice"],
          },
        },
      },
      note: {
        method: "elicitation/create",
        params: { message: "Anything else?" },
      },
    },
    created_at: NOW,
    expires_at: NOW + 900,
  };

  it("parseApprovalsSnapshot maps the questions key into answerable requests", () => {
    const snap = parseApprovalsSnapshot({ pending: [], questions: [QUESTION] });
    expect(snap.questions).toEqual([
      {
        id: "ques_1700000000_1",
        bot_id: "main",
        session_id: "default",
        tool: "mcp_design_ask",
        messages: ["Which color?", "Anything else?"],
        requests: [
          {
            key: "color",
            message: "Which color?",
            url: null,
            fields: [
              {
                name: "choice",
                label: "Color",
                kind: "enum",
                options: [
                  { value: "blue", label: "Ocean blue" },
                  { value: "red", label: "Sunset red" },
                ],
                required: true,
                description: null,
              },
            ],
          },
          { key: "note", message: "Anything else?", url: null, fields: null },
        ],
        created_at: NOW,
        expires_at: NOW + 900,
      },
    ]);
  });

  it("a snapshot without the questions key (older server) parses to no questions", () => {
    expect(parseApprovalsSnapshot({ pending: [] }).questions).toEqual([]);
  });

  it("malformed question entries are skipped, not fatal", () => {
    const snap = parseApprovalsSnapshot({
      pending: [],
      questions: [{ id: 42 }, { ...QUESTION, id: "ques_ok" }],
    });
    expect(snap.questions.map((q) => q.id)).toEqual(["ques_ok"]);
  });

  it("answerApprovalQuestion posts {id, input_responses} to /api/approvals/answer", async () => {
    const fetchMock = vi.fn(async (..._args: unknown[]) =>
      jsonResponse(200, { ok: true }),
    );
    vi.stubGlobal("fetch", fetchMock);
    await answerApprovalQuestion("ques_1", { color: { answer: "blue" } });
    expect(String(fetchMock.mock.calls[0][0])).toContain("/api/approvals/answer");
    const init = fetchMock.mock.calls[0][1] as RequestInit;
    expect(init.method).toBe("POST");
    expect(JSON.parse(String(init.body))).toEqual({
      id: "ques_1",
      input_responses: { color: { answer: "blue" } },
    });
  });

  it("denyApprovalQuestion posts {id, deny: true} to the same route", async () => {
    const fetchMock = vi.fn(async (..._args: unknown[]) =>
      jsonResponse(200, { ok: true }),
    );
    vi.stubGlobal("fetch", fetchMock);
    await denyApprovalQuestion("ques_1");
    expect(String(fetchMock.mock.calls[0][0])).toContain("/api/approvals/answer");
    const init = fetchMock.mock.calls[0][1] as RequestInit;
    expect(JSON.parse(String(init.body))).toEqual({ id: "ques_1", deny: true });
  });

  it("an expired question (404) surfaces as ApprovalRequestError with its status", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => jsonResponse(404, { ok: false, error: "not_found" })),
    );
    await expect(answerApprovalQuestion("ques_gone", {})).rejects.toMatchObject({
      name: "ApprovalRequestError",
      status: 404,
    });
  });
});
