/** @vitest-environment jsdom */
/**
 * Approval surfaces after the payments-only policy change (owner
 * directive 2026-11-07): tool calls execute automatically; the ONLY
 * card is the payment card.
 *
 * Pins the invariants reachable from the desktop:
 * - a payment pending renders the payment layout (wallet chip,
 *   plain title, prominent amount + currency when the core
 *   extracted them, ONE plain description line — the extracted
 *   description or the humanized summary, never a raw tool name)
 *   and EXACTLY two decisions (allow once / deny) — no remember
 *   affordance anywhere; decide() is called with the exact
 *   decision strings;
 * - the raw bot id is NEVER rendered — a bot line appears only when
 *   the host view supplies a resolvable display name;
 * - the removed surfaces stay gone: no saved-approvals section, no
 *   revoke, no Auto Review row/editor on the chat face — the end
 *   area renders nothing at rest, even when the server snapshot
 *   still carries legacy grants;
 * - a pending that vanishes from the snapshot vanishes from the UI;
 * - a failed decide surfaces the inline note and refreshes (the
 *   stale card disappears — never a dead button);
 * - the Auto Review annotation still renders on the payment card;
 * - the waiting notification fires once per NEW pending id, not on
 *   every poll;
 * - needs-human tickets (a different surface: failed work, not an
 *   approval) are untouched;
 * - the MRTR owner-question card (ApprovalQuestionCardView) renders
 *   the snapshot's `questions` — prompt lines, the asking tool,
 *   choice chips for an enumerated schema property, a free-text box
 *   for a schema-less request — and answers with the core's exact
 *   `{key: {answer}}` input_responses convention; declining calls
 *   the deny route and approves nothing; it coexists with a
 *   payment pending without touching it.
 *
 * The api + notifications modules are mocked; `useLanguage` is faked
 * with a t() that echoes the key and appends interpolated params, so
 * assertions see exactly which values a card interpolates.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => {
  /** Mirror of lib/api's ApprovalRequestError (status-carrying). */
  class ApprovalRequestError extends Error {
    readonly status: number;
    constructor(status: number, message: string) {
      super(message);
      this.name = "ApprovalRequestError";
      this.status = status;
    }
  }
  return {
  ApprovalRequestError,
  getApprovals: vi.fn(),
  decideApproval: vi.fn(async (_id: string, _decision: string) => {}),
  decidePlanApproval: vi.fn(
    async (_id: string, _decision: string, _steps?: string[]) => {},
  ),
  answerApprovalQuestion: vi.fn(
    async (_id: string, _inputResponses: unknown) => {},
  ),
  denyApprovalQuestion: vi.fn(async (_id: string) => {}),
  getNeedsHumanTickets: vi.fn(async () => [] as unknown[]),
  requeueTicket: vi.fn(async (_id: string) => {}),
  discardTicket: vi.fn(async (_id: string) => {}),
  notifyTaskComplete: vi.fn((_title: string, _body?: string) => {}),
  };
});

vi.mock("../lib/api", () => ({
  ApprovalRequestError: mocks.ApprovalRequestError,
  getApprovals: mocks.getApprovals,
  decideApproval: mocks.decideApproval,
  decidePlanApproval: mocks.decidePlanApproval,
  answerApprovalQuestion: mocks.answerApprovalQuestion,
  denyApprovalQuestion: mocks.denyApprovalQuestion,
  getNeedsHumanTickets: mocks.getNeedsHumanTickets,
  requeueTicket: mocks.requeueTicket,
  discardTicket: mocks.discardTicket,
}));

vi.mock("../lib/notifications", () => ({
  notifyTaskComplete: mocks.notifyTaskComplete,
}));

vi.mock("../lib/language", () => ({
  useLanguage: () => ({
    locale: "en",
    setLocale: () => {},
    t: (key: string, params?: Record<string, string | number>) =>
      params
        ? `${key}|${Object.values(params).join("|")}`
        : key,
  }),
}));

import {
  ApprovalPendingCardView,
  ApprovalPendingStack,
  ApprovalQuestionCardView,
  ApprovalSettledCardView,
  ApprovalsEndArea,
  NeedsHumanTicketCardView,
  brokerActionKey,
  buildInputResponses,
  formatPaymentAmount,
  questionAnswerComplete,
  sumPaymentAmounts,
  useApprovalsSurface,
} from "./ApprovalCard";
import type {
  ApprovalPending,
  ApprovalQuestion,
  ApprovalSettled,
  TicketSummary,
} from "../lib/api";

/**
 * Composition harness: ChatView renders the approvals surface as
 * hook + per-card views placed in the transcript + the end area.
 * These tests mount exactly that composition (flat, unplaced — the
 * placement derivation itself is pinned in
 * lib/approvalPlacement.test.ts), scoped to bot-7's DM.
 */
function ApprovalSurfaceHarness({
  botNames,
  roster,
}: {
  botNames?: ReadonlyMap<string, string>;
  roster?: readonly string[];
}) {
  const s = useApprovalsSurface("bot-7", roster);
  return (
    <div>
      {s.pending.map((p) => (
        <ApprovalPendingCardView
          key={p.id}
          pending={p}
          botNames={botNames}
          busy={s.busyId === p.id}
          onDecide={(pend, d) => void s.decide(pend, d)}
          onDecidePlan={(pend, d, steps) => void s.decidePlan(pend, d, steps)}
        />
      ))}
      {s.settled.map((rec) => (
        <ApprovalSettledCardView
          key={rec.id}
          settled={rec}
          botNames={botNames}
          busy={s.busyId === rec.id}
          onDecide={(r, d) => void s.decideSettled(r, d)}
        />
      ))}
      {s.questions.map((q) => (
        <ApprovalQuestionCardView
          key={q.id}
          question={q}
          botNames={botNames}
          busy={s.busyId === q.id}
          onAnswer={(ques, r) => void s.answerQuestion(ques, r)}
          onDecline={(ques) => void s.declineQuestion(ques)}
        />
      ))}
      {s.tickets.map((tk) => (
        <NeedsHumanTicketCardView
          key={tk.id}
          ticket={tk}
          botNames={botNames}
          busy={s.busyId === tk.id}
          onAction={(ticket, a) => void s.actOnTicket(ticket, a)}
        />
      ))}
      <ApprovalsEndArea notice={s.notice} />
    </div>
  );
}

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

function paymentPending(): ApprovalPending {
  const now = Math.floor(Date.now() / 1000);
  return {
    id: "brok_1",
    tool: "stripe_create_charge",
    bot_id: "bot-7",
    session_id: "s1",
    class: "payment",
    kind: "broker",
    summary: "Charge a card via Stripe",
    payment: null,
    created_at: now,
    expires_at: now + 900,
    plan_steps: null,
    review: null,
  };
}

/**
 * An owner question in the PARSED shape getApprovals serves: an
 * MCP tool asked for a color (single enumerated schema property)
 * and a free-form note (schema-less request).
 */
function designQuestion(): ApprovalQuestion {
  const now = Math.floor(Date.now() / 1000);
  return {
    id: "ques_1",
    bot_id: "bot-7",
    session_id: "s1",
    tool: "mcp_design_ask",
    messages: ["Which color?", "Anything else?"],
    requests: [
      {
        key: "color",
        message: "Which color?",
        url: null,
        fields: [
          {
            name: "choice",
            label: "Color",
            kind: "enum",
            options: [
              { value: "blue", label: "Ocean blue" },
              { value: "red", label: "Sunset red" },
            ],
            required: true,
            description: null,
          },
        ],
      },
      { key: "note", message: "Anything else?", url: null, fields: null },
    ],
    created_at: now,
    expires_at: now + 900,
  };
}

/** A payment whose core extracted amount / currency / description. */
function richPaymentPending(): ApprovalPending {
  return {
    ...paymentPending(),
    summary: "Charge a card via Stripe — Pro plan (2500 USD)",
    payment: { amount: "2500", currency: "USD", description: "Pro plan" },
  };
}

function needsHumanTicket(): TicketSummary {
  const now = Math.floor(Date.now() / 1000);
  return {
    id: "tkt_0123456789abcdef",
    kind: "channel_message",
    state: "needs_human",
    bot_id: "bot-7",
    reason: "turn_failed_exhausted",
    last_error: "provider timeout",
    channel: "telegram",
    attempts: 4,
    created_at: now - 3600,
    updated_at: now - 60,
    job_id: null,
    next_attempt_at: null,
    last_note: null,
    last_note_error: null,
  };
}

let container: HTMLDivElement;
let root: Root;
/** The snapshot the mocked getApprovals currently serves. */
let snapshot: { pending: ApprovalPending[]; grants?: unknown[] };
/** The settled records the mocked snapshot currently serves. */
let snapshotSettled: ApprovalSettled[];
/** The owner questions the mocked snapshot currently serves. */
let snapshotQuestions: ApprovalQuestion[];
/** The needs-human tickets the mocked route currently serves. */
let needsHuman: TicketSummary[];

beforeEach(() => {
  vi.useFakeTimers();
  snapshot = { pending: [] };
  snapshotSettled = [];
  snapshotQuestions = [];
  needsHuman = [];
  mocks.getNeedsHumanTickets.mockReset();
  mocks.getNeedsHumanTickets.mockImplementation(async () => needsHuman);
  mocks.requeueTicket.mockClear();
  mocks.requeueTicket.mockImplementation(async () => {});
  mocks.discardTicket.mockClear();
  mocks.discardTicket.mockImplementation(async () => {});
  mocks.getApprovals.mockReset();
  mocks.getApprovals.mockImplementation(async () => ({
    pending: snapshot.pending,
    questions: snapshotQuestions,
    settled: snapshotSettled,
    grants: snapshot.grants ?? [],
    broker_timeout_secs: 900,
  }));
  mocks.decideApproval.mockClear();
  mocks.decideApproval.mockImplementation(async () => {});
  mocks.decidePlanApproval.mockClear();
  mocks.decidePlanApproval.mockImplementation(async () => {});
  mocks.answerApprovalQuestion.mockClear();
  mocks.answerApprovalQuestion.mockImplementation(async () => {});
  mocks.denyApprovalQuestion.mockClear();
  mocks.denyApprovalQuestion.mockImplementation(async () => {});
  mocks.notifyTaskComplete.mockClear();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
  vi.useRealTimers();
});

async function mount(
  botNames?: ReadonlyMap<string, string>,
  roster?: readonly string[],
) {
  await act(async () => {
    root.render(<ApprovalSurfaceHarness botNames={botNames} roster={roster} />);
  });
}

async function poll(ms = 2000) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

function buttons(): HTMLButtonElement[] {
  return [...container.querySelectorAll("button")];
}

function buttonByText(text: string): HTMLButtonElement {
  const el = buttons().find((b) => b.textContent === text);
  expect(el, `button "${text}"`).toBeDefined();
  return el as HTMLButtonElement;
}

describe("ApprovalCard payment pending", () => {
  it("renders the payment layout and EXACTLY two decision buttons — never the raw bot id or tool name", async () => {
    snapshot = { pending: [paymentPending()] };
    await mount();
    const card = container.querySelector('[data-kind="broker"]');
    expect(card).not.toBeNull();
    expect(card!.classList.contains("approval-prompt-card--payment")).toBe(true);
    // Title = the plain payment title on its own line; the raw tool
    // name appears NOWHERE on the payment card (no tooltip either).
    const title = card!.querySelector(".approval-prompt-title");
    expect(title?.textContent).toBe("approvals.paymentTitle");
    expect(card!.textContent).not.toContain("stripe_create_charge");
    expect(card!.querySelector("[title]")?.getAttribute("title") ?? "").not.toContain(
      "stripe_create_charge",
    );
    // No bot line without a resolvable display name.
    expect(card!.textContent).not.toContain("bot-7");
    expect(card!.textContent).not.toContain("approvals.botLabel");
    // Fallback (no structured fields): the humanized summary is the
    // one description line, and there is NO amount block.
    const desc = card!.querySelector(".approval-prompt-desc");
    expect(desc?.textContent).toBe("Charge a card via Stripe");
    expect(card!.querySelector(".approval-prompt-amount")).toBeNull();
    // Expiry rides as a pill on the footer meta line, not the title.
    const chip = card!.querySelector(".approval-prompt-expchip");
    expect(chip?.textContent).toContain("approvals.expiresIn|15");
    // Exactly Allow once + Deny — the remember button is retired.
    const labels = buttons().map((b) => b.textContent);
    expect(labels).toEqual(["approvals.allowOnce", "approvals.deny"]);
    expect(container.textContent).not.toContain("approvals.allowRemember");
  });

  it("renders the structured payment facts: grouped amount + currency prominent, description as one plain line", async () => {
    snapshot = { pending: [richPaymentPending()] };
    await mount();
    const card = container.querySelector('[data-kind="broker"]');
    expect(card).not.toBeNull();
    const amount = card!.querySelector(".approval-prompt-amount");
    expect(amount).not.toBeNull();
    // The amount is the core's verbatim value, grouped for display;
    // the currency code rides beside it.
    expect(amount!.textContent).toBe(`${formatPaymentAmount("2500")}USD`);
    expect(amount!.querySelector(".approval-prompt-currency")?.textContent).toBe("USD");
    // The extracted description wins over the composed summary.
    const desc = card!.querySelector(".approval-prompt-desc");
    expect(desc?.textContent).toBe("Pro plan");
    expect(card!.textContent).not.toContain("stripe_create_charge");
    const labels = buttons().map((b) => b.textContent);
    expect(labels).toEqual(["approvals.allowOnce", "approvals.deny"]);
  });

  it("labels the card with the bot's display NAME when the host view resolves it — still never the id", async () => {
    snapshot = { pending: [paymentPending()] };
    await mount(new Map([["bot-7", "RigBot Seven"]]));
    const card = container.querySelector('[data-kind="broker"]');
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("approvals.botLabel|RigBot Seven");
    expect(card!.textContent).not.toContain("bot-7");
  });

  it("calls decideApproval with the exact decision strings (allow_once / deny)", async () => {
    snapshot = { pending: [paymentPending()] };
    await mount();
    await act(async () => {
      buttonByText("approvals.allowOnce").click();
    });
    expect(mocks.decideApproval).toHaveBeenCalledWith("brok_1", "allow_once");
    mocks.decideApproval.mockClear();
    await act(async () => {
      buttonByText("approvals.deny").click();
    });
    expect(mocks.decideApproval).toHaveBeenCalledWith("brok_1", "deny");
  });

  it("renders nothing at all when the snapshot is empty — no cards, no rows, no sections", async () => {
    snapshot = { pending: [] };
    await mount();
    expect(container.querySelector('[data-kind="broker"]')).toBeNull();
    expect(buttons()).toEqual([]);
    expect(container.textContent).toBe("");
  });

  it("a pending that vanishes from the snapshot disappears from the UI", async () => {
    snapshot = { pending: [paymentPending()] };
    await mount();
    expect(container.querySelector('[data-kind="broker"]')).not.toBeNull();
    snapshot = { pending: [] };
    await poll();
    expect(container.querySelector('[data-kind="broker"]')).toBeNull();
    expect(container.textContent).toBe("");
  });
});

describe("formatPaymentAmount", () => {
  it("groups thousands without ever rounding or rescaling the value", () => {
    expect(formatPaymentAmount("2500")).toBe("2,500");
    expect(formatPaymentAmount("2500.50")).toBe("2,500.50");
    expect(formatPaymentAmount("1234567")).toBe("1,234,567");
    expect(formatPaymentAmount("25")).toBe("25");
    expect(formatPaymentAmount("25.00")).toBe("25.00");
  });

  it("passes non-numeric amounts through verbatim", () => {
    expect(formatPaymentAmount("25.00 USD")).toBe("25.00 USD");
    expect(formatPaymentAmount("")).toBe("");
  });
});

describe("brokerActionKey taxonomy (card titles + status whisper)", () => {
  const base = paymentPending();
  it("maps every broker class to its phrase, payment first", () => {
    const cases: Array<[string | null, string, string]> = [
      ["payment", "stripe_create_charge", "approvals.actionPayment"],
      ["shell", "shell_run", "approvals.actionShell"],
      ["file_write", "file_write", "approvals.actionFileWrite"],
      ["file_outside_workspace", "file_write", "approvals.actionFileOutside"],
      ["outbound_send", "telegram_send_message", "approvals.actionOutboundSend"],
      ["skill_install", "install_skill", "approvals.actionSkillInstall"],
      ["credential_fill", "browser_fill_saved_login", "approvals.actionCredentialFill"],
      ["browser_action", "browser_click", "approvals.actionBrowserAction"],
    ];
    for (const [cls, tool, key] of cases) {
      expect(brokerActionKey({ ...base, class: cls, tool }), String(cls)).toBe(key);
    }
  });

  it("derives the phrase from the tool for class-less pendings, generic when unclassifiable", () => {
    expect(brokerActionKey({ ...base, class: null, tool: "email_send" })).toBe(
      "approvals.actionOutboundSend",
    );
    // Payment names classify by token boundary even without a class.
    expect(brokerActionKey({ ...base, class: null, tool: "stripe_create_charge" })).toBe(
      "approvals.actionPayment",
    );
    expect(brokerActionKey({ ...base, class: null, tool: "food_place_order" })).toBe(
      "approvals.actionPayment",
    );
    // Substring traps stay generic: payload is not pay.
    expect(brokerActionKey({ ...base, class: null, tool: "payload_processor" })).toBe(
      "approvals.brokerTitle",
    );
    expect(brokerActionKey({ ...base, class: null, tool: "some_future_tool" })).toBe(
      "approvals.brokerTitle",
    );
  });
});

describe("ApprovalCard removed surfaces stay gone", () => {
  it("no saved-approvals section and no Auto Review row, even with legacy grants in the snapshot", async () => {
    snapshot = {
      pending: [paymentPending()],
      grants: [
        {
          id: "grant_1",
          bot_id: "bot-7",
          tool: "shell_run",
          summary: "npm test (cwd: /tmp/x)",
          created_at: Math.floor(Date.now() / 1000),
        },
      ],
    };
    await mount();
    expect(container.textContent).not.toContain("approvals.savedTitle");
    expect(container.textContent).not.toContain("approvals.revoke");
    expect(container.textContent).not.toContain("approvals.autoReviewTitle");
    expect(container.textContent).not.toContain("approvals.grantSavedOn");
    expect(container.querySelector(".approval-autoreview-popover")).toBeNull();
    // The only buttons on the whole surface are the payment card's two.
    const labels = buttons().map((b) => b.textContent);
    expect(labels).toEqual(["approvals.allowOnce", "approvals.deny"]);
  });

  it("the end area alone renders nothing at rest", async () => {
    await act(async () => {
      root.render(<ApprovalsEndArea notice={null} />);
    });
    expect(container.textContent).toBe("");
    await act(async () => {
      root.render(<ApprovalsEndArea notice="boom" />);
    });
    expect(container.textContent).toBe("boom");
  });
});

describe("ApprovalCard decide failure", () => {
  it("surfaces the inline note, refreshes, and the stale card disappears", async () => {
    snapshot = { pending: [paymentPending()] };
    await mount();
    expect(container.querySelector('[data-kind="broker"]')).not.toBeNull();
    mocks.decideApproval.mockImplementation(async () => {
      throw new Error("approval request not found or expired");
    });
    // By the time the refresh after the failed decide runs, the
    // server no longer lists the pending (it expired).
    snapshot = { pending: [] };
    await act(async () => {
      buttonByText("approvals.allowOnce").click();
    });
    expect(container.textContent).toContain("approvals.decideFailed");
    expect(container.querySelector('[data-kind="broker"]')).toBeNull();
    expect(mocks.getApprovals.mock.calls.length).toBeGreaterThan(1);
  });
});

describe("ApprovalCard waiting notification", () => {
  it("fires once per new pending id — not on every poll — and again for a genuinely new id", async () => {
    snapshot = { pending: [paymentPending()] };
    await mount();
    expect(mocks.notifyTaskComplete).toHaveBeenCalledTimes(1);
    expect(mocks.notifyTaskComplete).toHaveBeenCalledWith(
      "approvals.title",
      "approvals.waitingNotification",
    );
    await poll();
    await poll();
    expect(mocks.notifyTaskComplete).toHaveBeenCalledTimes(1);
    snapshot = {
      pending: [paymentPending(), { ...paymentPending(), id: "brok_2" }],
    };
    await poll();
    expect(mocks.notifyTaskComplete).toHaveBeenCalledTimes(2);
    await poll();
    expect(mocks.notifyTaskComplete).toHaveBeenCalledTimes(2);
  });

  it("does not fire when no pending appears", async () => {
    snapshot = { pending: [] };
    await mount();
    await poll();
    expect(mocks.notifyTaskComplete).not.toHaveBeenCalled();
  });
});

describe("ApprovalCard auto review annotation", () => {
  it("renders the review verdict, reason and cited rule text on the payment card", async () => {
    snapshot = {
      pending: [
        {
          ...paymentPending(),
          review: {
            status: "ok" as const,
            verdict: "ask",
            reason: "owner wants to check charges",
            rules: ["Ask me before charging a card"],
          },
        },
      ],
    };
    await mount();
    const card = container.querySelector('[data-kind="broker"]');
    expect(card!.textContent).toContain("approvals.reviewLabel");
    expect(card!.textContent).toContain("approvals.reviewAsk");
    expect(card!.textContent).toContain("owner wants to check charges");
    expect(card!.textContent).toContain("Ask me before charging a card");
  });

  it("renders the unavailable annotation on the payment card", async () => {
    snapshot = {
      pending: [{ ...paymentPending(), review: { status: "unavailable" as const } }],
    };
    await mount();
    const card = container.querySelector('[data-kind="broker"]');
    expect(card!.textContent).toContain("approvals.reviewUnavailable");
  });
});

describe("ApprovalCard needs-human tickets (IDEA 1)", () => {
  it("renders reason, kind, age and bot for a needs_human ticket with Requeue/Discard", async () => {
    needsHuman = [needsHumanTicket()];
    await mount(new Map([["bot-7", "RigBot Seven"]]));
    const card = container.querySelector('[data-kind="needs-human"]');
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("approvals.needsHumanTitle");
    expect(card!.textContent).toContain("approvals.ticketKindChannelMessage");
    expect(card!.textContent).toContain("approvals.ticketReason|approvals.ticketReasonTurnFailed");
    expect(card!.textContent).not.toContain("turn_failed_exhausted");
    expect(card!.textContent).toContain("approvals.ticketChannel|telegram");
    expect(card!.textContent).toContain("approvals.ticketAge|");
    expect(card!.textContent).toContain("approvals.botLabel|RigBot Seven");
    expect(buttonByText("approvals.ticketRequeue")).toBeDefined();
    expect(buttonByText("approvals.ticketDiscard")).toBeDefined();
  });

  it("labels the bot with a generic unknown-bot string when no display name resolves — never the raw bot id", async () => {
    needsHuman = [needsHumanTicket()];
    await mount();
    const card = container.querySelector('[data-kind="needs-human"]');
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("approvals.ticketBotUnknown");
    expect(card!.textContent).not.toContain("bot-7");
    expect(card!.getAttribute("title") ?? "").not.toContain("bot-7");
  });

  it("never renders a raw snake_case reason code or an unknown raw ticket kind", async () => {
    needsHuman = [
      {
        ...needsHumanTicket(),
        kind: "mystery_kind",
        reason: "some_new_snake_code",
        last_error: null,
      },
    ];
    await mount(new Map([["bot-7", "RigBot Seven"]]));
    const card = container.querySelector('[data-kind="needs-human"]');
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("approvals.ticketKindOther");
    expect(card!.textContent).toContain(
      "approvals.ticketReason|approvals.ticketReasonUnknown",
    );
    expect(card!.textContent).not.toContain("mystery_kind");
    expect(card!.textContent).not.toContain("some_new_snake_code");
    expect(card!.innerHTML).not.toContain("some_new_snake_code");
  });

  it("renders the free-text last_error when the ticket carries no reason code", async () => {
    needsHuman = [
      { ...needsHumanTicket(), reason: null, last_error: "provider timeout" },
    ];
    await mount(new Map([["bot-7", "RigBot Seven"]]));
    const card = container.querySelector('[data-kind="needs-human"]');
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("approvals.ticketReason|provider timeout");
  });

  it("requeue and discard call the ticket routes with the ticket id", async () => {
    needsHuman = [needsHumanTicket()];
    await mount();
    await act(async () => {
      buttonByText("approvals.ticketRequeue").click();
    });
    expect(mocks.requeueTicket).toHaveBeenCalledWith("tkt_0123456789abcdef");
    await act(async () => {
      buttonByText("approvals.ticketDiscard").click();
    });
    expect(mocks.discardTicket).toHaveBeenCalledWith("tkt_0123456789abcdef");
  });

  it("renders no ticket cards when nothing needs a human", async () => {
    needsHuman = [];
    await mount();
    expect(container.querySelector('[data-kind="needs-human"]')).toBeNull();
  });

  it("notifies once per new needs-human ticket, not per poll", async () => {
    needsHuman = [needsHumanTicket()];
    await mount();
    await poll();
    await poll();
    const ticketNotices = mocks.notifyTaskComplete.mock.calls.filter(
      (c) => c[0] === "approvals.needsHumanTitle",
    );
    expect(ticketNotices.length).toBe(1);
  });
});

describe("Wave 4 finisher — orphan pendings (review F1)", () => {
  // The roster the host view knows about: bot-7 (this DM) + bot-9
  // (another EXISTING bot). "main" and "bot-gone" are NOT in it.
  const ROSTER = ["bot-7", "bot-9"];

  it("renders a bot-less main-chat pending (bot_id 'main') in the open DM, decidable", async () => {
    snapshot.pending = [
      { ...paymentPending(), id: "brok_main", bot_id: "main", session_id: "mainrev1" },
    ];
    await mount(undefined, ROSTER);
    const card = container.querySelector('[data-kind="broker"]');
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("Charge a card via Stripe");
    await act(async () => {
      buttonByText("approvals.deny").click();
    });
    expect(mocks.decideApproval).toHaveBeenCalledWith("brok_main", "deny");
  });

  it("renders a deleted bot's pending (bot_id not in the roster) in the open DM", async () => {
    snapshot.pending = [
      { ...paymentPending(), id: "brok_gone", bot_id: "bot-gone", session_id: "botmsg_bot-gone" },
    ];
    await mount(undefined, ROSTER);
    const card = container.querySelector('[data-kind="broker"]');
    expect(card).not.toBeNull();
    await act(async () => {
      buttonByText("approvals.allowOnce").click();
    });
    expect(mocks.decideApproval).toHaveBeenCalledWith("brok_gone", "allow_once");
  });

  it("does NOT render another EXISTING bot's pending in this DM (no leak)", async () => {
    snapshot.pending = [
      { ...paymentPending(), id: "brok_other", bot_id: "bot-9", session_id: "botmsg_bot-9" },
    ];
    await mount(undefined, ROSTER);
    expect(container.querySelector('[data-kind="broker"]')).toBeNull();
  });

  it("still renders legacy bot-less pendings (bot_id null) in the open DM", async () => {
    snapshot.pending = [
      { ...paymentPending(), id: "brok_legacy", bot_id: null, session_id: null },
    ];
    await mount(undefined, ROSTER);
    expect(container.querySelector('[data-kind="broker"]')).not.toBeNull();
  });

  it("a payment pending born from a main-chat turn (bot_id 'main') shows exactly 2 buttons", async () => {
    snapshot.pending = [
      { ...paymentPending(), id: "brok_main_pay", bot_id: "main", session_id: "mainrev1" },
    ];
    await mount(undefined, ROSTER);
    const card = container.querySelector('[data-kind="broker"]');
    expect(card).not.toBeNull();
    const labels = [...card!.querySelectorAll("button")].map((b) => b.textContent);
    expect(labels).toEqual(["approvals.allowOnce", "approvals.deny"]);
  });

  it("notifies for a newly seen orphan pending (bot_id 'main')", async () => {
    snapshot.pending = [
      { ...paymentPending(), id: "brok_main", bot_id: "main", session_id: "mainrev1" },
    ];
    await mount(undefined, ROSTER);
    await poll();
    const notices = mocks.notifyTaskComplete.mock.calls.filter(
      (c) => c[0] === "approvals.title",
    );
    expect(notices.length).toBe(1);
  });

  it("renders a needs-human ticket of a deleted bot in the open DM", async () => {
    needsHuman = [{ ...needsHumanTicket(), id: "tkt_gone", bot_id: "bot-gone" }];
    await mount(undefined, ROSTER);
    const card = container.querySelector('[data-kind="needs-human"]');
    expect(card).not.toBeNull();
    await act(async () => {
      buttonByText("approvals.ticketDiscard").click();
    });
    expect(mocks.discardTicket).toHaveBeenCalledWith("tkt_gone");
  });

  it("does NOT render another EXISTING bot's needs-human ticket in this DM", async () => {
    needsHuman = [{ ...needsHumanTicket(), id: "tkt_other", bot_id: "bot-9" }];
    await mount(undefined, ROSTER);
    expect(container.querySelector('[data-kind="needs-human"]')).toBeNull();
  });
});

async function typeInto(
  el: HTMLTextAreaElement | HTMLInputElement,
  value: string,
) {
  const proto =
    el instanceof HTMLTextAreaElement
      ? HTMLTextAreaElement.prototype
      : HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, "value")!.set!;
  await act(async () => {
    setter.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

describe("ApprovalCard owner question (MRTR)", () => {
  it("renders the question card from the snapshot: prompt lines, tool, bot NAME — never the raw id, never Allow/Deny", async () => {
    snapshotQuestions = [designQuestion()];
    await mount(new Map([["bot-7", "RigBot Seven"]]));
    const card = container.querySelector('[data-kind="question"]');
    expect(card).not.toBeNull();
    expect(card!.classList.contains("approval-prompt-card--question")).toBe(true);
    expect(card!.classList.contains("approval-prompt-card--payment")).toBe(false);
    expect(card!.querySelector(".approval-prompt-title")?.textContent).toBe(
      "approvals.questionTitle",
    );
    // Who is asking: the resolved bot NAME and the tool name line.
    expect(card!.textContent).toContain("RigBot Seven");
    expect(card!.textContent).not.toContain("bot-7");
    expect(card!.textContent).toContain("approvals.questionTool|mcp_design_ask");
    // The server's prompt lines, one per request.
    expect(card!.textContent).toContain("Which color?");
    expect(card!.textContent).toContain("Anything else?");
    // Enumerated property → choice chips; schema-less → free text.
    const chips = [...card!.querySelectorAll(".approval-prompt-qopt")].map(
      (b) => b.textContent,
    );
    expect(chips).toEqual(["Ocean blue", "Sunset red"]);
    expect(card!.querySelector("textarea")).not.toBeNull();
    // Its own honest labels — no approval wording anywhere.
    expect(card!.textContent).not.toContain("approvals.allowOnce");
    expect(card!.textContent).not.toContain("approvals.deny");
    // Unanswered: required enum unset → Answer stays disabled.
    expect(buttonByText("approvals.answerSubmit").disabled).toBe(true);
    expect(buttonByText("approvals.answerDecline").disabled).toBe(false);
  });

  it("submits the exact input_responses shape the core expects: {key: {answer}}", async () => {
    snapshotQuestions = [designQuestion()];
    await mount();
    await act(async () => {
      buttonByText("Ocean blue").click();
    });
    const textarea = container.querySelector("textarea")!;
    await typeInto(textarea, "Make it pop");
    expect(buttonByText("approvals.answerSubmit").disabled).toBe(false);
    await act(async () => {
      buttonByText("approvals.answerSubmit").click();
    });
    expect(mocks.answerApprovalQuestion).toHaveBeenCalledWith("ques_1", {
      color: { answer: "blue" },
      note: { answer: "Make it pop" },
    });
    expect(mocks.decideApproval).not.toHaveBeenCalled();
  });

  it("decline posts {id, deny: true} via the answer route and approves nothing", async () => {
    snapshotQuestions = [designQuestion()];
    await mount();
    await act(async () => {
      buttonByText("approvals.answerDecline").click();
    });
    expect(mocks.denyApprovalQuestion).toHaveBeenCalledWith("ques_1");
    expect(mocks.answerApprovalQuestion).not.toHaveBeenCalled();
    expect(mocks.decideApproval).not.toHaveBeenCalled();
  });

  it("coexists with a payment pending: both cards visible, fully independent", async () => {
    snapshot = { pending: [paymentPending()] };
    snapshotQuestions = [designQuestion()];
    await mount();
    expect(container.querySelector('[data-kind="broker"]')).not.toBeNull();
    expect(container.querySelector('[data-kind="question"]')).not.toBeNull();
    // Answer the question completely and submit it…
    await act(async () => {
      buttonByText("Sunset red").click();
    });
    await typeInto(container.querySelector("textarea")!, "no notes");
    await act(async () => {
      buttonByText("approvals.answerSubmit").click();
    });
    expect(mocks.answerApprovalQuestion).toHaveBeenCalledWith("ques_1", {
      color: { answer: "red" },
      note: { answer: "no notes" },
    });
    // …the payment card is untouched by the answer…
    expect(mocks.decideApproval).not.toHaveBeenCalled();
    expect(container.querySelector('[data-kind="broker"]')).not.toBeNull();
    // …and deciding the payment leaves the question alone.
    snapshotQuestions = [];
    await act(async () => {
      buttonByText("approvals.deny").click();
    });
    expect(mocks.decideApproval).toHaveBeenCalledWith("brok_1", "deny");
    expect(mocks.denyApprovalQuestion).not.toHaveBeenCalled();
  });

  it("notifies once for a newly seen question", async () => {
    snapshotQuestions = [designQuestion()];
    await mount();
    await poll();
    const notices = mocks.notifyTaskComplete.mock.calls.filter(
      (c) => c[0] === "approvals.questionTitle",
    );
    expect(notices.length).toBe(1);
  });
});

describe("question answer builders", () => {
  it("a single-property schema answers that property's value directly", () => {
    const q = designQuestion();
    const onlyColor: ApprovalQuestion = { ...q, requests: [q.requests[0]] };
    expect(
      buildInputResponses(onlyColor, { color: { choice: "0" } }),
    ).toEqual({ color: { answer: "blue" } });
    // Unchosen single optional-style property → the key is omitted.
    expect(
      buildInputResponses(
        { ...onlyColor, requests: [{ ...q.requests[0], fields: q.requests[0].fields!.map((f) => ({ ...f, required: false })) }] },
        {},
      ),
    ).toEqual({});
  });

  it("a multi-property schema answers an object of the filled properties only", () => {
    const q: ApprovalQuestion = {
      ...designQuestion(),
      requests: [
        {
          key: "spec",
          message: "Describe the banner",
          url: null,
          fields: [
            {
              name: "headline",
              label: "Headline",
              kind: "text",
              options: null,
              required: true,
              description: null,
            },
            {
              name: "count",
              label: "Count",
              kind: "number",
              options: null,
              required: false,
              description: null,
            },
            {
              name: "dark",
              label: "Dark mode",
              kind: "boolean",
              options: null,
              required: false,
              description: null,
            },
          ],
        },
      ],
    };
    expect(
      buildInputResponses(q, {
        spec: { headline: "Sale", count: "3", dark: "" },
      }),
    ).toEqual({ spec: { answer: { headline: "Sale", count: 3 } } });
    expect(questionAnswerComplete(q, { spec: { headline: "" } })).toBe(false);
    expect(questionAnswerComplete(q, { spec: { headline: "Sale" } })).toBe(
      true,
    );
  });

  it("gates completeness per request: enum required + free text both needed", () => {
    const q = designQuestion();
    expect(questionAnswerComplete(q, {})).toBe(false);
    expect(questionAnswerComplete(q, { color: { choice: "1" } })).toBe(false);
    expect(
      questionAnswerComplete(q, {
        color: { choice: "1" },
        note: { "": "hi" },
      }),
    ).toBe(true);
  });
});

/** A parked plan (P3): class "plan_gate", steps on the pending. */
function planPending(): ApprovalPending {
  const now = Math.floor(Date.now() / 1000);
  return {
    id: "plan_1",
    tool: "update_plan",
    bot_id: "bot-7",
    session_id: "s1",
    class: "plan_gate",
    kind: "broker",
    summary: "Plan approval — 2 steps. First: Research the options",
    payment: null,
    plan_steps: ["Research the options", "Write the report"],
    created_at: now,
    expires_at: now + 900,
    review: null,
  };
}

describe("ApprovalCard plan pending (P3)", () => {
  it("renders the plan card — steps verbatim, Approve/Edit/Decline, no payment buttons", async () => {
    snapshot = { pending: [planPending()] };
    await mount();
    const card = container.querySelector('[data-kind="plan-gate"]');
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("approvals.planGateTitle");
    expect(card!.textContent).toContain("Research the options");
    expect(card!.textContent).toContain("Write the report");
    const labels = buttons().map((b) => b.textContent);
    expect(labels).toEqual([
      "approvals.planGateApprove",
      "approvals.planGateEdit",
      "approvals.planGateDecline",
    ]);
    // A plan pending never routes through the payment decide.
    expect(container.textContent).not.toContain("approvals.allowOnce");
  });

  it("Approve posts the plan approve decision", async () => {
    snapshot = { pending: [planPending()] };
    await mount();
    await act(async () => {
      buttonByText("approvals.planGateApprove").click();
    });
    expect(mocks.decidePlanApproval).toHaveBeenCalledWith(
      "plan_1",
      "approve",
      undefined,
    );
    expect(mocks.decideApproval).not.toHaveBeenCalled();
  });

  it("Decline posts the plan decline decision", async () => {
    snapshot = { pending: [planPending()] };
    await mount();
    await act(async () => {
      buttonByText("approvals.planGateDecline").click();
    });
    expect(mocks.decidePlanApproval).toHaveBeenCalledWith(
      "plan_1",
      "decline",
      undefined,
    );
  });

  it("Edit opens one editor per step and posts the owner's replacement list", async () => {
    snapshot = { pending: [planPending()] };
    await mount();
    await act(async () => {
      buttonByText("approvals.planGateEdit").click();
    });
    const areas = [...container.querySelectorAll("textarea")];
    expect(areas).toHaveLength(2);
    expect(areas[0].value).toBe("Research the options");
    const setter = Object.getOwnPropertyDescriptor(
      HTMLTextAreaElement.prototype,
      "value",
    )!.set!;
    await act(async () => {
      setter.call(areas[0], "Research only vendor A");
      areas[0].dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => {
      buttonByText("approvals.planGateSaveApprove").click();
    });
    expect(mocks.decidePlanApproval).toHaveBeenCalledWith("plan_1", "edit", [
      "Research only vendor A",
      "Write the report",
    ]);
  });
});

/** A settled record in the PARSED shape getApprovals serves. */
function settledRecord(
  overrides: Partial<ApprovalSettled> = {},
): ApprovalSettled {
  const now = Math.floor(Date.now() / 1000);
  return {
    id: "brok_settled_1",
    bot_id: "bot-7",
    session_id: "s1",
    turn_id: null,
    tool: "stripe_create_charge",
    class: "payment",
    kind: "broker",
    summary: "Charge a card via Stripe",
    payment: { amount: "2500", currency: "USD", description: "Pro plan" },
    review: null,
    created_at: now - 600,
    expires_at: now - 60,
    state: "approved",
    resolution: "decided",
    decided_at: now - 30,
    late_decision: null,
    late_decided_at: null,
    late_decidable: false,
    late_window_ends_at: null,
    continuation: null,
    ...overrides,
  };
}

describe("ApprovalCard settled receipts (Q11)", () => {
  it("an approved settled record shows the payment facts + Approved badge, bot NAME — no buttons, no raw ids", async () => {
    snapshotSettled = [settledRecord()];
    await mount(new Map([["bot-7", "RigBot Seven"]]));
    const card = container.querySelector('[data-kind="settled"]');
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("approvals.settledApproved");
    expect(card!.querySelector(".approval-prompt-amount")?.textContent).toBe(
      `${formatPaymentAmount("2500")}USD`,
    );
    expect(card!.textContent).toContain("Pro plan");
    expect(card!.textContent).toContain("approvals.botLabel|RigBot Seven");
    expect(card!.textContent).not.toContain("bot-7");
    expect(card!.textContent).not.toContain("stripe_create_charge");
    // A receipt has no decision buttons at all.
    expect([...card!.querySelectorAll("button")]).toEqual([]);
  });

  it("a denied settled record shows the Denied badge", async () => {
    snapshotSettled = [settledRecord({ state: "denied" })];
    await mount();
    const card = container.querySelector('[data-kind="settled"]');
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("approvals.settledDenied");
    expect(card!.textContent).not.toContain("approvals.settledApproved");
  });

  it("an expired record inside its late window shows the hint + Allow once/Deny, deciding via the same route", async () => {
    const now = Math.floor(Date.now() / 1000);
    snapshotSettled = [
      settledRecord({
        state: "expired",
        resolution: "timeout",
        decided_at: null,
        late_decidable: true,
        late_window_ends_at: now + 3600,
      }),
    ];
    await mount();
    const card = container.querySelector('[data-kind="settled"]');
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("approvals.settledExpired");
    expect(card!.textContent).toContain("approvals.lateHint");
    const labels = [...card!.querySelectorAll("button")].map((b) => b.textContent);
    expect(labels).toEqual(["approvals.allowOnce", "approvals.deny"]);
    await act(async () => {
      buttonByText("approvals.allowOnce").click();
    });
    expect(mocks.decideApproval).toHaveBeenCalledWith(
      "brok_settled_1",
      "allow_once",
    );
    mocks.decideApproval.mockClear();
    await act(async () => {
      buttonByText("approvals.deny").click();
    });
    expect(mocks.decideApproval).toHaveBeenCalledWith("brok_settled_1", "deny");
  });

  it("an expired record past its late window shows only the Expired badge — no buttons", async () => {
    snapshotSettled = [
      settledRecord({
        state: "expired",
        resolution: "timeout",
        decided_at: null,
        late_decidable: false,
      }),
    ];
    await mount();
    const card = container.querySelector('[data-kind="settled"]');
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("approvals.settledExpired");
    expect(card!.textContent).not.toContain("approvals.lateHint");
    expect([...card!.querySelectorAll("button")]).toEqual([]);
  });

  it("a late-denied record shows the late badge + the finished continuation line", async () => {
    const now = Math.floor(Date.now() / 1000);
    snapshotSettled = [
      settledRecord({
        state: "expired",
        resolution: "timeout",
        decided_at: null,
        late_decision: "deny",
        late_decided_at: now - 120,
        continuation: { state: "done", error: null, finished_at: now - 60 },
      }),
    ];
    await mount();
    const card = container.querySelector('[data-kind="settled"]');
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("approvals.lateDenied");
    expect(card!.textContent).toContain("approvals.continuationDone");
    expect([...card!.querySelectorAll("button")]).toEqual([]);
  });

  it("a late-approved record with a running continuation shows the pending continuation line", async () => {
    const now = Math.floor(Date.now() / 1000);
    snapshotSettled = [
      settledRecord({
        state: "expired",
        resolution: "timeout",
        decided_at: null,
        late_decision: "allow",
        late_decided_at: now - 120,
        continuation: { state: "running", error: null, finished_at: null },
      }),
    ];
    await mount();
    const card = container.querySelector('[data-kind="settled"]');
    expect(card!.textContent).toContain("approvals.lateApproved");
    expect(card!.textContent).toContain("approvals.continuationPending");
  });

  it("a 410 late decide (window closed) surfaces the too-late note; a 409 surfaces already-decided", async () => {
    const now = Math.floor(Date.now() / 1000);
    snapshotSettled = [
      settledRecord({
        state: "expired",
        resolution: "timeout",
        decided_at: null,
        late_decidable: true,
        late_window_ends_at: now + 3600,
      }),
    ];
    await mount();
    mocks.decideApproval.mockImplementation(async () => {
      throw new mocks.ApprovalRequestError(410, "approval_too_late");
    });
    await act(async () => {
      buttonByText("approvals.allowOnce").click();
    });
    expect(container.textContent).toContain("approvals.tooLate");
    mocks.decideApproval.mockImplementation(async () => {
      throw new mocks.ApprovalRequestError(409, "approval_already_decided");
    });
    await act(async () => {
      buttonByText("approvals.deny").click();
    });
    expect(container.textContent).toContain("approvals.alreadyDecided");
  });

  it("settled records are scoped like pendings: another existing bot's receipt stays out of this DM", async () => {
    snapshotSettled = [settledRecord({ bot_id: "bot-9" })];
    await mount(undefined, ["bot-7", "bot-9"]);
    expect(container.querySelector('[data-kind="settled"]')).toBeNull();
  });
});

describe("sumPaymentAmounts", () => {
  it("adds amount strings exactly, across scales and signs", () => {
    expect(sumPaymentAmounts(["2500", "100"])).toBe("2600");
    expect(sumPaymentAmounts(["2500.50", "0.25"])).toBe("2500.75");
    expect(sumPaymentAmounts(["100", "250.50", "50"])).toBe("400.50");
    expect(sumPaymentAmounts(["-25.50", "10"])).toBe("-15.50");
    expect(sumPaymentAmounts(["0.1", "0.2"])).toBe("0.3");
  });

  it("returns null for a non-numeric amount", () => {
    expect(sumPaymentAmounts(["25.00 USD", "10"])).toBeNull();
    expect(sumPaymentAmounts(["", "10"])).toBeNull();
  });
});

const stackDecide = vi.fn(
  (_p: ApprovalPending, _d: "allow_once" | "deny") => {},
);

function stackPending(id: string, amount: string, currency = "USD"): ApprovalPending {
  return {
    ...richPaymentPending(),
    id,
    summary: `Charge a card via Stripe — ${id} (${amount} ${currency})`,
    payment: { amount, currency, description: `Charge ${id}` },
  };
}

async function mountStack(pendings: ApprovalPending[]) {
  await act(async () => {
    root.render(
      <ApprovalPendingStack
        pendings={pendings}
        busyId={null}
        onDecide={(p, d) => stackDecide(p, d)}
      />,
    );
  });
}

describe("ApprovalPendingStack (Q18)", () => {
  it("renders collapsed: count title + summed total for one shared currency, no cards", async () => {
    stackDecide.mockClear();
    await mountStack([
      stackPending("brok_a", "100"),
      stackPending("brok_b", "250.50"),
      stackPending("brok_c", "50"),
    ]);
    expect(container.querySelectorAll('[data-kind="broker"]')).toHaveLength(0);
    const head = container.querySelector(".approval-prompt-stack-head");
    expect(head).not.toBeNull();
    expect(head!.textContent).toContain("approvals.stackTitle|3");
    expect(head!.textContent).toContain("400.50");
    expect(head!.textContent).toContain("USD");
    expect(head!.getAttribute("aria-label")).toBe("approvals.stackExpand");
    expect(head!.getAttribute("aria-expanded")).toBe("false");
  });

  it("shows no total when the pendings mix currencies", async () => {
    await mountStack([
      stackPending("brok_a", "100", "USD"),
      stackPending("brok_b", "50", "EUR"),
    ]);
    expect(container.querySelector(".approval-prompt-stack-total")).toBeNull();
    expect(
      container.querySelector(".approval-prompt-stack-head")!.textContent,
    ).toContain("approvals.stackTitle|2");
  });

  it("expands to the individual cards; deciding one calls back with that pending only, and the stack stays expanded after it leaves", async () => {
    stackDecide.mockClear();
    const three = [
      stackPending("brok_a", "100"),
      stackPending("brok_b", "250.50"),
      stackPending("brok_c", "50"),
    ];
    await mountStack(three);
    const head = container.querySelector(
      ".approval-prompt-stack-head",
    ) as HTMLButtonElement;
    await act(async () => {
      head.click();
    });
    expect(head.getAttribute("aria-label")).toBe("approvals.stackCollapse");
    expect(container.querySelectorAll('[data-kind="broker"]')).toHaveLength(3);
    // Decide the FIRST card in the stack (its own Allow once).
    const firstCard = container.querySelector('[data-kind="broker"]')!;
    const allow = [...firstCard.querySelectorAll("button")].find(
      (b) => b.textContent === "approvals.allowOnce",
    )!;
    await act(async () => {
      allow.click();
    });
    expect(stackDecide).toHaveBeenCalledTimes(1);
    expect(stackDecide).toHaveBeenCalledWith(three[0], "allow_once");
    // The decided card leaves the snapshot; the other two stay
    // visible WITHOUT re-expanding (expanded state survives).
    await mountStack(three.slice(1));
    expect(container.querySelectorAll('[data-kind="broker"]')).toHaveLength(2);
    expect(container.textContent).toContain("Charge brok_b");
    expect(container.textContent).toContain("Charge brok_c");
  });
});
