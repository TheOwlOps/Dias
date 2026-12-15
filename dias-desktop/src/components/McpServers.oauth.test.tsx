/** @vitest-environment jsdom */
/**
 * OAuth connect surface of the installed-servers list: hosted
 * remote rows render their auth state as a quiet status line plus
 * ONE primary action (Connect / Reconnect / credentials form),
 * following the McpServers.test.tsx pattern (api mocked, fake
 * timers, `t` returns the i18n key itself).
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
    deleteMcpServer: vi.fn(async () => {}),
    refreshMcpServer: vi.fn(async () => 0),
    getMcpOAuthUrl: vi.fn(),
    postMcpOAuthClient: vi.fn(async () => {}),
  };
});

vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn(async () => {}),
}));

import {
  getMcpOAuthUrl,
  listMcpServers,
  postMcpOAuthClient,
} from "../lib/api";
import type { McpServerStatus } from "../lib/types";
import { McpServers } from "./McpServers";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

const HOSTED: McpServerStatus = {
  name: "Figma",
  command: "",
  args: [],
  transport: "http",
  url: "https://mcp.figma.com/mcp",
  env_keys: [],
  header_keys: [],
  disabled_tools: [],
  disabled: false,
  running: false,
  tool_count: 0,
  error: "mcp: server 'Figma' failed to start: initialize failed: HTTP 401",
  stream_connected: false,
  tools_dirty: false,
  recent_log: [],
  approval_state: "approved",
  verified: false,
  update_available: false,
};

const NEEDS_CONNECT: McpServerStatus = {
  ...HOSTED,
  error: "mcp: server 'Figma' is waiting for its vendor sign-in — open Connections → MCP servers and choose Connect",
  auth: { kind: "oauth", state: "needs_connect", client_configured: false },
};

const NEEDS_CLIENT: McpServerStatus = {
  ...HOSTED,
  name: "HubSpot",
  url: "https://mcp.hubspot.com",
  auth: { kind: "oauth", state: "needs_client", client_configured: false },
};

const CONNECTED: McpServerStatus = {
  ...NEEDS_CONNECT,
  running: true,
  tool_count: 12,
  error: null,
  auth: { kind: "oauth", state: "connected", client_configured: true },
};

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.useFakeTimers();
  vi.mocked(listMcpServers).mockReset();
  vi.mocked(getMcpOAuthUrl).mockReset();
  vi.mocked(postMcpOAuthClient).mockReset();
  vi.mocked(postMcpOAuthClient).mockResolvedValue(undefined);
  vi.stubGlobal("open", vi.fn());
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
  vi.unstubAllGlobals();
});

async function mount() {
  await act(async () => {
    root.render(<McpServers />);
  });
  await act(async () => {});
}

async function poll(ms: number) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

const text = () => container.textContent ?? "";

function button(label: string): HTMLButtonElement {
  const btn = [...container.querySelectorAll("button")].find(
    (b) => b.textContent === label,
  );
  if (!btn) throw new Error(`button not found: ${label}`);
  return btn as HTMLButtonElement;
}

async function click(label: string) {
  await act(async () => {
    button(label).click();
  });
  await act(async () => {});
}

function setInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(
    window.HTMLInputElement.prototype,
    "value",
  )!.set!;
  setter.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

describe("McpServers OAuth states", () => {
  it("needs_connect renders the quiet line + Connect, never the raw 401", async () => {
    vi.mocked(listMcpServers).mockResolvedValue([NEEDS_CONNECT]);
    await mount();
    expect(text()).toContain("mcp.oauth.needsConnect");
    expect(text()).not.toContain("HTTP 401");
    expect(button("mcp.oauth.connect")).toBeTruthy();
  });

  it("Connect opens the authorize URL, waits, and lands on the connected chip", async () => {
    vi.mocked(listMcpServers).mockResolvedValue([NEEDS_CONNECT]);
    vi.mocked(getMcpOAuthUrl).mockResolvedValue(
      "https://vendor.example/authorize?client_id=x",
    );
    await mount();
    await click("mcp.oauth.connect");
    expect(getMcpOAuthUrl).toHaveBeenCalledWith("Figma");
    expect(text()).toContain("mcp.oauth.waiting");

    // The callback lands: the next poll serves the connected row
    // and the waiting state clears.
    vi.mocked(listMcpServers).mockResolvedValue([CONNECTED]);
    await poll(3_000);
    expect(text()).toContain("mcp.oauth.connected");
    expect(text()).not.toContain("mcp.oauth.waiting");
  });

  it("needs_client opens the credentials form and saves through the API", async () => {
    vi.mocked(listMcpServers).mockResolvedValue([NEEDS_CLIENT]);
    await mount();
    expect(text()).toContain("mcp.oauth.needsClient");
    await click("mcp.oauth.addClient");
    expect(text()).toContain("mcp.oauth.clientHint");
    expect(text()).toContain("/api/mcp/oauth/callback");

    const inputs = [...container.querySelectorAll("input")];
    expect(inputs.length).toBe(2);
    await act(async () => {
      setInputValue(inputs[0] as HTMLInputElement, "cid-123");
      setInputValue(inputs[1] as HTMLInputElement, "shh-value");
    });
    await click("mcp.oauth.saveClient");
    expect(postMcpOAuthClient).toHaveBeenCalledWith("HubSpot", "cid-123", "shh-value");
  });

  it("connected renders the signed-in chip and no Connect action", async () => {
    vi.mocked(listMcpServers).mockResolvedValue([CONNECTED]);
    await mount();
    expect(text()).toContain("mcp.oauth.connected");
    const labels = [...container.querySelectorAll("button")].map((b) => b.textContent);
    expect(labels).not.toContain("mcp.oauth.connect");
    expect(labels).not.toContain("mcp.oauth.reconnect");
  });
});
