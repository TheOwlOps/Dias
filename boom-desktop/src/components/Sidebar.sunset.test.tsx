/** @vitest-environment jsdom */
/**
 * Sidebar in the group sunset:
 *  - groups with `hidden: true` never render (list or search);
 *  - visible groups carry the quiet read-only badge;
 *  - the "+" create menu no longer offers group creation — only
 *    creating a bot remains.
 *
 * Rendered without a LanguageProvider: `t` returns the i18n key.
 * Mount traffic (attention poll) rides a per-route fetch mock, the
 * same seam Sidebar.connections.test.tsx uses.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { BotGroup } from "../lib/botGroups";
import type { Bot } from "../lib/types";
import Sidebar from "./Sidebar";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

function jsonRes(body: unknown, status = 200) {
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

function bot(id: string, name: string): Bot {
  return {
    id,
    name,
    description: "",
    system_prompt: "",
    avatar_emoji: "",
    allowed_tools: [],
    denied_tools: [],
    channel_bindings: [],
    is_active: true,
  } as Bot;
}

const BOTS: Bot[] = [bot("bot-a", "Ala"), bot("bot-b", "Bee")];

const VISIBLE: BotGroup = {
  id: "g-visible",
  name: "Visible Team",
  bot_ids: ["bot-a", "bot-b"],
  chief_bot_id: "bot-a",
  created_at: "2026-01-01T00:00:00Z",
};

const HIDDEN: BotGroup = {
  id: "g-hidden",
  name: "Hidden Team",
  bot_ids: ["bot-a"],
  chief_bot_id: null,
  created_at: "2026-01-01T00:00:00Z",
  hidden: true,
};

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal("fetch", fetchMock);
  fetchMock.mockClear();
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

async function renderSidebar() {
  await act(async () => {
    root.render(
      <Sidebar
        collapsed={false}
        onToggle={() => {}}
        bots={BOTS}
        activeBotId={null}
        onSelectBot={() => {}}
        groups={[VISIBLE, HIDDEN]}
        groupPreviews={{}}
        activeGroupId={null}
        onSelectGroup={() => {}}
        onNewChat={() => {}}
        onOpenSettings={() => {}}
        onOpenMarketplace={() => {}}
        onBotsChanged={() => {}}
      />,
    );
  });
  await act(async () => {});
  await act(async () => {});
}

describe("Sidebar group sunset", () => {
  it("hidden groups never render; visible groups carry the read-only badge", async () => {
    await renderSidebar();
    expect(container.textContent).toContain("Visible Team");
    expect(container.textContent).not.toContain("Hidden Team");
    const badge = container.querySelector(".teammate-readonly-badge");
    expect(badge).not.toBeNull();
    expect(badge?.textContent).toContain("group.readOnly.short");
  });

  it("the create menu offers bot creation only — no create-group entry", async () => {
    await renderSidebar();
    const plus = container.querySelector<HTMLButtonElement>(
      'button[aria-label="sidebar.createBot"].sidebar-create-plus-btn',
    );
    if (!plus) throw new Error("create + button not found");
    await act(async () => {
      plus.click();
    });
    const menu = container.querySelector('[role="menu"]');
    expect(menu).not.toBeNull();
    expect(menu?.textContent).toContain("sidebar.createBot");
    expect(menu?.textContent).not.toContain("sidebar.createGroup");
    expect(container.textContent).not.toContain("sidebar.createGroup");
  });
});
