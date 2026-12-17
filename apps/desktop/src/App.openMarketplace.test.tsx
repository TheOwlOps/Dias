/** @vitest-environment jsdom */
/**
 * Regression test for the Marketplace blank-first-open defect (found by
 * the Wave 5 reviewer, root-caused to the MCP/Connections consolidation
 * signature change in 40b5923e):
 *
 * Sidebar wires its two Marketplace buttons as
 * `onClick={onOpenMarketplace}` directly, so React passes the click
 * MouseEvent as the FIRST argument. App's
 * `handleOpenMarketplace(tab = "bots", …)` only defaults on
 * `undefined` — the event object landed in `tab`, Marketplace mounted
 * with an initialTab that is neither "bots" nor "connections", and the
 * dialog opened with NO tab selected and an EMPTY body.
 *
 * This exercises the REAL wiring end to end:
 *  - the real App (its real handleOpenMarketplace + the
 *    `{marketplaceOpen && <Marketplace/>}` gate),
 *  - the real Sidebar (both call sites: the expanded footer's
 *    settings-btn and the collapsed rail's icon-btn),
 *  - a real click dispatched on the real button, so the handler
 *    receives exactly the MouseEvent-shaped argument production
 *    passes.
 *
 * Connections Wave 3 end state: handleOpenMarketplace is now
 * argument-less (the Marketplace has exactly one tab — Bots — and
 * connections live in the ConnectionsDialog), so the event-as-tab
 * corruption is impossible by construction. The probe below pins
 * what remains of the contract: the dialog mounts on the click,
 * App hands it an onOpenConnections hand-over, and onClose unmounts
 * it. The catalog body itself is covered by Marketplace.test.tsx.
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

const mocks = vi.hoisted(() => ({
  listBots: vi.fn(),
  setActiveBot: vi.fn(),
  never: () => new Promise<never>(() => {}),
  marketplaceOpens: [] as Array<{ hasOpenConnections: boolean; focusKey: string | null }>,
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
  // Sidebar's own lib/api surface.
  updateBot: vi.fn(async () => ({})),
  deleteBot: vi.fn(async () => ({})),
  getSidebarOrder: vi.fn(async () => []),
  setSidebarOrder: vi.fn(async () => ({})),
  getSidebarPins: vi.fn(async () => []),
  setSidebarPins: vi.fn(async () => ({})),
  // lib/connectionStatus's surface (Sidebar's connection-status
  // strip polls it on mount). These two were missing: vitest's mock
  // proxy throws on access, the throw rejected fetchConnectionStatus
  // before its per-leg .catch could attach, and the run exited 1 on
  // 2 unhandled rejections with every test green.
  getChannels: vi.fn(async () => []),
  listMcpServers: vi.fn(async () => []),
}));

vi.mock("./lib/botGroups", () => ({
  getGroups: vi.fn(async () => []),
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
  fetchSpeechStatus: vi.fn(async () => null),
}));

// --- Chrome stubs: not under test. Sidebar and App stay REAL. ---
vi.mock("./components/ChatView", () => ({ ChatView: () => null }));
vi.mock("./components/GroupChatView", () => ({ default: () => null }));
vi.mock("./components/BotPanel", () => ({ default: () => null }));
vi.mock("./components/BotGroupManager", () => ({
  NewGroupModal: () => null,
  MemberAvatarStack: () => null,
}));
vi.mock("./components/SettingsModal", () => ({ SettingsModal: () => null }));
vi.mock("./components/UpdateChecker", () => ({ default: () => null }));
vi.mock("./components/WindowControls", () => ({ default: () => null }));
vi.mock("./components/BackendStatus", () => ({ default: () => null }));
vi.mock("./components/WelcomeGate", () => ({
  default: (props: { children: React.ReactNode }) => <>{props.children}</>,
}));
vi.mock("./components/CommandPalette", () => ({ default: () => null }));
vi.mock("./components/Tooltip", () => ({ Tooltip: () => null }));
vi.mock("./components/CreateBotDialog", () => ({ CreateBotDialog: () => null }));
vi.mock("./components/ChannelMonitor", () => ({ ChannelMonitor: () => null }));
vi.mock("./components/BotAvatar", () => ({ BotAvatar: () => null }));
vi.mock("./components/DiasiAvatar", () => ({ DiasiAvatar: () => null }));

// --- Marketplace probe: records the props of every render. ---
vi.mock("./components/Marketplace", () => ({
  Marketplace: (props: {
    onClose: () => void;
    onOpenConnections: () => void;
    focusKey?: string | null;
  }) => {
    mocks.marketplaceOpens.push({
      hasOpenConnections: typeof props.onOpenConnections === "function",
      focusKey: props.focusKey ?? null,
    });
    return (
      <div className="marketplace-dialog">
        <button type="button" role="tab" aria-selected={true}>
          Bots
        </button>
        <button type="button" data-testid="mp-close" onClick={props.onClose}>
          Close
        </button>
      </div>
    );
  },
}));

import App from "./App";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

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
  localStorage.setItem("dias.locale", "en");
  localStorage.setItem("dias.setupComplete", "true");
  mocks.listBots.mockReset();
  mocks.listBots.mockResolvedValue([ALPHA]);
  mocks.setActiveBot.mockReset();
  mocks.setActiveBot.mockImplementation(never);
  mocks.marketplaceOpens.length = 0;
});

afterEach(() => {
  act(() => root?.unmount());
  host?.remove();
  root = null;
  host = null;
  localStorage.clear();
  window.location.hash = "";
});

async function flush(times = 6) {
  for (let i = 0; i < times; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
  }
}

async function renderApp() {
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  await act(async () => {
    root!.render(<App />);
  });
  await flush();
}

function clickEl(el: Element) {
  act(() => {
    el.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
}

// In jsdom the locale JSONs (fetched over HTTP in production) never
// load, so aria-labels render as their i18n keys — the Sidebar's
// Marketplace buttons carry aria-label "marketplace.open" here
// ("Open Marketplace" in the real app; same element, same wiring).
const sidebarMarketplaceButton = () =>
  host!.querySelector('aside button[aria-label="marketplace.open"]');

async function openViaSidebarAndAssertBotsTab() {
  const btn = sidebarMarketplaceButton();
  expect(btn, "sidebar Marketplace button").not.toBeNull();
  clickEl(btn!);
  await flush();
  // The dialog mounted (the click event reached the argument-less
  // handler and could not corrupt anything), and App handed it the
  // Connections hand-over prop.
  expect(host!.querySelector(".marketplace-dialog")).not.toBeNull();
  const last = mocks.marketplaceOpens[mocks.marketplaceOpens.length - 1];
  expect(last, "marketplace props recorded").toBeTruthy();
  expect(last.hasOpenConnections).toBe(true);
  // Close again for the next open in the same test.
  clickEl(host!.querySelector('[data-testid="mp-close"]')!);
  await flush();
  expect(host!.querySelector(".marketplace-dialog")).toBeNull();
}

describe("App open-Marketplace wiring (blank first-open defect)", () => {
  it("expanded sidebar footer button opens the Marketplace on the Bots tab", async () => {
    await renderApp();
    await openViaSidebarAndAssertBotsTab();
  });

  it("collapsed sidebar rail icon button opens the Marketplace on the Bots tab", async () => {
    localStorage.setItem("dias.sidebarCollapsed", "true");
    await renderApp();
    await openViaSidebarAndAssertBotsTab();
  });

  // Q10 share links: the dias://marketplace/<key> deeplink itself is
  // dispatched by the Tauri deep-link plugin, which this suite does
  // not mock (App's effect early-returns without __TAURI_INTERNALS__)
  // — so the focused open is exercised through the web-build hash
  // route, which runs the same parser + focus state in App. The
  // dias:// parser itself is covered by marketplaceDeeplink.test.ts
  // and the detail landing by Marketplace.test.tsx (focusKey suite).
  it("a #/marketplace/<key> hash opens the Marketplace focused on that listing", async () => {
    window.location.hash = "/marketplace/scout";
    await renderApp();
    expect(host!.querySelector(".marketplace-dialog")).not.toBeNull();
    const last = mocks.marketplaceOpens[mocks.marketplaceOpens.length - 1];
    expect(last, "marketplace props recorded").toBeTruthy();
    expect(last.focusKey).toBe("scout");
  });

  it("a plain sidebar open carries no stale focus key", async () => {
    await renderApp();
    await openViaSidebarAndAssertBotsTab();
    const last = mocks.marketplaceOpens[mocks.marketplaceOpens.length - 1];
    expect(last.focusKey).toBeNull();
  });
});
