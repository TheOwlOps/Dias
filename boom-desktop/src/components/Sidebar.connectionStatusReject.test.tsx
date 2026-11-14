/** @vitest-environment jsdom */
/**
 * useConnectionStatus rejection hardening (approved follow-up to the
 * small-followups wave): every leg inside fetchConnectionStatus
 * catches its own failure, but its post-Promise.all mapping is not
 * protected, so the whole read CAN reject. The Sidebar hook must
 * degrade to its empty state (status null — exactly what renders
 * before any successful fetch: no favicon strip, no count badge)
 * instead of leaving an unhandled rejection.
 *
 * fetchConnectionStatus is mocked at the module seam; the rest of
 * the Sidebar's mount traffic rides the same per-route global fetch
 * mock as Sidebar.connections.test.tsx. Rendered without a
 * LanguageProvider: `t` returns the i18n key.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import Sidebar from "./Sidebar";
import { fetchConnectionStatus, type ConnectionStatus } from "../lib/connectionStatus";

vi.mock("../lib/connectionStatus", () => ({
  fetchConnectionStatus: vi.fn(),
}));

const fetchStatusMock = vi.mocked(fetchConnectionStatus);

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

const fetchMock = vi.fn(async (input: unknown) => {
  const url = String(input);
  if (url.includes("/api/approvals")) {
    return jsonRes({ pending: [], grants: [], broker_timeout_secs: null });
  }
  if (url.includes("/api/tickets")) return jsonRes({ tickets: [] });
  return jsonRes({});
});

const ONE_CONNECTOR_STATUS: ConnectionStatus = {
  connectedConnectorIds: ["gmail"],
  connectedChannelIds: [],
  connectorTotal: 1,
  channelTotal: 0,
  mcpEnabled: 0,
};

let container: HTMLDivElement;
let root: Root;
let unhandled: unknown[];
let onUnhandled: (reason: unknown) => void;

beforeEach(() => {
  vi.stubGlobal("fetch", fetchMock);
  fetchMock.mockClear();
  fetchStatusMock.mockReset();
  unhandled = [];
  onUnhandled = (reason: unknown) => {
    unhandled.push(reason);
  };
  process.on("unhandledRejection", onUnhandled);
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
  process.removeListener("unhandledRejection", onUnhandled);
});

function sidebarElement(connectionsOpen: boolean) {
  return (
    <Sidebar
      collapsed={false}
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
      onOpenConnections={() => {}}
      onBotsChanged={() => {}}
      connectionsOpen={connectionsOpen}
    />
  );
}

async function renderSidebar(connectionsOpen: boolean) {
  await act(async () => {
    root.render(sidebarElement(connectionsOpen));
  });
  await act(async () => {});
  await act(async () => {});
}

/** Let queued microtasks AND the runtime's unhandled-rejection
 *  reporting tick settle, so an unhandled rejection — if the hook
 *  left one — has actually fired before we assert on it. */
async function settleFully() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
  await act(async () => {});
}

function expectEmptyStatusSurface() {
  const pill = container.querySelector<HTMLButtonElement>(
    'button[aria-label="connections.title"]',
  );
  if (!pill) throw new Error("connections pill not found");
  expect(pill.querySelector(".connections-strip")).toBeNull();
  expect(pill.querySelector(".connections-count-badge")).toBeNull();
}

describe("Sidebar useConnectionStatus rejection", () => {
  it("mount fetch rejects → settles on the empty state, no unhandled rejection", async () => {
    fetchStatusMock.mockRejectedValue(new Error("status mapping exploded"));
    await renderSidebar(false);
    await settleFully();
    expect(fetchStatusMock).toHaveBeenCalled();
    expectEmptyStatusSurface();
    expect(unhandled).toEqual([]);
  });

  it("dialog-close refetch rejects → status degrades to the empty state, no unhandled rejection", async () => {
    fetchStatusMock.mockResolvedValueOnce(ONE_CONNECTOR_STATUS);
    await renderSidebar(true);
    // The successful mount read rendered the strip (1 mark).
    const pill = container.querySelector<HTMLButtonElement>(
      'button[aria-label="connections.title"]',
    );
    if (!pill) throw new Error("connections pill not found");
    if (!pill.querySelector(".connections-strip")) {
      throw new Error("favicon strip not rendered after successful fetch");
    }
    // Closing the dialog refetches; that read rejects.
    fetchStatusMock.mockRejectedValue(new Error("status mapping exploded"));
    await renderSidebar(false);
    await settleFully();
    expect(fetchStatusMock.mock.calls.length).toBeGreaterThanOrEqual(2);
    expectEmptyStatusSurface();
    expect(unhandled).toEqual([]);
  });
});
