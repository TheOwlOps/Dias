/**
 * Phase 1 round-trip pin: an McpServerConfig carrying env + headers +
 * disabled_tools must survive parse → serialize byte-for-value equal.
 * Before Phase 1, `headers` only survived because the backend kept
 * stored headers when the field came back empty — the TS parser dropped
 * it. These helpers are what every config build/parse path uses now
 * (catalog templates, import preview, install, per-server PUT).
 */
import { describe, expect, it } from "vitest";
import { parseMcpServerConfig, serializeMcpServerConfig } from "./api";

const RAW = {
  command: "npx",
  args: ["-y", "@example/mcp-server", "--port", "8080"],
  env: { API_KEY: "secret-value", EMPTY_OK: "" },
  disabled: false,
  transport: "http",
  url: "https://mcp.example.com/sse",
  headers: { Authorization: "Bearer token-123", "X-Api-Key": "k-456" },
  disabled_tools: ["mcp_demo_delete_everything", "mcp_demo_send_money"],
};

describe("McpServerConfig headers + disabled_tools round-trip", () => {
  it("parse → serialize is byte-for-value equal for env+headers+disabled_tools", () => {
    const parsed = parseMcpServerConfig(RAW);
    const serialized = serializeMcpServerConfig(parsed);
    expect(serialized).toEqual(RAW);
    // Byte-level: identical JSON once key order is canonicalized by the
    // serializer's fixed emission order (same order as RAW above).
    expect(JSON.stringify(serialized)).toBe(JSON.stringify(RAW));
  });

  it("serialize → parse returns the identical config object", () => {
    const cfg = parseMcpServerConfig(RAW);
    expect(parseMcpServerConfig(serializeMcpServerConfig(cfg))).toEqual(cfg);
  });

  it("keeps headers and disabled_tools on a stdio config too", () => {
    const stdio = {
      command: "uvx",
      args: ["demo-server"],
      env: { TOKEN: "t" },
      disabled: true,
      headers: { "X-Trace": "1" },
      disabled_tools: ["mcp_demo_slow_tool"],
    };
    expect(serializeMcpServerConfig(parseMcpServerConfig(stdio))).toEqual(stdio);
  });

  it("omits absent headers/disabled_tools instead of inventing empty ones", () => {
    const minimal = { command: "npx", args: [], env: {}, disabled: false };
    const serialized = serializeMcpServerConfig(parseMcpServerConfig(minimal));
    expect(serialized).toEqual(minimal);
    expect("headers" in serialized).toBe(false);
    expect("disabled_tools" in serialized).toBe(false);
  });
});
