/**
 * Regression tests for the McpServers per-tool toggle save path
 * (Phase 1 review fixes):
 *
 * 1. `disabled_tools` must carry RAW server-side tool names. The
 *    backend compares the persisted values against the server's own
 *    tool names (`d.tool`); the previous payload built Boom names
 *    (`mcp_<server>_<tool>`), which never match — disabled tools
 *    stayed served/callable after reload (fail-open).
 * 2. `configFromStatus` must resend stored header KEYS as
 *    key → "" (exactly like env), or the backend's keep-on-empty
 *    merge has nothing to restore and a toggle save wipes the
 *    server's stored HTTP headers.
 */
import { describe, expect, it } from "vitest";
import { configFromStatus, nextDisabledTools } from "./mcpToggle";
import type { McpServerStatus, McpServerTool } from "./types";

const STATUS: McpServerStatus = {
  name: "demo",
  command: "",
  args: [],
  transport: "http",
  url: "https://mcp.example.com/sse",
  env_keys: ["API_KEY"],
  header_keys: ["Authorization"],
  disabled: false,
  running: true,
  tool_count: 2,
  error: null,
  stream_connected: true,
  tools_dirty: false,
  recent_log: [],
  approval_state: "approved",
};

const TOOLS: McpServerTool[] = [
  {
    name: "delete_everything",
    boom_name: "mcp_demo_delete_everything",
    description: "dangerous",
    disabled: false,
  },
  {
    name: "send_money",
    boom_name: "mcp_demo_send_money",
    description: "also dangerous",
    disabled: true,
  },
  {
    name: "list_items",
    boom_name: "mcp_demo_list_items",
    description: "harmless",
    disabled: false,
  },
];

describe("nextDisabledTools — toggle save sends RAW tool names", () => {
  it("toggling a tool off yields its raw name, never its boom_name", () => {
    const toggled = TOOLS[0]; // delete_everything, currently enabled
    const payload = nextDisabledTools(TOOLS, toggled);
    // send_money was already disabled and stays in the payload, also raw.
    expect(payload).toEqual(["delete_everything", "send_money"]);
    expect(payload).not.toContain("mcp_demo_delete_everything");
    expect(payload).not.toContain("mcp_demo_send_money");
  });

  it("toggling a disabled tool back on removes its raw name", () => {
    const toggled = TOOLS[1]; // send_money, currently disabled
    expect(nextDisabledTools(TOOLS, toggled)).toEqual([]);
  });

  it("the full config passed to saveMcpServer carries raw disabled_tools", () => {
    const cfg = configFromStatus(STATUS, nextDisabledTools(TOOLS, TOOLS[0]));
    expect(cfg.disabled_tools).toEqual(["delete_everything", "send_money"]);
  });
});

describe("configFromStatus — toggle save preserves headers like env", () => {
  it("resends header_keys and env_keys as key → \"\" and drops nothing else", () => {
    const cfg = configFromStatus(STATUS, ["delete_everything"]);
    expect(cfg.headers).toEqual({ Authorization: "" });
    expect(cfg.env).toEqual({ API_KEY: "" });
    expect(cfg.command).toBe(STATUS.command);
    expect(cfg.args).toEqual(STATUS.args);
    expect(cfg.disabled).toBe(STATUS.disabled);
    expect(cfg.transport).toBe("http");
    expect(cfg.url).toBe(STATUS.url);
    expect(cfg.disabled_tools).toEqual(["delete_everything"]);
  });

  it("a server with no stored headers/env gets empty maps, not invented keys", () => {
    const bare: McpServerStatus = {
      ...STATUS,
      transport: "stdio",
      command: "npx",
      args: ["-y", "demo"],
      url: "",
      env_keys: [],
      header_keys: [],
    };
    const cfg = configFromStatus(bare, []);
    expect(cfg.headers).toEqual({});
    expect(cfg.env).toEqual({});
    expect(cfg.command).toBe("npx");
    expect(cfg.args).toEqual(["-y", "demo"]);
    expect("transport" in cfg).toBe(false);
    expect("url" in cfg).toBe(false);
  });
});
