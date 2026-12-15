/** @vitest-environment jsdom */
/**
 * Risk test (b) for the arrive cascade (motion engine P3): a card
 * that is still animating in must stay fully interactive — the
 * cascade writes only transform/opacity, never pointer-events, and
 * a click landing mid-cascade opens the detail view exactly as a
 * click at rest does. Cards past the arrive cap render at rest.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Marketplace } from "./Marketplace";
import { MOTION } from "../lib/motion/tokens";
import { resetMotionOverride } from "../lib/motion/settings";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

interface MockRes {
  ok: boolean;
  status: number;
  json: () => Promise<unknown>;
}

function jsonRes(body: unknown, status = 200): MockRes {
  return {
    ok: status >= 200 && status < 300,
    status,
    json: async () => body,
  };
}

function template(overrides: Record<string, unknown>): Record<string, unknown> {
  return {
    key: "tpl",
    name: "Template Bot",
    description: "A template.",
    system_prompt: "You are a template.",
    avatar_variant: "daruma-do",
    avatar_color: "#888888",
    allowed_tools: [],
    skill_names: [],
    author: "Boom",
    category: "General",
    featured: false,
    instructions: "Do template things.",
    install_count: 0,
    source: "builtin",
    ...overrides,
  };
}

let botTemplatesFixture: Record<string, unknown>[] = [];

const fetchMock = vi.fn(async (input: unknown) => {
  const url = String(input);
  if (url.includes("/api/bot-templates/package")) {
    return jsonRes({ error: "not found" }, 404);
  }
  if (url.includes("/api/bot-templates")) return jsonRes({ templates: botTemplatesFixture });
  if (url.includes("/api/skills/marketplace")) return jsonRes({ skills: [] });
  if (url.includes("/api/mcp/catalog")) return jsonRes({ version: 1, entries: [] });
  if (url.includes("/api/mcp/servers")) return jsonRes({ servers: [] });
  if (url.includes("/api/channels")) return jsonRes({ channels: [] });
  if (url.includes("/api/tools")) return jsonRes({ tools: [] });
  if (url.includes("/api/connectors")) return jsonRes({ connectors: [] });
  if (url.includes("/api/bots")) return jsonRes({ bots: [] });
  return jsonRes({}, 404);
});

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  botTemplatesFixture = [];
  fetchMock.mockClear();
  vi.stubGlobal("fetch", fetchMock);
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
  vi.unstubAllGlobals();
  resetMotionOverride();
  window.localStorage.clear();
});

function dialogText(): string {
  return container.querySelector(".marketplace-dialog")?.textContent ?? "";
}

async function flushUntil(done: () => boolean, max = 40): Promise<void> {
  for (let i = 0; i < max && !done(); i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
  }
}

function cards(): HTMLElement[] {
  return [...container.querySelectorAll<HTMLElement>('[role="button"]')].filter(
    (el) => el.classList.contains("rounded-2xl"),
  );
}

async function mount() {
  await act(async () => {
    root.render(
      <Marketplace onClose={() => {}} onBotAdded={() => {}} onOpenConnections={() => {}} />,
    );
  });
  await flushUntil(() => cards().length > 0);
}

describe("Marketplace arrive cascade (P3)", () => {
  it("a card mid-cascade is clickable and opens its detail", async () => {
    botTemplatesFixture = [
      template({ key: "alpha", name: "Alpha Bot" }),
      template({ key: "beta", name: "Beta Bot" }),
    ];
    await mount();
    const card = cards()[0];
    expect(card).toBeTruthy();
    // The cascade is running (first card starts at opacity 0 /
    // risen) — and pointer events were never touched.
    expect(card.style.pointerEvents).toBe("");
    expect(card.style.opacity).toBe("0");
    // Click DURING the entrance: must open the detail view.
    await act(async () => {
      card.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    await flushUntil(() => dialogText().includes("Alpha Bot"));
    const back = container.querySelector(
      'button[aria-label="marketplace.detail.back"]',
    );
    expect(back).toBeTruthy();
    expect(dialogText()).toContain("Alpha Bot");
  });

  it("cards at or past the arrive cap render at rest", async () => {
    botTemplatesFixture = Array.from({ length: MOTION.arrive.cap + 2 }, (_, i) =>
      template({ key: `tpl-${i}`, name: `Bot ${i}` }),
    );
    await mount();
    const all = cards();
    expect(all.length).toBe(MOTION.arrive.cap + 2);
    const pastCap = all[MOTION.arrive.cap];
    expect(pastCap.style.opacity).toBe("");
    expect(pastCap.style.transform).toBe("");
    expect(pastCap.style.pointerEvents).toBe("");
  });
});
