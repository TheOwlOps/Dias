/** @vitest-environment jsdom */
/**
 * Super Agent panel section — UI contract tests.
 *
 * Contract: the section is the ONE master switch for the bot's
 * autonomy package. The checkbox mirrors `bot.super_agent`; flipping
 * it calls PUT /api/bots/{id}/super-agent with `{enabled}` and the
 * section reports the server's updated bot via `onBotUpdated`. The
 * per-layer status lines derive from the bot prop until a toggle
 * returns the server's package view (which is also the only source
 * of the external-agent count). A failed toggle shows the error
 * line and leaves the checkbox on its previous state. Rendered
 * without a LanguageProvider, so labels assert as i18n keys.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import BotSuperAgent from "./BotSuperAgent";
import { parseBot } from "../lib/api";
import type { Bot } from "../lib/types";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let superAgentEnabled = true;
let failToggle = false;
let calls: { url: string; method: string; body?: unknown }[] = [];

function botRecord(id: string, name: string) {
  return {
    id,
    name,
    super_agent: superAgentEnabled,
    initiative_enabled: superAgentEnabled,
  };
}

function installFetch() {
  calls = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: unknown, init?: { method?: string; body?: string }) => {
      const u = String(url);
      const method = init?.method ?? "GET";
      calls.push({
        url: u,
        method,
        body: init?.body ? JSON.parse(init.body) : undefined,
      });
      const m = u.match(/\/api\/bots\/([^/]+)\/super-agent$/);
      if (m && method === "PUT") {
        if (failToggle) {
          return {
            ok: false,
            status: 500,
            json: async () => ({ error: "dias" }),
          };
        }
        const body = init?.body ? JSON.parse(init.body) : {};
        superAgentEnabled = body.enabled === true;
        const id = decodeURIComponent(m[1]);
        return {
          ok: true,
          status: 200,
          json: async () => ({
            ok: true,
            bot: botRecord(id, "Bot One"),
            super_agent: {
              enabled: superAgentEnabled,
              goal_runner_enabled: superAgentEnabled,
              initiative_enabled: superAgentEnabled,
              external_agent_ids: superAgentEnabled ? ["agent-a", "agent-b"] : [],
            },
          }),
        };
      }
      throw new Error(`unexpected fetch ${u} ${method}`);
    }),
  );
}

function makeBot(superAgent: boolean, initiative: boolean): Bot {
  // Through parseBot, like the other panel tests — this also pins
  // the `super_agent` response field in the client parser.
  return parseBot({
    id: "bot-1",
    name: "Bot One",
    description: "Bot One description",
    system_prompt: "Bot One prompt",
    avatar_emoji: "",
    avatar_variant: "blob",
    avatar_color: null,
    allowed_tools: [],
    denied_tools: [],
    channel_bindings: [],
    skill_names: [],
    provider_id: null,
    model: null,
    is_active: true,
    super_agent: superAgent,
    initiative_enabled: initiative,
  });
}

let container: HTMLDivElement;
let root: Root;
let updated: Bot[];

async function renderSection(bot: Bot) {
  updated = [];
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root.render(
      <BotSuperAgent bot={bot} onBotUpdated={(b) => updated.push(b)} />,
    );
  });
}

function checkbox(): HTMLInputElement {
  const el = container.querySelector<HTMLInputElement>(
    '[data-testid="bot-super-agent"] input[type="checkbox"]',
  );
  expect(el).toBeTruthy();
  return el!;
}

async function clickCheckbox() {
  await act(async () => {
    checkbox().dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
  // The API client resolves its auth token through a dynamic
  // Tauri import before fetching, which takes real event-loop
  // turns (not just microtasks) — poll until the request lands,
  // then flush a few more turns for the response to settle.
  for (let i = 0; i < 100 && !calls.some((c) => c.url.includes("/super-agent")); i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 5));
    });
  }
  for (let i = 0; i < 5; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 5));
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

describe("BotSuperAgent", () => {
  it("renders checked with layer status derived from the bot prop", async () => {
    superAgentEnabled = true;
    failToggle = false;
    installFetch();
    await renderSection(makeBot(true, true));
    expect(checkbox().checked).toBe(true);
    expect(container.textContent).toContain("botPanel.superAgent.title");
    expect(container.textContent).toContain(
      "botPanel.superAgent.goalRunner: botPanel.superAgent.on",
    );
    expect(container.textContent).toContain(
      "botPanel.superAgent.initiative: botPanel.superAgent.on",
    );
    // The external-agent count only exists in the toggle response
    // view — no agents line before any toggle.
    expect(container.textContent).not.toContain("botPanel.superAgent.agents");
  });

  it("turning it off calls the route and reports the updated bot + view", async () => {
    superAgentEnabled = true;
    failToggle = false;
    installFetch();
    const bot = makeBot(true, true);
    await renderSection(bot);
    await clickCheckbox();
    const call = calls.find((c) => c.url.includes("/super-agent"));
    expect(call?.method).toBe("PUT");
    expect(call?.url).toContain("/api/bots/bot-1/super-agent");
    expect(call?.body).toEqual({ enabled: false });
    expect(updated).toHaveLength(1);
    expect(updated[0].super_agent).toBe(false);
    // Status lines now come from the returned view: package off,
    // and the agents line appears (count 0 in the mock view).
    expect(container.textContent).toContain(
      "botPanel.superAgent.goalRunner: botPanel.superAgent.off",
    );
    expect(container.textContent).toContain("botPanel.superAgent.agents");
  });

  it("shows the error and keeps the checkbox state when the API fails", async () => {
    superAgentEnabled = true;
    failToggle = true;
    installFetch();
    await renderSection(makeBot(true, true));
    await clickCheckbox();
    expect(container.textContent).toContain("botPanel.superAgent.error");
    expect(updated).toHaveLength(0);
    // The bot prop never changed, so the checkbox stays checked.
    expect(checkbox().checked).toBe(true);
  });
});
