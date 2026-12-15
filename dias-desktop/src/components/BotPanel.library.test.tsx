/** @vitest-environment jsdom */
/**
 * Wave 3 — BotLibrary results store + BotPanel drawer/resize shell.
 *
 * Rendered without a LanguageProvider, so labels are i18n keys.
 * Fetches are contract fixtures for the three existing endpoints:
 *   GET    /api/pages                      → {pages: [{title, slug, created_at, bytes}]}
 *   GET    /api/knowledge                  → {documents: [{id, title, source, chunks, added_at}]}
 *   GET    /api/bots/{id}/memory           → {facts: [{id, text, created_at}]}
 *   DELETE /api/pages/{slug} · /api/knowledge/{id} · /api/bots/{id}/memory/{fact_id}
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { getApiToken, parseBot } from "../lib/api";
import type { Bot } from "../lib/types";
import BotPanel, { BotLibrary } from "./BotPanel";

vi.mock("./BotAvatar", () => ({ BotAvatar: () => null }));
vi.mock("./ShareTemplateDialog", () => ({ default: () => null }));
vi.mock("./AllowedSendersEditor", () => ({ AllowedSendersEditor: () => null }));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

const nowSecs = () => Math.floor(Date.now() / 1000);

const BOT: Bot = parseBot({
  id: "bot-lib",
  name: "Lib",
  description: "",
  system_prompt: "",
  avatar_emoji: "",
  avatar_variant: "blob",
  avatar_color: null,
  allowed_tools: ["web_search"],
  denied_tools: [],
  channel_bindings: [],
  skill_names: ["deep-research"],
  provider_id: null,
  model: null,
  created_at: "2026-10-27T00:00:00Z",
  updated_at: "2026-10-27T00:00:00Z",
  is_active: true,
});

interface Fixtures {
  pages: Array<{ title: string; slug: string; created_at: number; bytes: number }>;
  docs: Array<{ id: number; title: string; source: string; chunks: number; added_at: number }>;
  facts: Array<{ id: string; text: string; created_at: number }>;
}

let fx: Fixtures;
let deletes: string[];

function mixedFixtures(): Fixtures {
  const now = nowSecs();
  return {
    pages: [
      { title: "Weekly report", slug: "weekly-report", created_at: now - 60, bytes: 1200 },
      { title: "Old chart", slug: "old-chart", created_at: now - 30 * 86400, bytes: 800 },
    ],
    docs: [
      { id: 5, title: "Style guide", source: "/docs/style.md", chunks: 4, added_at: now - 3 * 86400 },
    ],
    facts: [{ id: "f1", text: "Prefers dark roast", created_at: now - 120 }],
  };
}

function installFetch() {
  deletes = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: unknown, opts?: { method?: string }) => {
      const u = String(url);
      const method = opts?.method ?? "GET";
      if (method === "DELETE") {
        deletes.push(u);
        if (u.includes("/api/pages/")) {
          const slug = decodeURIComponent(u.split("/api/pages/")[1]);
          fx.pages = fx.pages.filter((p) => p.slug !== slug);
        }
        return { ok: true, json: async () => ({ ok: true }) };
      }
      if (u.includes("/api/pages")) return { ok: true, json: async () => ({ pages: fx.pages, count: fx.pages.length }) };
      if (u.includes("/api/knowledge")) return { ok: true, json: async () => ({ documents: fx.docs, count: fx.docs.length }) };
      if (u.includes("/memory")) return { ok: true, json: async () => ({ bot_id: BOT.id, facts: fx.facts, count: fx.facts.length }) };
      if (u.includes("/api/providers")) return { ok: true, json: async () => ({ providers: [] }) };
      if (u.includes("/crons")) return { ok: true, json: async () => ({ crons: [] }) };
      if (u.includes("/admission/decisions")) return { ok: true, json: async () => ({ decisions: [] }) };
      return { ok: true, json: async () => ({}) };
    }),
  );
}

let container: HTMLDivElement;
let root: Root;

async function render(node: React.ReactNode) {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root.render(node);
  });
}

async function click(el: HTMLElement) {
  await act(async () => {
    el.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
}

function mockMatchMedia(matches: boolean) {
  window.matchMedia = ((q: string) => ({
    matches,
    media: q,
    addEventListener: () => {},
    removeEventListener: () => {},
    addListener: () => {},
    removeListener: () => {},
    onchange: null,
    dispatchEvent: () => false,
  })) as typeof window.matchMedia;
}

beforeEach(async () => {
  fx = mixedFixtures();
  installFetch();
  localStorage.clear();
  await getApiToken();
});

afterEach(async () => {
  if (root) await act(async () => root.unmount());
  container?.remove();
  vi.unstubAllGlobals();
});

describe("BotLibrary results store", () => {
  it("PL-01: mixed kinds render sorted, grouped Today / This week / Older with kind chips", async () => {
    await render(<BotLibrary bot={BOT} />);
    const groups = [...container.querySelectorAll(".botpanel-lib-group-title")].map(
      (e) => e.textContent,
    );
    expect(groups).toEqual([
      "botPanel.library.groupToday",
      "botPanel.library.groupWeek",
      "botPanel.library.groupOlder",
    ]);
    const items = [...container.querySelectorAll(".botpanel-lib-item")];
    expect(items).toHaveLength(4);
    // Newest first inside Today: the page (60s ago) precedes the fact (120s ago).
    const todayItems = items.slice(0, 2).map((e) => e.textContent ?? "");
    expect(todayItems[0]).toContain("Weekly report");
    expect(todayItems[0]).toContain("botPanel.library.kindPage");
    expect(todayItems[1]).toContain("Prefers dark roast");
    expect(todayItems[1]).toContain("botPanel.library.kindMemory");
    expect(items[2].textContent).toContain("botPanel.library.kindKnowledge");
    expect(items[3].textContent).toContain("Old chart");
  });

  it("PL-02: clicking a page result opens the PageViewer for its slug", async () => {
    await render(<BotLibrary bot={BOT} />);
    const main = container.querySelector(".botpanel-lib-item.is-page .botpanel-lib-main");
    await click(main as HTMLElement);
    const viewer = document.querySelector('[data-testid="page-viewer"]');
    expect(viewer).not.toBeNull();
    const iframe = document.querySelector('[data-testid="page-viewer"] iframe');
    expect(iframe?.getAttribute("src") ?? "").toContain("/api/pages/weekly-report");
  });

  it("PL-03: page delete is a two-step confirm that DELETEs and refetches", async () => {
    await render(<BotLibrary bot={BOT} />);
    const del = container.querySelector(
      '.botpanel-lib-item.is-page .botpanel-lib-delete',
    ) as HTMLButtonElement;
    await click(del);
    // First click only arms the confirm — nothing deleted yet.
    expect(deletes).toHaveLength(0);
    const confirm = container.querySelector(
      ".botpanel-lib-delete.is-confirm",
    ) as HTMLButtonElement;
    expect(confirm.textContent).toContain("botPanel.library.confirmDelete");
    await click(confirm);
    expect(deletes.some((u) => u.includes("/api/pages/weekly-report"))).toBe(true);
    expect(container.textContent).not.toContain("Weekly report");
    expect(container.textContent).toContain("Old chart");
  });

  it("PL-04: empty store shows the plain zero-state line; capabilities stay below", async () => {
    fx = { pages: [], docs: [], facts: [] };
    await render(<BotLibrary bot={BOT} />);
    expect(container.textContent).toContain("botPanel.library.empty");
    expect(container.textContent).toContain("botPanel.library.capabilities");
    expect(container.textContent).toContain("deep-research");
    // All-tools semantics: the bot's stored allowed_tools list
    // (["web_search"] on this fixture) no longer renders as its
    // tool set — every bot has every tool, stated by the note.
    expect(container.textContent).toContain("bot.allToolsAllowed");
    expect(container.textContent).not.toContain("bot.deniedTools");
  });

  it("PL-05: a bot with owner-denied tools lists only the denials under the all-tools note", async () => {
    fx = { pages: [], docs: [], facts: [] };
    const deniedBot = parseBot({
      id: "bot-lib-denied",
      name: "LibDenied",
      description: "",
      system_prompt: "",
      avatar_emoji: "",
      avatar_variant: "blob",
      avatar_color: null,
      allowed_tools: ["web_search"],
      denied_tools: ["shell_run"],
      channel_bindings: [],
      skill_names: [],
      provider_id: null,
      model: null,
      created_at: "2026-10-27T00:00:00Z",
      updated_at: "2026-10-27T00:00:00Z",
      is_active: true,
    });
    await render(<BotLibrary bot={deniedBot} />);
    expect(container.textContent).toContain("bot.allToolsAllowed");
    expect(container.textContent).toContain("bot.deniedTools");
    expect(container.textContent).toContain("shell_run");
    expect(container.textContent).not.toContain("web_search");
  });
});

describe("BotPanel shell — drawer + resize (Wave 3)", () => {
  it("PD-01: below 1024px the panel renders as a drawer with a backdrop and no resize handle", async () => {
    mockMatchMedia(true);
    const onClose = vi.fn();
    await render(<BotPanel bot={BOT} onClose={onClose} onBotUpdated={() => {}} />);
    const aside = container.querySelector(".botpanel");
    expect(aside?.classList.contains("is-drawer")).toBe(true);
    expect(container.querySelector(".botpanel-backdrop")).not.toBeNull();
    expect(container.querySelector(".botpanel-resize")).toBeNull();
  });

  it("PD-02: backdrop click and Escape both close through onClose", async () => {
    mockMatchMedia(true);
    const onClose = vi.fn();
    await render(<BotPanel bot={BOT} onClose={onClose} onBotUpdated={() => {}} />);
    // Close plays the exit motion first (house pattern): onClose
    // lands after the 200ms modal-exit token, not synchronously.
    const settleExit = () =>
      act(async () => {
        await new Promise((r) => setTimeout(r, 250));
      });
    await click(container.querySelector(".botpanel-backdrop") as HTMLElement);
    await settleExit();
    expect(onClose).toHaveBeenCalledTimes(1);
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    });
    await settleExit();
    expect(onClose).toHaveBeenCalledTimes(2);
  });

  it("PD-03: wide layout has a keyboard-adjustable separator that persists the width", async () => {
    mockMatchMedia(false);
    await render(
      <BotPanel bot={BOT} onClose={() => {}} onBotUpdated={() => {}} />,
    );
    expect(container.querySelector(".botpanel-backdrop")).toBeNull();
    const sep = container.querySelector(".botpanel-resize") as HTMLElement;
    expect(sep).not.toBeNull();
    expect(sep.getAttribute("role")).toBe("separator");
    expect(sep.getAttribute("aria-valuenow")).toBe("320");
    await act(async () => {
      sep.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowLeft", bubbles: true }));
    });
    expect(sep.getAttribute("aria-valuenow")).toBe("330");
    expect(localStorage.getItem("dias.botPanelWidth")).toBe("330");
    // ArrowRight shrinks; clamping holds at the max via End.
    await act(async () => {
      sep.dispatchEvent(new KeyboardEvent("keydown", { key: "End", bubbles: true }));
    });
    expect(sep.getAttribute("aria-valuenow")).toBe("520");
    expect(localStorage.getItem("dias.botPanelWidth")).toBe("520");
  });
});
