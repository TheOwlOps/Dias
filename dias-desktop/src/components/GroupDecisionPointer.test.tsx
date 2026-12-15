/** @vitest-environment jsdom */
/**
 * GroupDecisionPointer (Wave 2, item 5): pins the group surface's
 * approval contract — the group renders NO decision card, only one
 * compact pointer line per member bot with a pending broker/consent
 * decision or a needs-human ticket, and the line navigates to that
 * bot's DM. Pendings belonging to non-member bots never surface here.
 * The api module is mocked; useLanguage is faked like ApprovalCard's
 * tests so assertions see the exact interpolation.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  getApprovals: vi.fn(),
  getNeedsHumanTickets: vi.fn(async () => [] as unknown[]),
}));

vi.mock("../lib/api", () => ({
  getApprovals: mocks.getApprovals,
  getNeedsHumanTickets: mocks.getNeedsHumanTickets,
}));

vi.mock("../lib/language", () => ({
  useLanguage: () => ({
    locale: "en",
    setLocale: () => {},
    t: (key: string, params?: Record<string, string | number>) =>
      params ? `${key}|${Object.values(params).join("|")}` : key,
  }),
}));

import { GroupDecisionPointer } from "./GroupDecisionPointer";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

const MEMBERS = [
  { id: "bot-1", name: "Alpha" },
  { id: "bot-2", name: "Beta" },
];

let root: Root | null = null;
let host: HTMLDivElement | null = null;

beforeEach(() => {
  mocks.getApprovals.mockReset();
  mocks.getNeedsHumanTickets.mockReset();
  mocks.getNeedsHumanTickets.mockResolvedValue([]);
  mocks.getApprovals.mockResolvedValue({ pending: [], grants: [], broker_timeout_secs: null });
});

afterEach(() => {
  act(() => root?.unmount());
  host?.remove();
  root = null;
  host = null;
  vi.useRealTimers();
});

async function render(onOpenBot?: (id: string) => void) {
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  await act(async () => {
    root!.render(<GroupDecisionPointer members={MEMBERS} onOpenBot={onOpenBot} />);
  });
  return host!;
}

function pending(botId: string, kind: "broker" | "consent" = "broker") {
  const now = Math.floor(Date.now() / 1000);
  return {
    id: `p-${botId}-${kind}`,
    tool: "shell_run",
    bot_id: botId,
    session_id: null,
    class: "shell",
    kind,
    summary: "x",
    payment: null,
    created_at: now,
    expires_at: now + 600,
    plan_steps: null,
    review: null,
  };
}

describe("GroupDecisionPointer", () => {
  it("renders nothing when no member bot is waiting", async () => {
    const el = await render(vi.fn());
    expect(el.querySelector(".group-decision-line")).toBeNull();
    expect(el.querySelector(".approval-prompt-card")).toBeNull();
  });

  it("names a member bot with a broker pending and navigates to its DM on click", async () => {
    mocks.getApprovals.mockResolvedValue({
      pending: [pending("bot-1")],
      grants: [],
      broker_timeout_secs: null,
    });
    const onOpenBot = vi.fn();
    const el = await render(onOpenBot);
    const line = el.querySelector(".group-decision-line");
    expect(line?.textContent).toContain("group.decisionWaiting|Alpha");
    // It is a pointer, never a card: no approval card chrome at all.
    expect(el.querySelector(".approval-prompt-card")).toBeNull();
    act(() => {
      line!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(onOpenBot).toHaveBeenCalledWith("bot-1");
  });

  it("covers consent pendings and needs-human tickets for members", async () => {
    mocks.getApprovals.mockResolvedValue({
      pending: [pending("bot-2", "consent")],
      grants: [],
      broker_timeout_secs: null,
    });
    mocks.getNeedsHumanTickets.mockResolvedValue([
      {
        id: "tk-1",
        kind: "channel_message",
        state: "needs_human",
        bot_id: "bot-1",
        reason: "x",
        last_error: null,
        channel: null,
        attempts: 3,
        created_at: 1,
        updated_at: 2,
      },
    ]);
    const el = await render(vi.fn());
    const lines = el.querySelectorAll(".group-decision-line");
    expect(lines.length).toBe(2);
    const text = el.textContent ?? "";
    expect(text).toContain("group.decisionWaiting|Alpha");
    expect(text).toContain("group.decisionWaiting|Beta");
  });

  it("ignores pendings that belong to non-member bots", async () => {
    mocks.getApprovals.mockResolvedValue({
      pending: [pending("bot-99")],
      grants: [],
      broker_timeout_secs: null,
    });
    const el = await render(vi.fn());
    expect(el.querySelector(".group-decision-line")).toBeNull();
  });
});
