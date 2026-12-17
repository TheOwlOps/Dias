/**
 * Settle-state predicate for the post-install MCP list poll
 * (install-dialog fix). The states encode the backend's approval
 * state machine (plugins/dias-mcp `approval_state_for`):
 *
 * - a fresh install whose background connect has not landed yet is
 *   "unapproved" (no baseline, nothing seen) + stopped + 0 tools —
 *   TRANSIENT, the poll must keep going;
 * - "approved" + connected (running or serving cached defs) is the
 *   settled success state;
 * - "pending_changes" is a REAL terminal state (connected, but the
 *   config/tools hash drifted from the approved baseline, so the
 *   backend paused the server for human review) — settled, and the
 *   row must show it truthfully instead of polling past it;
 * - a recorded connect `error` is terminal too;
 * - a REINSTALL keeps its old baseline while stopped with an empty
 *   cache ("approved" but never connected in this state) — that
 *   window is NOT settled.
 */
import { describe, expect, it } from "vitest";
import { isMcpServerSettled } from "./mcpSettle";
import type { McpServerStatus } from "./types";

const BASE: McpServerStatus = {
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

const row = (overrides: Partial<McpServerStatus>): McpServerStatus => ({
  ...BASE,
  ...overrides,
});

describe("isMcpServerSettled", () => {
  it("treats the fresh-install transient (stopped · 0 tools · unapproved) as NOT settled", () => {
    expect(isMcpServerSettled(row({}))).toBe(false);
  });

  it("treats running + approved with the real tool count as settled", () => {
    expect(
      isMcpServerSettled(row({ running: true, tool_count: 9, approval_state: "approved" })),
    ).toBe(true);
  });

  it("treats a connected server with genuinely zero tools as settled", () => {
    expect(
      isMcpServerSettled(row({ running: true, tool_count: 0, approval_state: "approved" })),
    ).toBe(true);
  });

  it("treats cached defs as settled even if the connection just dropped", () => {
    expect(
      isMcpServerSettled(row({ running: false, tool_count: 9, approval_state: "approved" })),
    ).toBe(true);
  });

  it("treats hash-drift pending_changes as settled (a real paused state, not staleness)", () => {
    expect(
      isMcpServerSettled(
        row({ running: true, tool_count: 0, approval_state: "pending_changes" }),
      ),
    ).toBe(true);
  });

  it("treats a recorded connect error as settled (terminal failure)", () => {
    expect(isMcpServerSettled(row({ error: "failed to spawn 'npx'" }))).toBe(true);
  });

  it("treats a user-disabled server as settled (never connects, by design)", () => {
    expect(isMcpServerSettled(row({ disabled: true }))).toBe(true);
  });

  it("treats the reinstall window (old baseline, stopped, empty cache) as NOT settled", () => {
    expect(
      isMcpServerSettled(row({ running: false, tool_count: 0, approval_state: "approved" })),
    ).toBe(false);
  });
});
