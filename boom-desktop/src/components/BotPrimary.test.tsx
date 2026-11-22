/** @vitest-environment jsdom */
/**
 * Primary Bot panel section — UI contract tests (design §3.1).
 *
 * Contract: designation lives on the server as roster state; the
 * section reads the current holder via GET /api/bots (the
 * `is_primary` join), designates via PUT /api/bots/{id}/primary and
 * clears via DELETE on the same path. After a successful change it
 * reports the updated bot AND asks for a full roster refresh — the
 * previous holder's state changed too. Rendered without a
 * LanguageProvider, so labels assert as i18n keys.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import BotPrimary from "./BotPrimary";
import { parseBot } from "../lib/api";
import type { Bot } from "../lib/types";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let primaryId: string | null = null;
let calls: { url: string; method: string }[] = [];

function botRecord(id: string, name: string) {
  return { id, name, is_primary: primaryId === id };
}

function installFetch() {
  calls = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: unknown, init?: { method?: string }) => {
      const u = String(url);
      const method = init?.method ?? "GET";
      calls.push({ url: u, method });
      if (u.endsWith("/api/bots") && method === "GET") {
        return {
          ok: true,
          status: 200,
          json: async () => ({
            bots: [botRecord("bot-1", "Bot One"), botRecord("bot-2", "Bot Two")],
            count: 2,
          }),
        };
      }
      const m = u.match(/\/api\/bots\/([^/]+)\/primary$/);
      if (m && (method === "PUT" || method === "DELETE")) {
        primaryId = method === "PUT" ? decodeURIComponent(m[1]) : null;
        const id = decodeURIComponent(m[1]);
        return {
          ok: true,
          status: 200,
          json: async () => ({
            ok: true,
            bot: botRecord(id, id === "bot-1" ? "Bot One" : "Bot Two"),
          }),
        };
      }
      throw new Error(`unexpected fetch ${u} ${method}`);
    }),
  );
}

function makeBot(id: string, name: string, isPrimary: boolean): Bot {
  // Through parseBot, like the other panel tests — this also pins
  // the `is_primary` response join in the client parser.
  return parseBot({
    id,
    name,
    description: `${name} description`,
    system_prompt: `${name} prompt`,
    avatar_emoji: "",
    avatar_variant: "blob",
    avatar_color: null,
    allowed_tools: [],
    denied_tools: [],
    channel_bindings: [],
    skill_names: [],
    provider_id: null,
    model: null,
    created_at: "2026-11-16T00:00:00Z",
    updated_at: "2026-11-16T00:00:00Z",
    is_active: true,
    is_primary: isPrimary,
  });
}

let container: HTMLDivElement;
let root: Root;
let updated: Bot[];
let rosterRefreshes: number;

async function renderSection(bot: Bot) {
  updated = [];
  rosterRefreshes = 0;
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root.render(
      <BotPrimary
        bot={bot}
        onBotUpdated={(b) => updated.push(b)}
        onRosterRefresh={() => {
          rosterRefreshes += 1;
        }}
      />,
    );
  });
  // The section's holder lookup (GET /api/bots) sits behind
  // `getApiToken()`'s cold dynamic import of the Tauri bridge, which
  // resolves on real timer/module hops — a fixed count of empty acts
  // flushes only queued microtasks and can return before the lookup
  // is even issued (the first test in the file pays the cold import;
  // later tests ride the cached token promise). Flush on a real
  // timer until the lookup fetch has actually been issued, then a
  // few more beats for its response to land as state.
  for (let i = 0; i < 100; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });
    if (calls.some((c) => c.method === "GET" && c.url.endsWith("/api/bots"))) {
      break;
    }
  }
  await act(async () => {});
  await act(async () => {});
}

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
  vi.unstubAllGlobals();
});

describe("BotPrimary", () => {
  it("shows who holds the role and designates this bot on click", async () => {
    primaryId = "bot-2";
    installFetch();
    await renderSection(makeBot("bot-1", "Bot One", false));
    expect(container.textContent).toContain("botPanel.primary.statusOther");
    const button = Array.from(container.querySelectorAll("button")).find(
      (b) => b.textContent === "botPanel.primary.set",
    );
    expect(button).toBeTruthy();
    await act(async () => {
      button!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    await act(async () => {});
    expect(
      calls.some(
        (c) => c.method === "PUT" && c.url.includes("/api/bots/bot-1/primary"),
      ),
    ).toBe(true);
    expect(updated).toHaveLength(1);
    expect(updated[0].is_primary).toBe(true);
    // The previous holder changed state too — full roster refetch.
    expect(rosterRefreshes).toBe(1);
  });

  it("clears the designation when this bot holds it", async () => {
    primaryId = "bot-1";
    installFetch();
    await renderSection(makeBot("bot-1", "Bot One", true));
    expect(container.textContent).toContain("botPanel.primary.statusIsPrimary");
    const button = Array.from(container.querySelectorAll("button")).find(
      (b) => b.textContent === "botPanel.primary.unset",
    );
    expect(button).toBeTruthy();
    await act(async () => {
      button!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    await act(async () => {});
    expect(
      calls.some(
        (c) => c.method === "DELETE" && c.url.includes("/api/bots/bot-1/primary"),
      ),
    ).toBe(true);
    expect(updated).toHaveLength(1);
    expect(updated[0].is_primary).toBe(false);
    expect(rosterRefreshes).toBe(1);
  });

  it("reports the none-state when nobody is primary", async () => {
    primaryId = null;
    installFetch();
    await renderSection(makeBot("bot-1", "Bot One", false));
    expect(container.textContent).toContain("botPanel.primary.statusNone");
  });
});
