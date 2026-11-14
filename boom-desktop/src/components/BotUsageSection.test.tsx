/** @vitest-environment jsdom */
/**
 * Usage section (Q1) — UI contract tests.
 *
 * Contract: the section reads GET /api/usage/bot?bot_id=..&window=..
 * (the same ledger aggregation the bot's my_usage tool reads) and
 * renders window totals, the cache-read share, the labeled cost
 * ESTIMATE, and the per-model breakdown. Switching the window
 * re-fetches with the new window. An unpriced model shows the
 * "no price" label, never a fabricated $0. Rendered without a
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
});
