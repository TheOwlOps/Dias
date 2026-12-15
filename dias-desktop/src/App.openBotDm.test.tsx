/** @vitest-environment jsdom */
/**
 * Regression test for the Wave 2 finisher defect (reviewer item 4):
 * the group view's decision pointer must open the CLICKED bot's DM.
 *
 * This exercises the REAL wiring, not a mocked onOpenBot:
 *  - the real App (its group/DM ternary, its real handleOpenBotDm,
 *    its real activeBotId state),
 *  - the real ChatView (its mount initializer + roster-restore effect
 *    reading localStorage `dias.activeBotId`),
 *  - the real unmount/remount sequence: selecting the group unmounts
 *    ChatView; the pointer click must land in Beta's DM even though
 *    Alpha was the previously active bot.
 * Only the surrounding chrome is stubbed (Sidebar, BotPanel, modals)
 * and GroupChatView is replaced by a stand-in that invokes the real
 * `onOpenBot` prop App passes it — the pointer component's own
 * id-passing contract is covered by GroupDecisionPointer.test.tsx.
 * lib/api is mocked; crucially `setActiveBot` NEVER settles, which
 * deterministically reproduces the original race window: the old
 * implementation awaited that call (inside the unmounted ChatView's
 * stale switchBot closure) before persisting the target, so the
 * remounted ChatView re-read the stale stored id and opened Alpha.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const ALPHA = {
  id: "bot-alpha",
  name: "Alpha",
  description: "",
  system_prompt: "",
  avatar_emoji: "A",
  allowed_tools: [],
  denied_tools: [],
  channel_bindings: [],
  is_active: true,
};
const BETA = { ...ALPHA, id: "bot-beta", name: "Beta", avatar_emoji: "B" };
const GROUP_ID = "group-1";

const mocks = vi.hoisted(() => ({
  listBots: vi.fn(),
  setActiveBot: vi.fn(),
  never: () => new Promise<never>(() => {}),
}));
const never = mocks.never;

vi.mock("./lib/api", () => ({
  API_BASE: "http://localhost:0",
  apiAuthHeaders: () => ({}),
  getApiToken: () => "test-token",
  listBots: mocks.listBots,
  setActiveBot: mocks.setActiveBot,
  listSessions: vi.fn(async () => []),
  listBotTemplates: vi.fn(async () => []),
  getSessionMessages: vi.fn(async () => []),
  getSessionPlan: vi.fn(async () => null),
  getLastTurnDigest: vi.fn(async () => null),
  getTurnStatus: vi.fn(mocks.never),
  getBrowserStatus: vi.fn(mocks.never),
  postChat: vi.fn(mocks.never),
  cancelTurn: vi.fn(async () => ({})),
  compactSession: vi.fn(async () => ({})),
  isProviderNotConfiguredError: () => false,
  isAgentBusyError: () => false,
  getApprovals: vi.fn(async () => ({ pending: [], grants: [], broker_timeout_secs: null })),
  getNeedsHumanTickets: vi.fn(async () => []),
  getAutoReview: vi.fn(async () => null),
  saveAutoReview: vi.fn(async () => ({})),
  decideApproval: vi.fn(async () => ({})),
  revokeApprovalGrant: vi.fn(async () => ({})),
  requeueTicket: vi.fn(async () => ({})),
  discardTicket: vi.fn(async () => ({})),
  browserViewUrl: () => "",
  postBrowserViewInput: vi.fn(async () => ({})),
  getProvidersState: vi.fn(async () => ({ providers: [], active: null })),
  setProviderEffort: vi.fn(async () => ({})),
  setProviderModel: vi.fn(async () => ({})),
  previewMcpImport: vi.fn(async () => { throw new Error("no tauri in test"); }),
  refreshAutoLocation: vi.fn(async () => {}),
  getUserLocationAuto: vi.fn(async () => ({ enabled: false, auto: null, location_watch_active: false })),
}));

vi.mock("./lib/botGroups", () => ({
  getGroups: vi.fn(async () => [
    { id: GROUP_ID, name: "Team One", bot_ids: [ALPHA.id, BETA.id], chief_bot_id: ALPHA.id, created_at: "2026-01-01T00:00:00Z", last_message: null },
  ]),
  getGroupPreviewLegacy: vi.fn(async () => null),
  previewFromGroup: () => null,
  reconcileGroups: (_prev: unknown, list: unknown) => list,
  reconcilePreviews: (_prev: unknown, map: unknown) => map,
}));

vi.mock("./lib/notify", () => ({
  TOAST_DURATIONS: { success: 1, error: 1, info: 1 },
  notify: { success: vi.fn(), error: vi.fn(), info: vi.fn(), warning: vi.fn(), promise: vi.fn(), dismiss: vi.fn() },
}));

vi.mock("./lib/speech", () => ({
  useSpeechStatus: () => null,
  speakText: vi.fn(async () => ""),
  transcribeAudio: vi.fn(async () => ""),
  transcribeClip: vi.fn(async () => ({ text: "", language: null, engine: null })),
  isTranscriptionUnavailable: () => false,
  fetchSpeechStatus: vi.fn(async () => null),
}));

// --- Chrome stubs: not under test, kept minimal but prop-faithful. ---
vi.mock("./components/Sidebar", () => ({
  default: (props: { onSelectGroup: (id: string) => void; activeBotId: string | null; activeGroupId: string | null }) => (
    <div>
      <span data-testid="sidebar-active-bot">{props.activeBotId ?? "none"}</span>
      <button type="button" data-testid="open-group" onClick={() => props.onSelectGroup(GROUP_ID)}>
        Team One
      </button>
    </div>
  ),
}));
vi.mock("./components/BotPanel", () => ({
  default: (props: { bot: { name: string } }) => <h2 className="botpanel-name">{props.bot.name}</h2>,
}));
vi.mock("./components/GroupChatView", () => ({
  // Stand-in for the group view: its decision pointer for Beta, wired
  // to the REAL onOpenBot prop App passes (same call the real
  // GroupDecisionPointer makes; see GroupDecisionPointer.test.tsx).
  default: (props: { onOpenBot?: (id: string) => void }) => (
    <div className="group-view">
      <button type="button" data-testid="pointer-beta" onClick={() => props.onOpenBot?.(BETA.id)}>
        Beta is waiting for your decision — open their chat to review
      </button>
    </div>
  ),
}));
vi.mock("./components/BotGroupManager", () => ({ NewGroupModal: () => null }));
vi.mock("./components/SettingsModal", () => ({ SettingsModal: () => null }));
vi.mock("./components/Marketplace", () => ({ Marketplace: () => null }));
vi.mock("./components/UpdateChecker", () => ({ default: () => null }));
vi.mock("./components/WindowControls", () => ({ default: () => null }));
vi.mock("./components/BackendStatus", () => ({ default: () => null }));
vi.mock("./components/WelcomeGate", () => ({
  default: (props: { children: React.ReactNode }) => <>{props.children}</>,
}));
vi.mock("./components/CommandPalette", () => ({ default: () => null }));
vi.mock("./components/Tooltip", () => ({ Tooltip: () => null }));

import App from "./App";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

// jsdom gaps the real ChatView/App tree touches on mount.
if (typeof window !== "undefined" && !window.matchMedia) {
  window.matchMedia = ((query: string) => ({
    matches: false,
    media: query,
    onchange: null,
    addEventListener: () => {},
    removeEventListener: () => {},
    addListener: () => {},
    removeListener: () => {},
    dispatchEvent: () => false,
  })) as typeof window.matchMedia;
}
class NoopObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}
(globalThis as Record<string, unknown>).ResizeObserver ??= NoopObserver;
(globalThis as Record<string, unknown>).IntersectionObserver ??= NoopObserver;
if (typeof Element !== "undefined" && !Element.prototype.scrollIntoView) {
  Element.prototype.scrollIntoView = () => {};
}

let root: Root | null = null;
let host: HTMLDivElement | null = null;

beforeEach(() => {
  localStorage.clear();
  // Alpha is the previously active bot — the stored selection every
  // fresh ChatView mount would restore.
  localStorage.setItem("dias.activeBotId", ALPHA.id);
  localStorage.setItem("dias.locale", "en");
  localStorage.setItem("dias.setupComplete", "true");
  mocks.listBots.mockReset();
  mocks.listBots.mockResolvedValue([ALPHA, BETA]);
  mocks.setActiveBot.mockReset();
  // The server switch NEVER settles: the exact race window of the bug.
  mocks.setActiveBot.mockImplementation(never);
});

afterEach(() => {
  act(() => root?.unmount());
  host?.remove();
  root = null;
  host = null;
  localStorage.clear();
});

async function flush(times = 6) {
  for (let i = 0; i < times; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
  }
}

function click(testId: string) {
  const el = host!.querySelector(`[data-testid="${testId}"]`);
  expect(el, `element ${testId}`).not.toBeNull();
  act(() => {
    el!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
}

const headerBotName = () => host!.querySelector(".tc-header-name")?.textContent?.trim() ?? null;

describe("App open-bot-DM navigation (Wave 2 pointer defect)", () => {
  it("opens the NON-active bot's DM when its group decision pointer is clicked, even while the server switch never settles", async () => {
    host = document.createElement("div");
    document.body.appendChild(host);
    root = createRoot(host);
    await act(async () => {
      root!.render(<App />);
    });
    await flush();

    // Starts in Alpha's DM (the previously active bot).
    expect(headerBotName()).toBe("Alpha");

    // Open the group: ChatView unmounts (App's ternary), the group
    // stand-in renders with App's real onOpenBot prop.
    click("open-group");
    await flush();
    expect(host.querySelector(".group-view")).not.toBeNull();
    expect(headerBotName()).toBeNull();

    // Click Beta's decision pointer.
    click("pointer-beta");
    await flush();

    // The remounted ChatView must be Beta's DM — header, App-level
    // selection (BotPanel title), and the persisted selection agree.
    expect(headerBotName()).toBe("Beta");
    expect(host.querySelector(".botpanel-name")?.textContent?.trim()).toBe("Beta");
    expect(localStorage.getItem("dias.activeBotId")).toBe(BETA.id);
  });
});
