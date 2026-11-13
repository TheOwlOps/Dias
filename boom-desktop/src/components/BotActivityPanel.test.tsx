/** @vitest-environment jsdom */
/**
 * BotActivityPanel (census W5 / D-5) — per-bot activity from the two
 * real sources: pending approvals (parked payments decidable in
 * place) and this bot's background tasks.
 *
 * Pins: a parked payment for THIS bot renders with its amount and
 * Allow/Deny; another bot's approvals and tasks never leak in; the
 * empty state is shown when neither source has anything; Deny calls
 * decideApproval with the deny decision.
 *
 * Rendered without a LanguageProvider, so labels are i18n keys.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const getApprovals = vi.fn();
const getTasks = vi.fn();
const decideApproval = vi.fn();

vi.mock("../lib/api", async (importOriginal) => {
  const original = await importOriginal<typeof import("../lib/api")>();
  return {
    ...original,
    getApprovals: (...args: unknown[]) => getApprovals(...args),
    getTasks: (...args: unknown[]) => getTasks(...args),
    decideApproval: (...args: unknown[]) => decideApproval(...args),
  };
});

import { BotActivityPanel } from "./BotActivityPanel";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let container: HTMLDivElement;
let root: Root;

const payment = {
  id: "appr-1",
  tool: "stripe_charge",
  bot_id: "bot-a",
  session_id: null,
  class: "payment",
  kind: "broker" as const,
  summary: "Charge for plan upgrade",
  payment: { amount: "25", currency: "USD", description: "Plan upgrade" },
  plan_steps: null,
  created_at: 1_700_000_000,
  expires_at: 1_700_000_900,
  review: null,
};

const otherBotTask = {
  kind: "subagent",
  id: "job-x",
  title: "Other bot research",
  bot_id: "bot-b",
  status: "running",
  started_at: 1_700_000_000,
  updated_at: 1_700_000_100,
};

const ownTask = {
  kind: "routine",
  id: "job-1",
  title: "Morning digest",
  bot_id: "bot-a",
  status: "done",
  started_at: 1_700_000_000,
  updated_at: 1_700_000_200,
};

async function renderPanel() {
  await act(async () => {
    root.render(<BotActivityPanel botId="bot-a" />);
  });
  // Let the load promise settle.
  await act(async () => {});
}

beforeEach(() => {
  vi.clearAllMocks();
  decideApproval.mockResolvedValue(undefined);
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

describe("BotActivityPanel", () => {
  it("shows this bot's parked payment with decide buttons and its tasks only", async () => {
    getApprovals.mockResolvedValue({
      pending: [
        payment,
        { ...payment, id: "appr-2", bot_id: "bot-b", summary: "Not yours" },
      ],
      questions: [],
      broker_timeout_secs: 900,
    });
    getTasks.mockResolvedValue([otherBotTask, ownTask]);
    await renderPanel();

    const text = container.textContent ?? "";
    expect(text).toContain("botPanel.activity.waitingTitle");
    expect(text).toContain("25 USD");
    expect(text).toContain("Charge for plan upgrade");
    expect(text).toContain("approvals.allowOnce");
    expect(text).toContain("approvals.deny");
    expect(text).toContain("botPanel.activity.workTitle");
    expect(text).toContain("Morning digest");
    // The other bot's items never leak into this bot's panel.
    expect(text).not.toContain("Not yours");
    expect(text).not.toContain("Other bot research");
  });

  it("shows the honest empty state when nothing waits and nothing ran", async () => {
    getApprovals.mockResolvedValue({ pending: [], questions: [], broker_timeout_secs: 900 });
    getTasks.mockResolvedValue([]);
    await renderPanel();
    expect(container.textContent).toContain("botPanel.activity.empty");
  });

  it("Deny decides the parked payment through the approvals API", async () => {
    getApprovals.mockResolvedValue({
      pending: [payment],
      questions: [],
      broker_timeout_secs: 900,
    });
    getTasks.mockResolvedValue([]);
    await renderPanel();

    const buttons = [...container.querySelectorAll("button")];
    const deny = buttons.find((b) => b.textContent === "approvals.deny");
    expect(deny).toBeTruthy();
    await act(async () => {
      deny!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(decideApproval).toHaveBeenCalledWith("appr-1", "deny");
  });
});
