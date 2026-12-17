/** @vitest-environment jsdom */
/**
 * Proactive Messages panel switches — UI contract tests.
 *
 * Contract: the global config comes from GET /api/settings/proactive
 * (`{config:{enabled, daily_cap}}`, default off, cap 5); this bot's
 * override rides the bot record (`proactive_enabled`, null = follow
 * the effective default) via a single-field PUT /api/bots/{id}. The
 * effective state mirrors the server gate: override wins, else a
 * Super Agent bot is on, else the global default. Rendered without
 * a LanguageProvider, so labels assert as i18n keys.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import { BotProactive } from "./BotProactive";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let globalEnabled = false;
let globalCap = 5;
let botOverride: boolean | null = null;
let putCalls: { url: string; body: unknown }[] = [];

function botJson() {
  return {
    ok: true,
    bot: {
      id: "bot-1",
      name: "Bot One",
      proactive_enabled: botOverride,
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
      if (u.includes("/api/settings/proactive")) {
        if (init?.method === "PUT") {
          putCalls.push({ url: u, body });
          globalEnabled = body?.enabled === true;
          globalCap =
            typeof body?.daily_cap === "number"
              ? Math.min(50, Math.max(1, body.daily_cap))
              : globalCap;
        }
        return {
          ok: true,
          status: 200,
          json: async () => ({
            ok: true,
            config: { enabled: globalEnabled, daily_cap: globalCap },
          }),
        };
      }
      if (u.includes("/api/bots/bot-1") && init?.method === "PUT") {
        putCalls.push({ url: u, body });
        botOverride =
          body && "proactive_enabled" in body ? body.proactive_enabled : botOverride;
        return { ok: true, status: 200, json: async () => botJson() };
      }
      throw new Error(`unexpected fetch ${u} ${init?.method ?? "GET"}`);
    }),
  );
}

let container: HTMLDivElement;
let root: Root;

async function renderSection(
  initialOverride: boolean | null = null,
  superAgent = false,
) {
  botOverride = initialOverride;
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root.render(
      <BotProactive
        botId="bot-1"
        initialOverride={initialOverride}
        superAgent={superAgent}
      />,
    );
  });
  // The settings fetch resolves through the api layer's macrotask
  // queue; flush a real timer tick so the seeded global + cap have
  // landed before asserting (microtask-only flushes race it under
  // load — same pattern as click() below).
  await act(async () => {
    await new Promise((r) => setTimeout(r, 25));
  });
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

function capInput(): HTMLInputElement {
  return container.querySelector('input[type="number"]') as HTMLInputElement;
}

async function flush() {
  // The api layer hops through the macrotask queue (auth headers +
  // fetch timeout plumbing), so flush a real timer tick inside act
  // (same pattern as BotInitiative.test.tsx).
  await act(async () => {
    await new Promise((r) => setTimeout(r, 25));
  });
}

async function click(el: HTMLElement) {
  await act(async () => {
    el.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
  await flush();
}

describe("BotProactive", () => {
  it("shows both switches off and the seeded cap when the global default is off and no override", async () => {
    globalEnabled = false;
    globalCap = 5;
    installFetch();
    await renderSection(null);
    const text = container.textContent ?? "";
    expect(text).toContain("botPanel.proactive.title");
    expect(text).toContain("botPanel.proactive.thisBot");
    expect(text).toContain("botPanel.proactive.allBots");
    expect(text).toContain("botPanel.proactive.dailyCap");
    const [botBox, globalBox] = checkboxes();
    expect(botBox.checked).toBe(false);
    expect(globalBox.checked).toBe(false);
    expect(capInput().value).toBe("5");
    expect(text).not.toContain("botPanel.proactive.overrideNote");
    expect(text).not.toContain("botPanel.proactive.superNote");
  });

  it("toggling this bot writes the per-bot override and shows the reset affordance", async () => {
    globalEnabled = false;
    globalCap = 5;
    installFetch();
    await renderSection(null);
    await click(checkboxes()[0]);
    expect(putCalls).toHaveLength(1);
    expect(putCalls[0].body).toEqual({ proactive_enabled: true });
    expect(checkboxes()[0].checked).toBe(true);
    expect(container.textContent).toContain("botPanel.proactive.overrideNote");
    // Reset clears the override back to following the default.
    const reset = Array.from(container.querySelectorAll("button")).find((b) =>
      b.textContent?.includes("botPanel.proactive.resetDefault"),
    );
    expect(reset).toBeTruthy();
    await click(reset as HTMLButtonElement);
    expect(putCalls[putCalls.length - 1].body).toEqual({
      proactive_enabled: null,
    });
    expect(container.textContent).not.toContain(
      "botPanel.proactive.overrideNote",
    );
  });

  it("toggling the global switch writes the full settings config, keeping the cap", async () => {
    globalEnabled = false;
    globalCap = 7;
    installFetch();
    await renderSection(null);
    await click(checkboxes()[1]);
    expect(putCalls).toHaveLength(1);
    expect(putCalls[0].url).toContain("/api/settings/proactive");
    expect(putCalls[0].body).toEqual({ enabled: true, daily_cap: 7 });
    // No per-bot override was written: this bot now follows (on).
    expect(checkboxes()[0].checked).toBe(true);
    expect(container.textContent).not.toContain(
      "botPanel.proactive.overrideNote",
    );
  });

  it("saving the cap writes the settings config with the global flag unchanged", async () => {
    globalEnabled = true;
    globalCap = 5;
    installFetch();
    await renderSection(null);
    const input = capInput();
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(
        HTMLInputElement.prototype,
        "value",
      )?.set;
      setter?.call(input, "12");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    const save = Array.from(container.querySelectorAll("button")).find((b) =>
      b.textContent?.includes("botPanel.proactive.saveCap"),
    );
    expect(save).toBeTruthy();
    await click(save as HTMLButtonElement);
    expect(putCalls).toHaveLength(1);
    expect(putCalls[0].url).toContain("/api/settings/proactive");
    expect(putCalls[0].body).toEqual({ enabled: true, daily_cap: 12 });
    expect(capInput().value).toBe("12");
  });

  it("a Super Agent bot shows effective-on with the Super note and no override", async () => {
    globalEnabled = false;
    globalCap = 5;
    installFetch();
    await renderSection(null, true);
    const [botBox, globalBox] = checkboxes();
    expect(botBox.checked).toBe(true);
    expect(globalBox.checked).toBe(false);
    expect(container.textContent).toContain("botPanel.proactive.superNote");
    expect(container.textContent).not.toContain(
      "botPanel.proactive.overrideNote",
    );
  });

  it("an explicit override wins over the Super Agent default", async () => {
    globalEnabled = true;
    globalCap = 5;
    installFetch();
    await renderSection(false, true);
    const [botBox] = checkboxes();
    expect(botBox.checked).toBe(false);
    expect(container.textContent).toContain("botPanel.proactive.overrideNote");
    expect(container.textContent).not.toContain("botPanel.proactive.superNote");
  });
});
