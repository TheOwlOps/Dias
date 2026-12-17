/** @vitest-environment jsdom */
/**
 * Usage section (Q1) — UI contract tests.
 *
 * Contract: the section reads GET /api/usage/bot?bot_id=..&window=..
 * (the same ledger aggregation the bot's my_usage tool reads) and
 * renders window totals, the cache-read share, the labeled cost
 * ESTIMATE, and the per-model breakdown. Switching the window
 * re-fetches with the new window. An unpriced model shows the
 * "no price" label, never a fabricated $0. The remaining-budget
 * block reads the goal-runner route's `budget` block on the same
 * refresh: enabled shows remaining turns/tokens with used-share
 * bars, an over-cap day shows 0 plus the overage line, disabled
 * shows only the quiet no-cap line, and the long-run line appears
 * only when long runs spent tokens today. Rendered without a
 * LanguageProvider, so labels assert as i18n keys.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import { BotUsageSection } from "./BotUsageSection";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let calls: string[] = [];
let empty = false;
let unpriced = false;
/** Budget block served by the goal-runner route; null = the route
 *  errors (budget block must stay hidden, usage unaffected). */
let budgetFixture: Record<string, unknown> | null = null;

function runnerJson() {
  return {
    ok: true,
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
    budget: budgetFixture,
  };
}

function budget(overrides: Record<string, unknown> = {}) {
  return {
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
    ...overrides,
  };
}

function usageJson(window: string) {
  const base = {
    bot_id: "bot-1",
    bot_name: "Tester",
    window,
    since: 1699000000,
    cache_write_tokens: 0,
    cost_is_estimate: true,
    pricing_as_of: 1699999999,
  };
  if (empty) {
    return {
      ...base,
      input_tokens: 0,
      output_tokens: 0,
      cache_read_tokens: 0,
      turns: 0,
      cache_read_share: 0,
      total_cost_usd: null,
      by_model: [],
    };
  }
  const claude = {
    provider: "anthropic",
    model: "claude-test-1",
    input_tokens: 200,
    output_tokens: 100,
    cache_read_tokens: 400,
    cache_write_tokens: 0,
    turns: 2,
    cache_read_share: 0.6667,
    cost_usd: unpriced ? null : 0.0273,
  };
  const gemini = {
    provider: "antigravity",
    model: "gemini-test-1",
    input_tokens: 1000,
    output_tokens: 200,
    cache_read_tokens: 250,
    cache_write_tokens: 0,
    turns: 1,
    cache_read_share: 0.25,
    cost_usd: 0.0014,
  };
  if (window === "30d") {
    return {
      ...base,
      input_tokens: 1977,
      output_tokens: 1077,
      cache_read_tokens: 650,
      turns: 4,
      cache_read_share: 0.40625,
      total_cost_usd: unpriced ? null : 0.0287,
      by_model: [gemini, claude],
    };
  }
  return {
    ...base,
    input_tokens: 1200,
    output_tokens: 300,
    cache_read_tokens: 650,
    turns: 3,
    cache_read_share: 0.40625,
    total_cost_usd: unpriced ? null : 0.0287,
    by_model: [gemini, claude],
  };
}

function installFetch() {
  calls = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: unknown) => {
      const u = String(url);
      calls.push(u);
      const reply = (payload: unknown) => ({
        ok: true,
        status: 200,
        json: async () => payload,
      });
      if (u.includes("/api/usage/bot")) {
        const window = new URL(u).searchParams.get("window") ?? "7d";
        return reply(usageJson(window));
      }
      if (u.includes("/api/bots/bot-1/goal-runner") && budgetFixture) {
        return reply(runnerJson());
      }
      throw new Error(`unexpected fetch ${u}`);
    }),
  );
}

let container: HTMLDivElement;
let root: Root;

async function waitForText(needle: string) {
  for (let i = 0; i < 40; i++) {
    if ((container.textContent ?? "").includes(needle)) return;
    await act(async () => {
      await new Promise((r) => setTimeout(r, 25));
    });
  }
  throw new Error(`timed out waiting for ${needle}; got: ${container.textContent}`);
}

async function renderSection() {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root.render(<BotUsageSection botId="bot-1" />);
  });
}

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
  vi.unstubAllGlobals();
  empty = false;
  unpriced = false;
  budgetFixture = null;
});

describe("BotUsageSection", () => {
  it("renders totals, cache share, estimate and per-model rows; window switch refetches", async () => {
    installFetch();
    await renderSection();
    await waitForText("gemini-test-1");

    const text = container.textContent ?? "";
    expect(text).toContain("botPanel.usage.title");
    expect(text).toContain("1,200"); // total input, 7d window
    expect(text).toContain("40.6%"); // overall cache-read share
    expect(text).toContain("$0.0287"); // labeled estimate total
    expect(text).toContain("botPanel.usage.estimateNote");
    expect(text).toContain("claude-test-1");
    expect(text).toContain("66.7%"); // anthropic row cache share
    expect(calls.some((u) => u.includes("window=7d"))).toBe(true);

    // Switch to the 30d window: a new fetch with window=30d and the
    // wider totals land.
    const btn = [...container.querySelectorAll("button")].find(
      (b) => b.textContent === "botPanel.usage.window30d",
    );
    expect(btn).toBeTruthy();
    await act(async () => {
      btn!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    await waitForText("1,977");
    expect(calls.some((u) => u.includes("window=30d"))).toBe(true);
  });

  it("shows the quiet empty state when the bot has no usage in the window", async () => {
    empty = true;
    installFetch();
    await renderSection();
    await waitForText("botPanel.usage.empty");
    expect(container.textContent ?? "").not.toContain("gemini-test-1");
  });

  it("labels an unpriced model as no-price and never invents a $0 total", async () => {
    unpriced = true;
    installFetch();
    await renderSection();
    await waitForText("gemini-test-1");
    const text = container.textContent ?? "";
    expect(text).toContain("botPanel.usage.priceUnknown");
    expect(text).not.toContain("$0.0000");
    expect(text).not.toContain("$0.0287");
  });

  it("shows today's remaining turns and tokens with used-share bars", async () => {
    budgetFixture = budget();
    installFetch();
    await renderSection();
    await waitForText("botPanel.usage.budgetTitle");

    const text = container.textContent ?? "";
    expect(text).toContain("21"); // turns remaining of 24
    expect(text).toContain("376,544"); // tokens remaining of 500,000
    expect(text).toContain("botPanel.usage.budgetOf");
    expect(text).toContain("botPanel.usage.budgetLongRunNote");
    // No long-run spend today → no long-run line.
    expect(text).not.toContain("botPanel.usage.budgetLongRunToday");

    const fills = container.querySelectorAll(
      ".botpanel-usage-budget .botpanel-usage-bar-fill",
    );
    expect(fills.length).toBe(2);
    // 3/24 turns used, 123456/500000 tokens used.
    expect((fills[0] as HTMLElement).style.transform).toBe("scaleX(0.125)");
    expect((fills[1] as HTMLElement).style.transform).toBe("scaleX(0.246912)");
  });

  it("shows 0 tokens remaining plus the overage line when a long run pushed past the cap", async () => {
    budgetFixture = budget({
      tokens_used: 542000,
      tokens_remaining: 0,
      tokens_over: 42000,
      long_run_tokens_today: 42000,
    });
    installFetch();
    await renderSection();
    await waitForText("botPanel.usage.budgetOverTokens");

    const text = container.textContent ?? "";
    expect(text).not.toContain("botPanel.usage.budgetOverTurns");
    const values = container.querySelectorAll(".botpanel-usage-budget-value");
    expect(values[1].textContent ?? "").toContain("0");
    // The token bar clamps to full instead of overflowing.
    const fills = container.querySelectorAll(
      ".botpanel-usage-budget .botpanel-usage-bar-fill",
    );
    expect((fills[1] as HTMLElement).style.transform).toBe("scaleX(1)");
  });

  it("shows the quiet no-cap line and no remaining figures when auto-run is off", async () => {
    budgetFixture = budget({ enabled: false });
    installFetch();
    await renderSection();
    await waitForText("botPanel.usage.budgetDisabled");

    const text = container.textContent ?? "";
    expect(text).not.toContain("botPanel.usage.budgetTitle");
    expect(text).not.toContain("376,544");
    expect(container.querySelector(".botpanel-usage-budget")).toBeNull();
  });

  it("shows the long-run line only when long runs spent tokens today", async () => {
    budgetFixture = budget({ long_run_tokens_today: 5000 });
    installFetch();
    await renderSection();
    await waitForText("botPanel.usage.budgetLongRunToday");
    expect(container.textContent ?? "").toContain(
      "botPanel.usage.budgetLongRunToday",
    );
  });
});
