/** @vitest-environment jsdom */
/**
 * ConnectionsDialog (Connections Wave 1) — the one home for every
 * connection. Contract pinned here:
 *  - the dialog lists ALL connectors (22/22 from GET /api/connectors)
 *    as full-width rows and ALL channels (11/11) as channel cards;
 *  - the category chips filter the sections (services / channels);
 *  - the "Connected" chip (and the summary line, which jumps to it)
 *    shows only what is actually connected;
 *  - the dialog's single search box drives both sections;
 *  - backdrop click closes through the fade-out path (onClose).
 *
 * Rendered without a LanguageProvider: the context default `t`
 * returns the i18n key itself, so assertions target keys/structure.
 * lib/api is mocked at the module level for the channel leg (same
 * pattern as ChannelAccordion.test.tsx); the connector/tools legs go
 * through a per-route global fetch mock (Marketplace.test.tsx
 * pattern).
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../lib/api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../lib/api")>();
  return {
    ...actual,
    getChannels: vi.fn(),
    listBots: vi.fn(async () => []),
    getFacebookPersonalServer: vi.fn(async () => ({
      available: false,
      path: null,
      session_present: false,
    })),
    listMcpServers: vi.fn(async () => []),
    listSshHosts: vi.fn(async () => []),
    disconnectChannel: vi.fn(async () => {}),
    testChannel: vi.fn(async () => ({ ok: true, message: "ok" })),
    setChannelBinding: vi.fn(async () => {}),
  };
});
vi.mock("../lib/loginFlows", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../lib/loginFlows")>();
  return { ...actual, getLoginFlows: vi.fn(async () => []) };
});
vi.mock("../lib/zaloPersonal", () => ({
  checkBridgeRunning: vi.fn(async () => false),
  getZaloPersonalStatus: vi.fn(),
  getZaloPersonalQR: vi.fn(),
}));

import { getChannels } from "../lib/api";
import { drainMcpReviews, queueMcpReview } from "../lib/mcpReviewBus";
import type { ChannelStatus } from "../lib/types";
import { ConnectionsDialog } from "./ConnectionsDialog";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

const CONNECTOR_IDS = [
  "gmail", "gcalendar", "gdrive", "github", "spotify", "social",
  "places", "flightaware", "duffel", "ticketmaster", "health", "canva",
  "finances", "meta_ads", "shopify", "stripe", "tailscale", "email", "gsearchconsole", "ganalytics", "gads", "qbooks",
];

const CHANNEL_IDS = [
  "telegram", "discord", "slack", "whatsapp", "line", "zalo",
  "feishu", "messenger", "zalo-personal", "whatsapp-personal",
  "facebook-personal",
];

function channelRow(id: string, connected: boolean): ChannelStatus {
  return {
    id,
    name: id,
    state: connected ? "connected" : "not-configured",
    detail: null,
    connected,
    bot_id: null,
    auto_reply: false,
    risk_acknowledged: false,
    risk_acknowledged_at: null,
  };
}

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

const fetchMock = vi.fn(async (input: unknown) => {
  const url = String(input);
  if (url.includes("/api/connectors")) {
    return jsonRes({
      connectors: CONNECTOR_IDS.map((id) => ({
        id,
        name: id,
        description: `${id} description`,
        connected: id === "gmail",
      })),
    });
  }
  if (url.includes("/api/mcp/catalog")) {
    return jsonRes({
      version: 1,
      entries: [
        {
          id: "demo-mcp",
          name: "Demo MCP",
          publisher: "Boom",
          verified: true,
          featured: true,
          category: "test",
          description: "Demo catalog server",
          license: "MIT",
          key_badge: "keyless",
          transport: "stdio",
          version: "1.0.0",
          config_template: { command: "npx", args: ["-y", "demo-mcp"] },
          required_secrets: [],
          risk_notes: [],
        },
      ],
    });
  }
  if (url.includes("/api/tools")) {
    return jsonRes({
      tools: [
        { name: "gmail_list_messages", description: "List mail", group: "gmail" },
        { name: "github_list_repos", description: "List repos", group: "github" },
      ],
      count: 2,
    });
  }
  return jsonRes({});
});

let container: HTMLDivElement;
let root: Root;
let onClose: ReturnType<typeof vi.fn>;

beforeEach(() => {
  vi.mocked(getChannels).mockResolvedValue(
    CHANNEL_IDS.map((id) => channelRow(id, id === "telegram")),
  );
  vi.stubGlobal("fetch", fetchMock);
  fetchMock.mockClear();
  onClose = vi.fn();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  drainMcpReviews();
  await act(async () => {
    root.unmount();
  });
  container.remove();
  vi.unstubAllGlobals();
});

async function renderDialog() {
  await act(async () => {
    root.render(<ConnectionsDialog onClose={onClose} />);
  });
  await act(async () => {});
  await act(async () => {});
}

async function renderDialogFocused(focus: "mcp" | "ssh") {
  await act(async () => {
    root.render(<ConnectionsDialog onClose={onClose} initialFocus={focus} />);
  });
  await act(async () => {});
  await act(async () => {});
}

function connectorRows(): HTMLElement[] {
  return [...container.querySelectorAll<HTMLElement>('[data-testid^="connector-card-"]')];
}

function channelCards(): HTMLElement[] {
  return [...container.querySelectorAll<HTMLElement>('[data-testid^="channel-card-"]')];
}

function chipByLabel(label: string): HTMLButtonElement {
  const btn = [...container.querySelectorAll("button")].find(
    (b) => b.textContent?.trim() === label,
  );
  if (!btn) throw new Error(`chip ${label} not found`);
  return btn as HTMLButtonElement;
}

describe("ConnectionsDialog", () => {
  it("lists all 22 connectors as rows and all 11 channels", async () => {
    await renderDialog();
    expect(connectorRows().length).toBe(22);
    expect(channelCards().length).toBe(11);
    // The summary line is present and reports through the keys.
    const summary = [...container.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("connections.connectedLabel"),
    );
    expect(summary).toBeTruthy();
  });

  it("services chip hides the channels section, channels chip hides services", async () => {
    await renderDialog();
    await act(async () => {
      chipByLabel("connections.chipServices").click();
    });
    expect(channelCards().length).toBe(0);
    expect(connectorRows().length).toBe(22);
    await act(async () => {
      chipByLabel("channels.header").click();
    });
    expect(connectorRows().length).toBe(0);
    expect(channelCards().length).toBe(11);
  });

  it("connected chip shows only the connected connector and channel", async () => {
    await renderDialog();
    await act(async () => {
      chipByLabel("connections.connectedLabel").click();
    });
    const rows = connectorRows();
    expect(rows.length).toBe(1);
    expect(rows[0].dataset.testid).toBe("connector-card-gmail");
    const cards = channelCards();
    expect(cards.length).toBe(1);
    expect(cards[0].dataset.testid).toBe("channel-card-telegram");
  });

  it("the dialog search box filters both sections", async () => {
    await renderDialog();
    const input = container.querySelector<HTMLInputElement>('input[type="search"]');
    if (!input) throw new Error("search input not found");
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(
        HTMLInputElement.prototype,
        "value",
      )?.set;
      setter?.call(input, "github");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => {});
    const rows = connectorRows();
    expect(rows.length).toBe(1);
    expect(rows[0].dataset.testid).toBe("connector-card-github");
    expect(channelCards().length).toBe(0);
  });

  it("backdrop click closes via onClose", async () => {
    await renderDialog();
    const backdrop = container.querySelector<HTMLElement>('[role="dialog"]');
    if (!backdrop) throw new Error("dialog not found");
    await act(async () => {
      backdrop.click();
    });
    // The fade-out path defers onClose by ~140ms.
    await act(async () => {
      await new Promise((r) => setTimeout(r, 200));
    });
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});

describe("ConnectionsDialog — MCP & SSH sections (Wave 2)", () => {
  it("all mode composes channels + services + MCP catalog + SSH", async () => {
    await renderDialog();
    expect(connectorRows().length).toBe(22);
    expect(channelCards().length).toBe(11);
    // The MCP catalog card renders under the services.
    expect(container.textContent).toContain("Demo MCP");
    // The SSH section heading renders below it.
    expect(container.textContent).toContain("marketplace.ssh.title");
  });

  it("mcp chip shows the section with its own search; the dialog search hides", async () => {
    await renderDialog();
    await act(async () => {
      chipByLabel("mcp.title").click();
    });
    await act(async () => {});
    expect(container.textContent).toContain("Demo MCP");
    expect(connectorRows().length).toBe(0);
    // The dialog's own search is gone; the section's searches remain:
    // the catalog filter plus the Official Registry search
    // (plugin-install wave added the second one on purpose).
    const inputs = container.querySelectorAll('input[type="search"]');
    expect(inputs.length).toBe(2);
    expect(inputs[0].getAttribute("aria-label")).toBe(
      "marketplace.searchPlugins",
    );
    expect(inputs[1].getAttribute("aria-label")).toBe("mcp.registry.title");
  });

  it("ssh chip shows SSH hosts with no search box at all", async () => {
    await renderDialog();
    await act(async () => {
      chipByLabel("marketplace.ssh.title").click();
    });
    await act(async () => {});
    expect(container.textContent).toContain("marketplace.ssh.title");
    expect(container.querySelectorAll('input[type="search"]').length).toBe(0);
    expect(connectorRows().length).toBe(0);
  });

  it("a queued deeplink review surfaces as the review modal on the MCP section", async () => {
    // App.tsx's boom:// handler: preview queued on the bus, dialog
    // opened with focus "mcp" — no Marketplace involved.
    queueMcpReview({
      dialect: "mcpServers-json",
      servers: [
        { name: "deeplink-srv", config: { command: "npx", args: ["-y", "deeplink-srv"], env: {}, disabled: false } },
      ],
      warnings: [],
      blocked: [],
    });
    await renderDialogFocused("mcp");
    // The mandatory review modal is up, naming the queued server.
    expect(container.textContent).toContain("deeplink-srv");
    const overlays = container.querySelectorAll(".fixed.inset-0");
    // Dialog root + the review modal root.
    expect(overlays.length).toBe(2);
  });
});

describe("ConnectionsDialog — nested overlay discipline", () => {
  it("Escape closes a nested channel connect dialog, not the ConnectionsDialog", async () => {
    // This suite's shared fixture has telegram connected; the
    // connect-dialog flow needs it not-configured.
    vi.mocked(getChannels).mockResolvedValue(
      CHANNEL_IDS.map((id) => channelRow(id, false)),
    );
    await renderDialog();
    // Telegram is a plain generic channel: its card's single
    // Connect button opens the token connect dialog directly.
    const card = container.querySelector('[data-testid="channel-card-telegram"]');
    if (!card) throw new Error("telegram card not found");
    const connectBtn = [...card.querySelectorAll<HTMLButtonElement>("button")].find(
      (b) => b.textContent?.includes("channels.connect"),
    );
    if (!connectBtn) throw new Error("connect button not found");
    await act(async () => {
      connectBtn.click();
    });
    await act(async () => {});
    expect(container.querySelector("#channel-token")).toBeTruthy();

    // Escape must dismiss ONLY the nested dialog. The nested dialog
    // closes through the fade-out path, which defers its unmount by
    // ~200ms (house closing pattern).
    await act(async () => {
      window.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true }),
      );
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 280));
    });
    expect(container.querySelector("#channel-token")).toBeNull();
    expect(container.querySelector('[role="dialog"]')).toBeTruthy();
    expect(onClose).not.toHaveBeenCalled();
  });
});
