/** @vitest-environment jsdom */
/**
 * Install settle wiring, end to end at the ConnectionsDialog level:
 * installing a catalog server must hand the server's NAME to the
 * installed list (McpServers) so it polls until the row settles.
 *
 * Host history: this contract was first driven through the
 * Marketplace dialog, back when its "Connections" tab hosted the
 * MCP section. Son's OP-1 redesign shrank that tab to a button
 * that hands over to the standalone ConnectionsDialog, and the MCP
 * section — catalog, mandatory review, installed list — moved
 * there with the wiring intact (McpInstallReview still names this
 * test as the pinner of the timing). The tab this file used to
 * click through no longer exists BY DESIGN, so the test now
 * renders the dialog the way ConnectionsDialog.test.tsx does
 * (initialFocus="mcp") and drives the same flow. Every settle
 * assertion is the original one, unchanged.
 *
 * The mocked backend reproduces the real timing: POST /api/mcp/install
 * succeeds immediately, but the first GET /api/mcp/servers afterwards
 * still serves the transient row (stopped · 0 tools · unapproved —
 * the backend's background connect has not landed); only the NEXT
 * fetch serves the settled row (running · 9 tools · approved).
 * Before the fix the list fetched exactly once after install and
 * stranded the transient row; the row below must converge on its own
 * and then stop fetching.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

// The dialog's ambient summary line also reads /api/mcp/servers
// (on a 15s poll) in the real app. That second consumer did not
// exist in the old host; stubbing the summary leg keeps
// totalServerGets a pure measure of the installed list's own
// fetches — the quantity the "polling stops" assertion is about.
vi.mock("../lib/connectionStatus", () => ({
  fetchConnectionStatus: vi.fn(async () => ({
    connectedConnectorIds: [],
    connectedChannelIds: [],
    connectorTotal: 0,
    channelTotal: 0,
    mcpEnabled: 0,
  })),
}));

import { ConnectionsDialog } from "./ConnectionsDialog";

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

function hasButtonWithText(text: string): boolean {
  return [...container.querySelectorAll<HTMLButtonElement>("button")].some(
    (b) => b.textContent?.includes(text),
  );
}

const text = () => container.textContent ?? "";

/**
 * Wait for a REAL condition under fake timers: advance the fake
 * clock in small steps (each step also yields to the real event
 * loop, which is what the load chain's dynamic-import hop needs)
 * until the condition holds. Fixed act() flushes cannot do this —
 * the chain includes a macrotask, so no number of microtask rounds
 * settles it. Fails loudly if the condition never arrives.
 */
async function until(cond: () => boolean, what: string) {
  for (let i = 0; i < 200; i++) {
    if (cond()) return;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(50);
    });
  }
  throw new Error(`condition never met: ${what}`);
}

describe("ConnectionsDialog install settle wiring", () => {
  it("the installed row converges to the settled state on its own after install", async () => {
    // Land directly on the MCP section, the dialog's own focus
    // mechanism — where the catalog and the installed list live now.
    await act(async () => {
      root.render(<ConnectionsDialog onClose={() => {}} initialFocus="mcp" />);
    });
    await until(
      () => text().includes("Memory") && hasButtonWithText("mcp.catalog.install"),
      "catalog entry rendered",
    );
    expect(text()).toContain("Memory");

    // Open the mandatory review and confirm the install.
    await act(async () => {
      buttonWithText("mcp.catalog.install").click();
    });
    await until(() => hasButtonWithText("mcp.review.install"), "install review open");
    await act(async () => {
      buttonWithText("mcp.review.install").click();
    });
    await until(
      () => text().includes("mcp.stopped") && text().includes("mcp.approval.unapproved"),
      "transient row rendered after install",
    );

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
