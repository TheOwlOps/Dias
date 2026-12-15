import { useCallback, useEffect, useMemo, useRef, useState, type Dispatch, type SetStateAction } from "react";
import { Menu, Rocket, Wrench } from "lucide-react";
import Sidebar from "./components/Sidebar";
import BotPanel from "./components/BotPanel";
import { ChatView, type BotApi } from "./components/ChatView";
import GroupChatView from "./components/GroupChatView";
import { SettingsModal, isSettingsSection, type SettingsSection } from "./components/SettingsModal";
import { Marketplace } from "./components/Marketplace";
import { ConnectionsDialog, type ConnectionsFocus } from "./components/ConnectionsDialog";
import { TasksPanel } from "./components/TasksPanel";
import {
  type BotGroup,
  type GroupPreview,
  getGroups,
  getGroupPreviewLegacy,
  previewFromGroup,
  reconcileGroups,
  reconcilePreviews,
} from "./lib/botGroups";
import UpdateChecker from "./components/UpdateChecker";
import WindowControls from "./components/WindowControls";
import { applyPlatformDataset } from "./lib/platform";
import { LanguageProvider } from "./lib/language";
import { Toaster } from "sonner";
import { notify } from "./lib/notify";
import "./styles/toast.css";
// Settings modal.
import { Tooltip } from "./components/Tooltip";
import BackendStatus from "./components/BackendStatus";
import { DevelopMosConsole } from "./components/DevelopMosConsole";
import { SkydivePanel } from "./components/SkydivePanel";
import WelcomeGate from "./components/WelcomeGate";
import { useKeyboardShortcuts } from "./hooks/useKeyboardShortcuts";
import { OPEN_SETTINGS_SECTION_KEY } from "./hooks/useSetupWizard";
import CommandPalette from "./components/CommandPalette";
import type { Bot, Session } from "./lib/types";
import {
  API_BASE,
  apiAuthHeaders,
  listBots,
  listSessions,
  previewMcpImport,
  refreshAutoLocation,
  getUserLocationAuto,
  setActiveBot,
} from "./lib/api";
import { buildCommands, type CommandDef } from "./lib/commands";
import { useLanguage } from "./lib/language";
import { parseMcpInstallDeeplink } from "./lib/mcpDeeplink";
import {
  parseMarketplaceDeeplink,
  parseMarketplaceHash,
} from "./lib/marketplaceDeeplink";
import { queueMcpReview } from "./lib/mcpReviewBus";

/**
 * Top-level app: Chat is the main view. All management views (Groups, Logs,
 * Activity, Bots, Tools, Skills) live inside the SettingsModal.
 * The old tab bar is gone — the header is a slim iMessage-style title row:
 * bot identity on the left, backend status dot + Settings
 * icon actions on the right.
 */

const LS_SIDEBAR_COLLAPSED = "dias.sidebarCollapsed";
const LS_APP_MODE = "dias.appMode";

/**
 * useState mirrored to localStorage. `validate` rejects stale/foreign values
 * (e.g. from an older tab id set) so the app falls back to `initial`.
 */
function usePersistedState<T>(
  key: string,
  initial: T,
  validate?: (value: unknown) => value is T,
): [T, Dispatch<SetStateAction<T>>] {
  const [value, setValue] = useState<T>(() => {
    try {
      const raw = localStorage.getItem(key);
      if (raw === null) return initial;
      const parsed: unknown = JSON.parse(raw);
      if (validate && !validate(parsed)) return initial;
      return parsed as T;
    } catch {
      return initial;
    }
  });
  useEffect(() => {
    try {
      localStorage.setItem(key, JSON.stringify(value));
    } catch {
      /* storage unavailable — state still works in memory */
    }
  }, [key, value]);
  return [value, setValue];
}

/**
 * Slim header row (52px), iMessage-style chat title bar.
 * Left: bot identity — avatar monogram + name + subtitle.
 * Right: backend status dot.
 * Settings now lives in the sidebar footer.
 * Monochrome: CSS vars only (var(--bg), var(--surface), var(--border),
 * var(--text), var(--muted)). Icon buttons are ghost circles with a gray
 * hover background.
 */
/** Shared empty set for the working-bot prop — a fresh Set() every render would defeat row memoization. */
const EMPTY_SET: ReadonlySet<string> = new Set();

/**
 * Root: mounts the LanguageProvider around AppContent — the content
 * (like every other view) resolves localized strings through
 * useLanguage, so it must live inside the provider subtree.
 */
export default function App() {
  return (
    <LanguageProvider>
      <AppContent />
    </LanguageProvider>
  );
}

function AppContent() {
  const { t } = useLanguage();
  // Global shortcuts: Cmd/Ctrl+, → settings (window CustomEvent; App
  // listens for it). The command palette owns Cmd/Ctrl+K itself.
  useKeyboardShortcuts();
  // P3.3 unified chrome: stamp the OS on <html> so the header
  // reservation CSS can key on :root[data-platform="mac"|"win"|"linux"]
  // (traffic-light reserve on macOS, caption-button reserve on Windows).
  useEffect(() => {
    applyPlatformDataset();
  }, []);
  useEffect(() => {
    const openSettings = () => {
      // Plain open (Cmd+,): no explicit section — SettingsModal lands
      // on the last-used section or Appearance.
      setSettingsSection(undefined);
      setSettingsOpen(true);
    };
    window.addEventListener("dias:open-settings", openSettings);
    return () => window.removeEventListener("dias:open-settings", openSettings);
  }, []);
  // Automatic user location: one best-effort refresh on mount (same
  // root that mounts UpdateChecker). Fire-and-forget — refreshAutoLocation
  // is fail-soft internally and never rejects; a missing core route or
  // a denied OS prompt must not affect startup. No polling.
  useEffect(() => {
    void refreshAutoLocation();
  }, []);

  // Geofence feeder for location routines: every 120s, ask the core
  // whether a location watch is active, and only then supply a fresh
  // OS fix. Privacy discipline: the shell must NOT read the OS
  // location on a timer unless the owner actually has a location
  // routine running (core reports `location_watch_active`) and
  // auto-detection is enabled. Fail-soft: any error skips the tick.
  useEffect(() => {
    const timer = setInterval(() => {
      void (async () => {
        try {
          const state = await getUserLocationAuto();
          if (state.enabled && state.location_watch_active) {
            await refreshAutoLocation();
          }
        } catch {
          /* fail-soft — the next tick retries */
        }
      })();
    }, 120_000);
    return () => clearInterval(timer);
  }, []);

  const [activeSession, setActiveSession] = useState<string | null>(null);
  const [sidebarCollapsed, setSidebarCollapsed] = usePersistedState(
    LS_SIDEBAR_COLLAPSED,
    false,
  );
  // Two mechanisms: "normal" (Dias as usual) and "develop-mos"
  // (operations console). Persisted; switching never unmounts
  // the chat session state above.
  const [appMode, setAppMode] = usePersistedState<"normal" | "develop-mos">(
    LS_APP_MODE,
    "normal",
  );
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.shiftKey && e.key.toLowerCase() === "m") {
        e.preventDefault();
        setAppMode((m) => (m === "normal" ? "develop-mos" : "normal"));
      }
      if ((e.metaKey || e.ctrlKey) && e.shiftKey && e.key.toLowerCase() === "s") {
        e.preventDefault();
        setSkydiveOpen((o) => !o);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [setAppMode]);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [skydiveOpen, setSkydiveOpen] = useState(false);
  const [marketplaceOpen, setMarketplaceOpen] = useState(false);
  /** Listing key a dias://marketplace/<key> link (or the web-build
   *  #/marketplace/<key> hash) asked the Marketplace to focus; the
   *  Marketplace consumes it once its catalog has loaded. Plain
   *  opens leave it null and land on the catalog home. */
  const [marketplaceFocusKey, setMarketplaceFocusKey] = useState<string | null>(null);
  const [connectionsOpen, setConnectionsOpen] = useState(false);
  const [tasksOpen, setTasksOpen] = useState(false);
  /** Section the Connections dialog should land on; set per opening
   *  by handleOpenConnections (palette / deeplink). Plain opens —
   *  including the sidebar pill — pass null ("All"). */
  const [connectionsFocus, setConnectionsFocus] = useState<ConnectionsFocus | null>(null);

  // dias://mcp/install deeplinks (Phase 1): a link never installs
  // anything by itself — it is run through the backend import preview
  // and queued for the mandatory review modal, exactly like a
  // paste-import. Since the Connections wave, the review lives in
  // McpSection inside the ConnectionsDialog: the handler queues the
  // preview on the review bus and opens the dialog on its MCP
  // section, whose mount drains the queue (no Marketplace detour).
  // Cold start: getCurrent() once on mount; warm start: onOpenUrl
  // for links arriving while the app runs. Tauri-only (same
  // __TAURI_INTERNALS__ guard as UpdateChecker).
  useEffect(() => {
    if (!("__TAURI_INTERNALS__" in window)) return;
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    const handleUrls = async (urls: string[]) => {
      for (const url of urls) {
        if (!parseMcpInstallDeeplink(url)) {
          // Not an MCP link — try a Marketplace share link
          // (dias://marketplace/<key>): focus that listing's
          // detail view. Anything else is ignored as before.
          const marketplaceLink = parseMarketplaceDeeplink(url);
          if (marketplaceLink) {
            setMarketplaceFocusKey(marketplaceLink.key);
            setMarketplaceOpen(true);
          }
          continue;
        }
        try {
          const preview = await previewMcpImport(url);
          if (cancelled) return;
          queueMcpReview(preview);
          setConnectionsFocus("mcp");
          setConnectionsOpen(true);
        } catch {
          /* a bad link must not break startup; the same text can be
             pasted into the dialog's import box for a visible error */
        }
      }
    };
    void (async () => {
      try {
        const deepLink = await import("@tauri-apps/plugin-deep-link");
        const current = await deepLink.getCurrent();
        if (!cancelled && current) await handleUrls(current);
        const un = await deepLink.onOpenUrl((urls) => {
          void handleUrls(urls);
        });
        if (cancelled) un();
        else unlisten = un;
      } catch {
        /* plugin unavailable (web dev build) — deeplinks are desktop-only */
      }
    })();
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  // Web-build counterpart of the dias://marketplace/<key> link:
  // a #/marketplace/<key> location hash focuses the same listing.
  // Runs in every environment (no Tauri guard) so the web build —
  // and drills — exercise the same parser + focus path.
  useEffect(() => {
    const key = parseMarketplaceHash(window.location.hash);
    if (key) {
      setMarketplaceFocusKey(key);
      setMarketplaceOpen(true);
    }
  }, []);
  // Explicit Settings section requested by the palette / a deep link;
  // undefined = plain open, which lands on the last-used section (or
  // Appearance) inside SettingsModal (Wave 0 item 6).
  const [settingsSection, setSettingsSection] = useState<SettingsSection | undefined>(undefined);

  const openSettingsSection = useCallback((section: SettingsSection) => {
    setSettingsSection(section);
    setSettingsOpen(true);
  }, []);

  // First-run handoff (W6): the welcome screen's "Connect an AI"
  // stashes a Settings section before the shell mounts; consume and
  // clear it exactly once, here on first mount.
  useEffect(() => {
    try {
      const stashed = window.localStorage.getItem(OPEN_SETTINGS_SECTION_KEY);
      if (stashed) {
        window.localStorage.removeItem(OPEN_SETTINGS_SECTION_KEY);
        if (isSettingsSection(stashed)) openSettingsSection(stashed);
      }
    } catch {
      // Storage unavailable: no handoff was possible either.
    }
  }, [openSettingsSection]);
  const [mobileNavOpen, setMobileNavOpen] = useState(false);

  // Bot roster — App is the single source of truth. Fetched once on mount
  // and refreshed by onBotsChanged after every create/rename/delete.
  // ChatView receives it as a prop and must NOT keep its own copy (a stale
  // private roster used to overwrite this list and resurrect deleted bots).
  const [bots, setBots] = useState<Bot[]>([]);
  const [activeBotId, setActiveBotId] = useState<string | null>(null);
  useEffect(() => {
    let cancelled = false;
    listBots()
      .then((list) => {
        if (!cancelled) setBots(list);
      })
      .catch(() => {
        /* sidebar renders empty; ChatView shows its own load error */
      });
    return () => {
      cancelled = true;
    };
  }, []);
  /**
   * Right-side bot info panel (Wave S1, G3): selecting a bot opens
   * its DM ONLY — the panel no longer auto-opens. It opens from the
   * chat header's bot identity (ChatView's onTogglePanel), the
   * palette's bot-settings command, a routine-draft open, or the
   * group decision pointer, and its open/closed state is persisted
   * PER BOT (`dias.botPanelOpenByBot`); a bot with no stored state
   * starts with the panel closed.
   */
  const [botPanelOpenByBot, setBotPanelOpenByBot] = usePersistedState<
    Record<string, boolean>
  >(
    "dias.botPanelOpenByBot",
    {},
    (v): v is Record<string, boolean> =>
      typeof v === "object" && v !== null && !Array.isArray(v),
  );
  const botPanelOpen =
    activeBotId !== null && botPanelOpenByBot[activeBotId] === true;
  const activeBotIdRef = useRef<string | null>(null);
  useEffect(() => {
    activeBotIdRef.current = activeBotId;
  }, [activeBotId]);
  const setBotPanelOpen = useCallback(
    (open: boolean, botId?: string) => {
      const id = botId ?? activeBotIdRef.current;
      if (!id) return;
      setBotPanelOpenByBot((prev) =>
        prev[id] === open ? prev : { ...prev, [id]: open },
      );
    },
    [setBotPanelOpenByBot],
  );
  /**
   * Wave 3 routines auto-open: when a chat-created routine draft
   * exists for the active bot while the BotPanel is CLOSED, open the
   * panel and signal BotRoutines (via BotPanel) to open that draft's
   * prefilled form — once per draft id per session. Polls
   * GET /api/bots/{id}/routine-drafts every 5s, only while the panel
   * is closed (when it is open, BotRoutines' own draft card + 15s
   * poll cover it; no forced form-open).
   */
  const [routineDraftSignal, setRoutineDraftSignal] = useState<string | null>(null);
  const autoOpenedDraftsRef = useRef<Set<string>>(new Set());
  /**
   * Wave 4: a routine-draft transcript card asks to open its draft in
   * the Routines editor (`dias:open-routine-draft` from ChatView).
   * The nonce makes every click a fresh signal, so re-clicking a card
   * re-opens the form even after the one-time auto-open consumed the
   * draft id. The card itself never saves — the editor does.
   */
  const [routineDraftSignalNonce, setRoutineDraftSignalNonce] = useState(0);
  useEffect(() => {
    const open = (e: Event) => {
      const d = (e as CustomEvent).detail as
        | { botId?: unknown; draftId?: unknown }
        | undefined;
      if (!d || typeof d.draftId !== "string" || d.draftId === "") return;
      setRoutineDraftSignal(d.draftId);
      setRoutineDraftSignalNonce((n) => n + 1);
      setBotPanelOpen(
        true,
        typeof d.botId === "string" && d.botId !== "" ? d.botId : undefined,
      );
    };
    window.addEventListener("dias:open-routine-draft", open);
    return () => window.removeEventListener("dias:open-routine-draft", open);
  }, []);
  /**
   * The bot currently mid-turn in 1:1 chat (reported by ChatView via
   * onTurnActive). Drives the sidebar row's working presence + avatar
   * motion — the Bot payload itself carries no working flag.
   */
  const [workingBotId, setWorkingBotId] = useState<string | null>(null);
  /**
   * Bumped on every working → idle edge: a bot's turn just ended
   * and its usage-ledger row has landed. The Settings usage screen
   * background-refreshes on it (BotPanel's per-bot section gets the
   * same edge directly via its `working` prop).
   */
  const [turnEndNonce, setTurnEndNonce] = useState(0);
  const prevWorkingRef = useRef<string | null>(null);
  const handleTurnActive = useCallback((botId: string | null) => {
    if (prevWorkingRef.current !== null && botId === null) {
      setTurnEndNonce((n) => n + 1);
    }
    prevWorkingRef.current = botId;
    setWorkingBotId(botId);
  }, []);
  const workingBotIds = useMemo(
    () => (workingBotId ? new Set([workingBotId]) : EMPTY_SET),
    [workingBotId],
  );
  // Bot groups (sidebar "Groups" section + full-page group chat).
  const [groups, setGroups] = useState<BotGroup[]>([]);
  const [loadingGroups, setLoadingGroups] = useState(false);
  const [activeGroupId, setActiveGroupId] = useState<string | null>(null);
  const [groupPreviews, setGroupPreviews] = useState<Record<string, GroupPreview>>({});
  useEffect(() => {
    if (!activeBotId || botPanelOpen || activeGroupId) return;
    let cancelled = false;
    const check = async () => {
      try {
        const r = await fetch(
          `${API_BASE}/api/bots/${activeBotId}/routine-drafts`,
          { headers: { ...(await apiAuthHeaders()) } },
        );
        if (!r.ok || cancelled) return;
        const d = (await r.json().catch(() => ({}))) as {
          drafts?: Array<{ id?: unknown }>;
        };
        const drafts = Array.isArray(d.drafts) ? d.drafts : [];
        for (const draft of drafts) {
          const id = typeof draft.id === "string" ? draft.id : null;
          if (id && !autoOpenedDraftsRef.current.has(id)) {
            autoOpenedDraftsRef.current.add(id);
            if (!cancelled) {
              setRoutineDraftSignal(id);
              setBotPanelOpen(true);
            }
            break;
          }
        }
      } catch {
        /* drafts route unavailable (older core) — nothing to auto-open */
      }
    };
    void check();
    const timer = setInterval(() => void check(), 5000);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [activeBotId, botPanelOpen, activeGroupId]);
  const botApiRef = useRef<BotApi | null>(null);
  const handleBotApi = useCallback((api: BotApi) => {
    botApiRef.current = api;
    // NOTE: never setBots(api.bots) here — App owns the roster. ChatView's
    // list used to go stale and overwrite the fresh list, resurrecting
    // deleted bots / hiding newly created ones.
    setActiveBotId(api.activeBotId);
  }, []);

  const loadGroups = useCallback(async () => {
    setLoadingGroups(true);
    try {
      const list = await getGroups();
      // F7 (perf-sidebar-audit): reconcile by value so groups whose
      // rendered fields did not change keep their object identity and
      // their memoized sidebar rows skip the re-render.
      setGroups((prev) => reconcileGroups(prev, list));
      // Last-message previews come embedded in the list response
      // (`last_message`) — one fetch total on a current backend.
      const map: Record<string, GroupPreview> = {};
      const legacy: BotGroup[] = [];
      for (const g of list) {
        if (g.last_message === undefined) {
          // Pre-feature backend: field absent → legacy fallback (§4.4).
          legacy.push(g);
          continue;
        }
        const pv = previewFromGroup(g);
        if (pv) map[g.id] = pv;
      }
      if (legacy.length > 0) {
        const fetched = await Promise.all(
          legacy.map((g) => getGroupPreviewLegacy(g.id)),
        );
        for (const pv of fetched) if (pv) map[pv.groupId] = pv;
      }
      setGroupPreviews((prev) => reconcilePreviews(prev, map));
    } catch {
      // Honest degradation: groups section stays empty, chat unaffected.
    } finally {
      setLoadingGroups(false);
    }
  }, []);

  useEffect(() => {
    void loadGroups();
  }, [loadGroups]);

  // App-level toasts run on Sonner via lib/notify (P3.2 durations).
  // showToast keeps its historical (message, type) signature so every
  // existing call site works unchanged.
  const showToast = useCallback(
    (message: string, type: "success" | "error" = "success") => {
      if (type === "error") notify.error(message);
      else notify.success(message);
    },
    [],
  );

  const handleUseBot = async (id: string) => {
    try {
      await setActiveBot(id);
      showToast(t("app.activeBotUpdated"), "success");
    } catch (err) {
      showToast(
        err instanceof Error ? err.message : t("app.activeBotUpdateFailed"),
        "error",
      );
    }
  };

  const closeOverlays = () => {
    setMobileNavOpen(false);
    setSettingsOpen(false);
  };

  // Escape closes any overlay (settings, mobile sidebar drawer).
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") closeOverlays();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  // Recent sessions for the command palette (Chats section, top 5).
  // C10: NOT a mount-time snapshot — the palette calls
  // refreshPaletteSessions every time it opens, so sessions created,
  // renamed or deleted since mount are reflected (and deleted ones
  // no longer open a dead session). The request counter drops stale
  // responses when two refreshes race.
  const [paletteSessions, setPaletteSessions] = useState<Session[]>([]);
  const paletteSessionsReqRef = useRef(0);
  const refreshPaletteSessions = useCallback(() => {
    const req = ++paletteSessionsReqRef.current;
    listSessions()
      .then((list) => {
        if (paletteSessionsReqRef.current === req) setPaletteSessions(list);
      })
      .catch(() => {
        /* palette renders without a Chats section */
      });
  }, []);
  useEffect(() => {
    refreshPaletteSessions();
  }, [refreshPaletteSessions]);

  // Command-registry callbacks (stable identities; the registry itself
  // is built by CommandPaletteHost inside the LanguageProvider).
  const handlePaletteSwitchBot = useCallback((id: string) => {
    void botApiRef.current?.switchBot(id);
    setActiveGroupId(null);
    setMobileNavOpen(false);
  }, []);
  const handleOpenBotSettings = useCallback((id: string) => {
    void botApiRef.current?.switchBot(id);
    setBotPanelOpen(true, id);
    setActiveGroupId(null);
    setMobileNavOpen(false);
  }, []);
  const handleOpenSession = useCallback((id: string) => {
    setActiveSession(id);
    setActiveGroupId(null);
    setMobileNavOpen(false);
  }, []);
  const handleOpenMarketplace = useCallback(() => {
    // Argument-less by design: the blank-first-open defect (a
    // Sidebar button wired straight into onClick handed the click
    // EVENT in as the tab argument, and the Marketplace mounted
    // with no valid tab) cannot recur — there is no tab argument
    // left to corrupt. The Marketplace has exactly one tab (Bots)
    // since the Connections wave; connections open through
    // handleOpenConnections instead.
    // A plain open clears any stale deeplink focus: the focus is
    // for the open the link asked for, not for later manual opens.
    setMarketplaceFocusKey(null);
    setMarketplaceOpen(true);
  }, []);

  const handleOpenConnections = useCallback(
    (focus?: ConnectionsFocus | null) => {
      // Same defensive validation as handleOpenMarketplace: a caller
      // wired straight into a DOM onClick hands us the click EVENT,
      // and a default parameter only covers `undefined`. Only the
      // exact known focus values pass; anything else is a plain open.
      setConnectionsFocus(
        focus === "channels" ||
          focus === "services" ||
          focus === "mcp" ||
          focus === "ssh"
          ? focus
          : null,
      );
      setConnectionsOpen(true);
    },
    [],
  );
  const handleOpenTasks = useCallback(() => {
    setTasksOpen(true);
  }, []);
  // Theme setter wired exactly like SettingsPage: persist to
  // localStorage `dias.theme` (JSON), apply the root class/dataset,
  // and broadcast `dias:settings-changed`.
  const handleSetTheme = useCallback((theme: "dark" | "light") => {
    try {
      localStorage.setItem("dias.theme", JSON.stringify(theme));
    } catch {
      /* storage unavailable — theme still applies this session */
    }
    const root = document.documentElement;
    root.classList.toggle("light", theme === "light");
    root.dataset.theme = theme;
    window.dispatchEvent(
      new CustomEvent("dias:settings-changed", {
        detail: { key: "dias.theme", value: theme },
      }),
    );
  }, []);

  // Sidebar handlers with stable identities (F1–F4, perf-sidebar-
  // audit): inline arrows here used to break the memoized rows'
  // shallow compare on every App render. Bodies only use stable
  // setters / refs; onSelectBot additionally reads activeBotId, so its
  // identity changes exactly when the active bot does (rows re-render
  // then anyway via their `active` prop).
  const handleToggleSidebar = useCallback(
    () => setSidebarCollapsed((v) => !v),
    [],
  );
  const handleSelectBot = useCallback((id: string) => {
    // Wave S1 (G3): selecting a bot opens its DM only. The BotPanel
    // keeps whatever open/closed state is persisted for that bot —
    // the roster never opens or closes it.
    // ChatView owns bot switching (API + localStorage); call through.
    void botApiRef.current?.switchBot(id);
    setActiveGroupId(null);
    setMobileNavOpen(false);
  }, []);
  /** Chat-header bot identity click: toggle the active bot's panel. */
  const handleToggleBotPanel = useCallback(() => {
    if (activeBotId) setBotPanelOpen(!botPanelOpen, activeBotId);
  }, [activeBotId, botPanelOpen, setBotPanelOpen]);
  const handleSelectGroup = useCallback((id: string) => {
    setActiveGroupId(id);
    setMobileNavOpen(false);
  }, []);
  const handleNewChat = useCallback(() => {
    setActiveSession(null);
    setActiveGroupId(null);
    setMobileNavOpen(false);
  }, []);
  const handleBotsChanged = useCallback(
    (selectBotId?: string) => {
      // Sidebar did an inline create/rename/delete — refresh the roster.
      void listBots()
        .then((list) => {
          setBots(list);
          if (selectBotId && list.some((b) => b.id === selectBotId)) {
            // Newly created bot — switch to it straight away, with
            // its panel open for first edits (a creation action,
            // not a roster select — Wave S1 G3 leaves this as-is).
            void botApiRef.current?.switchBot(selectBotId);
            setBotPanelOpen(true, selectBotId);
          } else {
            // The active bot may have been deleted — clear a stale selection.
            setActiveBotId((prev) =>
              prev && list.some((b) => b.id === prev) ? prev : null
            );
          }
        })
        .catch((err: unknown) => {
          showToast(
            err instanceof Error ? err.message : t("app.botListRefreshFailed"),
            "error",
          );
        });
      setMobileNavOpen(false);
    },
    [showToast],
  );
  const handleOpenSettings = useCallback(() => {
    setSettingsSection(undefined);
    setSettingsOpen(true);
  }, []);
  // Chat surfaces may name a section (W7: the model pill's "Manage AI
  // accounts" footer wants Providers); no section = the plain open.
  const handleOpenSettingsFromChat = useCallback(
    (section?: SettingsSection) => {
      if (section) openSettingsSection(section);
      else handleOpenSettings();
    },
    [openSettingsSection, handleOpenSettings],
  );
  // F5: stable GroupChatView callbacks (loadGroups is already stable).
  const handleGroupDeleted = useCallback(
    (id: string) => {
      setActiveGroupId((prev) => (prev === id ? null : prev));
      void loadGroups();
    },
    [loadGroups],
  );
  const handleGroupChanged = useCallback(() => {
    void loadGroups();
  }, [loadGroups]);
  // Wave 2, item 5: the group view's decision pointer navigates to the
  // parked bot's DM, where the full ApprovalCard renders its pending.
  // Wave 2 finisher: do NOT route this through botApiRef.switchBot.
  // ChatView is UNMOUNTED while a group is open (the ternary below), so
  // that call ran a stale closure owned by the dead ChatView instance:
  // it awaited the server switch before writing localStorage, while
  // setActiveGroupId(null) below remounted ChatView synchronously —
  // the fresh view re-initialized from the OLD stored bot id and the
  // stale closure's state setter targeted the unmounted instance, so
  // the DM opened on the previously active bot (reviewer repro: Beta's
  // pointer landed in Alpha's DM). Instead, make the target the
  // App-level selection FIRST, synchronously, before the group is
  // cleared: persist the exact localStorage key ChatView's mount
  // initializer and roster-restore effect read, and set App's own
  // activeBotId — the remounted ChatView then deterministically
  // initializes on `id` regardless of any async work. The server-side
  // active-bot switch is fired directly from App (the same setActiveBot
  // call switchBot used); navigation does not wait on it.
  const handleOpenBotDm = useCallback((id: string) => {
    try {
      localStorage.setItem("dias.activeBotId", id);
    } catch {
      /* storage unavailable — App state below still carries the target */
    }
    setActiveBotId(id);
    void setActiveBot(id).catch(() => {
      /* navigation already landed on the bot; a failed server switch
         leaves the server-side active bot stale, not the wrong DM open */
    });
    setBotPanelOpen(true, id);
    setActiveGroupId(null);
    setMobileNavOpen(false);
  }, [setBotPanelOpen]);

  const sidebarProps = {
    collapsed: sidebarCollapsed,
    onToggle: handleToggleSidebar,
    bots,
    activeBotId,
    onSelectBot: handleSelectBot,
    groups,
    groupPreviews,
    loadingGroups,
    activeGroupId,
    onSelectGroup: handleSelectGroup,
    onNewChat: handleNewChat,
    onBotsChanged: handleBotsChanged,
    onOpenSettings: handleOpenSettings,
    onOpenMarketplace: handleOpenMarketplace,
    workingBotIds,
  };

  // P3.3: effective BotPanel visibility, mirroring the render gate
  // below (bot selected + panel open + no group chat). The chrome
  // reservation CSS keys on this: when the panel is open ITS header
  // reserves the Windows caption space, otherwise the chat header does.
  const botPanelVisible = Boolean(
    botPanelOpen &&
      !activeGroupId &&
      activeBotId &&
      bots.some((b) => b.id === activeBotId),
  );

  return (
    <WelcomeGate>
    <a href="#dias-main" className="skip-link">
      Skip to content
    </a>
    <div
      className="app-root flex h-dvh w-full flex-col overflow-hidden bg-[var(--bg)] text-[var(--text)]"
      data-sidebar-collapsed={sidebarCollapsed}
      data-botpanel-open={botPanelVisible}
    >
      {/* Update banner — Tauri desktop only (renders null in the browser). */}
      <UpdateChecker />
      {/* Self-drawn Windows caption buttons (fixed top-right cluster
          over the unified 48px chrome row; null on macOS/Linux and
          outside the Tauri runtime). */}
      <WindowControls />
      {appMode === "develop-mos" ? (
        <DevelopMosConsole
          bots={bots}
          workingBotId={workingBotId}
          onExit={() => setAppMode("normal")}
        />
      ) : (
      <div className="flex min-h-0 w-full flex-1 overflow-hidden">
      {/* Left column — desktop sidebar (320px, 68px when collapsed;
          UI Slim S3: the bot-list width) */}
      <div
        className={`app-sidebar-col hidden shrink-0 overflow-hidden border-r border-[var(--border)] bg-[var(--surface)] md:block ${
          sidebarCollapsed ? "w-[68px]" : "w-[320px]"
        }`}
      >
        <Sidebar {...sidebarProps} />
      </div>

      {/* Center column — slim header, chat view */}
      <main id="dias-main" className="app-main-col flex min-w-0 flex-1 flex-col bg-[var(--bg)]">
        {/* Chat is the main view; group chat takes over when a group is selected. */}
        <div className="min-h-0 flex-1 overflow-y-auto" role="tabpanel" aria-label={t("app.chatView")}>
          {/* Full backend health panel — only visible while disconnected. */}
          <BackendStatus />
          {activeGroupId ? (
            <GroupChatView
              groupId={activeGroupId}
              onClose={() => setActiveGroupId(null)}
              onDeleted={handleGroupDeleted}
              onChanged={handleGroupChanged}
              onOpenBot={handleOpenBotDm}
              onOpenSettingsSection={openSettingsSection}
            />
          ) : (
            <ChatView
              sessionId={activeSession}
              onTogglePanel={handleToggleBotPanel}
              onOpenSettings={handleOpenSettingsFromChat}
              onBotApi={handleBotApi}
              bots={bots}
              onTurnActive={handleTurnActive}
            />
          )}
        </div>
      </main>

      {/* Right column — bot info panel (only when chatting with a bot). */}
      {(() => {
        const activeBot = activeBotId ? bots.find((b) => b.id === activeBotId) ?? null : null;
        if (!activeBot || activeGroupId || !botPanelOpen) return null;
        return (
          <BotPanel
            bot={activeBot}
            botWorking={workingBotId === activeBot.id}
            onOpenTasks={handleOpenTasks}
            routineDraftSignal={routineDraftSignal}
            routineDraftSignalNonce={routineDraftSignalNonce}
            onClose={() => setBotPanelOpen(false)}
            onBotUpdated={(updated) => {
              setBots((prev) =>
                prev.map((b) => (b.id === updated.id ? updated : b))
              );
            }}
            onRosterRefresh={() => void handleBotsChanged()}
          />
        );
      })()}
      </div>

      )}
      {appMode === "normal" && (
        <button
          type="button"
          onClick={() => setAppMode("develop-mos")}
          title={`${t("app.developMos")} (Ctrl+Shift+M)`}
          className="fixed bottom-4 left-4 z-40 flex items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--surface)] px-3 py-1.5 text-xs text-[var(--muted)] shadow-[var(--shadow-float)] transition-colors hover:text-emerald-300"
        >
          <Wrench size={13} />
          {t("app.developMos")}
        </button>
      )}
      <button
        type="button"
        onClick={() => setSkydiveOpen(true)}
        title={`${t("app.skydive")} (Ctrl+Shift+S)`}
        className="fixed bottom-4 left-40 z-40 flex items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--surface)] px-3 py-1.5 text-xs text-[var(--muted)] shadow-[var(--shadow-float)] transition-colors hover:text-sky-300"
      >
        <Rocket size={13} />
        {t("app.skydive")}
      </button>
      {skydiveOpen && (
        <SkydivePanel bots={bots} onClose={() => setSkydiveOpen(false)} />
      )}

      {/* Sidebar as overlay drawer on <768px */}
      {mobileNavOpen && (
        <div className="fixed inset-0 z-50 md:hidden" role="dialog" aria-modal="true" aria-label={t("app.sessions")}>
          <div
            className="fade-in absolute inset-0 bg-black/60"
            onClick={() => setMobileNavOpen(false)}
            aria-hidden="true"
          />
          <div className="panel-slide-in-left absolute inset-y-0 left-0 w-[320px] max-w-[85vw] border-r border-[var(--border)] bg-[var(--surface)]">
            <Sidebar
              {...sidebarProps}
              collapsed={false}
              onToggle={() => setMobileNavOpen(false)}
            />
          </div>
        </div>
      )}

      {/* Mobile nav trigger (<768px) — unchanged. */}
      {!mobileNavOpen && (
        <button
          type="button"
          onClick={() => setMobileNavOpen(true)}
          title={t("app.openSessions")}
          aria-label={t("app.openSessions")}
          className="btn-hover fixed bottom-5 left-5 z-30 flex h-11 w-11 items-center justify-center rounded-full bg-[var(--accent)] text-white shadow-lg md:hidden"
        >
          <Menu className="h-5 w-5" aria-hidden="true" />
        </button>
      )}

      {marketplaceOpen && (
        <Marketplace
          onClose={() => {
            setMarketplaceOpen(false);
            setMarketplaceFocusKey(null);
          }}
          onBotAdded={() => handleBotsChanged()}
          onOpenConnections={() => handleOpenConnections()}
          focusKey={marketplaceFocusKey}
        />
      )}
      {connectionsOpen && (
        <ConnectionsDialog
          onClose={() => setConnectionsOpen(false)}
          initialFocus={connectionsFocus}
        />
      )}
      {tasksOpen && (
        <TasksPanel onClose={() => setTasksOpen(false)} bots={bots} />
      )}
      <SettingsModal
        open={settingsOpen}
        onClose={() => setSettingsOpen(false)}
        initialSection={settingsSection}
        usageRefreshNonce={turnEndNonce}
        anyBotWorking={workingBotId !== null}
      />

      {/* Sonner toast host (P3.2 config; visuals in styles/toast.css). */}
      <Toaster
        position="bottom-right"
        visibleToasts={3}
        gap={14}
        offset={24}
        richColors={false}
        closeButton={false}
      />

      {/* Command palette (Cmd/Ctrl+K). Self-contained open state; its
          commands come from the ONE registry (lib/commands). */}
      <CommandPaletteHost
        bots={bots}
        groups={groups}
        sessions={paletteSessions}
        contextLabel={
          activeGroupId
            ? groups.find((g) => g.id === activeGroupId)?.name
            : activeBotId
              ? bots.find((b) => b.id === activeBotId)?.name
              : undefined
        }
        onNewChat={handleNewChat}
        onToggleSidebar={handleToggleSidebar}
        onOpenMarketplace={handleOpenMarketplace}
        onOpenConnections={handleOpenConnections}
        onSwitchBot={handlePaletteSwitchBot}
        onOpenGroup={handleSelectGroup}
        onOpenSession={handleOpenSession}
        onOpenSettingsSection={openSettingsSection}
        onOpenBotSettings={handleOpenBotSettings}
        onSetTheme={handleSetTheme}
        onPaletteOpen={refreshPaletteSessions}
      />
    </div>
    </WelcomeGate>
  );
}

/**
 * Builds the command registry and renders the palette. Lives inside
 * the LanguageProvider subtree (mounted by the App wrapper above) —
 * this host is the one place where the localized `t` meets
 * buildCommands(ctx) with App's real state.
 */
function CommandPaletteHost(props: {
  bots: Bot[];
  groups: BotGroup[];
  sessions: Session[];
  contextLabel?: string;
  onNewChat: () => void;
  onToggleSidebar: () => void;
  onOpenMarketplace: () => void;
  onOpenConnections: (focus?: ConnectionsFocus | null) => void;
  onSwitchBot: (botId: string) => void;
  onOpenGroup: (groupId: string) => void;
  onOpenSession: (sessionId: string) => void;
  onOpenSettingsSection: (section: SettingsSection) => void;
  onOpenBotSettings: (botId: string) => void;
  onSetTheme: (theme: "dark" | "light") => void;
  onPaletteOpen: () => void;
}) {
  const { t } = useLanguage();
  const commands: CommandDef[] = useMemo(
    () =>
      buildCommands({
        t,
        bots: props.bots,
        groups: props.groups,
        sessions: props.sessions,
        onNewChat: props.onNewChat,
        onToggleSidebar: props.onToggleSidebar,
        onOpenMarketplace: props.onOpenMarketplace,
        onOpenConnections: props.onOpenConnections,
        onSwitchBot: props.onSwitchBot,
        onOpenGroup: props.onOpenGroup,
        onOpenSession: props.onOpenSession,
        onOpenSettingsSection: props.onOpenSettingsSection,
        onOpenBotSettings: props.onOpenBotSettings,
        onSetTheme: props.onSetTheme,
      }),
    // Callbacks are stable useCallbacks in App; data deps drive rebuilds.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [t, props.bots, props.groups, props.sessions],
  );
  return (
    <CommandPalette
      commands={commands}
      contextLabel={props.contextLabel}
      onOpen={props.onPaletteOpen}
    />
  );
}
