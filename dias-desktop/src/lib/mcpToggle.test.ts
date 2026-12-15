/**
 * Regression tests for the McpServers per-tool toggle save path
 * (Phase 1 review fixes):
 *
 * 1. `disabled_tools` must carry RAW server-side tool names. The
 *    backend compares the persisted values against the server's own
 *    tool names (`d.tool`); the previous payload built Dias names
 *    (`mcp_<server>_<tool>`), which never match — disabled tools
 *    stayed served/callable after reload (fail-open).
 * 2. `configFromStatus` must resend stored header KEYS as
 *    key → "" (exactly like env), or the backend's keep-on-empty
 *    merge has nothing to restore and a toggle save wipes the
 *    server's stored HTTP headers.
 * 3. The Facebook-Personal register() path rebuilds EVERY existing
 *    server through the same `configFromStatus(s, s.disabled_tools)`
 *    call before its whole-config PUT — that rebuild must preserve
 *    headers, env and disabled_tools, or one registration silently
 *    wipes every other server's stored headers and re-enables tools
 *    the user disabled.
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
  disabled_tools: ["danger_tool"],
  disabled: false,
  running: true,
  tool_count: 2,
  error: null,
  stream_connected: true,
  tools_dirty: false,
  recent_log: [],
  approval_state: "approved",
  verified: false,
  update_available: false,
};

const TOOLS: McpServerTool[] = [
  {
    name: "delete_everything",
    dias_name: "mcp_demo_delete_everything",
    description: "dangerous",
    disabled: false,
  },
  {
    name: "send_money",
    dias_name: "mcp_demo_send_money",
    description: "also dangerous",
    disabled: true,
  },
  {
    name: "list_items",
    dias_name: "mcp_demo_list_items",
    description: "harmless",
    disabled: false,
  },
];

describe("nextDisabledTools — toggle save sends RAW tool names", () => {
  it("toggling a tool off yields its raw name, never its dias_name", () => {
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

describe("configFromStatus — Facebook-Personal register() rebuild path", () => {
  it("preserves headers, env and disabled_tools of an unrelated http server", () => {
    // The exact builder register() runs for every existing server:
    // configFromStatus(s, s.disabled_tools).
    const other: McpServerStatus = {
      ...STATUS,
      name: "other",
      transport: "http",
      url: "https://mcp.other.example/mcp",
      env_keys: ["K"],
      header_keys: ["Authorization"],
      disabled_tools: ["danger_tool"],
    };
    const cfg = configFromStatus(other, other.disabled_tools);
    expect(cfg.headers).toEqual({ Authorization: "" });
    expect(cfg.env).toEqual({ K: "" });
    expect(cfg.disabled_tools).toEqual(["danger_tool"]);
    expect(cfg.transport).toBe("http");
    expect(cfg.url).toBe("https://mcp.other.example/mcp");
  });

  it("the shared STATUS fixture's disabled_tools pass through unchanged", () => {
    const cfg = configFromStatus(STATUS, STATUS.disabled_tools);
    expect(cfg.disabled_tools).toEqual(["danger_tool"]);
  });
});

describe("configFromStatus — C5: a stdio server's url survives a toggle save", () => {
  it("preserves url for a stdio server whose status reports one", () => {
    const status: McpServerStatus = {
      name: "dual",
      command: "npx",
      args: ["-y", "pkg@1.0.0"],
      transport: "stdio",
      url: "https://example.com/mcp",
      env_keys: [],
      header_keys: [],
      disabled_tools: [],
      disabled: false,
      running: true,
      tool_count: 1,
      error: null,
      stream_connected: false,
      tools_dirty: false,
      recent_log: [],
      approval_state: "approved",
      verified: false,
      update_available: false,
    };
    const cfg = configFromStatus(status, []);
    expect(cfg.url).toBe("https://example.com/mcp");
    expect(cfg.command).toBe("npx");
  });

  it("still omits url entirely when the status carries none", () => {
    const bare: McpServerStatus = {
      ...STATUS,
      transport: "stdio",
      command: "npx",
      args: ["-y", "demo"],
      url: "",
    };
    const cfg = configFromStatus(bare, []);
    expect("url" in cfg).toBe(false);
  });
});
