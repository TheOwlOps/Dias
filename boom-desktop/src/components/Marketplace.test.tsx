/** @vitest-environment jsdom */
/**
 * Interactive tests for the Marketplace MCP catalog (C8, C9), mounted
 * in jsdom with fetch mocked per-route, following the
 * OAuthConnect.test.tsx pattern. Rendered without a LanguageProvider:
 * the context default `t` returns the i18n key itself.
 *
 * C8: hosted catalog entries legitimately carry version:"" — the UI
 * rendered `v{entry.version}` unconditionally, producing bare "v"
 * badges (15 of them against the real catalog). The badge may only
 * render when a version exists.
 *
 * WS2: community entries with a non-empty served config_template
 * (derived from an install hint) get an Install button wired to the
 * same review flow; hint-less rows keep the C9 rendering.
 *
 * C9: community entries carry no installable config_template (the
 * catalog ships it empty) but DO carry a source_url — which the UI
 * parsed and then rendered nowhere, leaving the section a dead end
 * whose hint told users to copy a config that was never shown. Each
 * community row must expose its source_url as a real link.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Marketplace } from "./Marketplace";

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

function catalogEntry(overrides: Record<string, unknown>): Record<string, unknown> {
  return {
    id: "entry",
    name: "Entry",
    publisher: "Example Org",
    verified: false,
    featured: false,
    category: "tools",
    description: "An example MCP server.",
    license: "MIT",
    key_badge: "keyless",
    transport: "stdio",
    version: "",
    config_template: {},
    required_secrets: [],
    risk_notes: [],
    ...overrides,
  };
}

const CATALOG = {
  version: 1,
  entries: [
    catalogEntry({
      id: "hosted-featured",
      name: "Hosted Featured",
      featured: true,
      version: "",
      transport: "http",
      config_template: { transport: "http", url: "https://example.com/mcp" },
      source_url: "https://github.com/example/hosted-featured",
    }),
    catalogEntry({
      id: "pinned-featured",
      name: "Pinned Featured",
      featured: true,
      version: "1.2.3",
      config_template: { command: "npx", args: ["-y", "pinned"] },
      source_url: "https://github.com/example/pinned-featured",
    }),
    catalogEntry({
      id: "community-one",
      name: "Community One",
      featured: false,
      version: "",
      source_url: "https://github.com/example/community-one",
    }),
    catalogEntry({
      id: "community-installable",
      name: "Community Installable",
      featured: false,
      version: "2.0.1",
      config_template: { command: "npx", args: ["-y", "@modelcontextprotocol/server-memory@2.0.1"] },
      source_url: "https://github.com/example/community-installable",
    }),
    catalogEntry({
      id: "community-two",
      name: "Community Two",
      featured: false,
      version: "2.0.0",
      source_url: "https://github.com/example/community-two",
    }),
  ],
};

/** Bot-template fixture served by the mocked /api/bot-templates
 *  route; empty for the catalog/Connections suites, populated by the
 *  Wave 5 includes-line suite below. */
let botTemplatesFixture: Record<string, unknown>[] = [];

const fetchMock = vi.fn(async (input: unknown) => {
  const url = String(input);
  if (url.includes("/api/bot-templates")) return jsonRes({ templates: botTemplatesFixture });
  if (url.includes("/api/skills/marketplace")) {
    return jsonRes({
      skills: [
        {
          name: "superpowers",
          publisher: "Jesse Vincent (obra)",
          description: "Development-workflow skills pack.",
          license: "MIT",
          category: "development",
          source: "https://github.com/obra/superpowers",
          kind: "pack",
        },
      ],
    });
  }
  if (url.includes("/api/mcp/catalog")) return jsonRes(CATALOG);
  if (url.includes("/api/mcp/servers")) return jsonRes({ servers: [] });
  // Connections tab (ToolManager tree) routes.
  if (url.includes("/api/channels/login-flows")) return jsonRes({ channels: [] });
  if (url.includes("/api/channels")) {
    return jsonRes({
      channels: [
        { id: "telegram", name: "telegram", status: "not-configured", detail: null, connected: false, bot_id: null, auto_reply: false },
      ],
    });
  }
  if (url.includes("/api/tools")) return jsonRes({ tools: [] });
  if (url.includes("/api/connectors")) return jsonRes({ connectors: [] });
  if (url.includes("/api/bots")) return jsonRes({ bots: [] });
  if (url.includes("/api/mcp/facebook-personal-server")) {
    return jsonRes({ path: null, available: false, session_present: false });
  }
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
});

function tabButton(text: string): HTMLButtonElement {
  const btn = [...container.querySelectorAll<HTMLButtonElement>('button[role="tab"]')].find(
    (b) => b.textContent?.includes(text),
  );
  if (!btn) throw new Error(`tab "${text}" not found`);
  return btn;
}

/** Mount the Marketplace and navigate to the MCP segment of the
 *  Connections tab (Connections tab → MCP segment), flush fetches. */
async function mountMcpTab() {
  await act(async () => {
    root.render(<Marketplace onClose={() => {}} onBotAdded={() => {}} />);
  });
  await act(async () => {});
  await act(async () => {
    tabButton("settings.sections.connections").click();
  });
  await act(async () => {});
  await act(async () => {
    tabButton("mcp.title").click();
  });
  await act(async () => {});
}

function dialogText(): string {
  return container.querySelector(".marketplace-dialog")?.textContent ?? "";
}

/** Every element whose entire text is exactly the string `text`. */
function elementsWithExactText(text: string): Element[] {
  return [...container.querySelectorAll("*")].filter(
    (el) => el.children.length === 0 && el.textContent === text,
  );
}

describe("Marketplace MCP catalog (C8, C9)", () => {
  it("renders no bare 'v' badge for entries whose version is empty (C8)", async () => {
    await mountMcpTab();
    expect(dialogText()).toContain("Hosted Featured");
    expect(elementsWithExactText("v")).toEqual([]);
  });

  it("still renders the version badge when a version exists (C8)", async () => {
    await mountMcpTab();
    expect(dialogText()).toContain("v1.2.3");
    expect(dialogText()).toContain("v2.0.0");
  });

  it("renders an Install button only for community entries with a served template (WS2)", async () => {
    await mountMcpTab();
    const buttons = [...container.querySelectorAll("button")].filter(
      (b) => b.textContent?.includes("mcp.catalog.install"),
    );
    // 2 featured + 1 installable community; hint-less community rows have none.
    expect(buttons.length).toBe(3);
    expect(dialogText()).toContain("Community Installable");
  });

  it("filters the MCP catalog client-side via the catalog search box", async () => {
    await mountMcpTab();
    // Unfiltered: featured + community entries all render.
    expect(dialogText()).toContain("Hosted Featured");
    expect(dialogText()).toContain("Community One");
    expect(dialogText()).toContain("Community Two");
    const input = container.querySelector<HTMLInputElement>(
      'input[placeholder="marketplace.searchPlugins"]',
    );
    if (!input) throw new Error("catalog search input not found");
    const setter = Object.getOwnPropertyDescriptor(
      HTMLInputElement.prototype,
      "value",
    )?.set;
    await act(async () => {
      setter?.call(input, "Community One");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => {});
    // Only the matching community entry remains; featured and the
    // other community entry are filtered out of the loaded list.
    expect(dialogText()).toContain("Community One");
    expect(dialogText()).not.toContain("Hosted Featured");
    expect(dialogText()).not.toContain("Community Two");
    // No new API calls were made for the filtering.
    const catalogCalls = fetchMock.mock.calls.filter(([u]) =>
      String(u).includes("/api/mcp/catalog"),
    );
    expect(catalogCalls.length).toBe(1);
  });

  it("renders community entries in the same card grid markup as featured (connections-cards)", async () => {
    await mountMcpTab();
    // Locate the card element for a name: the catalogCard root is the
    // rounded-2xl bordered div that directly wraps the name span.
    const cardFor = (name: string): HTMLElement => {
      const span = [...container.querySelectorAll("span")].find(
        (s) => s.children.length === 0 && s.textContent === name,
      );
      if (!span) throw new Error(`name span not found: ${name}`);
      let el: HTMLElement | null = span as HTMLElement;
      while (el && !(el.className.includes("rounded-2xl") && el.className.includes("p-4"))) {
        el = el.parentElement;
      }
      if (!el) throw new Error(`card not found for ${name}`);
      return el;
    };
    const featuredCard = cardFor("Hosted Featured");
    const communityCard = cardFor("Community One");
    // Same card classes, and both sit directly in a grid container
    // with the catalog grid classes.
    expect(communityCard.className).toBe(featuredCard.className);
    for (const cardEl of [featuredCard, communityCard]) {
      const parent = cardEl.parentElement;
      expect(parent?.className).toContain("grid");
      expect(parent?.className).toContain("sm:grid-cols-2");
      expect(parent?.className).toContain("lg:grid-cols-3");
    }
  });

  it("clicking Install on an installable community card opens the mandatory review", async () => {
    await mountMcpTab();
    const card = [...container.querySelectorAll("div")].find((d) =>
      d.className.includes("rounded-2xl") && d.textContent?.includes("Community Installable") && d.textContent?.includes("mcp.catalog.install"),
    );
    if (!card) throw new Error("community installable card not found");
    const btn = [...card.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
      b.textContent?.includes("mcp.catalog.install"),
    );
    if (!btn) throw new Error("community install button not found");
    await act(async () => { btn.click(); });
    await act(async () => {});
    // The McpInstallReview modal is queued (its install action shows).
    expect(dialogText() + (container.textContent ?? "")).toContain("mcp.review.install");
  });

  it("exposes each community entry's source_url as a real link (C9)", async () => {
    await mountMcpTab();
    const hrefs = [...container.querySelectorAll("a")].map((a) =>
      a.getAttribute("href"),
    );
    expect(hrefs).toContain("https://github.com/example/community-one");
    expect(hrefs).toContain("https://github.com/example/community-two");
  });
});

describe("Marketplace Connections tab (moved from Settings → Plugins)", () => {
  async function mountConnections(initial = true) {
    await act(async () => {
      root.render(
        <Marketplace
          onClose={() => {}}
          onBotAdded={() => {}}
          {...(initial ? { initialTab: "connections" as const } : {})}
        />,
      );
    });
    await act(async () => {});
    await act(async () => {});
  }

  it("renders ToolManager when opened with initialTab=connections", async () => {
    await mountConnections();
    const tab = [...container.querySelectorAll<HTMLButtonElement>('button[role="tab"]')].find(
      (b) => b.textContent?.includes("settings.sections.connections"),
    );
    expect(tab?.getAttribute("aria-selected")).toBe("true");
    // ToolManager's own search box is the Connections root UI.
    expect(
      container.querySelector('input[placeholder="tools.searchPlaceholder"]'),
    ).toBeTruthy();
    // The Telegram channel row from ChannelAccordion renders.
    expect(dialogText()).toContain("Telegram");
  });

  it("Escape closes a nested channel connect dialog, not the Marketplace", async () => {
    await mountConnections();
    // NEW simple-card flow: Telegram is a plain generic channel, so
    // its card's single Connect button opens the token connect
    // dialog directly — no prior expand click (OLD flow: expand row,
    // then Connect = 2 clicks; NEW: 1 click).
    const card = container.querySelector('[data-testid="channel-card-telegram"]');
    if (!card) throw new Error("telegram card not found");
    const connectBtn = [...card.querySelectorAll<HTMLButtonElement>("button")].find(
      (b) => b.textContent?.includes("channels.connect"),
    );
    if (!connectBtn) throw new Error("connect button not found");
    await act(async () => { connectBtn.click(); });
    await act(async () => {});
    expect(container.querySelector("#channel-token")).toBeTruthy();

    // Escape must dismiss ONLY the nested dialog.
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    await act(async () => {});
    expect(container.querySelector("#channel-token")).toBeNull();
    expect(container.querySelector(".marketplace-dialog")).toBeTruthy();
    expect(
      container.querySelector('input[placeholder="tools.searchPlaceholder"]'),
    ).toBeTruthy();
  });

  it("defaults to the channels segment: ToolManager shown, MCP catalog hidden", async () => {
    await mountConnections();
    // Channels segment selected; ToolManager is the visible content.
    expect(tabButton("channels.header").getAttribute("aria-selected")).toBe("true");
    expect(tabButton("mcp.title").getAttribute("aria-selected")).toBe("false");
    expect(
      container.querySelector('input[placeholder="tools.searchPlaceholder"]'),
    ).toBeTruthy();
    // The MCP catalog (search box + entries) is NOT rendered.
    expect(
      container.querySelector('input[placeholder="marketplace.searchPlugins"]'),
    ).toBeNull();
    expect(dialogText()).not.toContain("Hosted Featured");
  });

  it("switching segments swaps ToolManager and the MCP catalog", async () => {
    await mountConnections();
    await act(async () => {
      tabButton("mcp.title").click();
    });
    await act(async () => {});
    expect(tabButton("mcp.title").getAttribute("aria-selected")).toBe("true");
    expect(
      container.querySelector('input[placeholder="marketplace.searchPlugins"]'),
    ).toBeTruthy();
    expect(dialogText()).toContain("Hosted Featured");
    expect(
      container.querySelector('input[placeholder="tools.searchPlaceholder"]'),
    ).toBeNull();

    await act(async () => {
      tabButton("channels.header").click();
    });
    await act(async () => {});
    expect(tabButton("channels.header").getAttribute("aria-selected")).toBe("true");
    expect(
      container.querySelector('input[placeholder="tools.searchPlaceholder"]'),
    ).toBeTruthy();
    expect(
      container.querySelector('input[placeholder="marketplace.searchPlugins"]'),
    ).toBeNull();
    expect(dialogText()).not.toContain("Hosted Featured");
  });

  it("Skills segment lists marketplace skills with exactly one primary button per card", async () => {
    await act(async () => {
      root.render(<Marketplace onClose={() => {}} onBotAdded={() => {}} />);
    });
    await act(async () => {});
    await act(async () => {
      tabButton("settings.sections.connections").click();
    });
    await act(async () => {});
    await act(async () => {
      tabButton("settings.sections.skills").click();
    });
    await act(async () => {});
    expect(dialogText()).toContain("superpowers");
    expect(dialogText()).toContain("Development-workflow skills pack.");
    // One-button card contract: the card's only action button is Install.
    const card = [...container.querySelectorAll("div")]
      .filter((d) => d.textContent?.includes("Development-workflow skills pack."))
      .sort((a, b) => (a.textContent?.length ?? 0) - (b.textContent?.length ?? 0))[0];
    expect(card).toBeTruthy();
    const buttons = card!.querySelectorAll("button");
    expect(buttons.length).toBe(1);
    expect(buttons[0].textContent).toContain("skills.install");
  });

  it("initialTab=connections + initialFocus=mcp lands on the MCP segment directly", async () => {
    await act(async () => {
      root.render(
        <Marketplace
          onClose={() => {}}
          onBotAdded={() => {}}
          initialTab="connections"
          initialFocus="mcp"
        />,
      );
    });
    await act(async () => {});
    await act(async () => {});
    expect(tabButton("mcp.title").getAttribute("aria-selected")).toBe("true");
    expect(
      container.querySelector('input[placeholder="marketplace.searchPlugins"]'),
    ).toBeTruthy();
    expect(dialogText()).toContain("Hosted Featured");
    expect(
      container.querySelector('input[placeholder="tools.searchPlaceholder"]'),
    ).toBeNull();
  });
});

describe("Marketplace Bots tab — template card includes line (Wave 5 item 4)", () => {
  function template(overrides: Record<string, unknown>): Record<string, unknown> {
    return {
      key: "tpl",
      name: "Template Bot",
      description: "A template.",
      system_prompt: "You are a template.",
      avatar_variant: "bloub",
      avatar_color: "#888888",
      allowed_tools: [],
      skill_names: [],
      author: "Boom",
      category: "General",
      featured: false,
      instructions: "Do template things.",
      install_count: 4242,
      source: "builtin",
      ...overrides,
    };
  }

  async function mountBotsTab() {
    await act(async () => {
      root.render(<Marketplace onClose={() => {}} onBotAdded={() => {}} />);
    });
    await act(async () => {});
    await act(async () => {});
  }

  it("renders both counts joined by ' · ' from the record, and never the install count", async () => {
    botTemplatesFixture = [
      template({
        key: "both",
        name: "Both Counts",
        skill_names: ["a", "b", "c"],
        allowed_tools: ["t1", "t2", "t3", "t4", "t5"],
      }),
    ];
    await mountBotsTab();
    expect(dialogText()).toContain("3 templates.skills · 5 templates.tools");
    // Settled design: install counts stay off the cards.
    expect(dialogText()).not.toContain("4242");
  });

  it("omits the skills part when the template has no skills", async () => {
    botTemplatesFixture = [
      template({ key: "tools-only", name: "Tools Only", allowed_tools: ["t1", "t2"] }),
    ];
    await mountBotsTab();
    expect(dialogText()).toContain("2 templates.tools");
    expect(dialogText()).not.toContain("templates.skills");
  });

  it("omits the tools part when the template has no allowed tools", async () => {
    botTemplatesFixture = [
      template({ key: "skills-only", name: "Skills Only", skill_names: ["a"] }),
    ];
    await mountBotsTab();
    expect(dialogText()).toContain("1 templates.skills");
    expect(dialogText()).not.toContain("templates.tools");
  });

  it("renders no includes line at all when both counts are zero", async () => {
    botTemplatesFixture = [template({ key: "bare", name: "Bare Template" })];
    await mountBotsTab();
    expect(dialogText()).toContain("Bare Template");
    expect(dialogText()).not.toContain("templates.skills");
    expect(dialogText()).not.toContain("templates.tools");
  });
});
