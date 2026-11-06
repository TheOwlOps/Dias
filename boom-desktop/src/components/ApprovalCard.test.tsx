/** @vitest-environment jsdom */
/**
 * Approval surfaces (broker Phase 2; Wave 4 composition): the
 * in-transcript decision cards for the permission broker + the
 * saved-login consent flow.
 *
 * Pins the DESIGN invariants reachable from the desktop:
 * - a broker pending renders the server summary and all three
 *   decisions (allow once / allow + remember exact / deny), and
 *   decide() is called with the exact decision strings; the raw
 *   bot id is NEVER rendered — a bot line appears only when the
 *   host view supplies a resolvable display name;
 * - a consent pending renders NO remember affordance at all, and its
 *   body is the app-authored consent string whose only interpolated
 *   variable is the server summary (the bare hostname);
 * - a pending that vanishes from the snapshot vanishes from the UI;
 * - a failed decide surfaces the inline note and refreshes (the stale
 *   card disappears — never a dead button);
 * - the saved-grants section renders collapsed, expands, and its
 *   Revoke button calls the revoke route with the grant id;
 * - the waiting notification fires once per NEW pending id, not on
 *   every poll.
 *
 * The api + notifications modules are mocked; `useLanguage` is faked
 * with a t() that echoes the key and appends interpolated params, so
 * assertions see exactly which values a card interpolates.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  getApprovals: vi.fn(),
  decideApproval: vi.fn(async (_id: string, _decision: string) => {}),
  revokeApprovalGrant: vi.fn(async (_grantId: string) => {}),
  getNeedsHumanTickets: vi.fn(async () => [] as unknown[]),
  requeueTicket: vi.fn(async (_id: string) => {}),
  discardTicket: vi.fn(async (_id: string) => {}),
  notifyTaskComplete: vi.fn((_title: string, _body?: string) => {}),
  getAutoReview: vi.fn(async () => ({
    enabled: false,
    provider_id: null,
    model: null,
    timeout_secs: 15,
    rules: [],
    effective_provider: null,
    effective_model: null,
  })),
  saveAutoReview: vi.fn(async (cfg: unknown) => cfg),
}));

vi.mock("../lib/api", () => ({
  getApprovals: mocks.getApprovals,
  decideApproval: mocks.decideApproval,
  revokeApprovalGrant: mocks.revokeApprovalGrant,
  getAutoReview: mocks.getAutoReview,
  saveAutoReview: mocks.saveAutoReview,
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
  ApprovalsEndArea,
  NeedsHumanTicketCardView,
  useApprovalsSurface,
} from "./ApprovalCard";
import type { ApprovalGrant, ApprovalPending, TicketSummary } from "../lib/api";

/**
 * Wave 4 composition harness: ChatView renders the approvals surface
 * as hook + per-card views placed in the transcript + the end area.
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
      <ApprovalsEndArea
        notice={s.notice}
        grants={s.grants}
        botNames={botNames}
        busyId={s.busyId}
        onRevoke={(g) => void s.revoke(g)}
      />
    </div>
  );
}

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

function brokerPending(): ApprovalPending {
  const now = Math.floor(Date.now() / 1000);
  return {
    id: "brok_1",
    tool: "shell_run",
    bot_id: "bot-7",
    session_id: "s1",
    class: "shell",
    kind: "broker",
    summary: "npm test (cwd: /tmp/x)",
    created_at: now,
    expires_at: now + 900,
    review: null,
  };
}

function consentPending(): ApprovalPending {
  const now = Math.floor(Date.now() / 1000);
  return {
    id: "brok_2",
    tool: "browser_fill_saved_login",
    bot_id: "bot-7",
    session_id: "s1",
    class: "credential_fill",
    kind: "consent",
    summary: "example.com",
    created_at: now,
    expires_at: now + 900,
    review: null,
  };
}

function typedConsentPending(): ApprovalPending {
  const now = Math.floor(Date.now() / 1000);
  return {
    id: "brok_3",
    tool: "browser_type",
    bot_id: "bot-7",
    session_id: "s1",
    class: "credential_fill",
    kind: "consent",
    summary: "example.com",
    created_at: now,
    expires_at: now + 900,
    review: null,
  };
}

function grant(): ApprovalGrant {
  const now = Math.floor(Date.now() / 1000);
  return {
    id: "grant_1",
    bot_id: "bot-7",
    tool: "shell_run",
    summary: "npm test (cwd: /tmp/x)",
    created_at: now,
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
  };
}

let container: HTMLDivElement;
let root: Root;
/** The snapshot the mocked getApprovals currently serves. */
let snapshot: { pending: ApprovalPending[]; grants: ApprovalGrant[] };
/** The needs-human tickets the mocked route currently serves. */
let needsHuman: TicketSummary[];

beforeEach(() => {
  vi.useFakeTimers();
  snapshot = { pending: [], grants: [] };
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
    grants: snapshot.grants,
    broker_timeout_secs: 900,
  }));
  mocks.decideApproval.mockClear();
  mocks.decideApproval.mockImplementation(async () => {});
  mocks.revokeApprovalGrant.mockClear();
  mocks.revokeApprovalGrant.mockImplementation(async () => {});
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

function buttonContaining(text: string): HTMLButtonElement {
  const el = buttons().find((b) => (b.textContent ?? "").includes(text));
  expect(el, `button containing "${text}"`).toBeDefined();
  return el as HTMLButtonElement;
}

describe("ApprovalCard broker pending", () => {
  it("renders the server summary and all three decision buttons — and never the raw bot id", async () => {
    snapshot = { pending: [brokerPending()], grants: [] };
    await mount();
    const card = container.querySelector('[data-kind="broker"]');
    expect(card).not.toBeNull();
    // The title is the plain-language action phrase for the
    // pending's broker class (shell -> "Run a command"), never the
    // raw tool name; the tool name survives only in the title
    // tooltip the card already had.
    const title = card!.querySelector(".approval-prompt-title");
    expect(title?.textContent).toBe("approvals.actionShell");
    expect(title?.getAttribute("title")).toContain("shell_run");
    expect(card!.textContent).not.toContain("shell_run");
    // No bot line without a resolvable display name: the raw id is
    // an opaque identifier and must not reach the user.
    expect(card!.textContent).not.toContain("bot-7");
    expect(card!.textContent).not.toContain("approvals.botLabel");
    // The server-provided summary, verbatim plain text.
    expect(card!.textContent).toContain("npm test (cwd: /tmp/x)");
    expect(card!.textContent).toContain("approvals.expiresIn|15");
    expect(buttonByText("approvals.allowOnce")).toBeDefined();
    expect(buttonByText("approvals.allowRemember")).toBeDefined();
    expect(buttonByText("approvals.deny")).toBeDefined();
  });

  it("titles the card from the pending's broker class, for every class in the taxonomy", async () => {
    const cases: Array<[string, string, string]> = [
      // [class, tool, expected title key]
      ["file_write", "file_write", "approvals.actionFileWrite"],
      ["file_outside_workspace", "file_write", "approvals.actionFileOutside"],
      ["outbound_send", "telegram_send_message", "approvals.actionOutboundSend"],
      ["skill_install", "install_skill", "approvals.actionSkillInstall"],
      ["credential_fill", "browser_fill_saved_login", "approvals.actionCredentialFill"],
      ["browser_action", "browser_click", "approvals.actionBrowserAction"],
    ];
    for (const [cls, tool, key] of cases) {
      snapshot = {
        pending: [{ ...brokerPending(), id: `brok_${cls}`, class: cls, tool }],
        grants: [],
      };
      await mount();
      const title = container.querySelector(
        '[data-kind="broker"] .approval-prompt-title',
      );
      expect(title?.textContent, cls).toBe(key);
      expect(container.textContent, cls).not.toContain(tool);
      await act(async () => {
        root.unmount();
      });
      container = document.createElement("div");
      document.body.appendChild(container);
      root = createRoot(container);
    }
  });

  it("derives the title from the tool for legacy class-less pendings, generic when unclassifiable", async () => {
    snapshot = {
      pending: [{ ...brokerPending(), class: null, tool: "email_send" }],
      grants: [],
    };
    await mount();
    expect(
      container.querySelector('[data-kind="broker"] .approval-prompt-title')
        ?.textContent,
    ).toBe("approvals.actionOutboundSend");
    snapshot = {
      pending: [{ ...brokerPending(), class: null, tool: "some_future_tool" }],
      grants: [],
    };
    await poll();
    const title = container.querySelector(
      '[data-kind="broker"] .approval-prompt-title',
    );
    expect(title?.textContent).toBe("approvals.brokerTitle");
    expect(container.textContent).not.toContain("some_future_tool");
  });

  it("labels the card with the bot's display NAME when the host view resolves it — still never the id", async () => {
    snapshot = { pending: [brokerPending()], grants: [] };
    await mount(new Map([["bot-7", "RigBot Seven"]]));
    const card = container.querySelector('[data-kind="broker"]');
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("approvals.botLabel|RigBot Seven");
    expect(card!.textContent).not.toContain("bot-7");
  });

  it("calls decideApproval with the exact decision strings", async () => {
    snapshot = { pending: [brokerPending()], grants: [] };
    await mount();
    await act(async () => {
      buttonByText("approvals.allowRemember").click();
    });
    expect(mocks.decideApproval).toHaveBeenCalledWith("brok_1", "allow_remember");
    mocks.decideApproval.mockClear();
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

  it("renders no decision cards when the snapshot is empty — only the compact Auto Review row (Fix 4 + Wave S1 G1)", async () => {
    snapshot = { pending: [], grants: [] };
    await mount();
    expect(container.querySelector('[data-kind="broker"]')).toBeNull();
    expect(container.querySelector('[data-kind="consent"]')).toBeNull();
    expect(
      buttons().find((b) => b.textContent === "approvals.savedTitle (0)"),
    ).toBeUndefined();
    // The one thing that DOES render: the compact Auto Review row
    // (Wave S1, G1 — "Tool approvals · Auto Review: On/Off"), so the
    // feature can be enabled from an empty chat in one click.
    expect(buttonContaining("approvals.autoReviewTitle")).toBeDefined();
  });

  it("a pending that vanishes from the snapshot disappears from the UI", async () => {
    snapshot = { pending: [brokerPending()], grants: [] };
    await mount();
    expect(container.querySelector('[data-kind="broker"]')).not.toBeNull();
    snapshot = { pending: [], grants: [] };
    await poll();
    expect(container.querySelector('[data-kind="broker"]')).toBeNull();
    // The card is gone; the compact Auto Review row remains
    // (it renders in the empty state too — Fix 4).
    expect(container.textContent).toContain("approvals.autoReviewTitle");
    expect(container.querySelector('[data-kind="consent"]')).toBeNull();
  });
});

describe("ApprovalCard consent pending", () => {
  it("renders NO remember button and interpolates only the hostname into the app-authored body", async () => {
    snapshot = { pending: [consentPending()], grants: [] };
    await mount();
    const card = container.querySelector('[data-kind="consent"]');
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("approvals.consentTitle");
    // No raw bot id on the consent card either.
    expect(card!.textContent).not.toContain("bot-7");
    expect(card!.textContent).not.toContain("approvals.botLabel");
    // Body = the app-authored consent string; the one interpolated
    // value is the server summary (the bare hostname token).
    expect(card!.textContent).toContain("approvals.consentBody|example.com");
    expect(buttonByText("approvals.allowOnce")).toBeDefined();
    expect(buttonByText("approvals.deny")).toBeDefined();
    expect(
      buttons().find((b) => b.textContent === "approvals.allowRemember"),
    ).toBeUndefined();
    expect(card!.textContent).not.toContain("approvals.allowRemember");
  });

  it("a consent pending with no hostname renders the no-host wording and still no remember button", async () => {
    snapshot = { pending: [{ ...consentPending(), summary: null }], grants: [] };
    await mount();
    const card = container.querySelector('[data-kind="consent"]');
    expect(card).not.toBeNull();
    // No-host wording interpolates NOTHING (the fake t() would echo
    // "approvals.consentBody|<value>" for the host branch).
    expect(card!.textContent).toContain("approvals.consentBodyNoHost");
    expect(card!.textContent).not.toContain("approvals.consentBody|");
    expect(
      buttons().find((b) => b.textContent === "approvals.allowRemember"),
    ).toBeUndefined();
  });

  it("consent allow-once still decides with allow_once", async () => {
    snapshot = { pending: [consentPending()], grants: [] };
    await mount();
    await act(async () => {
      buttonByText("approvals.allowOnce").click();
    });
    expect(mocks.decideApproval).toHaveBeenCalledWith("brok_2", "allow_once");
  });
});

describe("ApprovalCard typed-password consent pending (Phase 5)", () => {
  it("renders the TYPED strings with ONLY the hostname interpolated, and no remember button", async () => {
    snapshot = { pending: [typedConsentPending()], grants: [] };
    await mount();
    const card = container.querySelector('[data-kind="consent"]');
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("approvals.consentTypedTitle");
    // The typed body, with the bare hostname as its sole variable.
    expect(card!.textContent).toContain("approvals.consentTypedBody|example.com");
    // The vault wording must NOT appear for a typed fill (it claims
    // "saved credentials" — a lie here).
    expect(card!.textContent).not.toContain("approvals.consentTitle");
    expect(card!.textContent).not.toContain("approvals.consentBody");
    expect(buttonByText("approvals.allowOnce")).toBeDefined();
    expect(buttonByText("approvals.deny")).toBeDefined();
    expect(
      buttons().find((b) => b.textContent === "approvals.allowRemember"),
    ).toBeUndefined();
    expect(card!.textContent).not.toContain("approvals.allowRemember");
  });

  it("a typed consent pending with no hostname renders the typed no-host string, interpolating nothing", async () => {
    snapshot = { pending: [{ ...typedConsentPending(), summary: null }], grants: [] };
    await mount();
    const card = container.querySelector('[data-kind="consent"]');
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("approvals.consentTypedTitle");
    expect(card!.textContent).toContain("approvals.consentTypedBodyNoHost");
    expect(card!.textContent).not.toContain("approvals.consentTypedBody|");
    expect(card!.textContent).not.toContain("approvals.consentBodyNoHost");
    expect(
      buttons().find((b) => b.textContent === "approvals.allowRemember"),
    ).toBeUndefined();
  });

  it("typed consent allow-once decides with allow_once for its own id", async () => {
    snapshot = { pending: [typedConsentPending()], grants: [] };
    await mount();
    await act(async () => {
      buttonByText("approvals.allowOnce").click();
    });
    expect(mocks.decideApproval).toHaveBeenCalledWith("brok_3", "allow_once");
  });
});

describe("ApprovalCard decide failure", () => {
  it("surfaces the inline note, refreshes, and the stale card disappears", async () => {
    snapshot = { pending: [brokerPending()], grants: [] };
    await mount();
    expect(container.querySelector('[data-kind="broker"]')).not.toBeNull();
    mocks.decideApproval.mockImplementation(async () => {
      throw new Error("approval request not found or expired");
    });
    // By the time the refresh after the failed decide runs, the
    // server no longer lists the pending (it expired).
    snapshot = { pending: [], grants: [] };
    await act(async () => {
      buttonByText("approvals.allowOnce").click();
    });
    expect(container.textContent).toContain("approvals.decideFailed");
    expect(container.querySelector('[data-kind="broker"]')).toBeNull();
    expect(mocks.getApprovals.mock.calls.length).toBeGreaterThan(1);
  });
});

describe("ApprovalCard saved grants", () => {
  it("renders the collapsible section and revoke calls through with the grant id", async () => {
    snapshot = { pending: [], grants: [grant()] };
    await mount();
    const toggle = buttonByText("approvals.savedTitle (1)");
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    // Collapsed: the grant rows (and their Revoke buttons) are not shown yet.
    expect(
      buttons().find((b) => b.textContent === "approvals.revoke"),
    ).toBeUndefined();
    await act(async () => {
      toggle.click();
    });
    expect(container.textContent).toContain("npm test (cwd: /tmp/x)");
    // Grant rows follow the same rule as the cards: no raw bot id
    // without a resolvable display name.
    expect(container.textContent).not.toContain("bot-7");
    expect(container.textContent).not.toContain("approvals.botLabel");
    await act(async () => {
      buttonByText("approvals.revoke").click();
    });
    expect(mocks.revokeApprovalGrant).toHaveBeenCalledWith("grant_1");
  });

  it("labels a grant row with the resolved bot NAME when the host view supplies one", async () => {
    snapshot = { pending: [], grants: [grant()] };
    await mount(new Map([["bot-7", "RigBot Seven"]]));
    const toggle = buttonByText("approvals.savedTitle (1)");
    await act(async () => {
      toggle.click();
    });
    expect(container.textContent).toContain("approvals.botLabel|RigBot Seven");
    expect(container.textContent).not.toContain("bot-7");
  });
});

describe("ApprovalCard waiting notification", () => {
  it("fires once per new pending id — not on every poll — and again for a genuinely new id", async () => {
    snapshot = { pending: [brokerPending()], grants: [] };
    await mount();
    expect(mocks.notifyTaskComplete).toHaveBeenCalledTimes(1);
    expect(mocks.notifyTaskComplete).toHaveBeenCalledWith(
      "approvals.title",
      "approvals.waitingNotification",
    );
    await poll();
    await poll();
    expect(mocks.notifyTaskComplete).toHaveBeenCalledTimes(1);
    snapshot = { pending: [brokerPending(), consentPending()], grants: [] };
    await poll();
    expect(mocks.notifyTaskComplete).toHaveBeenCalledTimes(2);
    await poll();
    expect(mocks.notifyTaskComplete).toHaveBeenCalledTimes(2);
  });

  it("does not fire when no pending appears", async () => {
    snapshot = { pending: [], grants: [grant()] };
    await mount();
    await poll();
    expect(mocks.notifyTaskComplete).not.toHaveBeenCalled();
  });
});

describe("ApprovalCard auto review annotation + editor", () => {
  it("renders the review verdict, reason and cited rule text on a broker card", async () => {
    snapshot = {
      pending: [
        {
          ...brokerPending(),
          review: {
            status: "ok" as const,
            verdict: "ask",
            reason: "owner wants to check sends",
            rules: ["Ask me before sending any email"],
          },
        },
      ],
      grants: [],
    };
    await mount();
    const card = container.querySelector('[data-kind="broker"]');
    expect(card!.textContent).toContain("approvals.reviewLabel");
    expect(card!.textContent).toContain("approvals.reviewAsk");
    expect(card!.textContent).toContain("owner wants to check sends");
    expect(card!.textContent).toContain("Ask me before sending any email");
  });

  it("renders the unavailable annotation on a consent card", async () => {
    snapshot = {
      pending: [{ ...consentPending(), review: { status: "unavailable" as const } }],
      grants: [],
    };
    await mount();
    const card = container.querySelector('[data-kind="consent"]');
    expect(card!.textContent).toContain("approvals.reviewUnavailable");
  });

  it("renders the Auto Review editor section next to saved approvals", async () => {
    snapshot = { pending: [brokerPending()], grants: [] };
    await mount();
    expect(container.textContent).toContain("approvals.autoReviewTitle");
  });

  it("renders the compact Auto Review row in the totally empty state, and enabling it from the popover saves through the existing PUT", async () => {
    // Fix 4 (2026-11-03) first-enable discoverability: no pendings,
    // no grants, feature disabled, no rules — the section shell and
    // its toggle must still render, or there is no way to ever
    // turn Auto Review on from an empty chat.
    snapshot = { pending: [], grants: [] };
    mocks.saveAutoReview.mockClear();
    await mount();
    const toggle = buttonContaining("approvals.autoReviewTitle");
    // At rest the row names the area AND the Auto Review state, and
    // the editor popover is not shown yet.
    expect(toggle.textContent).toContain("approvals.title");
    expect(toggle.textContent).toContain("appearance.off");
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(container.querySelector(".approval-autoreview-popover")).toBeNull();
    expect(
      buttons().find((b) => b.textContent === "approvals.autoReviewSave"),
    ).toBeUndefined();
    // Expanding opens the editor in the anchored popover (overlay —
    // the form is NOT in the transcript flow).
    await act(async () => {
      toggle.click();
    });
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(container.querySelector(".approval-autoreview-popover")).not.toBeNull();
    const enableBox = container.querySelector(
      'input[type="checkbox"]',
    ) as HTMLInputElement | null;
    expect(enableBox).not.toBeNull();
    expect(enableBox!.checked).toBe(false);
    // Toggling it on and saving issues the existing PUT through the
    // approvals API with enabled: true.
    await act(async () => {
      enableBox!.click();
    });
    expect(enableBox!.checked).toBe(true);
    await act(async () => {
      buttonByText("approvals.autoReviewSave").click();
    });
    expect(mocks.saveAutoReview).toHaveBeenCalledWith(
      expect.objectContaining({ enabled: true, rules: [] }),
    );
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
      { ...brokerPending(), id: "brok_main", bot_id: "main", session_id: "mainrev1" },
    ];
    await mount(undefined, ROSTER);
    const card = container.querySelector('[data-kind="broker"]');
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("npm test (cwd: /tmp/x)");
    await act(async () => {
      buttonByText("approvals.deny").click();
    });
    expect(mocks.decideApproval).toHaveBeenCalledWith("brok_main", "deny");
  });

  it("renders a deleted bot's pending (bot_id not in the roster) in the open DM", async () => {
    snapshot.pending = [
      { ...brokerPending(), id: "brok_gone", bot_id: "bot-gone", session_id: "botmsg_bot-gone" },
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
      { ...brokerPending(), id: "brok_other", bot_id: "bot-9", session_id: "botmsg_bot-9" },
    ];
    await mount(undefined, ROSTER);
    expect(container.querySelector('[data-kind="broker"]')).toBeNull();
  });

  it("still renders legacy bot-less pendings (bot_id null) in the open DM", async () => {
    snapshot.pending = [
      { ...brokerPending(), id: "brok_legacy", bot_id: null, session_id: null },
    ];
    await mount(undefined, ROSTER);
    expect(container.querySelector('[data-kind="broker"]')).not.toBeNull();
  });

  it("renders a consent pending born from a main-chat turn (bot_id 'main'), exactly 2 buttons", async () => {
    snapshot.pending = [
      { ...consentPending(), id: "brok_main_consent", bot_id: "main", session_id: "mainrev1" },
    ];
    await mount(undefined, ROSTER);
    const card = container.querySelector('[data-kind="consent"]');
    expect(card).not.toBeNull();
    const labels = [...card!.querySelectorAll("button")].map((b) => b.textContent);
    expect(labels).toEqual(["approvals.allowOnce", "approvals.deny"]);
  });

  it("notifies for a newly seen orphan pending (bot_id 'main')", async () => {
    snapshot.pending = [
      { ...brokerPending(), id: "brok_main", bot_id: "main", session_id: "mainrev1" },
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
