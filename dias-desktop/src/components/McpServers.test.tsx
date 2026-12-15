/** @vitest-environment jsdom */
/**
 * Post-install settle polling for the installed-servers list
 * (install-dialog fix), following the ApprovalCard.test.tsx pattern:
 * the api module is mocked, timers are fake, and `t` returns the
 * i18n key itself (no LanguageProvider).
 *
 * The install call returns BEFORE the backend's async connect /
 * approval baseline settles, so the row first renders the transient
 * "stopped · 0 tools · unapproved" state. With `settleName` set (the
 * install flow does this), the list must keep re-fetching until the
 * row converges to the settled state — and must STOP polling once
 * settled, once the settle timeout elapses, and immediately when the
 * server lands in the REAL "pending_changes" hash-drift pause.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../lib/api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../lib/api")>();
  return {
    ...actual,
    listMcpServers: vi.fn(),
    getMcpServerTools: vi.fn(async () => []),
    getMcpApproval: vi.fn(),
    approveMcpServer: vi.fn(async () => {}),
    saveMcpServer: vi.fn(async () => {}),
    testMcpServerInstalled: vi.fn(),
    refreshMcpServer: vi.fn(async () => 0),
  };
});

import { listMcpServers, testMcpServerInstalled } from "../lib/api";
import type { McpServerStatus } from "../lib/types";
import { McpServers } from "./McpServers";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

/** The transient row a just-installed server shows before its
 *  background connect lands: stopped, 0 tools, unapproved. */
const TRANSIENT: McpServerStatus = {
  name: "Memory",
  command: "npx",
  args: ["-y", "@modelcontextprotocol/server-memory@2.0.1"],
  transport: "stdio",
  url: "",
  env_keys: [],
  header_keys: [],
  disabled_tools: [],
  disabled: false,
  running: false,
  tool_count: 0,
  error: null,
  stream_connected: false,
  tools_dirty: false,
  recent_log: [],
  approval_state: "unapproved",
  verified: false,
  update_available: false,
};

/** The same server after its connect + baseline landed. */
const SETTLED: McpServerStatus = {
  ...TRANSIENT,
  running: true,
  tool_count: 9,
  approval_state: "approved",
};

/** The same server paused on hash drift: connected, but its
 *  config/tools no longer match the approved baseline. */
const DRIFTED: McpServerStatus = {
  ...TRANSIENT,
  running: true,
  approval_state: "pending_changes",
};

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.useFakeTimers();
  vi.mocked(listMcpServers).mockReset();
  vi.mocked(testMcpServerInstalled).mockReset();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
  vi.useRealTimers();
});

async function mount(props: {
  refreshTick?: number;
  settleName?: string | null;
  onRequestUpdate?: (catalogId: string) => void;
}) {
  await act(async () => {
    root.render(<McpServers {...props} />);
  });
  await act(async () => {});
}

async function poll(ms: number) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

const text = () => container.textContent ?? "";
const fetchCount = () => vi.mocked(listMcpServers).mock.calls.length;

describe("McpServers post-install settle polling", () => {
  it("converges the just-installed row from transient to settled, then stops polling", async () => {
    // Fetches 1–2 serve the transient row, fetch 3+ the settled one
    // (mock.calls already includes the in-flight call).
    vi.mocked(listMcpServers).mockImplementation(async () =>
      fetchCount() >= 3 ? [SETTLED] : [TRANSIENT],
    );
    await mount({ refreshTick: 1, settleName: "Memory" });
    expect(text()).toContain("mcp.stopped");
    expect(text()).toContain("mcp.approval.unapproved");

    await poll(2_000);
    expect(text()).toContain("mcp.stopped");
    expect(text()).toContain("mcp.approval.unapproved");

    await poll(2_000);
    expect(text()).toContain("mcp.running");
    expect(text()).toContain("9 mcp.tools");
    expect(text()).toContain("mcp.approval.approved");
    expect(text()).not.toContain("mcp.approval.unapproved");

    // Settled → the poll is done: no further fetches, however long
    // the panel stays open.
    const callsAtSettle = fetchCount();
    await poll(30_000);
    expect(fetchCount()).toBe(callsAtSettle);
  });

  it("stops polling once the settle timeout elapses", async () => {
    vi.mocked(listMcpServers).mockResolvedValue([TRANSIENT]);
    await mount({ refreshTick: 1, settleName: "Memory" });
    // Poll for well past the 60s settle timeout: polling happened…
    await poll(70_000);
    const callsAfterTimeout = fetchCount();
    expect(callsAfterTimeout).toBeGreaterThan(5);
    // …and then stopped for good; the last truthful render stays.
    await poll(30_000);
    expect(fetchCount()).toBe(callsAfterTimeout);
    expect(text()).toContain("mcp.stopped");
  });

  it("does not poll past a pending_changes row — hash drift is a real settled state", async () => {
    vi.mocked(listMcpServers).mockResolvedValue([DRIFTED]);
    await mount({ refreshTick: 1, settleName: "Memory" });
    expect(text()).toContain("mcp.approval.pending");
    expect(text()).toContain("mcp.approval.reviewChanges");
    await poll(20_000);
    expect(fetchCount()).toBe(1);
  });

  it("never polls without a settleName (no install in flight)", async () => {
    vi.mocked(listMcpServers).mockResolvedValue([TRANSIENT]);
    await mount({ refreshTick: 0 });
    await poll(20_000);
    expect(fetchCount()).toBe(1);
  });
});

/** A catalog-installed server with a pending catalog update. */
const CATALOGUED: McpServerStatus = {
  ...SETTLED,
  catalog_id: "memory",
  publisher: "Example Org",
  license: "MIT",
  verified: false,
  installed_version: "1.0.0",
  catalog_version: "1.1.0",
  update_available: true,
};

function buttonWithText(label: string): HTMLButtonElement {
  const btn = [...container.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    b.textContent?.includes(label),
  );
  if (!btn) throw new Error(`button not found: ${label}`);
  return btn;
}

describe("McpServers MCP actions (health test, metadata, update)", () => {
  it("Test button calls testMcpServerInstalled and shows the ok line", async () => {
    vi.mocked(listMcpServers).mockResolvedValue([SETTLED]);
    vi.mocked(testMcpServerInstalled).mockResolvedValue({
      ok: true,
      transport: "stdio",
      tools: ["a", "b"],
      tool_count: 2,
      warnings: [],
    });
    await mount({ refreshTick: 0 });
    await act(async () => {
      buttonWithText("mcp.installed.test").click();
    });
    await act(async () => {});
    expect(vi.mocked(testMcpServerInstalled).mock.calls).toEqual([["Memory"]]);
    expect(text()).toContain("mcp.installed.testOk");
  });

  it("update chip renders and calls onRequestUpdate with the catalog id", async () => {
    const onRequestUpdate = vi.fn();
    vi.mocked(listMcpServers).mockResolvedValue([CATALOGUED]);
    await mount({ refreshTick: 0, onRequestUpdate });
    const chip = buttonWithText("mcp.installed.updateTo");
    await act(async () => {
      chip.click();
    });
    await act(async () => {});
    expect(onRequestUpdate.mock.calls).toEqual([["memory"]]);
  });

  it("renders version, license and Community chips from the status metadata", async () => {
    vi.mocked(listMcpServers).mockResolvedValue([CATALOGUED]);
    await mount({ refreshTick: 0 });
    expect(text()).toContain("v1.0.0");
    expect(text()).toContain("MIT");
    expect(text()).toContain("mcp.installed.community");
  });
});
