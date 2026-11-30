/** @vitest-environment jsdom */
/**
 * Group-sunset tests for GroupChatView: groups are read-only now.
 *
 * Pinned behaviour:
 *  - the fixed read-only banner renders with both actions
 *    ("Continue with a Bot" + "Hide from sidebar");
 *  - the composer is fully disabled (textarea + send + attach) with
 *    the read-only placeholder;
 *  - the continue picker lists the group's member bots and picking
 *    one calls the continue endpoint, then navigates through the
 *    app's open-DM callback with the returned bot id;
 *  - hiding calls the hidden endpoint, refreshes the sidebar list
 *    (onChanged) and leaves the group view (onClose);
 *  - a leftover mutation (reaction) refused by the server with
 *    `group_read_only` surfaces the localized read-only notice
 *    instead of failing silently or showing the raw code;
 *  - the members inspector offers no chief/remove administration.
 *
 * The network layer is stubbed at lib/botGroups + lib/api (the same
 * seam ChatView's tests use); without a LanguageProvider, t() returns
 * the i18n key itself, so label assertions pin keys.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { BotGroup, BotRef, GroupMessage } from "../lib/botGroups";
import GroupChatView from "./GroupChatView";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

const GROUP: BotGroup = {
  id: "g1",
  name: "Team",
  bot_ids: ["bot-a", "bot-b"],
  chief_bot_id: "bot-a",
  created_at: "2026-01-01T00:00:00Z",
};

const BOTS: BotRef[] = [
  { id: "bot-a", name: "Ala", avatar_emoji: "🦉" },
  { id: "bot-b", name: "Bee", avatar_emoji: "🐝" },
];

const MESSAGES: GroupMessage[] = [
  {
    id: "m1",
    bot_id: "bot-a",
    bot_name: "Ala",
    text: "hello from Ala",
    created_at: "2026-01-01T00:00:00Z",
    reactions: [],
  },
];

const {
  apiGetGroupDetail,
  getBotsRef,
  apiContinueWithBot,
  apiSetGroupHidden,
  apiToggleReaction,
} = vi.hoisted(() => ({
  apiGetGroupDetail: vi.fn(
    async (): Promise<{ group: BotGroup; messages: GroupMessage[] }> => ({
      group: GROUP,
      messages: MESSAGES,
    }),
  ),
  getBotsRef: vi.fn(async (): Promise<BotRef[]> => BOTS),
  apiContinueWithBot: vi.fn(
    async (_groupId: string, _botId: string) => ({
      session_id: "sess-1",
      bot_id: "bot-a",
      group_id: "g1",
      carried: 2,
    }),
  ),
  apiSetGroupHidden: vi.fn(async (_groupId: string, _hidden: boolean) => undefined),
  apiToggleReaction: vi.fn(
    async (_groupId: string, _messageId: string, _emoji: string) =>
      [] as { emoji: string; count: number; reacted: boolean }[],
  ),
}));

vi.mock("../lib/botGroups", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../lib/botGroups")>();
  return {
    ...actual,
    apiGetGroupDetail,
    getBotsRef,
    apiContinueWithBot,
    apiSetGroupHidden,
    apiToggleReaction,
  };
});

vi.mock("../lib/api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../lib/api")>();
  return {
    ...actual,
    getTurnStatus: async () => ({ running: false }),
    getBrowserStatus: async () => ({ bots: [] }),
    getApprovals: async () => [],
    getNeedsHumanTickets: async () => [],
    cancelTurn: async () => false,
  };
});

let container: HTMLDivElement;
let root: Root;
let onClose: ReturnType<typeof vi.fn>;
let onDeleted: ReturnType<typeof vi.fn>;
let onChanged: ReturnType<typeof vi.fn>;
let onOpenBot: ReturnType<typeof vi.fn>;

async function flush(): Promise<void> {
  await act(async () => {
    await new Promise((r) => setTimeout(r, 0));
  });
}

async function renderView(): Promise<void> {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root.render(
      <GroupChatView
        groupId="g1"
        onClose={onClose}
        onDeleted={onDeleted}
        onChanged={onChanged}
        onOpenBot={onOpenBot}
      />,
    );
  });
  await flush();
  await flush();
}

function buttonByText(text: string): HTMLButtonElement {
  const btn = Array.from(container.querySelectorAll("button")).find(
    (b) => b.textContent?.trim() === text || b.textContent?.includes(text),
  );
  if (!btn) throw new Error(`button not found: ${text}`);
  return btn as HTMLButtonElement;
}

beforeEach(() => {
  vi.clearAllMocks();
  apiGetGroupDetail.mockResolvedValue({ group: GROUP, messages: MESSAGES });
  getBotsRef.mockResolvedValue(BOTS);
  apiContinueWithBot.mockResolvedValue({
    session_id: "sess-1",
    bot_id: "bot-a",
    group_id: "g1",
    carried: 2,
  });
  apiSetGroupHidden.mockResolvedValue(undefined);
  apiToggleReaction.mockResolvedValue([]);
  onClose = vi.fn();
  onDeleted = vi.fn();
  onChanged = vi.fn();
  onOpenBot = vi.fn();
});

afterEach(async () => {
  await act(async () => {
    root?.unmount();
  });
  container?.remove();
});

describe("GroupChatView group sunset (read-only)", () => {
  it("renders the read-only banner with both forward actions", async () => {
    await renderView();
    const banner = container.querySelector(".group-readonly-banner");
    expect(banner).not.toBeNull();
    expect(banner?.textContent).toContain("group.readOnly.banner");
    expect(banner?.textContent).toContain("group.readOnly.continueWithBot");
    expect(banner?.textContent).toContain("group.readOnly.hideFromSidebar");
  });

  it("disables the composer completely with the read-only placeholder", async () => {
    await renderView();
    const textarea = container.querySelector("textarea");
    expect(textarea).not.toBeNull();
    expect(textarea?.disabled).toBe(true);
    expect(textarea?.getAttribute("placeholder")).toBe("group.readOnly.composerNote");
    const send = container.querySelector<HTMLButtonElement>('button[aria-label="group.sendMessage"]');
    expect(send?.disabled).toBe(true);
    const attach = container.querySelector<HTMLButtonElement>('button[aria-label="composer.addFile"]');
    expect(attach?.disabled).toBe(true);
    // The send-as selector is gone with the composer.
    expect(container.textContent).not.toContain("group.sendAs");
  });

  it("continue picker lists member bots and opens the picked bot's DM", async () => {
    await renderView();
    await act(async () => {
      buttonByText("group.readOnly.continueWithBot").click();
    });
    const picker = container.querySelector(".group-continue-panel");
    expect(picker).not.toBeNull();
    expect(picker?.textContent).toContain("group.readOnly.pickerHint");
    expect(picker?.textContent).toContain("Ala");
    expect(picker?.textContent).toContain("Bee");

    await act(async () => {
      buttonByText("Ala").click();
    });
    await flush();
    expect(apiContinueWithBot).toHaveBeenCalledWith("g1", "bot-a");
    expect(onOpenBot).toHaveBeenCalledWith("bot-a");
  });

  it("hide calls the hidden endpoint, refreshes the list and leaves the view", async () => {
    await renderView();
    await act(async () => {
      buttonByText("group.readOnly.hideFromSidebar").click();
    });
    await flush();
    expect(apiSetGroupHidden).toHaveBeenCalledWith("g1", true);
    expect(onChanged).toHaveBeenCalled();
    expect(onClose).toHaveBeenCalled();
  });

  it("a group_read_only reaction refusal shows the localized notice, not the raw code", async () => {
    apiToggleReaction.mockRejectedValue(new Error("group_read_only"));
    await renderView();
    const reactBtn = Array.from(container.querySelectorAll("button")).find(
      (b) => b.textContent === "👍",
    );
    expect(reactBtn).toBeDefined();
    await act(async () => {
      reactBtn?.click();
    });
    await flush();
    const notice = container.querySelector(".group-readonly-notice");
    expect(notice?.textContent).toContain("group.readOnly.notice");
    expect(container.textContent).not.toContain("group_read_only");
  });

  it("members inspector offers no chief/remove administration", async () => {
    await renderView();
    const toggle = container.querySelector<HTMLButtonElement>(
      'button[aria-label="group.toggleMembersPanel"]',
    );
    expect(toggle).not.toBeNull();
    await act(async () => {
      toggle?.click();
    });
    await flush();
    const inspector = container.querySelector(".group-inspector");
    expect(inspector).not.toBeNull();
    expect(inspector?.textContent).toContain("Ala");
    expect(
      container.querySelector('button[aria-label^="group.removeFromGroupAria"]'),
    ).toBeNull();
    expect(
      container.querySelector('button[aria-label^="group.setChiefAria"]'),
    ).toBeNull();
    // No add-a-bot select either.
    expect(container.querySelector('select[aria-label="group.botToAdd"]')).toBeNull();
  });
});
