/** @vitest-environment jsdom */
/**
 * Sidebar footer entries after the Connections entry removal
 * (owner order 2026-11-30): Connections already lives behind the
 * Marketplace's "Kết nối" button, so the sidebar no longer carries
 * its own Connections entry — neither the expanded footer pill nor
 * the collapsed rail's Plug button. The footer keeps exactly the
 * Marketplace and Settings entries, and both still fire.
 *
 * Rendered without a LanguageProvider: `t` returns the i18n key.
 * The Sidebar's remaining mount traffic (attention poll) rides a
 * per-route global fetch mock.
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

const fetchMock = vi.fn(async (input: unknown) => {
  const url = String(input);
  if (url.includes("/api/approvals")) {
    return jsonRes({ pending: [], grants: [], broker_timeout_secs: null });
  }
  if (url.includes("/api/tickets")) return jsonRes({ tickets: [] });
  return jsonRes({});
});

let container: HTMLDivElement;
let root: Root;
let onOpenMarketplace: ReturnType<typeof vi.fn>;
let onOpenSettings: ReturnType<typeof vi.fn>;

beforeEach(() => {
  vi.stubGlobal("fetch", fetchMock);
  fetchMock.mockClear();
  onOpenMarketplace = vi.fn();
  onOpenSettings = vi.fn();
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
        onOpenSettings={onOpenSettings}
        onOpenMarketplace={onOpenMarketplace}
        onBotsChanged={() => {}}
      />,
    );
  });
  await act(async () => {});
  await act(async () => {});
}

describe("Sidebar footer entries (Connections entry removed)", () => {
  it("expanded footer has no Connections entry; Marketplace and Settings remain and fire", async () => {
    await renderSidebar(false);
    expect(
      container.querySelector('button[aria-label="connections.title"]'),
    ).toBeNull();
    expect(container.querySelector(".connections-strip")).toBeNull();
    const marketplace = container.querySelector<HTMLButtonElement>(
      '.sidebar-footer button[aria-label="marketplace.open"]',
    );
    if (!marketplace) throw new Error("marketplace footer button not found");
    const settings = container.querySelector<HTMLButtonElement>(
      '.sidebar-footer button[aria-label="sidebar.openSettings"]',
    );
    if (!settings) throw new Error("settings footer button not found");
    await act(async () => {
      marketplace.click();
    });
    expect(onOpenMarketplace).toHaveBeenCalledTimes(1);
    await act(async () => {
      settings.click();
    });
    expect(onOpenSettings).toHaveBeenCalledTimes(1);
  });

  it("collapsed rail has no Plug/Connections button; Marketplace and Settings remain", async () => {
    await renderSidebar(true);
    expect(
      container.querySelector('button[aria-label="connections.title"]'),
    ).toBeNull();
    expect(container.querySelector(".connections-count-badge")).toBeNull();
    const marketplace = container.querySelector<HTMLButtonElement>(
      'button[aria-label="marketplace.open"]',
    );
    if (!marketplace) throw new Error("marketplace rail button not found");
    const settings = container.querySelector<HTMLButtonElement>(
      'button[aria-label="sidebar.openSettings"]',
    );
    if (!settings) throw new Error("settings rail button not found");
    await act(async () => {
      marketplace.click();
    });
    expect(onOpenMarketplace).toHaveBeenCalledTimes(1);
  });
});
