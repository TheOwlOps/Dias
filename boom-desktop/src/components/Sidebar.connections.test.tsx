/** @vitest-environment jsdom */
/**
 * Sidebar Connections entry (Connections Wave 1, DESIGN §5.1):
 *  - the expanded footer gains a full-width "Connections" pill above
 *    the Marketplace/Settings row, carrying the favicon strip of
 *    connected services (connectors first, then channels, max 5
 *    marks, the rest folded into the overflow);
 *  - the collapsed rail gains a Plug icon-button with a count badge;
 *  - both fire onOpenConnections (arrow-wrapped, so no MouseEvent
 *    leaks into the opener as a focus argument).
 *
 * Rendered without a LanguageProvider: `t` returns the i18n key.
 * Statuses ride a per-route global fetch mock.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import Sidebar from "./Sidebar";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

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

const CONNECTED_CONNECTORS = ["gmail", "github"];
const ALL_CONNECTORS = ["gmail", "github", "spotify", "email"];

function channelFixture(id: string, connected: boolean) {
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

const fetchMock = vi.fn(async (input: unknown) => {
  const url = String(input);
  if (url.includes("/api/connectors")) {
    return jsonRes({
      connectors: ALL_CONNECTORS.map((id) => ({
        id,
        name: id,
        connected: CONNECTED_CONNECTORS.includes(id),
      })),
    });
  }
  if (url.includes("/api/channels")) {
    return jsonRes({
      channels: [channelFixture("telegram", true), channelFixture("discord", false)],
    });
  }
  if (url.includes("/api/approvals")) {
    return jsonRes({ pending: [], grants: [], broker_timeout_secs: null });
  }
  if (url.includes("/api/tickets")) return jsonRes({ tickets: [] });
  return jsonRes({});
});

let container: HTMLDivElement;
let root: Root;
let onOpenConnections: ReturnType<typeof vi.fn>;

beforeEach(() => {
  vi.stubGlobal("fetch", fetchMock);
  fetchMock.mockClear();
  onOpenConnections = vi.fn();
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

async function renderSidebar(collapsed: boolean) {
  await act(async () => {
    root.render(
      <Sidebar
        collapsed={collapsed}
        onToggle={() => {}}
        bots={[]}
        activeBotId={null}
        onSelectBot={() => {}}
        groups={[]}
        groupPreviews={{}}
        activeGroupId={null}
        onSelectGroup={() => {}}
        onNewChat={() => {}}
        onCreateGroup={() => {}}
        onOpenSettings={() => {}}
        onOpenMarketplace={() => {}}
        onOpenConnections={onOpenConnections}
        onBotsChanged={() => {}}
      />,
    );
  });
  await act(async () => {});
  await act(async () => {});
}

/** Flush until the async connection-status fetch lands (the strip /
 *  badge render only once it resolves), or give up after N rounds. */
async function flushUntil(selector: string): Promise<boolean> {
  for (let i = 0; i < 30; i++) {
    if (container.querySelector(selector)) return true;
    await act(async () => {});
  }
  return container.querySelector(selector) !== null;
}

describe("Sidebar Connections entry", () => {
  it("expanded pill shows the favicon strip of connected services and opens the dialog", async () => {
    await renderSidebar(false);
    await flushUntil(".connections-strip");
    const pill = container.querySelector<HTMLButtonElement>(
      'button[aria-label="connections.title"]',
    );
    if (!pill) throw new Error("connections pill not found");
    const strip = pill.querySelector(".connections-strip");
    if (!strip) throw new Error("favicon strip not rendered");
    // gmail + github (connectors) + telegram (channel) = 3 marks, no overflow.
    expect(strip.childElementCount).toBe(3);
    await act(async () => {
      pill.click();
    });
    expect(onOpenConnections).toHaveBeenCalledTimes(1);
    // Arrow-wrapped: the opener receives no MouseEvent as focus.
    expect(onOpenConnections.mock.calls[0].length).toBe(0);
  });

  it("collapsed rail shows a Plug button with the connected count badge", async () => {
    await renderSidebar(true);
    await flushUntil(".connections-count-badge");
    const btn = container.querySelector<HTMLButtonElement>(
      'button[aria-label="connections.title"]',
    );
    if (!btn) throw new Error("collapsed connections button not found");
    const badge = btn.querySelector(".connections-count-badge");
    if (!badge) throw new Error("count badge not rendered");
    expect(badge.textContent).toBe("3");
    await act(async () => {
      btn.click();
    });
    expect(onOpenConnections).toHaveBeenCalledTimes(1);
  });
});
