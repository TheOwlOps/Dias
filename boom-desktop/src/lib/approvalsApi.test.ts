/**
 * Tests for the approvals client layer (broker Phase 2) in lib/api.ts.
 *
 * Pins the client against the REAL server shapes in
 * crates/boom-core/src/server/routes/approvals.rs +
 * server/approvals.rs (Phase 1, origin/main):
 * - GET /api/approvals: `{pending, grants, broker_timeout_secs, …}`
 *   where broker pendings carry {id, tool, bot_id, session_id, class,
 *   kind, summary, created_at, expires_at}, legacy pendings carry only
 *   {id, tool, args_digest, created_at, expires_at}, and grants carry
 *   {id, bot_id, tool, args_sha256, summary, created_at};
 * - POST /api/approvals/decide `{id, decision}`;
 * - POST /api/approvals/revoke `{grant_id}`;
 * - decide/revoke failures keep their HTTP status (404 expired,
 *   400 remember-rejected for consent) via ApprovalRequestError.
 */
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  ApprovalRequestError,
  decideApproval,
  getApprovals,
  getAutoReview,
  parseApprovalsSnapshot,
  parseAutoReviewConfig,
  revokeApprovalGrant,
  saveAutoReview,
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
  it("parses broker + legacy pendings and grants from the real snapshot shape", () => {
    const snap = parseApprovalsSnapshot({
      enabled: false,
      allow_always: [],
      ask_first: [],
      window_secs: 600,
      broker_timeout_secs: 900,
      pending: [
        {
          id: "brok_1",
          tool: "shell_run",
          bot_id: "bot-7",
          session_id: "s1",
          class: "shell",
          kind: "broker",
          summary: "npm test (cwd: /tmp/x)",
          created_at: NOW,
          expires_at: NOW + 900,
        },
        {
          id: "brok_2",
          tool: "browser_fill_saved_login",
          bot_id: "bot-7",
          session_id: "s1",
          class: "credential_fill",
          kind: "consent",
          summary: "example.com",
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
    expect(snap.pending).toHaveLength(3);
    expect(snap.pending[0]).toMatchObject({
      id: "brok_1",
      kind: "broker",
      bot_id: "bot-7",
      class: "shell",
      summary: "npm test (cwd: /tmp/x)",
    });
    expect(snap.pending[1]).toMatchObject({ id: "brok_2", kind: "consent", summary: "example.com" });
    // Legacy pending: normalized to kind "broker", no summary, and the
    // raw args digest is NOT carried through as a summary.
    expect(snap.pending[2]).toMatchObject({ id: "appr_1", kind: "broker", bot_id: null, summary: null });
    expect(snap.pending[2].summary).toBeNull();
    expect(snap.grants).toEqual([
      { id: "grant_1", bot_id: "bot-7", tool: "shell_run", summary: "npm test (cwd: /tmp/x)", created_at: NOW },
    ]);
  });

  it("tolerates a snapshot with no grants/pending arrays", () => {
    const snap = parseApprovalsSnapshot({ enabled: false });
    expect(snap.pending).toEqual([]);
    expect(snap.grants).toEqual([]);
    expect(snap.broker_timeout_secs).toBeNull();
  });
});

describe("approvals requests", () => {
  it("getApprovals fetches /api/approvals and parses the snapshot", async () => {
    const fetchMock = vi.fn(async (..._args: unknown[]) =>
      jsonResponse(200, { pending: [], grants: [], broker_timeout_secs: 900 }),
    );
    vi.stubGlobal("fetch", fetchMock);
    const snap = await getApprovals();
    expect(snap.grants).toEqual([]);
    expect(String(fetchMock.mock.calls[0][0])).toContain("/api/approvals");
  });

  it("decideApproval posts {id, decision} to /api/approvals/decide", async () => {
    const fetchMock = vi.fn(async (..._args: unknown[]) => jsonResponse(200, { ok: true, outcome: "granted_remembered" }));
    vi.stubGlobal("fetch", fetchMock);
    await decideApproval("brok_1", "allow_remember");
    const [url, init] = fetchMock.mock.calls[0] as unknown as [string, RequestInit];
    expect(url).toContain("/api/approvals/decide");
    expect(init.method).toBe("POST");
    expect(JSON.parse(String(init.body))).toEqual({ id: "brok_1", decision: "allow_remember" });
  });

  it("revokeApprovalGrant posts {grant_id} to /api/approvals/revoke", async () => {
    const fetchMock = vi.fn(async (..._args: unknown[]) => jsonResponse(200, { ok: true }));
    vi.stubGlobal("fetch", fetchMock);
    await revokeApprovalGrant("grant_1");
    const [url, init] = fetchMock.mock.calls[0] as unknown as [string, RequestInit];
    expect(url).toContain("/api/approvals/revoke");
    expect(JSON.parse(String(init.body))).toEqual({ grant_id: "grant_1" });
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

  it("a 400 decide (allow_remember rejected for consent) keeps status 400", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () =>
        jsonResponse(400, { error: "allow_remember is not available for consent requests" }),
      ),
    );
    const err: unknown = await decideApproval("brok_2", "allow_remember").then(
      () => null,
      (e: unknown) => e,
    );
    expect(err).toBeInstanceOf(ApprovalRequestError);
    expect((err as ApprovalRequestError).status).toBe(400);
  });
});

describe("auto review client", () => {
  it("parses review annotations defensively", () => {
    const snap = parseApprovalsSnapshot({
      pending: [
        { id: "b1", tool: "email_send", kind: "broker", created_at: NOW, expires_at: NOW + 900, review: { status: "ok", verdict: "deny", reason: "no sends", rules: ["Never send"] } },
        { id: "b2", tool: "shell_run", kind: "broker", created_at: NOW, expires_at: NOW + 900, review: { status: "unavailable" } },
        { id: "b3", tool: "shell_run", kind: "broker", created_at: NOW, expires_at: NOW + 900, review: "junk" },
        { id: "b4", tool: "shell_run", kind: "broker", created_at: NOW, expires_at: NOW + 900 },
      ],
      grants: [],
    });
    expect(snap.pending[0].review).toEqual({ status: "ok", verdict: "deny", reason: "no sends", rules: ["Never send"] });
    expect(snap.pending[1].review).toEqual({ status: "unavailable" });
    expect(snap.pending[2].review).toBeNull();
    expect(snap.pending[3].review).toBeNull();
  });

  it("parses auto-review config and round-trips via GET/PUT", async () => {
    const cfg = parseAutoReviewConfig({
      enabled: true, provider_id: null, model: "m1", timeout_secs: 20,
      rules: [{ id: "rule_1", text: "Ask first", effect: "ask", auto_approve: false }],
      effective_provider: "openai", effective_model: "m1",
    });
    expect(cfg.rules[0].effect).toBe("ask");
    expect(cfg.effective_provider).toBe("openai");
    const fetchMock = vi.fn(async (..._args: unknown[]) => jsonResponse(200, { enabled: false, rules: [], timeout_secs: 15 }));
    vi.stubGlobal("fetch", fetchMock);
    await getAutoReview();
    expect(String(fetchMock.mock.calls[0][0])).toContain("/api/approvals/auto-review");
    await saveAutoReview({ enabled: true, provider_id: null, model: null, timeout_secs: 15, rules: [] });
    const [url, init] = fetchMock.mock.calls[1] as unknown as [string, RequestInit];
    expect(url).toContain("/api/approvals/auto-review");
    expect(init.method).toBe("PUT");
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
      },
    ]);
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
