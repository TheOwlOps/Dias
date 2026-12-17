/** @vitest-environment jsdom */
/**
 * Initiative-lite panel switches — UI contract tests.
 *
 * Contract: the global default comes from GET /api/settings/initiative
 * (`{config:{enabled}}`, default off); this bot's override rides the
 * bot record (`initiative_enabled`, null = follow the default) via a
 * single-field PUT /api/bots/{id}. Rendered without a
 * LanguageProvider, so labels assert as i18n keys.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import { BotInitiative } from "./BotInitiative";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let globalEnabled = false;
let botOverride: boolean | null = null;
let putCalls: { url: string; body: unknown }[] = [];

function botJson() {
  return {
    ok: true,
    bot: {
      id: "bot-1",
      name: "Bot One",
      initiative_enabled: botOverride,
    },
  };
}

function installFetch() {
  putCalls = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: unknown, init?: { method?: string; body?: string }) => {
      const u = String(url);
      const body = init?.body ? JSON.parse(String(init.body)) : undefined;
      if (u.includes("/api/settings/initiative")) {
        if (init?.method === "PUT") {
          putCalls.push({ url: u, body });
          globalEnabled = body?.enabled === true;
        }
        return {
          ok: true,
          status: 200,
          json: async () => ({ ok: true, config: { enabled: globalEnabled } }),
        };
      }
      if (u.includes("/api/bots/bot-1") && init?.method === "PUT") {
        putCalls.push({ url: u, body });
        botOverride =
          body && "initiative_enabled" in body ? body.initiative_enabled : botOverride;
        return { ok: true, status: 200, json: async () => botJson() };
      }
      throw new Error(`unexpected fetch ${u} ${init?.method ?? "GET"}`);
    }),
  );
}

let container: HTMLDivElement;
let root: Root;

async function renderSection(initialOverride: boolean | null = null) {
  botOverride = initialOverride;
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root.render(<BotInitiative botId="bot-1" initialOverride={initialOverride} />);
  });
  await act(async () => {});
}

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
  vi.unstubAllGlobals();
});

function checkboxes(): HTMLInputElement[] {
  return Array.from(container.querySelectorAll('input[type="checkbox"]'));
}

async function click(el: HTMLElement) {
  await act(async () => {
    el.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
  // The api layer hops through the macrotask queue (auth headers +
  // fetch timeout plumbing), so flush a real timer tick inside act —
  // microtask-only flushes race the PUT (same pattern as
  // McpSection.test.tsx / InitiativeCard.test.tsx).
  await act(async () => {
    await new Promise((r) => setTimeout(r, 25));
  });
}

describe("BotInitiative", () => {
  it("shows both switches off when the global default is off and no override", async () => {
    globalEnabled = false;
    installFetch();
    await renderSection(null);
    const text = container.textContent ?? "";
    expect(text).toContain("botPanel.initiative.title");
    expect(text).toContain("botPanel.initiative.thisBot");
    expect(text).toContain("botPanel.initiative.allBots");
    const [botBox, globalBox] = checkboxes();
    expect(botBox.checked).toBe(false);
    expect(globalBox.checked).toBe(false);
    expect(text).not.toContain("botPanel.initiative.overrideNote");
  });

  it("toggling this bot writes the per-bot override and shows the reset affordance", async () => {
    globalEnabled = false;
    installFetch();
    await renderSection(null);
    await click(checkboxes()[0]);
    expect(putCalls).toHaveLength(1);
    expect(putCalls[0].body).toEqual({ initiative_enabled: true });
    expect(checkboxes()[0].checked).toBe(true);
    expect(container.textContent).toContain("botPanel.initiative.overrideNote");
    // Reset clears the override back to following the default.
    const reset = Array.from(container.querySelectorAll("button")).find((b) =>
      b.textContent?.includes("botPanel.initiative.resetDefault"),
    );
    expect(reset).toBeTruthy();
    await click(reset as HTMLButtonElement);
    expect(putCalls[putCalls.length - 1].body).toEqual({
      initiative_enabled: null,
    });
    expect(container.textContent).not.toContain(
      "botPanel.initiative.overrideNote",
    );
  });

  it("toggling the global switch writes the settings default, not the bot", async () => {
    globalEnabled = false;
    installFetch();
    await renderSection(null);
    await click(checkboxes()[1]);
    expect(putCalls).toHaveLength(1);
    expect(putCalls[0].url).toContain("/api/settings/initiative");
    expect(putCalls[0].body).toEqual({ enabled: true });
    // No per-bot override was written: this bot now follows (on).
    expect(checkboxes()[0].checked).toBe(true);
    expect(container.textContent).not.toContain(
      "botPanel.initiative.overrideNote",
    );
  });
});
