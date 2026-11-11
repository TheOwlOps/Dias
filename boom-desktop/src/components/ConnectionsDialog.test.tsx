/** @vitest-environment jsdom */
/**
 * ConnectionsDialog (Connections Wave 1) — the one home for every
 * connection. Contract pinned here:
 *  - the dialog lists ALL connectors (18/18 from GET /api/connectors)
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
import type { ChannelStatus } from "../lib/types";
import { ConnectionsDialog } from "./ConnectionsDialog";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

const CONNECTOR_IDS = [
  "gmail", "gcalendar", "gdrive", "github", "spotify", "social",
  "places", "flightaware", "duffel", "ticketmaster", "health", "canva",
  "finances", "meta_ads", "shopify", "stripe", "tailscale", "email",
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
  it("lists all 18 connectors as rows and all 11 channels", async () => {
    await renderDialog();
    expect(connectorRows().length).toBe(18);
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
    expect(connectorRows().length).toBe(18);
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
