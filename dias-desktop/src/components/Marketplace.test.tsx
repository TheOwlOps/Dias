/** @vitest-environment jsdom */
/**
 * Interactive tests for the Marketplace, mounted in jsdom with
 * fetch mocked per-route, following the OAuthConnect.test.tsx
 * pattern. Rendered without a LanguageProvider: the context
 * default `t` returns the i18n key itself.
 *
 * Wave 3 note: the MCP catalog suites (C8, C9, WS2) moved to
 * McpSection.test.tsx when the catalog became McpSection's, and
 * the old Connections-tab suites were replaced by the hand-over
 * contract below (the tab is a button now; the surfaces themselves
 * are covered by ConnectionsDialog.test.tsx).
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

/** Verified-package fixture for the community detail route
 *  (Marketplace Đường A W2 suite). */
let botPackageFixture: Record<string, unknown> | null = null;

const fetchMock = vi.fn(async (input: unknown) => {
  const url = String(input);
  if (url.includes("/api/bot-templates/package")) {
    return botPackageFixture ? jsonRes(botPackageFixture) : jsonRes({ error: "not found" }, 404);
  }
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
  botPackageFixture = null;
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

function dialogText(): string {
  return container.querySelector(".marketplace-dialog")?.textContent ?? "";
}

/** Flush act rounds until `done` holds (fetch chains land at
 *  different depths depending on how much else the tree mounts;
 *  fixed flush counts proved brittle across the Wave 3 reshaping). */
async function flushUntil(done: () => boolean, max = 40): Promise<void> {
  for (let i = 0; i < max && !done(); i++) {
    // Yield to the macrotask queue too — microtask-only rounds
    // proved too shallow for cold module loads under VM load.
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
  }
}

/** Every element whose entire text is exactly the string `text`. */
function elementsWithExactText(text: string): Element[] {
  return [...container.querySelectorAll("*")].filter(
    (el) => el.children.length === 0 && el.textContent === text,
  );
}

describe("Marketplace after the Connections wave (Wave 3)", () => {
  it("Connections is a button that hands over to the dialog — no tab, no ToolManager inside", async () => {
    const onOpenConnections = vi.fn();
    await act(async () => {
      root.render(
        <Marketplace
          onClose={() => {}}
          onBotAdded={() => {}}
          onOpenConnections={onOpenConnections}
        />,
      );
    });
    await act(async () => {});
    await act(async () => {});
    // The only real tab is Bots, selected.
    const tabs = [...container.querySelectorAll<HTMLButtonElement>('button[role="tab"]')];
    const botsTab = tabs.find((b) => b.textContent?.includes("marketplace.tabBots"));
    expect(botsTab?.getAttribute("aria-selected")).toBe("true");
    // The Connections entry is NOT a tab and carries a Plug affordance
    // by label; clicking it fires the hand-over exactly once.
    const connBtn = [...container.querySelectorAll<HTMLButtonElement>("button")].find(
      (b) =>
        b.textContent?.includes("settings.sections.connections") &&
        b.getAttribute("role") !== "tab",
    );
    expect(connBtn).toBeTruthy();
    await act(async () => {
      connBtn!.click();
    });
    expect(onOpenConnections).toHaveBeenCalledTimes(1);
    // Nothing connection-shaped is mounted inside the Marketplace:
    // no ToolManager search, no channel cards, no MCP catalog.
    expect(
      container.querySelector('input[placeholder="tools.searchPlaceholder"]'),
    ).toBeNull();
    expect(container.querySelector('[data-testid^="channel-card-"]')).toBeNull();
    expect(
      container.querySelector('input[placeholder="marketplace.searchPlugins"]'),
    ).toBeNull();
  });

  it("Skills segment inside the Bots tab lists marketplace skills with exactly one primary button per card", async () => {
    await act(async () => {
      root.render(
        <Marketplace
          onClose={() => {}}
          onBotAdded={() => {}}
          onOpenConnections={() => {}}
        />,
      );
    });
    await act(async () => {});
    await act(async () => {
      tabButton("settings.sections.skills").click();
    });
    await flushUntil(() => dialogText().includes("superpowers"));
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
    // Switching back to the templates segment unmounts the skills
    // grid. (The segment toggle is the SECOND "tabBots" tab — the
    // first is the static Bots tab in the tab bar above it.)
    const tabButtons = [...container.querySelectorAll<HTMLButtonElement>('button[role="tab"]')]
      .filter((b) => b.textContent?.includes("marketplace.tabBots"));
    const segmentToggle = tabButtons[tabButtons.length - 1];
    await act(async () => {
      segmentToggle!.click();
    });
    await act(async () => {});
    expect(dialogText()).not.toContain("superpowers");
  });
});

describe("Marketplace Bots tab — template card includes line (Wave 5 item 4)", () => {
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
      author: "Dias",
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
      root.render(<Marketplace onClose={() => {}} onBotAdded={() => {}} onOpenConnections={() => {}} />);
    });
    await flushUntil(() => !dialogText().includes("marketplace.loading"));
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

describe("Marketplace Bots tab — community listings (Đường A W2)", () => {
  const communityTemplate = {
    key: "gh-ryanowlops/scout",
    name: "Scout",
    description: "Watches competitor prices daily and reports changes.",
    system_prompt: "",
    instructions: "",
    avatar_variant: "",
    avatar_color: "",
    allowed_tools: [],
    skill_names: [],
    author: "Son",
    author_handle: "ryanowlops",
    author_url: "https://github.com/ryanowlops",
    category: "Research",
    featured: false,
    install_count: 0,
    source: "community",
    version: "1.0.0",
    license: "MIT",
    price: { amount: 0, currency: "USD" },
  };

  const communityPackage = {
    key: "gh-ryanowlops/scout",
    name: "Scout",
    description: "Watches competitor prices daily and reports changes.",
    instructions: "You are Scout. Watch the prices.",
    example: "",
    does: "",
    does_not: "",
    avatar_variant: "gem",
    avatar_color: "#3b82f6",
    denied_tools: ["shell_run"],
    skill_names: [],
    skills: [{ name: "price-watch", description: "Watches prices." }],
    routines: [{ name: "Daily check", kind: "schedule" }],
    requires: ["gmail"],
    author: "Son",
    author_handle: "ryanowlops",
    author_url: "https://github.com/ryanowlops",
    category: "Research",
    version: "1.0.0",
    license: "MIT",
    price: { amount: 0, currency: "USD" },
    source: "community",
  };

  async function mountBotsTab() {
    await act(async () => {
      root.render(<Marketplace onClose={() => {}} onBotAdded={() => {}} onOpenConnections={() => {}} />);
    });
    await flushUntil(() => dialogText().includes("Scout"));
  }

  it("card carries the community tag and an Add button that opens the install review (W3)", async () => {
    botTemplatesFixture = [communityTemplate];
    botPackageFixture = communityPackage;
    await mountBotsTab();
    expect(dialogText()).toContain("marketplace.detail.sourceCommunity");
    const addButton = [...container.querySelectorAll("button")].find(
      (b) => b.textContent === "marketplace.add",
    );
    expect(addButton).toBeTruthy();
    await act(async () => {
      addButton!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    // The review lists what arrives off (skill + routine by name),
    // what arrives unconnected, and the refused tools — before any
    // install happens. (The review dialog renders beside the
    // marketplace panel, so read the whole container, not
    // .marketplace-dialog.)
    const allText = () => container.textContent ?? "";
    await flushUntil(() => allText().includes("marketplace.review.withdrawalNote"));
    const text = allText();
    expect(text).toContain("marketplace.review.title");
    expect(text).toContain("price-watch");
    expect(text).toContain("Daily check");
    expect(text).toContain("marketplace.review.arrivesUnconnected");
    expect(text).toContain("shell_run");
    expect(text).toContain("marketplace.review.confirm");
  });

  it("detail fetches the package and shows instructions, version, license, handle, requires, report", async () => {
    botTemplatesFixture = [communityTemplate];
    botPackageFixture = communityPackage;
    await mountBotsTab();
    const cardEl = [...container.querySelectorAll<HTMLElement>('[role="button"]')].find((el) =>
      el.textContent?.includes("Scout"),
    );
    expect(cardEl).toBeTruthy();
    await act(async () => {
      cardEl!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    await flushUntil(() => dialogText().includes("You are Scout. Watch the prices."));
    const text = dialogText();
    expect(text).not.toContain("marketplace.detail.installNote");
    expect(text).toContain("1.0.0");
    expect(text).toContain("MIT");
    expect(text).toContain("@ryanowlops");
    expect(text).toContain("gmail");
    expect(text).toContain("marketplace.detail.report");
    expect(text).toContain("marketplace.detail.priceFree");
  });

  it("detail shows the unavailable note when the package cannot be fetched", async () => {
    botTemplatesFixture = [communityTemplate];
    botPackageFixture = null; // route answers 404
    await mountBotsTab();
    const cardEl = [...container.querySelectorAll<HTMLElement>('[role="button"]')].find((el) =>
      el.textContent?.includes("Scout"),
    );
    await act(async () => {
      cardEl!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    await flushUntil(() => dialogText().includes("marketplace.detail.packageUnavailable"));
    expect(dialogText()).toContain("marketplace.detail.packageUnavailable");
  });
});

describe("Marketplace share links + focusKey (Q10)", () => {
  const writeText = vi.fn(async () => {});

  function shareTemplate(overrides: Record<string, unknown>): Record<string, unknown> {
    return {
      key: "scout",
      name: "Scout",
      description: "Watches things.",
      system_prompt: "You are Scout.",
      avatar_variant: "daruma-do",
      avatar_color: "#888888",
      allowed_tools: [],
      skill_names: [],
      author: "Dias",
      category: "Research",
      featured: false,
      instructions: "Scout instructions, only visible in detail.",
      install_count: 0,
      source: "builtin",
      ...overrides,
    };
  }

  async function mountMarketplace(focusKey?: string | null) {
    await act(async () => {
      root.render(
        <Marketplace
          onClose={() => {}}
          onBotAdded={() => {}}
          onOpenConnections={() => {}}
          focusKey={focusKey}
        />,
      );
    });
    await flushUntil(() => dialogText().includes("Scout"));
  }

  function shareButtons(): HTMLButtonElement[] {
    return [...container.querySelectorAll<HTMLButtonElement>("button")].filter(
      (b) =>
        b.getAttribute("aria-label") === "marketplace.shareLink" ||
        b.getAttribute("aria-label") === "marketplace.shareLinkCopied",
    );
  }

  beforeEach(() => {
    writeText.mockClear();
    Object.defineProperty(window.navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });
  });

  it("focusKey opens the focused listing's detail once the catalog loads", async () => {
    botTemplatesFixture = [shareTemplate({})];
    await mountMarketplace("scout");
    await flushUntil(() =>
      dialogText().includes("Scout instructions, only visible in detail."),
    );
    expect(dialogText()).toContain("Scout instructions, only visible in detail.");
  });

  it("an unknown focusKey leaves the home view up without crashing", async () => {
    botTemplatesFixture = [shareTemplate({})];
    await mountMarketplace("no-such-listing");
    await act(async () => {});
    expect(dialogText()).toContain("Scout");
    expect(dialogText()).not.toContain("Scout instructions, only visible in detail.");
  });

  it("the card Share button copies the dias:// link and does NOT open the detail", async () => {
    botTemplatesFixture = [shareTemplate({})];
    await mountMarketplace();
    const btn = shareButtons()[0];
    expect(btn).toBeTruthy();
    await act(async () => {
      btn!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    await act(async () => {});
    expect(writeText).toHaveBeenCalledTimes(1);
    expect(writeText).toHaveBeenCalledWith("dias://marketplace/scout");
    // Still on the home view: the detail-only instructions never render.
    expect(dialogText()).not.toContain("Scout instructions, only visible in detail.");
    // The button flipped to its copied state.
    expect(shareButtons()[0].getAttribute("aria-label")).toBe("marketplace.shareLinkCopied");
  });

  it("the detail Share button copies the same link for a slash-carrying key", async () => {
    botTemplatesFixture = [
      shareTemplate({ key: "gh-ryanowlops/scout", source: "builtin" }),
    ];
    await mountMarketplace("gh-ryanowlops/scout");
    await flushUntil(() =>
      dialogText().includes("Scout instructions, only visible in detail."),
    );
    const btn = shareButtons()[0];
    expect(btn).toBeTruthy();
    await act(async () => {
      btn!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    await act(async () => {});
    expect(writeText).toHaveBeenCalledWith(
      "dias://marketplace/gh-ryanowlops%2Fscout",
    );
    expect(btn!.textContent).toContain("marketplace.shareLinkCopied");
  });
});

describe("Marketplace Bots tab — discovery metadata (keywords / domains / components)", () => {
  const discovered = {
    key: "gh-ryanowlops/scout",
    name: "Scout",
    description: "Watches competitor prices daily and reports changes.",
    system_prompt: "",
    instructions: "",
    avatar_variant: "",
    avatar_color: "",
    allowed_tools: [],
    skill_names: ["price-watch"],
    author: "Son",
    author_handle: "ryanowlops",
    author_url: "https://github.com/ryanowlops",
    category: "Research",
    featured: false,
    install_count: 0,
    source: "community",
    version: "1.0.0",
    license: "MIT",
    price: { amount: 0, currency: "USD" },
    keywords: ["price tracking", "competitor pricing"],
    domains: ["example.com"],
    components: {
      skills: [{ name: "price-watch", description: "Watches prices." }],
      routines: ["Morning brief"],
      requires: ["gmail"],
    },
  };

  const plain = {
    key: "plain",
    name: "Plain Helper",
    description: "A plain template.",
    system_prompt: "You are plain.",
    avatar_variant: "daruma-do",
    avatar_color: "#888888",
    allowed_tools: [],
    skill_names: [],
    author: "Dias",
    category: "General",
    featured: false,
    instructions: "Be plain.",
    install_count: 0,
    source: "builtin",
  };

  async function mountBotsTab() {
    await act(async () => {
      root.render(<Marketplace onClose={() => {}} onBotAdded={() => {}} onOpenConnections={() => {}} />);
    });
    await flushUntil(() => dialogText().includes("Scout"));
  }

  async function typeSearch(text: string) {
    const input = container.querySelector<HTMLInputElement>('input[type="search"]');
    if (!input) throw new Error("search input not found");
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(
        window.HTMLInputElement.prototype,
        "value",
      )?.set;
      setter?.call(input, text);
      input.dispatchEvent(new window.Event("input", { bubbles: true }));
    });
  }

  it("search matches a listing's declared keywords", async () => {
    botTemplatesFixture = [discovered, plain];
    await mountBotsTab();
    await typeSearch("price tracking");
    expect(dialogText()).toContain("Scout");
    expect(dialogText()).not.toContain("Plain Helper");
  });

  it("search matches component skill and routine names from the index", async () => {
    botTemplatesFixture = [discovered, plain];
    await mountBotsTab();
    await typeSearch("price-watch");
    expect(dialogText()).toContain("Scout");
    expect(dialogText()).not.toContain("Plain Helper");
    await typeSearch("morning brief");
    expect(dialogText()).toContain("Scout");
  });

  it("a pasted link suggests the listings whose domains cover its host", async () => {
    botTemplatesFixture = [discovered, plain];
    await mountBotsTab();
    await typeSearch("https://app.example.com/pricing");
    const text = dialogText();
    expect(text).toContain("marketplace.suggestedForLink");
    expect(text).toContain("Scout");
    expect(text).not.toContain("Plain Helper");
  });

  it("a pasted link for an unclaimed host suggests nothing", async () => {
    botTemplatesFixture = [discovered, plain];
    await mountBotsTab();
    await typeSearch("https://unclaimed.example.org/page");
    expect(dialogText()).not.toContain("marketplace.suggestedForLink");
    expect(dialogText()).toContain("marketplace.noBots");
  });
});
