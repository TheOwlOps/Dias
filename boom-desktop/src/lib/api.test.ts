/**
 * Tests for lib/api error mapping + turn status (switch-session fix).
 *
 * The behavior pinned here is the M3 fix: an HTTP 429 from the chat
 * route is the server's per-conversation turn lock saying "agent
 * busy" — it must surface as the typed AgentBusyError, NEVER as
 * BackendUnreachableError (whose copy tells the user the backend is
 * dead and to restart the app).
 *
 * The taxonomy was completed after the v0.4.0 field incident (a 400
 * session-guard rejection rendered as "backend is not running —
 * restart the app"): ANY HTTP response proves the backend is up, so
 * non-2xx responses now surface as the typed ApiHttpError (status +
 * the server's message + its machine-readable code when present),
 * and BackendUnreachableError is reserved for genuine transport
 * failures (fetch throwing, timeouts). On the pre-fix tree
 * ApiHttpError does not exist, so this suite fails there at import
 * time.
 */
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  AgentBusyError,
  ApiHttpError,
  BackendUnreachableError,
  getBotShiftReports,
  getSessionMessages,
  getTurnStatus,
  parseBotShiftReports,
  parseGoalRunnerView,
  parseShiftReport,
  isAgentBusyError,
  isApiHttpError,
  isBackendUnreachableError,
  isProviderNotConfiguredError,
  parseBrowserStatus,
  parseTurnStatus,
  parseUserLocationAuto,
  postChat,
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

describe("postChat error mapping", () => {
  it("maps HTTP 429 'agent busy' to AgentBusyError, not BackendUnreachableError", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => jsonResponse(429, { error: "agent busy" })),
    );
    const err: unknown = await postChat({ prompt: "hi" }).then(
      () => null,
      (e: unknown) => e,
    );
    expect(err).toBeInstanceOf(AgentBusyError);
    expect(isAgentBusyError(err)).toBe(true);
    expect(isBackendUnreachableError(err)).toBe(false);
    expect(err).not.toBeInstanceOf(BackendUnreachableError);
    expect((err as AgentBusyError).detail).toBe("agent busy");
  });

  it("still maps a network failure (fetch throws) to BackendUnreachableError", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => {
        throw new TypeError("fetch failed");
      }),
    );
    const err: unknown = await postChat({ prompt: "hi" }).then(
      () => null,
      (e: unknown) => e,
    );
    expect(err).toBeInstanceOf(BackendUnreachableError);
    expect(isBackendUnreachableError(err)).toBe(true);
    expect(isAgentBusyError(err)).toBe(false);
  });

  it("maps HTTP 500 to ApiHttpError — the backend answered, so it is not an outage", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => jsonResponse(500, { error: "chat turn failed" })),
    );
    const err: unknown = await postChat({ prompt: "hi" }).then(
      () => null,
      (e: unknown) => e,
    );
    expect(err).toBeInstanceOf(ApiHttpError);
    expect(isApiHttpError(err)).toBe(true);
    expect(isBackendUnreachableError(err)).toBe(false);
    expect(isAgentBusyError(err)).toBe(false);
    expect((err as ApiHttpError).status).toBe(500);
    expect((err as ApiHttpError).serverMessage).toBe("chat turn failed");
    expect((err as ApiHttpError).code).toBeUndefined();
  });

  it("maps the session-guard 400 to ApiHttpError carrying the machine-readable code", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () =>
        jsonResponse(400, {
          error: "session_id must belong to this bot",
          code: "session_bot_mismatch",
        }),
      ),
    );
    const err: unknown = await postChat({
      prompt: "xin chào",
      session_id: "botmsg_bot-gone",
    }).then(
      () => null,
      (e: unknown) => e,
    );
    expect(err).toBeInstanceOf(ApiHttpError);
    expect(isBackendUnreachableError(err)).toBe(false);
    expect((err as ApiHttpError).status).toBe(400);
    expect((err as ApiHttpError).code).toBe("session_bot_mismatch");
    expect((err as ApiHttpError).serverMessage).toBe(
      "session_id must belong to this bot",
    );
    // The server's message stays available on `detail` for the
    // consumers that deliberately surface it (ShareTemplateDialog).
    expect((err as ApiHttpError).detail).toBe(
      "session_id must belong to this bot",
    );
  });

  it("maps HTTP 503 'agent brain not configured' to a provider-not-configured ApiHttpError", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => jsonResponse(503, { error: "agent brain not configured" })),
    );
    const err: unknown = await postChat({ prompt: "hi" }).then(
      () => null,
      (e: unknown) => e,
    );
    expect(err).toBeInstanceOf(ApiHttpError);
    expect(isProviderNotConfiguredError(err)).toBe(true);
    expect(isBackendUnreachableError(err)).toBe(false);
  });

  it("maps non-chat HTTP failures (GET 404) to ApiHttpError too", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => jsonResponse(404, { error: "not found" })),
    );
    const err: unknown = await getSessionMessages("botmsg_nope").then(
      () => null,
      (e: unknown) => e,
    );
    expect(err).toBeInstanceOf(ApiHttpError);
    expect((err as ApiHttpError).status).toBe(404);
    expect(isBackendUnreachableError(err)).toBe(false);
  });
});

describe("getTurnStatus", () => {
  it("queries /api/turns/status with the given ids and parses running", async () => {
    const fetchMock = vi.fn(async (input: unknown) => {
      void input;
      return jsonResponse(200, { running: true });
    });
    vi.stubGlobal("fetch", fetchMock);
    const status = await getTurnStatus({ session_id: "botmsg_b1", bot_id: "b1" });
    expect(status).toEqual({ running: true });
    const url = String(fetchMock.mock.calls[0]?.[0] ?? "");
    expect(url).toContain("/api/turns/status?");
    expect(url).toContain("session_id=botmsg_b1");
    expect(url).toContain("bot_id=b1");
  });

  it("parses a not-running answer for an unknown conversation", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => jsonResponse(200, { running: false })),
    );
    await expect(getTurnStatus({ group_id: "nope" })).resolves.toEqual({
      running: false,
    });
  });
});

describe("parseTurnStatus", () => {
  it("reads the running flag strictly", () => {
    expect(parseTurnStatus({ running: true })).toEqual({ running: true });
    expect(parseTurnStatus({ running: false })).toEqual({ running: false });
    expect(parseTurnStatus({})).toEqual({ running: false });
    expect(() => parseTurnStatus(null)).toThrow();
  });
});

describe("parseBrowserStatus — cold merge + retained live fields", () => {
  it("retains used_at_ms and title on live entries", () => {
    const s = parseBrowserStatus({
      bots: [
        {
          bot_id: "b1",
          tier: "hot",
          has_page: true,
          last_url: "https://example.com/",
          title: "Example Domain",
          used_at_ms: 123_456,
          control_held: false,
          help: null,
        },
      ],
      cold_bots: [],
    });
    expect(s.bots).toHaveLength(1);
    expect(s.bots[0].used_at_ms).toBe(123_456);
    expect(s.bots[0].title).toBe("Example Domain");
  });

  it("synthesizes cold entries from cold_details, merged into bots", () => {
    const s = parseBrowserStatus({
      bots: [],
      cold_bots: ["b-cold"],
      cold_details: [
        {
          bot_id: "b-cold",
          last_url: "https://news.example/story",
          last_active_ms: 999,
        },
      ],
    });
    expect(s.bots).toHaveLength(1);
    expect(s.bots[0]).toEqual({
      bot_id: "b-cold",
      tier: "cold",
      has_page: false,
      last_url: "https://news.example/story",
      last_active_ms: 999,
      help: null,
    });
    expect(s.cold_details).toHaveLength(1);
  });

  it("synthesizes a bare cold entry from cold_bots when no detail row exists", () => {
    const s = parseBrowserStatus({ bots: [], cold_bots: ["b-old"] });
    expect(s.bots).toEqual([
      { bot_id: "b-old", tier: "cold", has_page: false, help: null },
    ]);
  });

  it("live entry wins over cold detail and cold_bots for the same bot", () => {
    const s = parseBrowserStatus({
      bots: [
        {
          bot_id: "b1",
          tier: "warm",
          has_page: false,
          used_at_ms: 5,
          title: null,
          help: null,
        },
      ],
      cold_bots: ["b1"],
      cold_details: [{ bot_id: "b1", last_url: "https://stale.example/", last_active_ms: 1 }],
    });
    expect(s.bots).toHaveLength(1);
    expect(s.bots[0].tier).toBe("warm");
    expect(s.bots[0].used_at_ms).toBe(5);
    expect(s.bots[0].last_url).toBeUndefined();
  });

  it("dedupes repeated cold detail rows", () => {
    const s = parseBrowserStatus({
      bots: [],
      cold_bots: ["b-cold", "b-cold"],
      cold_details: [
        { bot_id: "b-cold", last_url: "https://a.example/", last_active_ms: 1 },
        { bot_id: "b-cold", last_url: "https://b.example/", last_active_ms: 2 },
      ],
    });
    expect(s.bots).toHaveLength(1);
    expect(s.bots[0].last_url).toBe("https://a.example/");
  });

  it("merges pool-wide help + held control into synthesized cold entries", () => {
    const s = parseBrowserStatus({
      bots: [],
      cold_bots: ["b-cold", "b-bare"],
      cold_details: [
        { bot_id: "b-cold", last_url: "https://news.example/story", last_active_ms: 999 },
      ],
      help_requests: [
        { bot_id: "b-cold", reason: "stuck at 2FA", since_ms: 4242 },
        { bot_id: "b-bare", reason: "login wall", since_ms: 7 },
        { bot_id: "b-other", reason: "not a cold bot here", since_ms: 1 },
      ],
      control_held_bots: ["b-cold", "b-bare"],
    });
    expect(s.bots).toHaveLength(2);
    const detailed = s.bots.find((b) => b.bot_id === "b-cold");
    expect(detailed?.help).toEqual({ reason: "stuck at 2FA", since_ms: 4242 });
    expect(detailed?.control_held).toBe(true);
    // Bare cold entries (from cold_bots only) get the same merge.
    const bare = s.bots.find((b) => b.bot_id === "b-bare");
    expect(bare?.help).toEqual({ reason: "login wall", since_ms: 7 });
    expect(bare?.control_held).toBe(true);
  });

  it("Wave 6: parses last_help_resolution on live entries and merges it into cold ones", () => {
    const s = parseBrowserStatus({
      bots: [
        {
          bot_id: "b-live",
          tier: "hot",
          has_page: true,
          help: null,
          last_help_resolution: { outcome: "skipped", reason: "sign in task", at_ms: 99 },
        },
        {
          bot_id: "b-bad",
          tier: "hot",
          has_page: true,
          help: null,
          last_help_resolution: { outcome: "maybe", reason: "bogus", at_ms: 1 },
        },
      ],
      cold_bots: ["b-cold"],
      last_help_resolutions: [
        { bot_id: "b-cold", outcome: "done", reason: "cold task", at_ms: 5 },
      ],
    });
    const live = s.bots.find((b) => b.bot_id === "b-live");
    expect(live?.last_help_resolution).toEqual({
      outcome: "skipped",
      reason: "sign in task",
      at_ms: 99,
    });
    // An outcome that is not done/skipped is not trusted.
    const bad = s.bots.find((b) => b.bot_id === "b-bad");
    expect(bad?.last_help_resolution).toBeUndefined();
    const cold = s.bots.find((b) => b.bot_id === "b-cold");
    expect(cold?.last_help_resolution).toEqual({
      outcome: "done",
      reason: "cold task",
      at_ms: 5,
    });
  });

  it("live entries keep their own help/control (top-level does not override)", () => {
    const s = parseBrowserStatus({
      bots: [
        {
          bot_id: "b1",
          tier: "hot",
          has_page: true,
          control_held: false,
          help: null,
        },
      ],
      cold_bots: ["b1"],
      help_requests: [{ bot_id: "b1", reason: "pool-wide", since_ms: 9 }],
      control_held_bots: ["b1"],
    });
    expect(s.bots).toHaveLength(1);
    expect(s.bots[0].help).toBeNull();
    expect(s.bots[0].control_held).toBe(false);
  });

  it("ignores malformed top-level help_requests / control_held_bots safely", () => {
    const s = parseBrowserStatus({
      bots: [],
      cold_bots: ["b-cold"],
      help_requests: "not-an-array",
      control_held_bots: 42,
    });
    expect(s.bots).toEqual([
      { bot_id: "b-cold", tier: "cold", has_page: false, help: null },
    ]);

    const s2 = parseBrowserStatus({
      bots: [],
      cold_bots: ["b-cold"],
      help_requests: [
        { reason: "no bot id" },
        { bot_id: 42, reason: "bad id" },
        { bot_id: "b-cold" },
        { bot_id: "b-cold", reason: 7 },
        null,
      ],
      control_held_bots: [42, null, { bot_id: "b-cold" }],
    });
    expect(s2.bots).toEqual([
      { bot_id: "b-cold", tier: "cold", has_page: false, help: null },
    ]);
    expect(s2.bots[0].control_held).toBeUndefined();
  });

  it("ignores malformed cold_details without dropping live entries", () => {
    const s = parseBrowserStatus({
      bots: [{ bot_id: "b1", tier: "hot", has_page: true, help: null }],
      cold_bots: [],
      cold_details: "not-an-array",
    });
    expect(s.bots).toHaveLength(1);
    expect(s.bots[0].bot_id).toBe("b1");
    expect(s.cold_details).toEqual([]);

    const s2 = parseBrowserStatus({
      bots: [],
      cold_details: [
        { last_url: "https://x.example/" },
        { bot_id: 42 },
        null,
        { bot_id: "b-ok", last_url: 7, last_active_ms: "soon" },
      ],
    });
    expect(s2.bots).toEqual([
      { bot_id: "b-ok", tier: "cold", has_page: false, help: null },
    ]);
  });
});

describe("shift reports", () => {
  const report = {
    id: "sr_1",
    bot_id: "bot-1",
    run_id: "run_1",
    run_kind: "long_run",
    goal_id: null,
    goal_title: "",
    session_id: "botmsg_bot-1",
    status: "done",
    started_at: 1700000000,
    ended_at: 1700003600,
    turns: 6,
    input_tokens: 2000,
    output_tokens: 800,
    total_tokens: 2800,
    steps_closed: [{ n: 1, text: "Do the thing", evidence: null }],
    steps_open: [],
    goal_progress: null,
    parks_waiting: [],
    denies: [],
    zero_progress: false,
    outcome: "Finished",
    generated_at: 1700003600,
  };

  it("parses a full shift report, keeping nullables null", () => {
    const parsed = parseShiftReport(report);
    expect(parsed).toEqual(report);
    expect(parseBotShiftReports({ ok: true, reports: [report] })).toEqual([
      report,
    ]);
  });

  it("parses a goal-runner report with open steps and a standing park", () => {
    // The shape the live server actually serves for a run that
    // was interrupted mid-shift: open step with a null note, a
    // payment park waiting on the owner, an owner deny.
    const runnerReport = {
      ...report,
      id: "sr_2",
      run_id: "run_2",
      run_kind: "goal_runner",
      goal_id: "goal-1",
      goal_title: "Charge the test card",
      status: "interrupted",
      steps_closed: [],
      steps_open: [{ n: 2, text: "Charge the card", note: null }],
      goal_progress: { done: 1, total: 2, status: "active" },
      parks_waiting: [
        {
          id: "pq_1",
          kind: "payment",
          tool: "mcp_stripe_create_charge",
          text: "Charge a card via Stripe (250 USD)",
          created_at: 1700000100,
          expires_at: 1700001000,
        },
      ],
      denies: [
        {
          request_id: "brok_1",
          tool: "mcp_stripe_create_charge",
          summary: "Charge a card via Stripe (250 USD)",
          at: 1700000200,
        },
      ],
      outcome: null,
    };
    expect(parseShiftReport(runnerReport)).toEqual(runnerReport);
  });

  it("rejects malformed shift reports", () => {
    expect(() => parseBotShiftReports({ ok: true })).toThrow(/malformed/);
    expect(() => parseBotShiftReports({ reports: "nope" })).toThrow(
      /malformed/,
    );
    expect(() =>
      parseShiftReport({ ...report, total_tokens: "2800" }),
    ).toThrow(/malformed/);
    expect(() => parseShiftReport({ ...report, run_kind: "cron" })).toThrow(
      /malformed/,
    );
    expect(() =>
      parseShiftReport({
        ...report,
        parks_waiting: [
          {
            id: "p1",
            kind: "other",
            tool: "x",
            text: "y",
            created_at: 1,
            expires_at: 2,
          },
        ],
      }),
    ).toThrow(/malformed/);
    expect(() =>
      parseShiftReport({ ...report, zero_progress: "no" }),
    ).toThrow(/malformed/);
  });

  it("getBotShiftReports reads the list route", async () => {
    const fetchMock = vi.fn(async (input: unknown) => {
      void input;
      return jsonResponse(200, { ok: true, reports: [report] });
    });
    vi.stubGlobal("fetch", fetchMock);
    const reports = await getBotShiftReports("bot-1");
    expect(reports).toEqual([report]);
    const url = String(fetchMock.mock.calls[0]?.[0] ?? "");
    expect(url).toContain("/api/bots/bot-1/shift-reports");
  });
});

describe("parseUserLocationAuto — location_watch_active", () => {
  it("reads location_watch_active when the core sends it", () => {
    expect(
      parseUserLocationAuto({ enabled: true, auto: null, location_watch_active: true }),
    ).toEqual({ enabled: true, auto: null, location_watch_active: true });
    expect(
      parseUserLocationAuto({ enabled: false, auto: null, location_watch_active: false }),
    ).toEqual({ enabled: false, auto: null, location_watch_active: false });
  });

  it("defaults to false when the field is absent (older core) or not a boolean", () => {
    expect(parseUserLocationAuto({ enabled: true, auto: null }).location_watch_active).toBe(
      false,
    );
    expect(
      parseUserLocationAuto({ enabled: true, auto: null, location_watch_active: "yes" })
        .location_watch_active,
    ).toBe(false);
    expect(
      parseUserLocationAuto({ enabled: true, auto: null, location_watch_active: 1 })
        .location_watch_active,
    ).toBe(false);
  });
});

describe("goal-runner budget", () => {
  const budget = {
    enabled: true,
    day_start: 1795104000,
    turn_budget: 24,
    token_budget: 500000,
    turns_used: 3,
    tokens_used: 123456,
    turns_remaining: 21,
    tokens_remaining: 376544,
    turns_over: 0,
    tokens_over: 0,
    long_run_tokens_today: 0,
  };
  const view = {
    config: {
      enabled: true,
      daily_turn_budget: 24,
      daily_token_budget: 500000,
      quiet_start: null,
      quiet_end: null,
    },
    turns_today: 3,
    tokens_today: 123456,
    pause: null,
    last_run: null,
    budget,
  };

  it("parses the budget block verbatim, including an over-cap excess", () => {
    expect(parseGoalRunnerView(view).budget).toEqual(budget);
    const over = {
      ...view,
      budget: { ...budget, tokens_remaining: 0, tokens_over: 42000 },
    };
    expect(parseGoalRunnerView(over).budget.tokens_over).toBe(42000);
  });

  it("rejects a missing or malformed budget block instead of defaulting it", () => {
    const { budget: _dropped, ...noBudget } = view;
    expect(() => parseGoalRunnerView(noBudget)).toThrow(/malformed/);
    expect(() => parseGoalRunnerView({ ...view, budget: null })).toThrow(
      /malformed/,
    );
    expect(() =>
      parseGoalRunnerView({
        ...view,
        budget: { ...budget, tokens_remaining: "376544" },
      }),
    ).toThrow(/malformed/);
    expect(() =>
      parseGoalRunnerView({ ...view, budget: { ...budget, enabled: "yes" } }),
    ).toThrow(/malformed/);
    const { long_run_tokens_today: _omit, ...budgetMissingField } = budget;
    expect(() =>
      parseGoalRunnerView({ ...view, budget: budgetMissingField }),
    ).toThrow(/malformed/);
  });
});
