/** @vitest-environment jsdom */
/**
 * Install-dialog stale-row fix, end to end at the Marketplace level:
 * installing a catalog server must hand the server's NAME to the
 * installed list (McpServers) so it polls until the row settles.
 *
 * The mocked backend reproduces the real timing: POST /api/mcp/install
 * succeeds immediately, but the first GET /api/mcp/servers afterwards
 * still serves the transient row (stopped · 0 tools · unapproved —
 * the backend's background connect has not landed); only the NEXT
 * fetch serves the settled row (running · 9 tools · approved).
 * Before the fix the dialog fetched exactly once after install and
 * stranded the transient row; the row below must converge on its own
 * and then stop fetching.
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

const CATALOG = {
  version: 1,
  entries: [
    {
      id: "community-memory",
      name: "Memory",
      publisher: "Model Context Protocol",
      verified: false,
      featured: false,
      category: "tools",
      description: "Knowledge graph memory.",
      license: "MIT",
      key_badge: "keyless",
      transport: "stdio",
      version: "2.0.1",
      config_template: {
        command: "npx",
        args: ["-y", "@modelcontextprotocol/server-memory@2.0.1"],
      },
      required_secrets: [],
      risk_notes: [],
      source_url: "https://github.com/example/memory",
    },
  ],
};

const TRANSIENT_ROW = {
  name: "Memory",
  command: "npx",
  args: ["-y", "@modelcontextprotocol/server-memory@2.0.1"],
  transport: "stdio",
  running: false,
  tool_count: 0,
  approval_state: "unapproved",
  error: null,
};

const SETTLED_ROW = { ...TRANSIENT_ROW, running: true, tool_count: 9, approval_state: "approved" };

let installed = false;
let postInstallGets = 0;
let totalServerGets = 0;

const fetchMock = vi.fn(async (input: unknown) => {
  const url = String(input);
  if (url.includes("/api/bot-templates")) return jsonRes({ templates: [] });
  if (url.includes("/api/mcp/catalog")) return jsonRes(CATALOG);
  if (url.includes("/api/mcp/install")) {
    installed = true;
    return jsonRes({ ok: true, warnings: [] });
  }
  if (url.includes("/api/mcp/servers")) {
    totalServerGets += 1;
    if (!installed) return jsonRes({ servers: [] });
    postInstallGets += 1;
    return jsonRes({ servers: [postInstallGets >= 2 ? SETTLED_ROW : TRANSIENT_ROW] });
  }
  return jsonRes({}, 404);
});

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.useFakeTimers();
  installed = false;
  postInstallGets = 0;
  totalServerGets = 0;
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
  vi.useRealTimers();
});

function buttonWithText(text: string): HTMLButtonElement {
  const el = [...container.querySelectorAll<HTMLButtonElement>("button")].find(
    (b) => b.textContent?.includes(text),
  );
  if (!el) throw new Error(`button "${text}" not found`);
  return el;
}

const text = () => container.textContent ?? "";

describe("Marketplace install settle wiring", () => {
  it("the installed row converges to the settled state on its own after install", async () => {
    await act(async () => {
      root.render(<Marketplace onClose={() => {}} onBotAdded={() => {}} onOpenConnections={() => {}} />);
    });
    await act(async () => {});
    // MCP now lives as a segment of the Connections tab:
    // Connections tab → MCP segment.
    const connTab = [...container.querySelectorAll<HTMLButtonElement>('button[role="tab"]')].find(
      (b) => b.textContent?.includes("settings.sections.connections"),
    );
    if (!connTab) throw new Error("Connections tab not found");
    await act(async () => {
      connTab.click();
    });
    await act(async () => {});
    const seg = [...container.querySelectorAll<HTMLButtonElement>('button[role="tab"]')].find(
      (b) => b.textContent?.includes("mcp.title"),
    );
    if (!seg) throw new Error("MCP segment not found");
    await act(async () => {
      seg.click();
    });
    await act(async () => {});
    expect(text()).toContain("Memory");

    // Open the mandatory review and confirm the install.
    await act(async () => {
      buttonWithText("mcp.catalog.install").click();
    });
    await act(async () => {});
    await act(async () => {
      buttonWithText("mcp.review.install").click();
    });
    await act(async () => {});

    // The review closed and the installed list did its first reload —
    // which still serves the transient row (the bug's stale render).
    expect(text()).not.toContain("mcp.review.install");
    expect(text()).toContain("mcp.stopped");
    expect(text()).toContain("mcp.approval.unapproved");

    // One settle poll later the row converges to the real state…
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2_000);
    });
    expect(text()).toContain("mcp.running");
    expect(text()).toContain("9 mcp.tools");
    expect(text()).toContain("mcp.approval.approved");
    expect(text()).not.toContain("mcp.approval.unapproved");

    // …and the polling stops instead of fetching for the panel's life.
    const getsAtSettle = totalServerGets;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(totalServerGets).toBe(getsAtSettle);
  });
});
