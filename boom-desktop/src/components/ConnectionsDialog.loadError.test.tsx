/** @vitest-environment jsdom */
/**
 * ConnectionsDialog load-error state (audit Q20): the summary line
 * is read through the STRICT status fetch, so a backend that cannot
 * be read at all must surface as a persistent banner + Retry button
 * under the header — not as silence, and not as a misleading
 * all-zero summary line. Contract pinned here:
 *  - first load rejects → banner + Retry visible, dialog title and
 *    subtitle intact, NO summary line;
 *  - Retry (with the read now succeeding) → banner gone, summary
 *    line present, and the chip + search query the user had already
 *    picked/typed are preserved (dialog state is not reset).
 *
 * lib/connectionStatus is mocked at the module level (the settle
 * test's pattern); lib/api + the per-route fetch mock mirror
 * ConnectionsDialog.test.tsx so the sections render for real.
 * Rendered without a LanguageProvider: `t` returns the i18n key
 * itself, so assertions target keys/structure.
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
vi.mock("../lib/connectionStatus", () => ({
  fetchConnectionStatus: vi.fn(async () => ({
    connectedConnectorIds: [],
    connectedChannelIds: [],
    connectorTotal: 0,
    channelTotal: 0,
    mcpEnabled: 0,
  })),
  fetchConnectionStatusStrict: vi.fn(),
}));

import { getChannels } from "../lib/api";
import { fetchConnectionStatusStrict } from "../lib/connectionStatus";
import { drainMcpReviews } from "../lib/mcpReviewBus";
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
    return jsonRes({ version: 1, entries: [] });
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

const GOOD_STATUS = {
  connectedConnectorIds: ["gmail"],
  connectedChannelIds: ["telegram"],
  connectorTotal: 22,
  channelTotal: 11,
  mcpEnabled: 0,
};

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

function chipByLabel(label: string): HTMLButtonElement {
  const btn = [...container.querySelectorAll("button")].find(
    (b) => b.textContent?.trim() === label,
  );
  if (!btn) throw new Error(`chip ${label} not found`);
  return btn as HTMLButtonElement;
}

function retryButton(): HTMLButtonElement | undefined {
  return [...container.querySelectorAll<HTMLButtonElement>("button")].find(
    (b) => b.textContent?.includes("common.retry"),
  );
}

/** The summary line is the only button carrying the summary keys. */
function summaryLine(): HTMLButtonElement | undefined {
  return [...container.querySelectorAll<HTMLButtonElement>("button")].find(
    (b) => b.textContent?.includes("connections.summaryChannels"),
  );
}

describe("ConnectionsDialog — load error + retry (Q20)", () => {
  it("first strict load fails → banner + Retry, title intact, no summary; Retry recovers and keeps chip + query", async () => {
    const strict = vi.mocked(fetchConnectionStatusStrict);
    strict.mockReset();
    strict.mockRejectedValueOnce(new Error("backend unreachable"));
    strict.mockResolvedValue(GOOD_STATUS);

    await renderDialog();

    // Banner with the actionable message + Retry button is up…
    expect(container.textContent).toContain("connections.loadError");
    expect(retryButton()).toBeTruthy();
    expect(container.querySelector('[role="alert"]')).toBeTruthy();
    // …the dialog's own title/subtitle are untouched…
    expect(container.querySelector("h1")?.textContent).toBe("connections.title");
    expect(container.textContent).toContain("connections.subtitle");
    // …and there is NO summary line (status stayed null — no
    // misleading all-zero counts).
    expect(summaryLine()).toBeUndefined();

    // The user picks a chip and types a query while the banner is up.
    await act(async () => {
      chipByLabel("connections.chipServices").click();
    });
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

    // Retry: strict read now succeeds.
    const btn = retryButton();
    if (!btn) throw new Error("retry button not found");
    await act(async () => {
      btn.click();
    });
    await act(async () => {});
    await act(async () => {});

    // Banner gone, summary line present with the real counts.
    expect(container.textContent).not.toContain("connections.loadError");
    expect(retryButton()).toBeUndefined();
    expect(summaryLine()).toBeTruthy();
    // Chip + query survived the retry (dialog never closed/reset).
    expect(chipByLabel("connections.chipServices").getAttribute("aria-pressed")).toBe("true");
    const inputAfter = container.querySelector<HTMLInputElement>('input[type="search"]');
    expect(inputAfter?.value).toBe("github");
    expect(onClose).not.toHaveBeenCalled();
    expect(strict.mock.calls.length).toBeGreaterThanOrEqual(2);
  });

  it("a poll failure after a good load keeps the old summary and shows the banner", async () => {
    vi.useFakeTimers();
    try {
      const strict = vi.mocked(fetchConnectionStatusStrict);
      strict.mockReset();
      strict.mockResolvedValueOnce(GOOD_STATUS);
      strict.mockRejectedValue(new Error("backend down"));

      await renderDialog();
      expect(summaryLine()).toBeTruthy();
      expect(container.textContent).not.toContain("connections.loadError");
      expect(retryButton()).toBeUndefined();

      // The 15s poll fires and the strict read now rejects.
      await act(async () => {
        await vi.advanceTimersByTimeAsync(15_000);
      });
      await act(async () => {});

      // Banner appears, but the last good summary stays on screen.
      expect(container.textContent).toContain("connections.loadError");
      expect(retryButton()).toBeTruthy();
      expect(summaryLine()).toBeTruthy();
    } finally {
      vi.useRealTimers();
    }
  });
});
