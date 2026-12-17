/** @vitest-environment jsdom */
/**
 * Interactive tests for McpSection's MCP catalog (C8, C9, WS2),
 * mounted in jsdom with fetch mocked per-route. These suites lived
 * in Marketplace.test.tsx while the catalog was inline in the
 * Marketplace; they moved here with the component in Connections
 * Wave 2/3. Rendered without a LanguageProvider: the context
 * default `t` returns the i18n key itself.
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
 * C9 (superseded by the desktop-polish wave, owner's call 2026-11-29):
 * community entries carry a source_url in the data, but the raw git
 * link must NOT be rendered on the card — nor the registry card's
 * repo_url. The data stays parsed (search/provenance use it); only
 * the display is gone.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { McpSection } from "./McpSection";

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
      domains: ["example.com"],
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
      required_secrets: [
        { name: "EXAMPLE_API_KEY", description: "API key for the service.", in: "env" },
      ],
      risk_notes: ["Runs a local process with your files.", "Second risk note."],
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

const REGISTRY = {
  results: [
    {
      id: "io.example/memory",
      name: "Memory Server",
      description: "Registry memory server.",
      repo_url: "https://github.com/example/memory",
      packages: [
        { ecosystem: "npm", identifier: "@example/memory", version: "1.0.0", transport: "stdio", env_names: [] },
      ],
      remotes: [],
      typosquat_warning: "Similar name to a known package — double-check the publisher.",
    },
    {
      id: "io.example/oci-thing",
      name: "OCI Thing",
      description: "Registry OCI server.",
      license: "Apache-2.0",
      packages: [
        { ecosystem: "oci", identifier: "ghcr.io/example/oci-thing", version: "2.0.0", transport: "stdio", env_names: [] },
      ],
      remotes: [],
    },
  ],
};

const PLUGIN_PREVIEW = {
  name: "Demo Plugin",
  version: "1.0.0",
  license: "MIT",
  instructions: "Always cite your sources.",
  components: [
    { name: "memory", kind: "mcp", cve: { status: "clean" } },
    { name: "demo-skill", kind: "skill", verdict: "pass" },
  ],
};

let pluginInstallCalls = 0;
let registrySearchCalls = 0;

const fetchMock = vi.fn(async (input: unknown) => {
  const url = String(input);
  if (url.includes("/api/mcp/catalog")) return jsonRes(CATALOG);
  if (url.includes("/api/mcp/registry/search")) {
    registrySearchCalls += 1;
    return jsonRes(REGISTRY);
  }
  if (url.includes("/api/mcp/install/preflight")) {
    return jsonRes({ ok: true, blocked: false, warnings: [], cve: { status: "clean" } });
  }
  if (url.includes("/api/plugins/preview")) return jsonRes(PLUGIN_PREVIEW);
  if (url.includes("/api/plugins/install")) {
    pluginInstallCalls += 1;
    return jsonRes(PLUGIN_PREVIEW);
  }
  if (url.includes("/api/bots")) {
    return jsonRes({ bots: [{ id: "bot-1", name: "Bot One" }], count: 1 });
  }
  if (url.includes("/api/mcp/servers")) return jsonRes({ servers: [] });
  return jsonRes({}, 404);
});

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  fetchMock.mockClear();
  pluginInstallCalls = 0;
  registrySearchCalls = 0;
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

async function mountSection() {
  await act(async () => {
    root.render(<McpSection />);
  });
  // Flush until the catalog fetch lands. Rounds yield to the
  // macrotask queue (setTimeout 0), not just microtasks: this
  // suite's first test pays the module cold-start under load, and
  // pure-microtask rounds proved too shallow there.
  for (let i = 0; i < 40; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
    if (!sectionText().includes("mcp.catalog.loading")) break;
  }
}

function sectionText(): string {
  return container.textContent ?? "";
}

/** Every element whose entire text is exactly the string `text`. */
function elementsWithExactText(text: string): Element[] {
  return [...container.querySelectorAll("*")].filter(
    (el) => el.children.length === 0 && el.textContent === text,
  );
}

describe("McpSection MCP catalog (C8, C9)", () => {
  it("renders no bare 'v' badge for entries whose version is empty (C8)", async () => {
    await mountSection();
    expect(sectionText()).toContain("Hosted Featured");
    expect(elementsWithExactText("v")).toEqual([]);
  });

  it("still renders the version badge when a version exists (C8)", async () => {
    await mountSection();
    expect(sectionText()).toContain("v1.2.3");
    expect(sectionText()).toContain("v2.0.0");
  });

  it("renders an Install button only for community entries with a served template (WS2)", async () => {
    await mountSection();
    const buttons = [...container.querySelectorAll("button")].filter(
      (b) => b.textContent?.includes("mcp.catalog.install"),
    );
    // 2 featured + 1 installable community; hint-less community rows have none.
    expect(buttons.length).toBe(3);
    expect(sectionText()).toContain("Community Installable");
  });

  it("filters the MCP catalog client-side via the catalog search box", async () => {
    await mountSection();
    // Unfiltered: featured + community entries all render.
    expect(sectionText()).toContain("Hosted Featured");
    expect(sectionText()).toContain("Community One");
    expect(sectionText()).toContain("Community Two");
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
    expect(sectionText()).toContain("Community One");
    expect(sectionText()).not.toContain("Hosted Featured");
    expect(sectionText()).not.toContain("Community Two");
    // No new API calls were made for the filtering.
    const catalogCalls = fetchMock.mock.calls.filter(([u]) =>
      String(u).includes("/api/mcp/catalog"),
    );
    expect(catalogCalls.length).toBe(1);
  });

  it("a pasted link matches the entry whose domains cover its host", async () => {
    await mountSection();
    const input = container.querySelector<HTMLInputElement>(
      'input[placeholder="marketplace.searchPlugins"]',
    );
    if (!input) throw new Error("catalog search input not found");
    const setter = Object.getOwnPropertyDescriptor(
      HTMLInputElement.prototype,
      "value",
    )?.set;
    await act(async () => {
      setter?.call(input, "https://app.example.com/dashboard");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => {});
    // The URL text itself matches nothing; the domain rule keeps
    // the hosted entry whose declared domains cover the host.
    expect(sectionText()).toContain("Hosted Featured");
    expect(sectionText()).not.toContain("Community One");
    expect(sectionText()).not.toContain("Pinned Featured");
  });

  it("renders community entries in the same card grid markup as featured", async () => {
    await mountSection();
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
    await mountSection();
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
    expect(sectionText()).toContain("mcp.review.install");
  });

  it("renders the Community chip on unverified catalog cards", async () => {
    await mountSection();
    expect(sectionText()).toContain("mcp.catalog.community");
  });

  it("shows the required-secret names on a card that needs secrets", async () => {
    await mountSection();
    expect(sectionText()).toContain("mcp.catalog.needs");
  });

  it("shows the first risk note with a (+N more) suffix on a card with risk notes", async () => {
    await mountSection();
    expect(sectionText()).toContain("Runs a local process with your files.");
    expect(sectionText()).toContain("(+1 more)");
    expect(sectionText()).not.toContain("Second risk note.");
  });

  it("does not render any entry's source_url as a link (desktop-polish)", async () => {
    await mountSection();
    const hrefs = [...container.querySelectorAll("a")].map((a) =>
      a.getAttribute("href"),
    );
    expect(hrefs).not.toContain("https://github.com/example/community-one");
    expect(hrefs).not.toContain("https://github.com/example/community-two");
    expect(sectionText()).not.toContain("github.com/example");
  });
});

describe("McpSection Official Registry + plugin packages (plugin-install wave)", () => {
  function setInputValue(input: HTMLInputElement, value: string) {
    const setter = Object.getOwnPropertyDescriptor(
      HTMLInputElement.prototype,
      "value",
    )?.set;
    setter?.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  }

  async function searchRegistry() {
    const input = container.querySelector<HTMLInputElement>(
      'input[placeholder="mcp.registry.searchPlaceholder"]',
    );
    if (!input) throw new Error("registry search input not found");
    await act(async () => {
      setInputValue(input, "memory");
    });
    const form = input.closest("form");
    if (!form) throw new Error("registry search form not found");
    await act(async () => {
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    for (let i = 0; i < 40; i++) {
      await act(async () => {
        await new Promise((r) => setTimeout(r, 0));
      });
      if (sectionText().includes("Memory Server")) break;
    }
  }

  it("renders the registry section and only searches on submit", async () => {
    await mountSection();
    expect(sectionText()).toContain("mcp.registry.title");
    expect(registrySearchCalls).toBe(0);
    await searchRegistry();
    expect(registrySearchCalls).toBe(1);
    // Result card: name, description, license fallback,
    // ecosystem+version badge and the typosquat warning. The result's
    // repo_url is NOT rendered (desktop-polish: no raw git links).
    expect(sectionText()).toContain("Memory Server");
    expect(sectionText()).toContain("Registry memory server.");
    expect(sectionText()).toContain("mcp.registry.licenseUnknown");
    expect(sectionText()).toContain("npm@1.0.0");
    expect(sectionText()).toContain("Similar name to a known package");
    const hrefs = [...container.querySelectorAll("a")].map((a) => a.getAttribute("href"));
    expect(hrefs).not.toContain("https://github.com/example/memory");
    expect(sectionText()).not.toContain("github.com/example/memory");
  });

  it("disables 1-click install for OCI packages with an explanation", async () => {
    await mountSection();
    await searchRegistry();
    expect(sectionText()).toContain("OCI Thing");
    expect(sectionText()).toContain("mcp.registry.ociUnsupported");
    const ociCard = [...container.querySelectorAll("div")].find(
      (d) =>
        d.className.includes("rounded-2xl") &&
        d.textContent?.includes("OCI Thing") &&
        d.textContent?.includes("mcp.registry.ociUnsupported"),
    );
    if (!ociCard) throw new Error("OCI card not found");
    const btn = ociCard.querySelector<HTMLButtonElement>("button");
    expect(btn?.disabled).toBe(true);
  });

  it("registry Install opens the mandatory review with the built config", async () => {
    await mountSection();
    await searchRegistry();
    const card = [...container.querySelectorAll("div")].find(
      (d) =>
        d.className.includes("rounded-2xl") &&
        d.textContent?.includes("Memory Server") &&
        d.textContent?.includes("mcp.catalog.install"),
    );
    if (!card) throw new Error("registry card not found");
    const btn = [...card.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
      b.textContent?.includes("mcp.catalog.install"),
    );
    if (!btn) throw new Error("registry install button not found");
    await act(async () => {
      btn.click();
    });
    await act(async () => {});
    expect(sectionText()).toContain("mcp.review.install");
    // The review shows the exact command the registry package built.
    expect(sectionText()).toContain("npx -y @example/memory@1.0.0");
  });

  it("plugin URL preview opens a modal listing components and verdicts, then installs", async () => {
    await mountSection();
    const input = container.querySelector<HTMLInputElement>(
      'input[placeholder="mcp.plugin.urlPlaceholder"]',
    );
    if (!input) throw new Error("plugin URL input not found");
    await act(async () => {
      setInputValue(input, "https://example.com/dias-plugin.json");
    });
    const previewBtn = [...container.querySelectorAll<HTMLButtonElement>("button")].find(
      (b) => b.textContent === "mcp.plugin.preview",
    );
    if (!previewBtn) throw new Error("plugin preview button not found");
    await act(async () => {
      previewBtn.click();
    });
    for (let i = 0; i < 40; i++) {
      await act(async () => {
        await new Promise((r) => setTimeout(r, 0));
      });
      if (sectionText().includes("mcp.plugin.previewTitle")) break;
    }
    expect(sectionText()).toContain("Demo Plugin");
    expect(sectionText()).toContain("memory");
    expect(sectionText()).toContain("CVE: clean");
    expect(sectionText()).toContain("demo-skill");
    expect(sectionText()).toContain("pass");
    expect(sectionText()).toContain("Always cite your sources.");
    const installBtn = [...container.querySelectorAll<HTMLButtonElement>("button")].find(
      (b) => b.textContent === "mcp.plugin.install",
    );
    if (!installBtn) throw new Error("plugin install button not found");
    await act(async () => {
      installBtn.click();
    });
    for (let i = 0; i < 40 && pluginInstallCalls === 0; i++) {
      await act(async () => {
        await new Promise((r) => setTimeout(r, 0));
      });
    }
    expect(pluginInstallCalls).toBe(1);
    expect(sectionText()).toContain("mcp.plugin.installed");
  });
});
