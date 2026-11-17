/**
 * Tests for the MCP add/edit form's pure helpers (Wave 1).
 */
import { describe, expect, it } from "vitest";
import type { McpServerStatus } from "./types";
import {
  buildFromForm,
  emptyMcpForm,
  formFromStatus,
  parseArgsText,
  parseKeyValueText,
} from "./mcpForm";

describe("parseArgsText", () => {
  it("splits lines and drops blanks", () => {
    expect(parseArgsText("  -y\n\n pkg@1.0 \n")).toEqual(["-y", "pkg@1.0"]);
  });
  it("keeps an argument containing spaces whole", () => {
    expect(parseArgsText("echo hello world")).toEqual(["echo hello world"]);
  });
});

const errOf = (r: ReturnType<typeof parseKeyValueText>): string =>
  "error" in r ? r.error : "";

describe("parseKeyValueText", () => {
  it("parses KEY=value lines incl. blank (keep-secret) values", () => {
    const r = parseKeyValueText("A=1\nB=\nC=x=y", "env");
    expect(r).toEqual({ values: { A: "1", B: "", C: "x=y" } });
  });
  it("rejects a line without =", () => {
    expect(errOf(parseKeyValueText("JUSTKEY", "env"))).toContain("JUSTKEY");
  });
  it("rejects an empty key", () => {
    expect(errOf(parseKeyValueText("=v", "headers"))).not.toBe("");
  });
  it("rejects duplicate keys instead of silently overwriting", () => {
    expect(errOf(parseKeyValueText("A=1\nA=2", "env"))).toContain("duplicate");
  });
});

describe("buildFromForm", () => {
  it("builds a stdio config", () => {
    const s = { ...emptyMcpForm(), name: "fs", command: "npx", argsText: "-y\npkg@2.2.0", envText: "TOKEN=" };
    const r = buildFromForm(s, { requireName: true });
    expect(r).toEqual({
      ok: true,
      name: "fs",
      config: {
        command: "npx",
        args: ["-y", "pkg@2.2.0"],
        env: { TOKEN: "" },
        disabled: false,
      },
    });
  });
  it("requires a name in add mode only", () => {
    const s = { ...emptyMcpForm(), command: "npx" };
    expect(buildFromForm(s, { requireName: true })).toMatchObject({ ok: false, error: "name-required" });
    expect(buildFromForm(s, { requireName: false })).toMatchObject({ ok: true });
  });
  it("requires a command for stdio", () => {
    const s = { ...emptyMcpForm(), name: "x" };
    expect(buildFromForm(s, { requireName: true })).toMatchObject({ ok: false, error: "command-required" });
  });
  it("builds a remote config with the sse transport kept", () => {
    const s = { ...emptyMcpForm(), name: "r", transport: "sse" as const, url: "https://x.test/sse", headersText: "Authorization=" };
    const r = buildFromForm(s, { requireName: true });
    expect(r.ok && r.config).toEqual({
      command: "",
      args: [],
      env: {},
      url: "https://x.test/sse",
      transport: "sse",
      headers: { Authorization: "" },
      disabled: false,
    });
  });
  it("rejects non-http(s) URLs", () => {
    const s = { ...emptyMcpForm(), name: "r", transport: "http" as const, url: "ftp://x.test/mcp" };
    expect(buildFromForm(s, { requireName: true })).toMatchObject({ ok: false, error: "url-invalid" });
  });
  it("carries disabled_tools over in edit mode", () => {
    const s = { ...emptyMcpForm(), command: "npx" };
    const r = buildFromForm(s, { requireName: false, disabledTools: ["a", "b"] });
    expect(r.ok && r.config.disabled_tools).toEqual(["a", "b"]);
  });
});

function status(overrides: Partial<McpServerStatus>): McpServerStatus {
  return {
    name: "s",
    command: "",
    args: [],
    env_keys: [],
    disabled: false,
    running: false,
    approval_state: "approved",
    verified: false,
    update_available: false,
    transport: "stdio",
    url: "",
    header_keys: [],
    disabled_tools: [],
    tool_count: 0,
    error: null,
    stream_connected: false,
    tools_dirty: false,
    recent_log: [],
    ...overrides,
  };
}

describe("formFromStatus", () => {
  it("seeds env lines as KEY= (keep-stored) and maps stdio fields", () => {
    const f = formFromStatus(
      status({ command: "npx", args: ["-y", "pkg@1.0.0"], env_keys: ["API_KEY", "REGION"] }),
    );
    expect(f.transport).toBe("stdio");
    expect(f.command).toBe("npx");
    // The status row carries the real args; the form edits them.
    expect(f.argsText).toBe("-y\npkg@1.0.0");
    expect(f.envText).toBe("API_KEY=\nREGION=");
  });
  it("maps a remote server to url + header lines", () => {
    const f = formFromStatus(
      status({
        transport: "sse",
        url: "https://x.test/sse",
        header_keys: ["Authorization"],
      }),
    );
    expect(f.transport).toBe("sse");
    expect(f.url).toBe("https://x.test/sse");
    expect(f.headersText).toBe("Authorization=");
  });
});
