/** @vitest-environment jsdom */
/**
 * Goal panel (P6) — UI contract tests.
 *
 * Contract: the panel reads the bot's live goal (GET
 * /api/bots/{id}/goal — steps carry their P4 evidence pointers),
 * the Goal Runner view (GET/PUT /api/bots/{id}/goal-runner —
 * the toggle defaults OFF), the plan-gate switch (GET/PUT
 * /api/bots/{id}/plan-gate), the work-until-done runs
 * (GET/POST /api/bots/{id}/long-runs) and the shift reports
 * (GET /api/bots/{id}/shift-reports). Pause rides POST
 * /api/bots/{id}/goal/pause. Rendered without a LanguageProvider,
 * so labels assert as i18n keys.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import { BotGoalPanel } from "./BotGoalPanel";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let goalStatus = "active";
let runnerEnabled = false;
let gateEnabled = false;
let shiftReportsFixture: unknown[] = [];
let calls: { url: string; method: string; body: unknown }[] = [];

function shiftReportJson() {
  return {
    id: "sr_1",
    bot_id: "bot-1",
    run_id: "run_1",
    run_kind: "goal_runner",
    goal_id: "goal_1",
    goal_title: "Ship the report",
    session_id: "botmsg_bot-1",
    status: "stopped",
    started_at: 1700000000,
    ended_at: 1700003600,
    turns: 4,
    input_tokens: 1000,
    output_tokens: 500,
    total_tokens: 1500,
    steps_closed: [
      { n: 1, text: "Archive the raw exports", evidence: "exports.zip" },
    ],
    steps_open: [
      { n: 2, text: "Send the digest", note: "Waiting on owner review" },
    ],
    goal_progress: { done: 1, total: 2, status: "active" },
    parks_waiting: [
      {
        id: "park_1",
        kind: "payment",
        tool: "pay_invoice",
        text: "Pay invoice 42",
        created_at: 1700001000,
        expires_at: 1700001900,
      },
    ],
    denies: [
      {
        request_id: "req_1",
        tool: "pay_invoice",
        summary: "Owner denied the charge",
        at: 1700001200,
      },
    ],
    zero_progress: true,
    outcome: "Parked on a payment",
    generated_at: 1700003600,
  };
}

function goalJson() {
  return {
    ok: true,
    goal: {
      id: "goal_1",
      title: "Ship the report",
      detail: "Quarterly summary for the owner",
      status: goalStatus,
      steps: [
        { n: 1, text: "Collect the data", done: true, evidence: "data.csv" },
        { n: 2, text: "Write the summary", done: false },
      ],
      steps_done: 1,
      steps_total: 2,
      notes: [{ text: "Owner wants charts", at: 1700000000, label: "note" }],
      created_at: 1700000000,
      updated_at: 1700000100,
    },
  };
}

function runnerJson() {
  return {
    ok: true,
    config: {
      enabled: runnerEnabled,
      daily_turn_budget: 24,
      daily_token_budget: 500000,
      quiet_start: null,
      quiet_end: null,
    },
    turns_today: 3,
    tokens_today: 12000,
    pause: null,
    last_run: null,
    budget: {
      enabled: runnerEnabled,
      day_start: 1795104000,
      turn_budget: 24,
      token_budget: 500000,
      turns_used: 3,
      tokens_used: 12000,
      turns_remaining: 21,
      tokens_remaining: 488000,
      turns_over: 0,
      tokens_over: 0,
      long_run_tokens_today: 0,
    },
  };
}

function installFetch() {
  calls = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: unknown, init?: { method?: string; body?: string }) => {
      const u = String(url);
      const method = init?.method ?? "GET";
      const body = init?.body ? JSON.parse(String(init.body)) : undefined;
      calls.push({ url: u, method, body });
      const reply = (payload: unknown) => ({
        ok: true,
        status: 200,
        json: async () => payload,
      });
      if (u.includes("/api/bots/bot-1/goal-runner")) {
        if (method === "PUT" && body && "enabled" in body) {
          runnerEnabled = body.enabled === true;
        }
        return reply(runnerJson());
      }
      if (u.includes("/api/bots/bot-1/plan-gate")) {
        if (method === "PUT") gateEnabled = body?.enabled === true;
        return reply({ ok: true, enabled: gateEnabled });
      }
      if (u.includes("/api/bots/bot-1/long-runs")) {
        if (method === "POST") {
          return reply({
            ok: true,
            run: {
              id: "lr_1",
              bot_id: "bot-1",
              session_id: "botmsg_bot-1",
              task: body?.task ?? "",
              budget_mins: body?.budget_mins ?? 90,
              status: "running",
              started_at: 1700000200,
              ended_at: null,
              report: null,
            },
          });
        }
        return reply({ ok: true, runs: [], count: 0 });
      }
      if (u.includes("/api/bots/bot-1/shift-reports")) {
        return reply({ ok: true, reports: shiftReportsFixture });
      }
      if (u.includes("/api/bots/bot-1/goal/pause")) {
        goalStatus = body?.paused === true ? "paused" : "active";
        return reply(goalJson());
      }
      if (u.includes("/api/bots/bot-1/goal/notes")) {
        return reply(goalJson());
      }
      if (u.endsWith("/api/bots/bot-1/goal")) {
        return reply(goalJson());
      }
      throw new Error(`unexpected fetch ${u} ${method}`);
    }),
  );
}

let container: HTMLDivElement;
let root: Root;

async function renderPanel() {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root.render(<BotGoalPanel botId="bot-1" />);
  });
  // The four seed reads hop through the api layer's async auth
  // plumbing; under parallel test files 25ms is not always
  // enough, so wait until the goal actually lands (max ~1s).
  for (let i = 0; i < 40; i++) {
    if ((container.textContent ?? "").includes("Ship the report")) break;
    await act(async () => {
      await new Promise((r) => setTimeout(r, 25));
    });
  }
}

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
  vi.unstubAllGlobals();
});

async function click(el: HTMLElement) {
  await act(async () => {
    el.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
  await act(async () => {
    await new Promise((r) => setTimeout(r, 25));
  });
}

function buttonByKey(key: string): HTMLButtonElement {
  const el = Array.from(container.querySelectorAll("button")).find((b) =>
    b.textContent?.includes(key),
  );
  expect(el, `button ${key}`).toBeTruthy();
  return el as HTMLButtonElement;
}

function checkboxes(): HTMLInputElement[] {
  return Array.from(container.querySelectorAll('input[type="checkbox"]'));
}

describe("BotGoalPanel", () => {
  it("renders the goal with steps and evidence, runner + gate off by default", async () => {
    goalStatus = "active";
    runnerEnabled = false;
    gateEnabled = false;
    installFetch();
    await renderPanel();
    const text = container.textContent ?? "";
    expect(text).toContain("Ship the report");
    expect(text).toContain("Collect the data");
    expect(text).toContain("data.csv");
    expect(text).toContain("Write the summary");
    expect(text).toContain("botPanel.goal.statusActive");
    const [runnerBox, gateBox] = checkboxes();
    expect(runnerBox.checked).toBe(false);
    expect(gateBox.checked).toBe(false);
  });

  it("enabling the Goal Runner PUTs {enabled: true}", async () => {
    runnerEnabled = false;
    installFetch();
    await renderPanel();
    await click(checkboxes()[0]);
    const put = calls.find(
      (c) => c.method === "PUT" && c.url.includes("/goal-runner"),
    );
    expect(put?.body).toEqual({ enabled: true });
    expect(checkboxes()[0].checked).toBe(true);
  });

  it("enabling the plan gate PUTs to the plan-gate route", async () => {
    gateEnabled = false;
    installFetch();
    await renderPanel();
    await click(checkboxes()[1]);
    const put = calls.find(
      (c) => c.method === "PUT" && c.url.includes("/plan-gate"),
    );
    expect(put?.body).toEqual({ enabled: true });
    expect(checkboxes()[1].checked).toBe(true);
  });

  it("pausing the goal POSTs {paused: true} and the chip flips", async () => {
    goalStatus = "active";
    installFetch();
    await renderPanel();
    await click(buttonByKey("botPanel.goal.pause"));
    const post = calls.find(
      (c) => c.method === "POST" && c.url.includes("/goal/pause"),
    );
    expect(post?.body).toEqual({ paused: true });
    expect(container.textContent).toContain("botPanel.goal.statusPaused");
  });

  it("renders the shift-reports empty state when the bot has none", async () => {
    shiftReportsFixture = [];
    installFetch();
    await renderPanel();
    const section = container.querySelector('[data-testid="bot-shift-reports"]');
    expect(section).toBeTruthy();
    expect(section?.textContent).toContain("botPanel.shiftReports.title");
    expect(section?.textContent).toContain("botPanel.shiftReports.none");
  });

  it("renders a shift report summary with zero-progress, park and deny flags", async () => {
    shiftReportsFixture = [shiftReportJson()];
    installFetch();
    await renderPanel();
    const section = container.querySelector('[data-testid="bot-shift-reports"]');
    const text = section?.textContent ?? "";
    expect(text).toContain("Ship the report");
    expect(text).toContain("stopped");
    expect(text).toContain("botPanel.shiftReports.tokens");
    expect(text).toContain("botPanel.shiftReports.steps");
    expect(text).toContain("botPanel.shiftReports.zeroProgress");
    expect(text).toContain("botPanel.shiftReports.waiting");
    expect(text).toContain("botPanel.shiftReports.denied");
    // Detail stays collapsed until the owner opens it.
    expect(text).not.toContain("Archive the raw exports");
    expect(
      calls.some((c) => c.url.includes("/api/bots/bot-1/shift-reports")),
    ).toBe(true);
  });

  it("expanding a shift report shows closed/open steps, parks and denies", async () => {
    shiftReportsFixture = [shiftReportJson()];
    installFetch();
    await renderPanel();
    await click(buttonByKey("botPanel.shiftReports.details"));
    const detail = container.querySelector(
      '[data-testid="bot-shift-report-detail"]',
    );
    expect(detail).toBeTruthy();
    const text = detail?.textContent ?? "";
    expect(text).toContain("botPanel.shiftReports.stepsClosed");
    expect(text).toContain("Archive the raw exports");
    expect(text).toContain("exports.zip");
    expect(text).toContain("botPanel.shiftReports.stepsOpen");
    expect(text).toContain("Send the digest");
    expect(text).toContain("Waiting on owner review");
    expect(text).toContain("botPanel.parks.kindPayment");
    expect(text).toContain("Pay invoice 42");
    expect(text).toContain("botPanel.shiftReports.deniesTitle");
    expect(text).toContain("Owner denied the charge");
    expect(text).toContain("Parked on a payment");
  });

  it("starting a work-until-done run posts the task with the chosen budget", async () => {
    installFetch();
    await renderPanel();
    const area = container.querySelector(
      '[data-testid="bot-long-runs"] textarea',
    ) as HTMLTextAreaElement;
    const setter = Object.getOwnPropertyDescriptor(
      HTMLTextAreaElement.prototype,
      "value",
    )!.set!;
    await act(async () => {
      setter.call(area, "Clean up the downloads folder");
      area.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await click(buttonByKey("botPanel.longRun.start"));
    const post = calls.find(
      (c) => c.method === "POST" && c.url.includes("/long-runs"),
    );
    expect(post?.body).toEqual({
      task: "Clean up the downloads folder",
      budget_mins: 90,
    });
  });
});
