import { Fragment, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { effectiveAttachmentMime, isVideoAttachmentMime } from "../lib/api";
import { ArrowUp, Brain, Flame, Globe, Radio, Sparkles, RotateCcw, Copy, Check, ChevronDown, ChevronLeft, ChevronRight, Mic, Monitor, Pencil, Square, AtSign, AudioLines, Code2, Laptop } from "lucide-react";
import { listBots, listBotTemplates, postChat, setActiveBot, isProviderNotConfiguredError, isAgentBusyError, isApiHttpError, isBackendUnreachableError, getTurnStatus, getSessionMessages, getSessionPlan, compactSession, listSessions, API_BASE, getBrowserStatus, cancelTurn, apiAuthHeaders } from "../lib/api";
import { humanizeTurnError } from "../lib/turnErrors";
import { TurnRevalidator, reconcilePolledMessages } from "../lib/turnRevalidation";
import { PlanCard } from "./PlanCard";
import {
  applyLoadedPlan,
  applyPublishedPlan,
  beginPlanTurn,
  formatElapsedClock,
  initialPlanSessionState,
  parsePlanSteps,
  planToAttach,
  switchPlanSession,
  type PlanSessionState,
} from "../lib/planState";
import { useChatScroll } from "../lib/useChatScroll";
import { TextDrain } from "../lib/textDrain";
import { useViewSwitchIn } from "../lib/motion/react";
import { usePrefersReducedMotion } from "../lib/usePrefersReducedMotion";
import {
  anchorDelta,
  badgeLabel,
  captureAnchor,
  distanceFromBottom,
  isPinnedDistance,
  type ScrollSnapshot,
} from "../lib/scrollMachine";
import { specialtyPlaceholderKey } from "../lib/specialtyPlaceholder";
import { useRotatingPlaceholder } from "../lib/rotatingPlaceholder";
import { parseSlashCommand, SLASH_COMMANDS } from "../lib/slashCommands";
import type { Bot as BotInfo, BotTemplate, ChatMessage, ChatRequest, Strategy, ThoughtStep } from "../lib/types";
import { formatSmartTime, formatFullTime, sameLocalDay } from "../lib/formatTime";
import { MessageBubble } from "./MessageParts";
import { DiasiAvatar } from "./DiasiAvatar";
import { BotAvatar } from "./BotAvatar";
import BackendStatus from "./BackendStatus";
import {
  ApprovalPendingCardView,
  ApprovalPendingStack,
  ApprovalQuestionCardView,
  ApprovalSettledCardView,
  ApprovalsEndArea,
  NeedsHumanTicketCardView,
  useApprovalsSurface,
} from "./ApprovalCard";
import type { ApprovalPending } from "../lib/api";
import { placeByTurnSpan, placePendings } from "../lib/approvalPlacement";
import {
  InitiativeSuggestionCard,
  useInitiativeSuggestion,
} from "./InitiativeCard";
import {
  RoutineDraftCard,
  openRoutineDraft,
  useRoutineDrafts,
} from "./RoutineDraftCard";
import { BrowserViewPanel } from "./BrowserViewPanel";
import { StudioDrawer } from "./StudioDrawer";
import { DesktopControlPanel } from "./DesktopControlPanel";
import { VoiceModeOverlay } from "./VoiceModeOverlay";
import { DiasiEmptyState } from "./DiasiEmptyState";
import { OnboardingCards } from "./OnboardingCards";
import { DaySeparator } from "./DaySeparator";
import { NoProviderBanner, NoProviderCard } from "./NoProviderGate";
import { Thoughts } from "./Thoughts";
import { deriveWhisper, type Whisper } from "./statusWhisper";
import { StatusWhisperLine } from "./StatusWhisperLine";
import { LastTurnBrowserActions } from "./LastTurnBrowserActions";
import { MessageFeedbackButtons } from "./MessageFeedbackButtons";
import { isPersistedDmMessageId } from "../lib/feedback";
import { notifyTaskComplete } from "../lib/notifications";
import { useLanguage } from "../lib/language";
import { useBotIdentity } from "../lib/botIdentity";
import { useDraft } from "../lib/drafts";
import { ComposerMenuWithPill, ComposerMicToggle, HeaderModelPill, MessageSpeakButton } from "./ComposerMenu";
import type { SettingsSection } from "./SettingsModal";
import { isAudioAttachment } from "./VoiceMemoPlayer";
import { Skeleton } from "./Skeleton";
import "../styles/effects.css";
import "../styles/teamchat.css"; // tc-header only; messages use grokchat.css
import "../styles/grokchat.css";
import { uid, animatedSegmentIndex, closePartialMarkdown, guardedSegments, splitRevealedSegments } from "./chatHelpers";
import { clampMentionIndex, getMentionQuery } from "./GroupMessageParts";
import { connectorLabel } from "./connectorLabels";
import { filterAppChoices, type AppChoice } from "../lib/appMention";

// TEXT REVEAL (Grok-style block reveal): the client does NOT render
// text character-by-character. Both paths buffer the reply and reveal
// it as COMPLETE segments (chatHelpers.splitRevealedSegments): a
// block lands only when safely complete — terminated by a blank line
// outside any fenced code block, or a completed ATX heading line —
// and each landed segment animates in once with .gc-seg / gc-rise.
//  - Live (token) path: tokens are buffered into one state write per
//    animation frame (see the token branch in `send`) and the live
//    bubble reveals COMPLETED segments as they land — the user reads
//    the answer while it is still being written, instead of staring
//    at the status whisper until the whole reply settles (the Wave 1
//    no-live-text experiment; reverted by the desktop-polish wave on
//    the owner's "chat is not optimized like GrokBot" call). Only
//    safely-complete segments render (splitRevealedSegments), so
//    partial markdown never paints; the first-paint guard is back
//    too: for the first ~2s only whole blocks reveal, then
//    guardedSegments falls back to sentence boundaries inside the
//    pending block so a long first paragraph still starts reading.
//  - Whole-reply path: agent (ReAct) replies arrive whole; the
//    reveal lands every segment in a single state write (one block),
//    then the settled MessageBubble renders the full text.
// At settle the streaming message is replaced with the full reply,
// so no text is ever lost to the reveal. A slim caret rides the last
// revealed segment (grokchat.css .gc-streaming).
const MAX_INPUT_PX = 200; // composer auto-resize cap
/** Live reveal first-paint guard: whole blocks only for this long,
 * then sentence-boundary reveal inside the pending block. */
const LIVE_GUARD_MS = 2000;
const COPY_FEEDBACK_MS = 1500;
/** Voice-memo intake cap: Whisper-style transcription caps at 25 MB
 * and a 2-minute opus clip is far below it — larger files are not
 * auto-sent (they stage in the composer instead, see below). */
const MAX_VOICE_MEMO_BYTES = 25 * 1024 * 1024;

/**
 * Skeleton bubble widths for the history-loading state: alternating
 * bot/user rows with varied widths so the placeholder reads like a
 * real conversation.
 */
const HISTORY_SKELETON_WIDTHS = ["52%", "34%", "61%", "28%", "47%"];


/**
 * Every segment of a COMPLETE reply: the safely-completed blocks plus
 * the final rest (a whole reply is finished, so its unterminated tail
 * is a segment too — unlike the live path, which hides the rest).
 */
function allSegments(text: string): string[] {
  const { revealed, rest } = splitRevealedSegments(text);
  return rest.trim() ? [...revealed, rest] : revealed;
}

/** Bot-switching surface exposed to parents (e.g. the sidebar) via onBotApi. */
export interface BotApi {
  bots: BotInfo[];
  activeBotId: string | null;
  switchBot: (id: string) => Promise<void>;
}

/**
 * Parallel-chat (TurnPool): one in-flight turn of this view. Several
 * turns of the same conversation can fly at once — each send opens
 * its own turn with its own streaming bubble, Thoughts timeline and
 * Stop button, and replies pair with their question by `turnId`
 * (the server's `turn_id`/`reply_to`), not by arrival order.
 *
 * `LiveTurnView` is the render snapshot; `TurnRuntime` is the
 * mutable per-turn working state (buffers, rAF handles, step dedupe)
 * kept in a ref map so token bursts never touch React state directly.
 */
interface LiveTurnView {
  key: string;
  streamId: string;
  sessionId: string;
  /** Server turn identity, learned from the first SSE status event. */
  turnId: string | null;
  steps: ThoughtStep[];
  thought: string;
  phase: string | null;
  startedAt: number;
  lastActivityAt: number;
}

interface TurnRuntime {
  key: string;
  streamId: string;
  userMsgId: string;
  sessionId: string;
  gen: number;
  turnId: string | null;
  seq: number | null;
  steps: ThoughtStep[];
  seenPhases: Set<string>;
  tokenBuf: string;
  thoughtBuf: string;
  /** Steady-cadence reveal of tokenBuf into the live bubble
   * (motion engine P2): the buffer stays the source of truth for
   * settle/error paths; the drain only paces what is painted. */
  drain: TextDrain | null;
  thoughtRaf: number | null;
  streamedAny: boolean;
  turnStart: number;
  lastActivity: number;
  phase: string | null;
  /** Regenerate version chain staged for THIS turn (P2.10). */
  pendingVersions: string[] | null;
}

type Props = {
  sessionId: string | null;
  /**
   * Toggles the active bot's BotPanel (Wave S1, G3): fired by clicking
   * the bot's avatar/name in the chat header. App owns the panel state
   * (persisted per bot); ChatView only reports the click.
   */
  onTogglePanel(): void;
  /**
   * Opens the Settings view (defaults to the Providers section, which holds
   * the full provider configuration). Optional so older callers keep
   * compiling — when absent, the provider prompt still renders, just
   * without the shortcut button.
   */
  onOpenSettings?: (section?: SettingsSection) => void;
  /**
   * Optional hook for parents that own bot selection (e.g. a sidebar):
   * receives { bots, activeBotId, switchBot } whenever it changes, so the
   * parent can render its own picker and switch bots without the in-header
   * dropdown this component used to have.
   */
  onBotApi?: (api: BotApi) => void;
  /**
   * True while the session's message history is loading — renders
   * skeleton message bubbles instead of the empty state. Defaults to
   * false; no history fetch exists yet (see the sessionId effect).
   */
  loadingHistory?: boolean;
  /**
   * The bot roster, owned by the parent (App). Single source of truth —
   * ChatView must NOT keep its own copy: a stale private roster used to
   * overwrite the parent's fresh list via onBotApi, resurrecting deleted
   * bots and hiding newly created ones.
   */
  bots: BotInfo[];
  /**
   * Reports the bot currently mid-turn (its id while `sending`, else
   * null) so the parent can light up the roster row's working presence
   * and avatar motion. Without this the sidebar never learns a bot is
   * working — the Bot payload carries no such flag.
   */
  onTurnActive?: (botId: string | null) => void;
};

export function ChatView({ sessionId, onTogglePanel, onOpenSettings, onBotApi, loadingHistory = false, bots, onTurnActive }: Props) {
  const { t } = useLanguage();
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  // Grok-style per-conversation draft: typing is preserved when switching
  // conversations and restored on return (localStorage `dias.draft.*`).
  const { draft: input, setDraft: setInput, clearDraft } = useDraft(sessionId);
  // Mirror of the draft for the voice-memo listener (registered
  // once; the draft setter itself only accepts a plain value).
  const inputRefText = useRef(input);
  inputRefText.current = input;
  // Parallel-chat (TurnPool): the turns THIS view started that are
  // still in flight, keyed by a local turn key. `sending` is derived
  // — true while ANY of them flies — and no longer gates the
  // composer: the owner can always send another message, which opens
  // another turn (the server queues past its concurrency budget
  // instead of refusing with 429).
  const [liveTurns, setLiveTurns] = useState<LiveTurnView[]>([]);
  const turnsRef = useRef(new Map<string, TurnRuntime>());
  /** sessionId → keys of this view's in-flight turns for it. */
  const turnKeysBySessionRef = useRef(new Map<string, Set<string>>());
  const sending = liveTurns.length > 0;
  const sessionHasLiveTurn = useCallback(
    (sid: string) => (turnKeysBySessionRef.current.get(sid)?.size ?? 0) > 0,
    [],
  );
  /** Publish a turn runtime's render snapshot (steps/thought/phase). */
  const syncLiveTurn = useCallback((rt: TurnRuntime) => {
    const view: LiveTurnView = {
      key: rt.key,
      streamId: rt.streamId,
      sessionId: rt.sessionId,
      turnId: rt.turnId,
      steps: [...rt.steps],
      thought: rt.thoughtBuf,
      phase: rt.phase,
      startedAt: rt.turnStart,
      lastActivityAt: rt.lastActivity,
    };
    setLiveTurns((prev) => {
      const idx = prev.findIndex((v) => v.key === rt.key);
      if (idx < 0) return [...prev, view];
      const next = [...prev];
      next[idx] = view;
      return next;
    });
  }, []);
  /** Retire a turn: drop its runtime, session key and live face. */
  const endLiveTurn = useCallback((rt: TurnRuntime) => {
    turnsRef.current.delete(rt.key);
    const keys = turnKeysBySessionRef.current.get(rt.sessionId);
    if (keys) {
      keys.delete(rt.key);
      if (keys.size === 0) turnKeysBySessionRef.current.delete(rt.sessionId);
    }
    setLiveTurns((prev) => prev.filter((v) => v.key !== rt.key));
  }, []);
  // Remote-busy: a turn for the DISPLAYED session is running
  // server-side but was not started by this view instance (sent from
  // another session view, a channel, a cron). Discovered and tracked
  // by the TurnRevalidator effect below. Display-only now: it drives
  // the remote whisper row and the Stop-all button, never the
  // composer's ability to send (TurnPool accepts parallel sends).
  const [remoteBusy, setRemoteBusy] = useState(false);
  const remoteBusyRef = useRef(false);
  const setRemoteBusyBoth = useCallback((v: boolean) => {
    remoteBusyRef.current = v;
    setRemoteBusy(v);
  }, []);
  const revalidatorRef = useRef<TurnRevalidator | null>(null);
  const busy = sending || remoteBusy;
  /** Bot whose live browser panel is open (Bot Browser v2); null = closed. */
  const [browserBotId, setBrowserBotId] = useState<string | null>(null);
  const [studioOpen, setStudioOpen] = useState(false);
  const [desktopOpen, setDesktopOpen] = useState(false);
  const [voiceModeOpen, setVoiceModeOpen] = useState(false);
  const [chatMode, setChatMode] = useState<"auto" | "think" | "deepsearch" | "harvest" | "x_live" | "desktop">("auto");
  const [modeMenuOpen, setModeMenuOpen] = useState(false);
  const modeMenuRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    if (!modeMenuOpen) return;
    const onDown = (e: MouseEvent) => {
      if (modeMenuRef.current && !modeMenuRef.current.contains(e.target as Node)) setModeMenuOpen(false);
    };
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") setModeMenuOpen(false); };
    document.addEventListener("mousedown", onDown);
    document.addEventListener("keydown", onKey);
    return () => { document.removeEventListener("mousedown", onDown); document.removeEventListener("keydown", onKey); };
  }, [modeMenuOpen]);
  /** Grokbot access levels: "side" = pinned preview panel in the chat
   *  layout, "takeover" = full-screen driving seat. The user opens the
   *  panel deliberately from the header Monitor button — no auto-pop. */
  const [browserMode, setBrowserMode] = useState<"side" | "takeover">("side");
  /** True while the active bot has a live browser page (hot/warm tier) —
   *  drives the status dot on the Monitor button (Grokbot's Status level). */
  const [botBrowsing, setBotBrowsing] = useState(false);
  /** Brief "sent" bounce on the composer (see .gc-sent in micro-interactions.css). */
  const [sentPulse, setSentPulse] = useState(false);
  // @-app picker: typing "@" in the composer offers the CONNECTED
  // apps; picking one sets `appFocus`, which rides the next send as
  // `app_hint` (a steering note for that turn — never a tool gate).
  // The chip above the composer is the focus's source of truth.
  const [appSummaries, setAppSummaries] = useState<{ id: string; name: string }[]>([]);
  const [appMention, setAppMention] = useState<{ query: string; start: number; index: number } | null>(null);
  const [appFocus, setAppFocus] = useState<AppChoice | null>(null);

  useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        const res = await fetch(`${API_BASE}/api/connectors`, {
          headers: { ...(await apiAuthHeaders()) },
        });
        if (!res.ok) return;
        const body = (await res.json()) as {
          connectors?: { id?: unknown; name?: unknown; connected?: unknown }[];
        };
        if (cancelled || !Array.isArray(body.connectors)) return;
        setAppSummaries(
          body.connectors
            .filter((c) => c.connected === true && typeof c.id === "string")
            .map((c) => ({
              id: c.id as string,
              name: typeof c.name === "string" ? c.name : (c.id as string),
            })),
        );
      } catch {
        // No picker without a connector list — typing "@" stays plain text.
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  const appChoices = useMemo<AppChoice[]>(
    () =>
      appSummaries.map((c) => {
        const label = connectorLabel(c.id, t).label;
        return { id: c.id, label: label !== c.id ? label : c.name };
      }),
    [appSummaries, t],
  );
  const appFiltered = appMention ? filterAppChoices(appChoices, appMention.query) : [];
  const activeAppChoice =
    appMention && appFiltered.length > 0
      ? appFiltered[clampMentionIndex(appMention.index, appFiltered.length)]
      : undefined;
  const placeholderIdeas = [
    t("chat.ph1"),
    t("chat.ph2"),
    t("chat.ph3"),
    t("chat.ph4"),
  ];
  const rotatingPh = useRotatingPlaceholder(
    placeholderIdeas,
    !sending && input.trim() === "",
  );
  // Live "Thoughts" timelines are per-turn now (LiveTurnView.steps):
  // each in-flight turn collects its own SSE status events and
  // renders its own <Thoughts live> under its own bubble.
  const [lastStrategy, setLastStrategy] = useState<Strategy | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Gentle, non-blocking prompt shown when the user sends a message before
  // any AI provider is configured (see the catch in `send`). It never blocks
  // sending — the message still goes through once a key is added in Settings.
  const [noProvider, setNoProvider] = useState(false);

  // Block-reveal state for whole replies: id of the assistant message
  // being revealed and how many segments are currently visible.
  const [typingId, setTypingId] = useState<string | null>(null);
  const [revealedSegCount, setRevealedSegCount] = useState(0);

  // Copy-to-clipboard feedback: id of the message showing "Copied".
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const copyTimer = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
    },
    [],
  );

  // Custom bots (Grok-style): roster + active bot. The in-header dropdown
  // picker is gone (the sidebar owns selection now) but the roster logic
  // is unchanged, and switchBot is exposed to parents via onBotApi.
  // bots comes from props (parent-owned single source of truth).
  const [activeBotId, setActiveBotId] = useState<string | null>(() => {
    try {
      return localStorage.getItem("dias.activeBotId");
    } catch {
      return null;
    }
  });
  const [botMenuOpen, setBotMenuOpen] = useState(false);
  const [botError, setBotError] = useState<string | null>(null);
  // Session variant for /new and /resume. Empty = default `botmsg_<bot_id>`.
  const [sessionSuffix, setSessionSuffix] = useState<string>("");
  // No composer mode: the bot routes each message itself (fast
  // chitchat path vs the tool-using agent loop) — nothing to pick.
  // Streaming state (token/thought buffers, rAF handles, the live
  // bubble's message id) is per-turn: it lives on each TurnRuntime
  // in turnsRef, so parallel turns never share a buffer or a bubble.
  // The session's current agent plan (update_plan): shown pinned
  // above the composer and attached to the reply that produced it.
  // All transitions go through the pure state machine in
  // lib/planState.ts: a new plan replaces the old one, a session
  // switch clears the old session's plan synchronously, and only a
  // plan published during the current turn is attached to its reply
  // (the previous ad-hoc ref was never reset, so stale plans — blocked
  // steps included — stacked onto every later reply and session).
  const [planState, setPlanState] = useState<PlanSessionState>(
    initialPlanSessionState,
  );
  const planStateRef = useRef(planState);
  // Synchronous dispatch: the ref is updated immediately (the SSE
  // handler and the turn-end attachment read it within the same turn),
  // the state twin drives the pinned card's render.
  const dispatchPlan = useCallback(
    (fn: (s: PlanSessionState) => PlanSessionState) => {
      planStateRef.current = fn(planStateRef.current);
      setPlanState(planStateRef.current);
    },
    [],
  );
  const sessionPlan = planState.steps;

  // Phase 2 chat behavior (P2.1/P2.2/P2.4/P2.8/P2.13):
  // - reducedMotion: the JS-side signal (OS media query + the in-app
  //   Settings toggle) driving reveal ticks and programmatic scroll.
  // - (removed in Wave 1: the first-paint guard — the live bubble no
  //   longer renders text mid-turn, so there is nothing to guard.)
  // - turnStart/lastActivity + a 500ms tick while sending drive the
  //   narration ladder: plan-card elapsed (>10s) and the stall rules
  //   (Thoughts stall line at 15s without activity, plan flag at 60s).
  const reducedMotion = usePrefersReducedMotion();
  // Live mirror for the streaming drain (created inside turn
  // closures that must read the CURRENT preference, not the value
  // from the render that started the turn).
  const reducedMotionRef = useRef(reducedMotion);
  reducedMotionRef.current = reducedMotion;
  const turnStartRef = useRef(0);
  const lastActivityRef = useRef(0);
  // Turn generation guard (A4-H5): the history effect bumps this on
  // every session change; a turn captures it at start and every late
  // mutation (status events, settle, error, cleanup) checks it — a
  // bot switch mid-turn makes the old turn's UI effects no-ops
  // instead of leaking its plan/reply into the new conversation.
  const turnGenRef = useRef(0);
  // Sessions with an in-flight turn from this view live in
  // turnKeysBySessionRef (for the history-load race: a same-session
  // history fetch resolving mid-turn must not wipe the turns'
  // optimistic messages — it defers instead).
  const deferredHistoryRef = useRef<string | null>(null);
  const [historyNonce, setHistoryNonce] = useState(0);
  const [turnNow, setTurnNow] = useState(() => Date.now());
  useEffect(() => {
    if (!sending) return;
    const iv = window.setInterval(() => setTurnNow(Date.now()), 500);
    return () => window.clearInterval(iv);
  }, [sending]);
  const turnElapsed = sending ? Math.max(0, turnNow - turnStartRef.current) : 0;
  const stallMs = sending ? Math.max(0, turnNow - lastActivityRef.current) : 0;
  // Regenerate version chain (P2.10): texts of the reply being
  // regenerated, consumed by the next turn's settle.
  const pendingVersionsRef = useRef<string[] | null>(null);
  // Burst-coalescing bookkeeping (P2.8): per reveal path, the segment
  // count at the last commit and which index animated for it. Mutated
  // during render but idempotently — same inputs, same result.
  const typingAnimRef = useRef<{ count: number; idx: number }>({
    count: 0,
    idx: -1,
  });
  // Same burst-coalescing bookkeeping for the LIVE path's progressive
  // segment reveal (desktop-polish). One live message exists at a
  // time; its segment count starts at 0 each turn, which resets this
  // on the first render of a new stream.
  const liveAnimRef = useRef<{ count: number; idx: number }>({
    count: 0,
    idx: -1,
  });
  // Template catalog for specialty placeholders (P2.13), fetched once.
  const [templates, setTemplates] = useState<BotTemplate[]>([]);
  useEffect(() => {
    let cancelled = false;
    listBotTemplates()
      .then((ts) => {
        if (!cancelled) setTemplates(ts);
      })
      .catch(() => {
        // No catalog: placeholders stay generic.
      });
    return () => {
      cancelled = true;
    };
  }, []);
  // Images staged in the composer (vision input), as data URLs.
  const [attachments, setAttachments] = useState<
    { id: string; name: string; mime: string; dataUrl: string }[]
  >([]);
  const attachmentsLenRef = useRef(0);
  attachmentsLenRef.current = attachments.length;

  // The "+" menu's file picker dispatches picked image/video files here.
  useEffect(() => {
    const MAX_ATTACHMENT_BYTES = 8 * 1024 * 1024;
    const onAttach = (e: Event) => {
      const files = (e as CustomEvent<{ files: File[] }>).detail?.files ?? [];
      for (const file of files) {
        const mime = effectiveAttachmentMime(file);
        if (!mime) continue;
        const isVideo = isVideoAttachmentMime(mime);
        if (file.size > MAX_ATTACHMENT_BYTES) {
          setError(t(isVideo ? "composer.videoTooLarge" : "composer.imageTooLarge"));
          continue;
        }
        const reader = new FileReader();
        reader.onload = () => {
          setAttachments((prev) => {
            const sameKind = prev.filter((a) =>
              isVideo ? isVideoAttachmentMime(a.mime) : a.mime.startsWith("image/"),
            );
            if (sameKind.length >= 4) {
              setError(t(isVideo ? "composer.tooManyVideos" : "composer.tooManyImages"));
              return prev;
            }
            return [
              ...prev,
              {
                id: uid(),
                name: file.name,
                mime,
                dataUrl: String(reader.result),
              },
            ];
          });
        };
        reader.readAsDataURL(file);
      }
    };
    window.addEventListener("dias:attach-images", onAttach);
    return () => window.removeEventListener("dias:attach-images", onAttach);
  }, [t]);
  // Grokbot-style avatar mood: speaking (streaming), working (tools),
  // happy (turn just finished), thinking, online.
  const [avatarMood, setAvatarMood] = useState<"online" | "thinking" | "speaking" | "working" | "happy">("online");
  const sessionIdForBot = activeBotId
    ? `botmsg_${activeBotId}${sessionSuffix ? `_${sessionSuffix}` : ""}`
    : "";

  // Wave 4: approval/consent cards live IN this transcript. The hook
  // polls the server's pending state scoped to this bot; placement is
  // re-derived on every render (placePendings) — a card anchors right
  // after the user message that opened its turn, or renders in-flow
  // at the transcript end when its turn is not in this session
  // (channel-/routine-/ticket-born). No placement state is kept here.
  // Roster for the orphan test (review F1): pendings whose bot_id
  // is not a live roster bot — "main" (bot-less turns) or a deleted
  // bot — render at the end of this DM. While the roster has not
  // loaded (empty), pass null so unknown ids stay strict-scoped.
  const rosterBotIds = useMemo(() => bots.map((b) => b.id), [bots]);
  const approvals = useApprovalsSurface(
    activeBotId,
    bots.length > 0 ? rosterBotIds : null,
  );
  const botNames = useMemo(
    () => new Map(bots.map((b) => [b.id, b.name])),
    [bots],
  );
  const pendingPlacement = useMemo(
    () => placePendings(messages, sessionIdForBot, approvals.pending),
    [messages, sessionIdForBot, approvals.pending],
  );
  // Owner questions (MRTR) ride the same placement derivation:
  // they carry the snapshot's session_id/created_at linkage, so a
  // question parks right after the user message that opened its
  // turn, or at the transcript end when its turn is not this one.
  const questionPlacement = useMemo(
    () => placePendings(messages, sessionIdForBot, approvals.questions),
    [messages, sessionIdForBot, approvals.questions],
  );
  // Settled receipts (Q11) carry the same session_id/created_at
  // linkage, so they anchor after the message that opened their
  // turn exactly like the pendings they settled from.
  const settledPlacement = useMemo(
    () => placePendings(messages, sessionIdForBot, approvals.settled),
    [messages, sessionIdForBot, approvals.settled],
  );
  // One transcript bucket of pendings: ≥2 collapse into the stack
  // (Q18), keyed by BUCKET (message id / transcript end) so the
  // stack's expanded state survives deciding one of its cards; a
  // lone pending keeps the plain card render it has always had.
  const renderPendingBucket = (list: ApprovalPending[], stackKey: string) => {
    if (list.length >= 2) {
      return (
        <ApprovalPendingStack
          key={stackKey}
          pendings={list}
          botNames={botNames}
          busyId={approvals.busyId}
          onDecide={(pend, d) => void approvals.decide(pend, d)}
          onDecidePlan={(pend, d, steps) =>
            void approvals.decidePlan(pend, d, steps)
          }
        />
      );
    }
    return list.map((p) => (
      <ApprovalPendingCardView
        key={p.id}
        pending={p}
        botNames={botNames}
        busy={approvals.busyId === p.id}
        onDecide={(pend, d) => void approvals.decide(pend, d)}
        onDecidePlan={(pend, d, steps) =>
          void approvals.decidePlan(pend, d, steps)
        }
      />
    ));
  };
  // Wave 4, item 2: routine drafts staged from chat turns render as
  // compact cards at their turn (span rule — drafts carry no
  // session). The card only opens the staged draft in the Routines
  // editor; it never saves (Wave 3 guards intact).
  const routineDrafts = useRoutineDrafts(activeBotId);
  const draftPlacement = useMemo(
    () => placeByTurnSpan(messages, routineDrafts),
    [messages, routineDrafts],
  );

  // Load persisted chat history for the active bot (P1). Session IDs are
  // namespaced per bot (`botmsg_<bot_id>`), so this only ever loads the
  // current bot's own history.
  // Session identity of the previous history-effect run: the
  // switch-only resets below (error card, remote-busy) must not fire
  // on the deferred-history re-run (historyNonce), which is the SAME
  // session settling after a local turn.
  const prevHistorySessionRef = useRef<string | null>(null);

  useEffect(() => {
    // A4-H5: a new session generation begins — any turn still in
    // flight from the previous session is now stale.
    turnGenRef.current += 1;
    if (prevHistorySessionRef.current !== sessionIdForBot) {
      prevHistorySessionRef.current = sessionIdForBot;
      // Parity with GroupChatView's switch effect: a fatal error card
      // from the previous session must not follow the user into this
      // one (it previously survived every bot switch).
      setError(null);
      setRemoteBusyBoth(false);
      // The no-provider card belongs to the previous bot too: a bot
      // WITH a provider must not inherit the previous bot's card.
      setNoProvider(false);
    }
    // Turns of the previous session keep running server-side and
    // their runtimes retire themselves in their own finally blocks;
    // only their live faces leave this view — otherwise the new
    // conversation would render the old turns' bubbles/steps. (On
    // the deferred-history re-run this is a no-op: that session's
    // turns already settled and removed themselves.)
    setLiveTurns((prev) =>
      prev.filter((v) => v.sessionId === sessionIdForBot),
    );
    setTypingId(null);
    // Scroll restore (P2.12): stash the OUTGOING conversation's
    // position first (the DOM still shows it), then arm the incoming
    // conversation's saved position for the post-render restore.
    saveScrollSnapshot(prevScrollKeyRef.current);
    prevScrollKeyRef.current = sessionIdForBot || null;
    let snap: ScrollSnapshot | null = null;
    if (sessionIdForBot) {
      try {
        const raw = window.localStorage.getItem(
          `dias.scrollpos.${sessionIdForBot}`,
        );
        if (raw) snap = JSON.parse(raw) as ScrollSnapshot;
      } catch {
        /* a corrupt snapshot just means "open at the bottom" */
      }
    }
    pendingSnapRef.current = snap && !snap.pinned ? snap : null;
    setRestoringScroll(pendingSnapRef.current !== null);
    // Session switch: drop the previous session's plan synchronously
    // (before any fetch resolves), so its card — blocked steps
    // included — never renders in the new session. A failed plan
    // fetch afterwards simply leaves the bar hidden.
    dispatchPlan((s) => switchPlanSession(s, sessionIdForBot || null));
    if (!sessionIdForBot) return;
    let cancelled = false;
    getSessionPlan(sessionIdForBot)
      .then((plan) => {
        if (cancelled) return;
        dispatchPlan((s) => applyLoadedPlan(s, sessionIdForBot, plan));
      })
      .catch(() => {
        // No plan endpoint / no plan: the bar simply stays hidden.
      });
    getSessionMessages(sessionIdForBot)
      .then((history) => {
        if (cancelled) return;
        if (sessionHasLiveTurn(sessionIdForBot)) {
          // A4-H5 mirror race: the user sent a message in this
          // session before its history resolved — replacing the list
          // would wipe the in-flight turns' messages. Defer the load;
          // the last settling turn's finally re-runs this effect
          // (historyNonce).
          deferredHistoryRef.current = sessionIdForBot;
          return;
        }
        setMessages(
          history.map((m) => ({
            id: `h-${m.id}`,
            role: m.role === "assistant" ? "assistant" : "user",
            text: m.content,
            ts: m.created_at * 1000,
          })),
        );
      })
      .catch(() => {
        // History is a progressive enhancement; chat works without it.
      });
    return () => {
      cancelled = true;
    };
    // saveScrollSnapshot is a stable useCallback declared with the
    // scroll wiring below; the effect body only runs post-render.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionIdForBot, dispatchPlan, historyNonce]);

  // Turn revalidation (remote-busy): on entry — and lightly while
  // this view stays open — ask the server whether a turn is running
  // for the DISPLAYED session. A running turn flips the composer
  // into its busy presentation (disabled, stop wired to this
  // session's cancel); while busy, persisted messages are polled so
  // the remote reply renders in place when it lands; when the turn
  // clears, a final refetch settles the transcript. Keyed to the
  // displayed session only: switching stops this revalidator, and
  // the `alive` flag makes any in-flight refetch a no-op afterwards.
  useEffect(() => {
    if (!sessionIdForBot) {
      revalidatorRef.current = null;
      return;
    }
    const sid = sessionIdForBot;
    let alive = true;
    const refetchMessages = async () => {
      const history = await getSessionMessages(sid);
      if (!alive) return;
      const mapped = history.map((m) => ({
        id: `h-${m.id}`,
        role: (m.role === "assistant" ? "assistant" : "user") as "assistant" | "user",
        text: m.content,
        ts: m.created_at * 1000,
      }));
      setMessages((prev) => reconcilePolledMessages(prev, mapped));
      // The remote turn's plan settles with it — refresh the card too.
      try {
        const plan = await getSessionPlan(sid);
        if (alive) dispatchPlan((st) => applyLoadedPlan(st, sid, plan));
      } catch {
        /* no plan endpoint / no plan: the bar simply stays as-is */
      }
    };
    const rv = new TurnRevalidator({
      // Bug A1: query the SESSION lock only. A DM turn via /api/chat
      // takes only the chat:{session} lock; the bot:{id} lock belongs
      // to bot-message/cron turns on OTHER sessions, and OR-ing it
      // here showed a false busy (and armed a Stop that cancelled a
      // stranger's turn) whenever such a turn ran anywhere.
      fetchStatus: async () =>
        (await getTurnStatus({ session_id: sid })).running,
      refetchMessages,
      onBusyChange: (b) => {
        if (alive) setRemoteBusyBoth(b);
      },
      isLocalTurnActive: () => sessionHasLiveTurn(sid),
    });
    revalidatorRef.current = rv;
    rv.start();
    return () => {
      alive = false;
      rv.stop();
      if (revalidatorRef.current === rv) revalidatorRef.current = null;
    };
    // dispatchPlan is a stable useCallback; activeBotId stays a dep
    // because sessionIdForBot is derived from it (bot switch = new
    // session = new revalidator).
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionIdForBot, activeBotId]);

  // Reset to the default session when switching bots.
  useEffect(() => {
    setSessionSuffix("");
  }, [activeBotId]);

  // The roster comes from the parent prop (single source of truth). Here we
  // only restore the selected bot: localStorage hint wins, else first bot.
  // Runs when the roster arrives/changes so a fresh list can repair a stale
  // activeBotId (e.g. the selected bot was deleted elsewhere).
  useEffect(() => {
    if (bots.length === 0) return;
    let restored: string | null = null;
    try {
      restored = localStorage.getItem("dias.activeBotId");
    } catch {
      /* storage unavailable — state still works in memory */
    }
    const pick =
      (restored && bots.find((b) => b.id === restored)) ?? bots[0] ?? null;
    if (pick && pick.id !== activeBotId) {
      setActiveBotId(pick.id);
      try {
        localStorage.setItem("dias.activeBotId", pick.id);
      } catch {
        /* storage unavailable — state still works in memory */
      }
    } else if (!pick) {
      setBotError(t("chat.botsUnavailable"));
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [bots]);

  const activeBot: BotInfo | null = bots.find((b) => b.id === activeBotId) ?? null;

  // Identity colour scope for the whole 1:1 view: the header ring,
  // the live Thoughts marker, the empty-state glow and the onboarding
  // icons read --bot-graphic / --bot-text from the section element.
  // No active bot (the owner's own main chat) → no vars, every
  // consumer falls back to its neutral token.
  const { style: activeIdentityStyle } = useBotIdentity(
    activeBot?.id ?? "",
    activeBot?.avatar_color,
  );

  // Report the working bot to the parent while a turn runs, so the
  // sidebar row can show its working presence + avatar motion. Clears
  // when the turn settles or the bot switches.
  useEffect(() => {
    onTurnActive?.(busy && activeBot ? activeBot.id : null);
    return () => onTurnActive?.(null);
  }, [busy, activeBot, onTurnActive]);

  // The browser panel is per-bot: switching bots closes it (its unmount
  // releases any control hold and stops that bot's screencast stream).
  useEffect(() => {
    if (browserBotId !== null && browserBotId !== activeBotId) {
      setBrowserBotId(null);
    }
  }, [browserBotId, activeBotId]);

  // Status level: poll the pool so the Monitor button can show a dot
  // while the active bot is browsing. Opening the panel is the user's
  // call (Grokbot: ambient signal, deliberate access).
  useEffect(() => {
    let cancelled = false;
    const pollBrowser = async () => {
      if (!activeBotId) {
        setBotBrowsing(false);
        return;
      }
      try {
        const status = await getBrowserStatus();
        if (cancelled) return;
        const entry = status.bots.find((b) => b.bot_id === activeBotId) ?? null;
        setBotBrowsing(entry !== null && entry.tier !== "cold" && !!entry.last_url);
      } catch {
        // Browser pool is optional; silence is fine.
      }
    };
    void pollBrowser();
    const browserTimer = setInterval(() => void pollBrowser(), 8000);
    return () => {
      cancelled = true;
      clearInterval(browserTimer);
    };
  }, [activeBotId]);

  const switchBot = useCallback(
    async (id: string) => {
      if (id === activeBotId) {
        setBotMenuOpen(false);
        return;
      }
      setBotError(null);
      try {
        await setActiveBot(id);
        setActiveBotId(id);
        try {
          localStorage.setItem("dias.activeBotId", id);
        } catch {
          /* storage unavailable — state still works in memory */
        }
      } catch (err) {
        setBotError(err instanceof Error ? err.message : "Failed to switch bot");
      } finally {
        setBotMenuOpen(false);
      }
    },
    [activeBotId]
  );

  // Expose bot control to the parent (sidebar picker). onBotApi is optional;
  // when absent, everything above still works exactly as before.
  useEffect(() => {
    onBotApi?.({ bots, activeBotId, switchBot });
  }, [onBotApi, bots, activeBotId, switchBot]);

  const listRef = useRef<HTMLDivElement>(null);
  const bottomRef = useRef<HTMLDivElement>(null);
  const columnRef = useRef<HTMLDivElement | null>(null);
  const inputRef = useRef<HTMLTextAreaElement>(null);

  // View-switch entrances via the motion engine (P4): the section
  // root animates when the chat view mounts/swaps in, and the
  // message column — keyed by session, so it remounts on every
  // conversation switch — crossfades + rises through the engine
  // instead of the one-way CSS .view-switch-in keyframe.
  const viewRootRef = useViewSwitchIn<HTMLElement>();
  const columnSwitchRef = useViewSwitchIn<HTMLDivElement>();
  const setColumnRefs = useCallback(
    (el: HTMLDivElement | null) => {
      columnRef.current = el;
      columnSwitchRef(el);
    },
    [columnSwitchRef],
  );

  // Pinned/detached scroll machine (P2.1, lib/useChatScroll): while
  // pinned, a ResizeObserver on the column follows every append and
  // block-reveal resize to the bottom instantly; while detached the
  // viewport never moves and arrivals are counted for the
  // jump-to-latest badge. Replaces the old nearBottomRef checks +
  // smooth-scroll effects (smooth per segment queued up and lagged,
  // and a detached reader could still be yanked by phase changes).
  const {
    pinned: scrollPinned,
    unreadCount,
    onScroll: chatOnScroll,
    notifyAppended,
    jumpToLatest,
    forcePinOnSend,
    setPinned: setScrollPinned,
  } = useChatScroll({
    scrollRef: listRef,
    sentinelRef: bottomRef,
    contentRef: columnRef,
    conversationKey: sessionIdForBot || sessionId || "none",
    reducedMotion,
  });

  // Arrivals feed the unread badge (baseline call = history load).
  useEffect(() => {
    notifyAppended(messages.map((m) => m.id));
  }, [messages, notifyAppended]);

  /* Restore-by-identity (P2.12): per conversation, the scroll
   * position is saved as {anchorMessageId, offsetPx, pinned} and
   * restored after the history render — never by index or raw
   * scrollTop. The list stays hidden until the restore lands. */
  const [restoringScroll, setRestoringScroll] = useState(false);
  const pendingSnapRef = useRef<ScrollSnapshot | null>(null);
  const prevScrollKeyRef = useRef<string | null>(null);
  const saveRafRef = useRef<number | null>(null);

  const saveScrollSnapshot = useCallback((key: string | null) => {
    const el = listRef.current;
    if (!el || !key) return;
    let snap: ScrollSnapshot;
    if (isPinnedDistance(distanceFromBottom(el))) {
      snap = { anchorId: null, offsetPx: 0, pinned: true };
    } else {
      const listRect = el.getBoundingClientRect();
      const rows = Array.from(
        el.querySelectorAll<HTMLElement>("[data-mid]"),
      ).map((r) => {
        const rect = r.getBoundingClientRect();
        return {
          id: r.dataset.mid ?? "",
          top: rect.top - listRect.top,
          bottom: rect.bottom - listRect.top,
        };
      });
      const anchor = captureAnchor(rows);
      snap = anchor
        ? { anchorId: anchor.anchorId, offsetPx: anchor.offsetPx, pinned: false }
        : { anchorId: null, offsetPx: 0, pinned: true };
    }
    try {
      window.localStorage.setItem(
        `dias.scrollpos.${key}`,
        JSON.stringify(snap),
      );
    } catch {
      /* storage unavailable — restore is best-effort */
    }
  }, []);

  const handleScroll = useCallback(() => {
    chatOnScroll();
    // Persist the position (rAF-throttled) for restore-by-identity.
    if (saveRafRef.current === null) {
      saveRafRef.current = window.requestAnimationFrame(() => {
        saveRafRef.current = null;
        saveScrollSnapshot(prevScrollKeyRef.current);
      });
    }
  }, [chatOnScroll, saveScrollSnapshot]);

  // Apply a pending restore once the restored conversation rendered.
  useEffect(() => {
    const snap = pendingSnapRef.current;
    if (!snap) return;
    const el = listRef.current;
    if (!el) return;
    if (snap.pinned || !snap.anchorId) {
      pendingSnapRef.current = null;
      setRestoringScroll(false);
      return;
    }
    const row = el.querySelector<HTMLElement>(
      `[data-mid="${CSS.escape(snap.anchorId)}"]`,
    );
    if (!row) return; // history not rendered yet — a later commit retries
    const listRect = el.getBoundingClientRect();
    const top = row.getBoundingClientRect().top - listRect.top;
    el.scrollTop += anchorDelta(top, snap.offsetPx);
    setScrollPinned(false);
    pendingSnapRef.current = null;
    setRestoringScroll(false);
  }, [messages, sessionIdForBot, setScrollPinned]);

  const autoresize = useCallback((el: HTMLTextAreaElement) => {
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, MAX_INPUT_PX)}px`;
    // Pill geometry: one line stays fully round; once the text
    // wraps, the composer squares off to the multi-line radius.
    el.closest(".gc-composer")?.classList.toggle("is-multi", el.scrollHeight > 34);
  }, []);

  // Same stale-measure guard as GroupChatView: re-measure after
  // React commits the current value, so a programmatic clear
  // (send) shrinks the composer immediately instead of leaving it
  // pinned at the sent message's height.
  useEffect(() => {
    if (inputRef.current) autoresize(inputRef.current);
  }, [input, autoresize]);

  // When the draft is restored (session switch), resize the textarea to fit.
  useEffect(() => {
    if (inputRef.current) autoresize(inputRef.current);
  }, [sessionId, autoresize]);

  // `/` global shortcut → focus the composer (via dias:focus-composer).
  useEffect(() => {
    const focus = () => inputRef.current?.focus();
    window.addEventListener("dias:focus-composer", focus);
    return () => window.removeEventListener("dias:focus-composer", focus);
  }, []);

  // Load this session's messages whenever the session changes.
  useEffect(() => {
    setMessages([]);
    setError(null);
    setNoProvider(false);
    setLastStrategy(null);
    setTypingId(null);
  }, [sessionId]);

  // CLIENT-SIDE block reveal for whole replies: see the comment block
  // at the top of file. This is NOT live token streaming — the full
  // reply already arrived. Wave 1: the reveal lands as ONE block —
  // every segment becomes visible in a single state write (the
  // pre-Wave-1 stepper added one segment per 150ms tick, which still
  // read as streaming). The typing state lasts a single render: the
  // settle effect below clears it once the count covers the reply.
  useEffect(() => {
    if (!typingId) return;
    const typingMsg = messages.find((m) => m.id === typingId);
    if (!typingMsg) {
      setTypingId(null);
      return;
    }
    const totalSegs = allSegments(typingMsg.text).length;
    if (totalSegs === 0) {
      setTypingId(null);
      return;
    }
    setRevealedSegCount(totalSegs);
    // Only (re)start when the typing target changes; `messages` is read
    // for the target's text but a new array identity must not restart
    // the reveal mid-flight.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [typingId]);

  useEffect(() => {
    if (!typingId) return;
    const typingMsg = messages.find((m) => m.id === typingId);
    if (typingMsg && revealedSegCount >= allSegments(typingMsg.text).length) {
      setTypingId(null);
    }
  }, [typingId, messages, revealedSegCount]);

  const send = useCallback(
    async (
      promptText?: string,
      overrideAttachments?: {
        id: string;
        name: string;
        mime: string;
        dataUrl: string;
      }[],
    ) => {
      const prompt = (promptText ?? input).trim();
      // The @-app focus applies only to composer sends (no promptText
      // override): regenerate and voice-memo sends never carry it.
      const focusAtSend = promptText === undefined ? appFocus : null;
      // Attachments travelling with this message: an explicit
      // override (a voice memo sends its clip directly, without
      // staging it in the composer first) wins; a promptText send
      // (regenerate / onboarding pick) carries none, as before;
      // otherwise the composer's staged attachments go, through
      // this same one pipeline.
      const sentAttachments =
        overrideAttachments ?? (promptText ? [] : attachments);
      if (!prompt && sentAttachments.length === 0) {
        // Bug A8: this send will not run — an armed regenerate version
        // chain must die with it, or it leaks into the next unrelated
        // turn and stamps it with a phantom version pager.
        // (Parallel-chat: a busy conversation no longer blocks here —
        // TurnPool runs this send as its own concurrent turn.)
        pendingVersionsRef.current = null;
        return;
      }
      const sentImages = sentAttachments.filter((a) =>
        a.mime.startsWith("image/"),
      );
      const sentFiles = sentAttachments.filter(
        (a) => !a.mime.startsWith("image/"),
      );
      // Videos ride the same wire array as images (the core splits
      // by mime); voice-memo audio in sentFiles is NOT sent.
      const sentVideos = sentFiles.filter((a) =>
        isVideoAttachmentMime(a.mime),
      );
      const usedStagedAttachments =
        overrideAttachments === undefined && !promptText;
      setError(null);

      // Slash commands (/help, /new, /clear, /compact, /resume, ...) are
      // handled locally and never reach the LLM.
      const cmd = parseSlashCommand(prompt);
      if (cmd) {
        setInput("");
        clearDraft();
        if (inputRef.current) autoresize(inputRef.current);
        const sysMsg = (text: string): ChatMessage => ({
          id: uid(),
          role: "assistant",
          text,
          ts: Date.now(),
        });
        const pushSys = (text: string) =>
          setMessages((prev) => [...prev, sysMsg(text)]);
        if (cmd.name === "help") {
          const lines = SLASH_COMMANDS.map(
            (c) => "`" + t(c.usageKey) + "` \u2014 " + t(c.descKey),
          );
          pushSys(`${t("slash.helpTitle")}\n${lines.join("\n")}`);
        } else if (cmd.name === "new") {
          // Fresh session variant for this bot: its plan card starts
          // empty too (the sessionIdForBot effect also clears on the
          // suffix change, this covers the render in between).
          dispatchPlan((s) => switchPlanSession(s, null));
          setSessionSuffix(String(Date.now()));
          setMessages([sysMsg(t("slash.newDone"))]);
        } else if (cmd.name === "clear") {
          setMessages([]);
        } else if (cmd.name === "compact") {
          void (async () => {
            if (!sessionIdForBot) return;
            // A4-H5: compact is an LLM call (seconds). If the user
            // switches bots meanwhile, the generation bump makes the
            // late list replacement a no-op — it must not overwrite
            // the new bot's transcript with this session's history.
            const compactGen = turnGenRef.current;
            pushSys(t("slash.compacting"));
            try {
              const r = await compactSession(sessionIdForBot);
              if (turnGenRef.current !== compactGen) return;
              if (r.ok) {
                const history = await getSessionMessages(sessionIdForBot);
                if (turnGenRef.current !== compactGen) return;
                setMessages(
                  history.map((m) => ({
                    id: `h-${m.id}`,
                    role: (m.role === "assistant" ? "assistant" : "user") as "assistant" | "user",
                    text: m.content,
                    ts: m.created_at * 1000,
                  })),
                );
                pushSys(t("slash.compactDone"));
              } else {
                pushSys(r.reason || t("slash.compactShort"));
              }
            } catch {
              if (turnGenRef.current === compactGen) {
                pushSys(t("slash.compactFailed"));
              }
            }
          })();
        } else if (cmd.name === "resume") {
          void (async () => {
            if (!activeBotId) return;
            const prefix = `botmsg_${activeBotId}`;
            if (cmd.args) {
              // /resume <session_id> — must belong to this bot.
              const sid = cmd.args.trim();
              if (sid === prefix || sid.startsWith(prefix + "_")) {
                pushSys(t("slash.resuming"));
                const suffix = sid.slice(prefix.length);
                setSessionSuffix(suffix.startsWith("_") ? suffix.slice(1) : suffix);
              } else {
                pushSys(t("slash.unknown"));
              }
              return;
            }
            try {
              const all = await listSessions();
              const mine = all
                .filter((x) => x.id === prefix || x.id.startsWith(prefix + "_"))
                .sort((a, b) => (b.updated_at ?? "").localeCompare(a.updated_at ?? ""));
              if (mine.length === 0) {
                pushSys(t("slash.resumeEmpty"));
                return;
              }
              const lines = mine.map(
                (x) =>
                  "`" + x.id + "` — " + x.message_count + " msgs",
              );
              pushSys(
                t("slash.resumeTitle") + "\n" + lines.join("\n") + "\n" + t("slash.resumeHint"),
              );
            } catch {
              pushSys(t("slash.compactFailed"));
            }
          })();
        } else {
          pushSys(t("slash.unknown"));
        }
        return;
      }

      const userMsg: ChatMessage = {
        id: uid(),
        role: "user",
        text: prompt,
        ts: Date.now(),
        images: sentImages.length > 0 ? sentImages.map((a) => a.dataUrl) : undefined,
        attachments:
          sentFiles.length > 0
            ? sentFiles.map((a) => ({
                name: a.name,
                mime: a.mime,
                dataUrl: a.dataUrl,
              }))
            : undefined,
      };
      setMessages((prev) => [...prev, userMsg]);
      // Sending force-pins (P2.1): the user's own message always
      // lands in view, and the reply follows from there.
      forcePinOnSend();
      if (usedStagedAttachments && sentAttachments.length > 0) setAttachments([]);
      setSentPulse(true);
      window.setTimeout(() => setSentPulse(false), 320);
      clearDraft();
      // The focus is spent with this send — the chip clears with the draft.
      if (focusAtSend) {
        setAppFocus(null);
        setAppMention(null);
      }
      if (inputRef.current) autoresize(inputRef.current);
      // Pre-flight: don't show the thinking avatar if no provider is
      // actually configured — that was showing a fake "working" state.
      // A bot with its own provider_id counts as configured when that
      // provider has a key.
      try {
        const h = await fetch(`${API_BASE}/api/health`).then((r) => (r.ok ? r.json() : null));
        const botPid = activeBot?.provider_id ?? null;
        let ok = h?.configured === true;
        if (!ok && botPid) {
          const p = await fetch(`${API_BASE}/api/providers`, { headers: { ...(await apiAuthHeaders()) } }).then((r) => (r.ok ? r.json() : null));
          const prov = (p?.providers ?? []).find((x: { id: string }) => x.id === botPid);
          ok = !!prov?.has_key;
        }
        if (!ok) {
          // W1 (Maus census): the no-provider gate is ONE surface —
          // the NoProviderCard + slim banner keyed off this state.
          // Setting the generic error too used to stack a second,
          // near-identical card under it.
          setNoProvider(true);
          return;
        }
      } catch { /* fall through — backend will report the real error */ }
      // A4-H5: capture the turn generation — a bot switch bumps it
      // (history effect) and every late mutation from this turn then
      // becomes a no-op instead of leaking into the new conversation.
      const gen = turnGenRef.current;
      // Parallel-chat: every send gets its OWN turn runtime — its own
      // streaming bubble, token/thought buffers, step timeline and
      // (once the first SSE status lands) server turn_id. Nothing is
      // shared with sibling turns flying for the same conversation.
      const rt: TurnRuntime = {
        key: uid(),
        streamId: uid(),
        userMsgId: userMsg.id,
        sessionId: sessionIdForBot,
        gen,
        turnId: null,
        seq: null,
        steps: [],
        seenPhases: new Set<string>(),
        tokenBuf: "",
        thoughtBuf: "",
        drain: null,
        thoughtRaf: null,
        // A4-M4: "the reply streamed" must mean tokens actually
        // arrived — not "a bubble was pre-created" (that made the
        // whole-reply block-reveal path unreachable). Set by the
        // token and segment_end branches of onStatus below.
        streamedAny: false,
        turnStart: Date.now(),
        lastActivity: Date.now(),
        phase: "thinking",
        // The staged regenerate chain (P2.10) belongs to THIS turn.
        pendingVersions: pendingVersionsRef.current,
      };
      pendingVersionsRef.current = null;
      if (turnsRef.current.size === 0) {
        turnStartRef.current = rt.turnStart;
      }
      lastActivityRef.current = rt.turnStart;
      turnsRef.current.set(rt.key, rt);
      {
        const keys = turnKeysBySessionRef.current.get(rt.sessionId) ?? new Set<string>();
        keys.add(rt.key);
        turnKeysBySessionRef.current.set(rt.sessionId, keys);
      }
      // New turn: only a plan published during THIS turn may be
      // attached to its reply (see planToAttach at turn end).
      dispatchPlan(beginPlanTurn);
      // Create the empty assistant message immediately so its avatar is
      // visible — spinning gently with eyes on the (soon to stream) text.
      // No separate "thinking" bubble (Grok style). It sits right
      // under THIS turn's user message, so parallel replies stay
      // paired with their questions in the transcript.
      const streamId = rt.streamId;
      setMessages((prev) => [...prev, { id: streamId, role: "assistant", text: "", ts: Date.now() }]);
      syncLiveTurn(rt);
      // Thoughts timeline: record each distinct backend phase with its
      // offset from turn start. Attached to the reply when it lands.
      // Dedupe key includes the detail (e.g. tool name) so two different
      // tool calls show as two steps instead of collapsing into one.
      const turnStart = rt.turnStart;
      const steps = rt.steps;
      // (Desktop-polish: the P2.2 first-paint guard is back with the
      // progressive live reveal — see LIVE_GUARD_MS at the render.)
      // Per-turn state lives on rt (not locals): sibling turns share
      // this closure's scope, so a local steps/seenPhases would mix
      // their timelines. turnStartRef is NOT re-stamped here — it
      // already holds the first in-flight turn's start (above) and
      // drives the global turnElapsed clock.
      const onStatus = (st: { phase: string; detail?: string; kind?: string; object?: string; turn_id?: string; seq?: number; reply_to?: string }) => {
        // A4-H5: a stale turn (bot switched mid-flight) must not
        // mutate the new conversation's plan, phase, thoughts or
        // streaming bubble.
        if (gen !== turnGenRef.current) return;
        // Any backend activity resets the stall clock (P2.4).
        lastActivityRef.current = Date.now();
        rt.lastActivity = lastActivityRef.current;
        // Parallel-chat: the first status event carries this turn's
        // server identity. Learn it, stamp it on this turn's user +
        // streaming rows (the reply pairs by reply_to === turn_id),
        // and arm the bubble's own Stop button (cancel by turn_id).
        if (st.turn_id && rt.turnId !== st.turn_id) {
          rt.turnId = st.turn_id;
          if (typeof st.seq === "number") rt.seq = st.seq;
          const tid = st.turn_id;
          setMessages((prev) =>
            prev.map((m) =>
              m.id === rt.userMsgId || m.id === rt.streamId
                ? { ...m, turnId: tid, replyTo: tid }
                : m,
            ),
          );
          syncLiveTurn(rt);
        }
        // Avatar mood follows the turn phase.
        if (st.phase === "token") setAvatarMood("speaking");
        else if (st.phase === "tool_call" || st.phase === "searching") setAvatarMood("working");
        else if (st.phase === "thinking" || st.phase === "reasoning") setAvatarMood("thinking");
        else if (st.phase === "done") {
          setAvatarMood("happy");
          window.setTimeout(() => setAvatarMood("online"), 1200);
        }
        if (st.phase === "reasoning_token" && st.detail) {
          // The bot's thinking, streamed: buffer it and flush to the
          // live Thoughts panel per frame. Kept out of the steps list
          // (it would spam one step per chunk); the full text is
          // attached as a single "thought" step when the turn ends.
          rt.thoughtBuf += st.detail;
          if (rt.thoughtRaf === null) {
            rt.thoughtRaf = window.requestAnimationFrame(() => {
              rt.thoughtRaf = null;
              syncLiveTurn(rt);
            });
          }
          return;
        }
        if (st.phase === "plan" && st.detail) {
          // The bot published/updated its step plan (update_plan).
          // The shared parser normalizes statuses against the full
          // PlanStep union ("blocked" included); the new plan REPLACES
          // the previous one wholesale — no stacking, no merging.
          try {
            const parsed = parsePlanSteps(JSON.parse(st.detail));
            if (parsed) dispatchPlan((s) => applyPublishedPlan(s, parsed));
          } catch {
            // Malformed plan payload: ignore, the card stays as-is.
          }
          return;
        }
        if (st.phase === "segment_end") {
          // The model streamed preamble text, then decided to call
          // tools: seal the preamble as a narration step in the
          // Thoughts timeline and clear the live bubble, so the text
          // relocates instead of vanishing when the final answer
          // replaces the streamed content.
          if (rt.tokenBuf) rt.streamedAny = true; // A4-M4
          const narration = rt.tokenBuf.trim();
          // The seal reads the FULL buffer (narration keeps text the
          // drain had not revealed yet); the drain restarts empty
          // for the next segment.
          rt.drain?.reset();
          rt.tokenBuf = "";
          const sid = rt.streamId;
          setMessages((prev) =>
            prev.map((m) => (m.id === sid ? { ...m, text: "" } : m)),
          );
          if (narration) {
            const step: ThoughtStep = {
              phase: "narration",
              atMs: Date.now() - turnStart,
              detail: narration,
            };
            steps.push(step);
            syncLiveTurn(rt);
          }
          return;
        }
        if (st.phase === "token" && st.detail) {
          // Buffer the token; the drain reveals the accumulated text
          // into the bubble at a steady cadence on the motion
          // engine's rAF loop, so network bursts stop dictating the
          // reading pace (motion engine P2). tokenBuf remains the
          // full source of truth — the drain only paces the paint,
          // and every settle/error path below still reads tokenBuf
          // or the server reply, never the revealed prefix.
          const sid = rt.streamId;
          rt.streamedAny = true; // A4-M4: a token actually arrived
          rt.tokenBuf += st.detail;
          if (!rt.drain) {
            rt.drain = new TextDrain({
              reduced: () => reducedMotionRef.current,
              onReveal: (text) => {
                // A stale turn (bot switched mid-flight) must not
                // paint into the new conversation — retire the drain.
                if (gen !== turnGenRef.current) {
                  rt.drain?.dispose();
                  return;
                }
                setMessages((prev) =>
                  prev.map((m) =>
                    m.id === sid && m.role === "assistant" ? { ...m, text } : m
                  )
                );
              },
            });
          }
          rt.drain.push(rt.tokenBuf);
          return;
        }
        rt.phase = st.phase;
        const key = `${st.phase}\u0000${st.detail ?? ""}\u0000${st.kind ?? ""}\u0000${st.object ?? ""}`;
        if (!rt.seenPhases.has(key)) {
          rt.seenPhases.add(key);
          const step: ThoughtStep = {
            phase: st.phase,
            atMs: Date.now() - turnStart,
            detail: st.detail,
            // Structured narration fields, copied ONLY from the SSE
            // payload's own kind/object — never derived from detail.
            kind: st.kind,
            object: st.object,
          };
          steps.push(step);
        }
        syncLiveTurn(rt);
      };
      // Seed with the initial thinking phase so the timeline is never empty.
      onStatus({ phase: "thinking" });

      try {
        const modePrefix: Record<typeof chatMode, string> = {
          auto: "",
          think: "[Mode: Think deeply step-by-step before answering]\n",
          deepsearch: "[Mode: DeepSearch — use deep_research and web_harvest with citations]\n",
          harvest: "[Mode: Web Harvest — use web_harvest (scrape/extract/search/map/crawl) for structured web data]\n",
          x_live: "[Mode: X Live — use x_search / x_timeline / x_trends for real-time X posts]\n",
          desktop: "[Mode: OS Desktop Control — use desktop_screenshot / desktop_ui_tree / desktop_click / desktop_type]\n",
        };
        const wirePrompt =
          promptText === undefined && chatMode !== "auto" && prompt
            ? `${modePrefix[chatMode]}${prompt}`
            : prompt;
        const req: ChatRequest = { prompt: wirePrompt };
        if (focusAtSend) req.app_hint = focusAtSend.id;
        if (sentImages.length > 0 || sentVideos.length > 0) {
          req.images = [
            ...sentImages.map((a) => ({
              mime: a.mime,
              data_base64: a.dataUrl.split(",")[1] ?? "",
            })),
            ...sentVideos.map((a) => ({
              mime: a.mime,
              data_base64: a.dataUrl.split(",")[1] ?? "",
              name: a.name,
            })),
          ];
        }
        // Send the active session variant (for /new and /resume) so the
        // backend persists history to the right session. Session id and
        // bot_id go out as a PAIR from the same source: the server
        // rejects a `botmsg_<bot>` session sent without (or with a
        // different) bot_id, and a stale selection — the bot was
        // deleted or the roster is empty, so `activeBot` is null while
        // `sessionIdForBot` still names it — must degrade to a plain
        // bot-less turn instead of bricking the DM on that rejection
        // (the v0.4.0 incident: every send 400'd, rendered as a fake
        // "backend is not running" outage).
        if (activeBot) {
          if (sessionIdForBot) req.session_id = sessionIdForBot;
          req.bot_id = activeBot.id;
        }
        const res = await postChat(req, onStatus);

        // A4-H5: the user switched bots while this turn was in
        // flight. Its reply belongs to the old conversation — it is
        // persisted server-side and reappears on switch-back — so
        // every UI mutation is dropped here (the finally block is
        // generation-guarded the same way).
        if (gen !== turnGenRef.current) return;

        // Attach the streamed reasoning as one readable step.
        if (rt.thoughtBuf.trim()) {
          steps.push({
            phase: "thought",
            atMs: Date.now() - turnStart,
            detail: rt.thoughtBuf.trim(),
          });
        }
        if (rt.thoughtRaf !== null) {
          window.cancelAnimationFrame(rt.thoughtRaf);
          rt.thoughtRaf = null;
        }
        // If tokens were streamed live, the message already exists —
        // just attach the thoughts metadata instead of duplicating.
        // A4-M4: keyed on tokens actually arriving (streamedAny), so
        // whole replies (non-streaming provider paths) take the
        // block-reveal branch below instead of popping in whole.
        const wasStreaming = rt.streamedAny;
        // The settle mapping below overwrites the bubble text in
        // every branch (server reply / full buffer), so the drain's
        // pacing job is done — retire it.
        rt.drain?.dispose();
        rt.drain = null;
        // P2.3: a stopped turn is a first-class state. Whatever text
        // exists is kept and stamped incomplete — never rendered as a
        // finished reply, never silently deleted. (The backend marks
        // a user-stopped turn with errors.cancelled and drops its own
        // copy of the partial; the streamed tokens here are the only
        // surviving record.)
        const wasCancelled = "cancelled" in (res.errors ?? {});
        // P2.10: a regenerate consumes the pending version chain —
        // the one staged for THIS turn when it was sent.
        const pendingVersions = rt.pendingVersions;
        rt.pendingVersions = null;
        // Parallel-chat pairing: the settled reply carries its turn
        // identity (reply_to === the turn_id of its question), so it
        // stays paired with its own user row even when a sibling
        // turn settled first.
        const settledTurnId = res.turn_id ?? rt.turnId ?? undefined;
        const withVersions = (m: ChatMessage): ChatMessage => {
          const stamped: ChatMessage = {
            ...m,
            ...(settledTurnId
              ? { turnId: settledTurnId, replyTo: res.reply_to ?? settledTurnId }
              : {}),
          };
          return pendingVersions
            ? {
                ...stamped,
                versions: [...pendingVersions, stamped.text],
                versionIdx: pendingVersions.length,
              }
            : stamped;
        };
        if (wasStreaming) {
          const sid = rt.streamId;
          setMessages((prev) =>
            prev.map((m) =>
              m.id === sid
                ? withVersions({
                    ...m,
                    text: res.reply,
                    thoughts: steps,
                    turnMs: Date.now() - turnStart,
                    plan: planToAttach(planStateRef.current),
                    ...(wasCancelled
                      ? { incomplete: "stopped" as const }
                      : {}),
                  })
                : m,
            ),
          );
          // No block-reveal replay: the reply already streamed in live.
        } else if (wasCancelled) {
          // Stopped before any token streamed: keep the partial reply
          // as a stamped message — no reveal animation for a backlog.
          // It REPLACES the pre-created streaming bubble in place
          // (parallel-chat: the bubble sits under this turn's own
          // question, so the reply stays paired with it — appending
          // at the tail would mis-pair it once siblings interleave).
          const reply: ChatMessage = {
            id: streamId,
            role: "assistant",
            text: res.reply,
            ts: Date.now(),
            thoughts: steps,
            turnMs: Date.now() - turnStart,
            plan: planToAttach(planStateRef.current),
            incomplete: "stopped",
          };
          setMessages((prev) =>
            prev.map((m) => (m.id === streamId ? withVersions(reply) : m)),
          );
        } else {
          // Whole reply, nothing streamed: replace the empty
          // pre-created bubble in place (same pairing reason as
          // above) and reveal the answer block by block (A4-M4).
          const reply: ChatMessage = {
            id: streamId,
            role: "assistant",
            text: res.reply,
            ts: Date.now(),
            thoughts: steps,
            turnMs: Date.now() - turnStart,
            plan: planToAttach(planStateRef.current),
          };
          setMessages((prev) =>
            prev.map((m) => (m.id === streamId ? withVersions(reply) : m)),
          );
          setTypingId(reply.id); // start the block-reveal animation
        }
        setLastStrategy(
          (["auto", "react", "dag", "mass"] as const).includes(res.strategy as Strategy)
            ? (res.strategy as Strategy)
            : null,
        );
        setNoProvider(false); // a reply proves a provider is configured
        // Notify (sound + browser notification) when the bot finishes.
        if (!wasCancelled) {
          notifyTaskComplete(activeBot ? activeBot.name : "Dias", t("chat.replyDoneNotify"));
        }
      } catch (err) {
        // A4-H5: a stale turn's failure must not stamp the new
        // conversation (its bubble is already gone from the list).
        const stale = gen !== turnGenRef.current;
        // Failure mid-stream: if tokens already arrived, settle the
        // streaming bubble with the FULL buffered text (revealed +
        // unrevealed — no lost text) instead of deleting it; only an
        // empty buffer deletes the pre-created bubble, as before.
        const sid = rt.streamId;
        if (!stale) {
          rt.drain?.dispose();
          rt.drain = null;
          const buffered = rt.tokenBuf;
          if (buffered.trim()) {
            // P2.3: the partial is kept AND stamped as interrupted —
            // it must not read as a completed reply.
            setMessages((prev) =>
              prev.map((m) =>
                m.id === sid
                  ? { ...m, text: buffered, incomplete: "error" as const }
                  : m,
              ),
            );
          } else {
            setMessages((prev) => prev.filter((m) => m.id !== sid));
          }
        }
        if (!stale) {
          if (isAgentBusyError(err)) {
            // The server refused this send (429): with TurnPool that
            // only happens when the conversation's queue is full —
            // the bot is working, not dead. The optimistic user
            // bubble was never persisted (intake refuses before the
            // user message is stored), so it comes back out; the UI
            // enters remote-busy mode and the revalidator polls the
            // running turns to completion, rendering replies in place.
            setMessages((prev) => prev.filter((m) => m.id !== userMsg.id));
            setMessages((prev) => prev.filter((m) => m.id !== rt.streamId));
            // Bug A2: hand the busy state to the revalidator, which
            // OWNS the flag — setting the view flag directly here left
            // it stuck when the revalidator itself never transitioned
            // (429 landing just as the running turn ended).
            if (revalidatorRef.current) {
              void revalidatorRef.current.noteExternalBusy();
            } else {
              setRemoteBusyBoth(true);
            }
          } else if (isProviderNotConfiguredError(err)) {
            // The backend is up but no AI provider key is configured (HTTP 503
            // "agent brain not configured"). Show the gentle inline prompt
            // instead of the scary backend-unreachable error card.
            setNoProvider(true);
          } else if (isApiHttpError(err)) {
            // The backend ANSWERED with an HTTP error — not an outage,
            // and its raw message is an internal string, not user copy.
            // Map the known codes to localized human sentences (the
            // message match covers servers too old to send the code);
            // anything else gets the generic sentence. The raw message
            // goes to the console for debugging, never to the card.
            console.error(
              "[dias] chat request failed:",
              err.status,
              err.serverMessage,
            );
            if (
              err.code === "session_bot_mismatch" ||
              err.serverMessage === "session_id must belong to this bot"
            ) {
              setError(t("chat.errorSessionMismatch"));
            } else {
              setError(t("chat.errorRequestFailed"));
            }
          } else if (isBackendUnreachableError(err)) {
            // Genuine transport failure: the composed outage copy
            // (base message + detail) IS the user-facing text.
            setError(err.message);
          } else if (err instanceof Error) {
            // A failed TURN (the provider died mid-answer): postChat
            // surfaces the server's flattened error string — classify
            // it into a human message with the next step; the raw
            // nested dump never renders.
            console.error("[dias] chat turn failed:", err.message);
            setError(humanizeTurnError(err.message, t));
          } else {
            setError("Request failed");
          }
        }
      } finally {
        // The turn retires ITSELF from the registry — even when it
        // went stale mid-flight (A4-H5): its live face was already
        // filtered out of the new conversation at switch time, and
        // sibling turns of either conversation are untouched (the
        // pre-TurnPool cleanup cleared shared flags, which a stale
        // turn could use to kill a fresh turn's state).
        rt.drain?.dispose();
        rt.drain = null;
        if (rt.thoughtRaf !== null) {
          window.cancelAnimationFrame(rt.thoughtRaf);
          rt.thoughtRaf = null;
        }
        endLiveTurn(rt);
        if (gen === turnGenRef.current) {
          // A same-session history load deferred itself while turns
          // were in flight (it would have wiped their messages); run
          // it once the LAST turn of the session has settled.
          if (
            deferredHistoryRef.current === sessionIdForBot &&
            !sessionHasLiveTurn(sessionIdForBot)
          ) {
            deferredHistoryRef.current = null;
            setHistoryNonce((n) => n + 1);
          }
        }
      }
    },
    [input, attachments, sessionId, sessionIdForBot, activeBot, activeBotId, autoresize, clearDraft, t, dispatchPlan, forcePinOnSend, appFocus, syncLiveTurn, endLiveTurn, sessionHasLiveTurn]
  );

  // Mirrors of the latest send / translator for the voice-memo
  // listener (registered once, like the transcript one).
  const sendRef = useRef(send);
  sendRef.current = send;
  const tRef = useRef(t);
  tRef.current = t;

  // The composer mic toggle dispatches a recorded clip here: it
  // goes through the SAME attachment pipeline as picked images
  // (FileReader → data-URL attachment → send), its text is the
  // transcript — or, when there is none, the honest localized
  // no-transcript note. The toggle asks for the draft (`toDraft`):
  // the clip stages as a composer attachment with the text in the
  // draft, so the take is reviewed and leaves through the normal
  // Send button. A dispatch without `toDraft` (the pre-merge memo
  // contract) sends immediately when the pipeline can take it.
  // When the pipeline cannot take it (not audio / over the size
  // cap) or the attachment cap is reached, the clip still stages
  // with a hint so the user can send it manually — the memo is
  // never dropped. (Parallel-chat: a turn already running no
  // longer forces staging — a sent memo opens its own turn.)
  useEffect(() => {
    const onVoiceMemo = (e: Event) => {
      const detail = (
        e as CustomEvent<{
          file?: File;
          transcript?: string | null;
          transcriptError?: string | null;
          toDraft?: boolean;
        }>
      ).detail;
      const file = detail?.file;
      if (!file) return;
      const tr = tRef.current;
      const transcript = detail.transcript?.trim()
        ? detail.transcript.trim()
        : null;
      const reason =
        detail.transcriptError?.trim() ||
        tr("composer.voiceMemoSttUnavailable");
      const memoText =
        transcript ??
        tr("composer.voiceMemoNoTranscript", { reason });
      const reader = new FileReader();
      reader.onload = () => {
        const att = {
          id: uid(),
          name: file.name,
          mime: file.type || "audio/webm",
          dataUrl: String(reader.result),
        };
        const acceptable =
          isAudioAttachment(att) && file.size <= MAX_VOICE_MEMO_BYTES;
        if (acceptable && (!detail.toDraft || attachmentsLenRef.current >= 4)) {
          void sendRef.current(memoText, [att]);
          return;
        }
        setAttachments((prev) =>
          prev.length >= 4 ? prev : [...prev, att],
        );
        const cur = inputRefText.current;
        const sep = cur && !/\s$/.test(cur) ? " " : "";
        setInput(cur + sep + memoText);
        setError(tr("composer.voiceMemoStaged"));
        if (detail.toDraft) {
          // The take landed in the draft for review: put the
          // caret there, as the dictation flow did.
          const el = inputRef.current;
          if (el) {
            el.focus();
            requestAnimationFrame(() => autoresize(el));
          }
        }
      };
      reader.readAsDataURL(file);
    };
    window.addEventListener("dias:voice-memo", onVoiceMemo);
    return () => window.removeEventListener("dias:voice-memo", onVoiceMemo);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Initiative-lite: at most one proactive suggestion card for this
  // conversation (server-gated: opt-in switches, one per day-part,
  // dismiss memory). Accepting sends the suggestion's prompt
  // through THIS send path — a completely normal turn.
  const initiative = useInitiativeSuggestion(activeBotId, sessionIdForBot, (prompt) => {
    void send(prompt);
  });

  const retryLast = useCallback(() => {
    const lastUser = [...messages].reverse().find((m) => m.role === "user");
    if (lastUser) void send(lastUser.text);
  }, [messages, send]);

  /**
   * Regenerate the latest assistant reply (P2.10): the old text is
   * NOT thrown away — it becomes the first entry of the new reply's
   * version chain, so the pager can bring it back for comparison.
   * (Session-local: the backend persists every reply and has no
   * version model; a reload shows only the latest.)
   */
  const regenerate = useCallback(() => {
    // Bug A8: while a REMOTE turn owns this session, regenerating
    // would truncate the transcript and arm a version chain for a
    // send that then no-ops on the busy guard — the chain leaked
    // into the next unrelated turn (phantom version pager).
    if (sending || remoteBusyRef.current) return;
    const lastUserIdx = messages.map((m) => m.role).lastIndexOf("user");
    if (lastUserIdx < 0) return;
    const prompt = messages[lastUserIdx].text;
    const old = [...messages]
      .reverse()
      .find((m) => m.role === "assistant" && m.text.trim());
    pendingVersionsRef.current = old
      ? old.versions
        ? [...old.versions]
        : [old.text]
      : null;
    setMessages((prev) => {
      const idx = prev.map((m) => m.role).lastIndexOf("user");
      return idx < 0 ? prev : prev.slice(0, idx + 1);
    });
    void send(prompt);
  }, [messages, sending, send]);

  /** Pager for a versioned reply (P2.10): swap the displayed text. */
  const setMessageVersion = useCallback(
    (msg: ChatMessage, dir: -1 | 1) => {
      if (!msg.versions || msg.versions.length < 2) return;
      const cur = msg.versionIdx ?? msg.versions.length - 1;
      const next = Math.min(
        msg.versions.length - 1,
        Math.max(0, cur + dir),
      );
      if (next === cur) return;
      setMessages((prev) =>
        prev.map((m) =>
          m.id === msg.id
            ? { ...m, versionIdx: next, text: msg.versions![next] }
            : m,
        ),
      );
    },
    [],
  );

  /** Edit & resubmit (P2.10): load a user message back into the
   * composer. Sending forks a NEW turn — the old turn (and its reply)
   * stays in the transcript, nothing is silently overwritten. */
  const editUserMessage = useCallback(
    (text: string) => {
      setInput(text);
      const el = inputRef.current;
      if (el) {
        el.focus();
        requestAnimationFrame(() => autoresize(el));
      }
    },
    [setInput, autoresize],
  );

  /** "Sửa prompt" for a stamped partial reply (P2.3): the prompt that
   * produced it goes back into the composer for editing. */
  const editPromptFor = useCallback(
    (assistantMsg: ChatMessage) => {
      const idx = messages.findIndex((m) => m.id === assistantMsg.id);
      for (let i = idx - 1; i >= 0; i--) {
        if (messages[i].role === "user") {
          editUserMessage(messages[i].text);
          return;
        }
      }
    },
    [messages, editUserMessage],
  );

  const copyText = useCallback(async (id: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      // Fallback for non-secure contexts (same approach as MessageParts).
      const ta = document.createElement("textarea");
      ta.value = text;
      document.body.appendChild(ta);
      ta.select();
      document.execCommand("copy");
      document.body.removeChild(ta);
    }
    setCopiedId(id);
    if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
    copyTimer.current = window.setTimeout(() => setCopiedId(null), COPY_FEEDBACK_MS);
  }, []);

  // Sync the @-app picker with the text before the caret. Mirrors
  // the group composer's mention sync, including the completed-token
  // guard: once an app is picked, the restored caret sits behind
  // "@Label " and must not reopen the picker.
  const syncAppMention = (value: string, caret: number) => {
    const found = getMentionQuery(value, caret);
    if (found && appChoices.length > 0) {
      const trimmed = found.query.trim().toLowerCase();
      if (
        /\s$/.test(found.query) &&
        appFocus &&
        appFocus.label.toLowerCase() === trimmed
      ) {
        setAppMention(null);
        return;
      }
      setAppMention((prev) => ({
        query: found.query,
        start: found.start,
        index: prev && prev.query === found.query ? prev.index : 0,
      }));
    } else {
      setAppMention(null);
    }
  };

  /** Insert the chosen app's @label and set it as the turn's focus. */
  const pickApp = (choice: AppChoice) => {
    setAppMention((prev) => {
      if (!prev) return prev;
      const el = inputRef.current;
      const caret = el?.selectionStart ?? input.length;
      const before = input.slice(0, prev.start);
      const after = input.slice(caret);
      const next = `${before}@${choice.label} ${after}`;
      setInput(next);
      requestAnimationFrame(() => {
        if (inputRef.current) {
          const pos = before.length + choice.label.length + 2;
          inputRef.current.setSelectionRange(pos, pos);
          inputRef.current.focus();
          autoresize(inputRef.current);
        }
      });
      return null;
    });
    setAppFocus(choice);
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    // The @-app picker takes over Enter/Tab/Escape/Arrows while open.
    if (appMention) {
      const len = appFiltered.length;
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        if (len > 0) {
          const cur = clampMentionIndex(appMention.index, len);
          const next =
            e.key === "ArrowDown" ? (cur + 1) % len : (cur - 1 + len) % len;
          setAppMention({ ...appMention, index: next });
        }
        return;
      }
      if (e.key === "Enter" || e.key === "Tab") {
        e.preventDefault();
        if (activeAppChoice) {
          pickApp(activeAppChoice);
        } else {
          // Open but nothing matches: dismiss — never send the
          // unfinished "@…" text.
          setAppMention(null);
        }
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        setAppMention(null);
        return;
      }
    }
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      void send();
    }
  };

  const handleInput = (e: React.ChangeEvent<HTMLTextAreaElement>) => {
    setInput(e.target.value);
    autoresize(e.target);
    syncAppMention(e.target.value, e.target.selectionStart ?? e.target.value.length);
  };

  const handleSelect = (e: React.SyntheticEvent<HTMLTextAreaElement>) => {
    const el = e.currentTarget;
    syncAppMention(el.value, el.selectionStart ?? el.value.length);
  };

  // `lastStrategy` is still tracked (set in `send`) but the team-chat
  // header is minimal — no strategy badge rendered. Read here to keep the
  // state intentionally alive for future use / debugging.
  void lastStrategy;

  // Parallel-chat: the composer is never gated by in-flight turns —
  // a sendable draft is all the send button needs.
  const canSend = input.trim().length > 0 || attachments.length > 0;
  // Live turn faces by streaming-bubble message id, for the row render.
  const liveByStreamId = useMemo(
    () => new Map(liveTurns.map((v) => [v.streamId, v])),
    [liveTurns],
  );

  // Id of the newest assistant message — the only one that gets Regenerate.
  const lastAssistantId = useMemo(() => {
    for (let i = messages.length - 1; i >= 0; i--) {
      if (messages[i].role === "assistant") return messages[i].id;
    }
    return null;
  }, [messages]);

  // P2.13: a brand-new bot (no history yet) gets ONE specialty-shaped
  // example sentence as its composer placeholder, drawn from its
  // template — never "Ask anything", never a greeting. Established
  // chats keep the rotating generic ideas.
  const specialtyKey =
    activeBot && messages.length === 0
      ? specialtyPlaceholderKey(activeBot, templates)
      : null;
  const specialtyText =
    specialtyKey && t(specialtyKey) !== specialtyKey
      ? t(specialtyKey)
      : null;

  // Wave 1 status whisper, per in-flight turn (parallel-chat: each
  // turn derives its own from its own activity — plan step → current
  // tool → generic, see statusWhisper.ts). A stall (>15s without any
  // backend activity on THAT turn) is itself the honest specific
  // status and wins.
  const whisperForTurn = (view: LiveTurnView): Whisper => {
    const stalledMs = Math.max(0, turnNow - view.lastActivityAt);
    return stalledMs > 15000
      ? {
          text: t("chat.stallWaiting", {
            elapsed: formatElapsedClock(stalledMs),
          }),
          specific: true,
        }
      : deriveWhisper(
          { plan: sessionPlan, steps: view.steps, phase: view.phase },
          t,
        );
  };

  return (
    <section
      ref={viewRootRef}
      className="chat-view relative"
      aria-label={t("chat.chatLabel")}
      style={activeBot ? activeIdentityStyle : undefined}
    >
      {/* Team-chat header: avatar + bot name + Online status.
          No bot-picker dropdown (sidebar owns selection via onBotApi),
          no panel toggle button. */}
      {/* P3.3: Tauri drag region (deep — the 32px avatar + name stay
          drag-enabled; interactive children opt out with "false").
          Double-click toggles maximize natively — no manual handler. */}
      <header className="tc-header" data-tauri-drag-region="deep">
        {/* Wave S1 (G3): the bot identity IS the BotPanel toggle —
            clicking the avatar/name opens or closes the panel
            (App owns the per-bot persisted state). */}
        <button
          type="button"
          data-tauri-drag-region="false"
          className={`tc-header-identity${sending || remoteBusy ? " is-live" : ""}`}
          onClick={onTogglePanel}
          title={t("bot.panelAria")}
        >
          {activeBot ? (
            <BotAvatar
              botId={activeBot.id} avatarVariant={activeBot.avatar_variant} color={activeBot.avatar_color ?? undefined}
              name={activeBot.name}
              emoji={activeBot.avatar_emoji}
              size={32}
              status={sending ? avatarMood : remoteBusy ? "thinking" : input.trim() ? "listening" : "online"}
              followGaze
            />
          ) : (
            <DiasiAvatar size={32} alt={t("chat.diasiAvatarAlt")} />
          )}
          <span className="tc-header-meta">
            <span className="tc-header-name">{activeBot ? activeBot.name : "Diasi"}</span>
            {botError && (
              <span className="tc-header-note" role="alert" title={botError}>
                · {t("chat.botsUnavailable")}
              </span>
            )}
          </span>
        </button>
        <div className="ml-auto flex shrink-0 items-center gap-1">
          {/* UI Slim S3 (G14): the header model pill — top-right, the
              one model switcher in the header (see ComposerMenu). */}
          <HeaderModelPill
            bot={activeBot}
            onManageAccounts={() => onOpenSettings?.("providers")}
          />
          {activeBot && (
            <button
              type="button"
              data-tauri-drag-region="false"
              onClick={() => {
                if (browserBotId === activeBot.id) {
                  setBrowserBotId(null);
                } else {
                  setBrowserMode("side");
                  setBrowserBotId(activeBot.id);
                }
              }}
              aria-pressed={browserBotId === activeBot.id}
              aria-label={t("browserView.title")}
              title={t("browserView.title")}
              className={`rounded-lg p-1.5 transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)] ${
                browserBotId === activeBot.id
                  ? "bg-[var(--surface-2)] text-[var(--text)]"
                  : "text-[var(--muted)]"
              }`}
            >
              <span className="relative inline-flex">
                <Monitor className="h-4 w-4" aria-hidden="true" />
                {botBrowsing && browserBotId !== activeBot.id && (
                  <span className="absolute -right-1 -top-1 h-2 w-2 rounded-full bg-emerald-400" aria-hidden="true" />
                )}
              </span>
            </button>
          )}
          <button
            type="button"
            data-tauri-drag-region="false"
            onClick={() => {
              setStudioOpen((v) => {
                if (!v) {
                  setDesktopOpen(false);
                  setBrowserBotId(null);
                }
                return !v;
              });
            }}
            aria-pressed={studioOpen}
            aria-label={t("studio.title")}
            title={t("studio.title")}
            className={`rounded-lg p-1.5 transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)] ${
              studioOpen ? "bg-[var(--surface-2)] text-[var(--text)]" : "text-[var(--muted)]"
            }`}
          >
            <Code2 className="h-4 w-4" aria-hidden="true" />
          </button>
          <button
            type="button"
            data-tauri-drag-region="false"
            onClick={() => {
              setDesktopOpen((v) => {
                if (!v) {
                  setStudioOpen(false);
                  setBrowserBotId(null);
                }
                return !v;
              });
            }}
            aria-pressed={desktopOpen}
            aria-label={t("desktopControl.title")}
            title={t("desktopControl.title")}
            className={`rounded-lg p-1.5 transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)] ${
              desktopOpen ? "bg-[var(--surface-2)] text-[var(--text)]" : "text-[var(--muted)]"
            }`}
          >
            <Laptop className="h-4 w-4" aria-hidden="true" />
          </button>
          <button
            type="button"
            data-tauri-drag-region="false"
            onClick={() => setVoiceModeOpen(true)}
            aria-label={t("voiceMode.title")}
            title={t("voiceMode.title")}
            className="rounded-lg p-1.5 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
          >
            <AudioLines className="h-4 w-4" aria-hidden="true" />
          </button>
          <BackendStatus compact />
        </div>
      </header>

      <div className="flex min-h-0 flex-1">
      <div className={`flex min-w-0 flex-1 flex-col${messages.length === 0 && !sending && !loadingHistory ? " gc-hero-stage" : ""}`}>
      {messages.length === 0 && !sending && !loadingHistory ? (
        <div className="gc-hero-header relative">
          {activeBot && <div className="bot-glow" aria-hidden="true" />}
          {activeBot ? (
            <BotAvatar
              botId={activeBot.id}
              avatarVariant={activeBot.avatar_variant}
              color={activeBot.avatar_color ?? undefined}
              name={activeBot.name}
              emoji={activeBot.avatar_emoji}
              size={48}
              status={input.trim() ? "listening" : "online"}
              followGaze
            />
          ) : (
            <DiasiAvatar size={48} alt={t("chat.diasiAvatarAlt")} />
          )}
          <h1 className="gc-hero-title">{t("onboarding.question")}</h1>
          {activeBot?.description && (
            <p className="gc-hero-sub">{activeBot.description}</p>
          )}
        </div>
      ) : (
      <div className="chat-scroll-anchor">
      <div className="gc-scroll" ref={listRef} onScroll={handleScroll} role="log" aria-live="polite" aria-label={t("chat.messagesLabel")}>
      <div key={sessionId} className="gc-column" ref={setColumnRefs} style={restoringScroll ? { visibility: "hidden" } : undefined}>
        {/* History loading: bubble-shaped skeletons. */}
        { loadingHistory && messages.length === 0 && (
          <div role="status" aria-busy="true" aria-label={t("chat.loadingHistory")}>
            {HISTORY_SKELETON_WIDTHS.map((w, i) => (
              <div key={i} className={`gc-skel-row ${i % 2 ? "gc-skel-row-user" : "gc-skel-row-bot"}`} aria-hidden="true" style={{ marginBottom: 20 }}>
                <Skeleton width={w} height={i % 3 === 2 ? 72 : 48} style={{ borderRadius: 22 }} />
              </div>
            ))}
          </div>
        )}


        {messages.map((msg, msgIdx) => {
          const isTyping = msg.id === typingId;
          const liveView = liveByStreamId.get(msg.id);
          const isLive = liveView !== undefined;
          const copied = copiedId === msg.id;
          const isUser = msg.role === "user";
          const ts = formatSmartTime(msg.ts);
          const fullTs = formatFullTime(msg.ts);
          // W1 (Maus census): centered day stamp when the local
          // calendar day changes between consecutive messages.
          const showDaySep =
            Number.isFinite(msg.ts) &&
            msg.ts > 0 &&
            (msgIdx === 0 || !sameLocalDay(messages[msgIdx - 1].ts, msg.ts));
          const typingSegs = isTyping
            ? allSegments(msg.text).slice(0, revealedSegCount)
            : null;
          if (typingSegs && typingAnimRef.current.count !== typingSegs.length) {
            typingAnimRef.current = {
              count: typingSegs.length,
              idx: animatedSegmentIndex(
                typingAnimRef.current.count,
                typingSegs.length,
              ),
            };
          }
          // Live progressive reveal (desktop-polish): completed
          // segments of the in-flight reply, nothing partial. The
          // first-paint guard is per-turn (this turn's own start,
          // not the shared turnStartRef — a sibling turn must not
          // trip or reset this bubble's guard) and uses the 500ms
          // turn clock, so it trips on schedule even while the
          // model pauses mid-block.
          const liveSegs = isLive
            ? (turnNow - liveView.startedAt >= LIVE_GUARD_MS
                ? guardedSegments(msg.text)
                : splitRevealedSegments(msg.text)
              ).revealed
            : null;
          if (liveSegs && liveAnimRef.current.count !== liveSegs.length) {
            liveAnimRef.current = {
              count: liveSegs.length,
              idx: animatedSegmentIndex(
                liveAnimRef.current.count,
                liveSegs.length,
              ),
            };
          }
          return (
            <Fragment key={msg.id}>
            {showDaySep && <DaySeparator ts={msg.ts} />}
            <div data-mid={msg.id} className={`gc-row ${isUser ? "gc-row-user" : "gc-row-bot"}`}>
              {/* Bot avatar on the left (iMessage/Grok style). */}
              {!isUser && (
                <div
                  className={`gc-avatar${
                    isLive || isTyping
                      ? avatarMood === "speaking"
                        ? " gc-avatar-speaking"
                        : avatarMood === "working" || avatarMood === "thinking"
                          ? " gc-avatar-working"
                          : ""
                      : ""
                  }`}
                  aria-hidden="true"
                >
                  {activeBot ? (
                    <BotAvatar
                      botId={activeBot.id} avatarVariant={activeBot.avatar_variant} color={activeBot.avatar_color ?? undefined}
                      name={activeBot.name}
                      emoji={activeBot.avatar_emoji}
                      size={34}
                      status={
                        isLive || isTyping
                          ? avatarMood === "speaking"
                            ? "streaming"
                            : avatarMood
                          : "online"
                      }
                    />
                  ) : isTyping || isLive ? (
                    <DiasiAvatar size={34} status="thinking" alt={t("chat.diasiTypingAlt")} />
                  ) : (
                    <DiasiAvatar size={34} alt={t("chat.diasiAvatarAlt")} />
                  )}
                </div>
              )}
              <div className="gc-main">
                {/* Grok-style Thoughts: collapsible reasoning timeline. */}
                {!isUser && msg.thoughts && msg.thoughts.length > 0 && !isTyping && (
                  <Thoughts steps={msg.thoughts} turnMs={msg.turnMs} />
                )}
                {!isUser && msg.plan && msg.plan.length > 0 && !isTyping && (
                  <PlanCard steps={msg.plan} compact collapsibleSummary turnMs={msg.turnMs} />
                )}
                {/* Live turn face: ONE status whisper — the
                    Thoughts header carries it, with the
                    narration/reasoning prose as a collapsed drill-in
                    under it. The bubble below progressively reveals
                    the answer's completed segments as they land. */}
                {isLive && liveView && (liveView.steps.length > 0 || liveView.thought) && (
                  <Thoughts
                    live
                    steps={liveView.steps}
                    thoughtText={liveView.thought}
                    liveWhisper={whisperForTurn(liveView)}
                  />
                )}
                {/* Parallel-chat: every in-flight turn carries its
                    OWN Stop — cancelling by turn_id stops exactly
                    this turn; its siblings keep running. (Disabled
                    only until the first SSE status teaches us the
                    turn_id.) */}
                {isLive && liveView && (
                  <div className="gc-turn-stop-row">
                    <button
                      type="button"
                      className="gc-turn-stop"
                      disabled={!liveView.turnId}
                      onClick={() => {
                        if (liveView.turnId) {
                          // Freeze this turn's text reveal NOW, in
                          // the same click — the server cancel
                          // settles the turn a moment later and
                          // stamps the partial as stopped.
                          for (const rt of turnsRef.current.values()) {
                            if (rt.turnId === liveView.turnId) {
                              rt.drain?.stop();
                            }
                          }
                          void cancelTurn({ turn_id: liveView.turnId });
                        }
                      }}
                      aria-label={t("chat.stop")}
                      title={t("chat.stop")}
                    >
                      <Square size={11} aria-hidden="true" /> {t("chat.stop")}
                    </button>
                  </div>
                )}
                {msg.images && msg.images.length > 0 && (
                  <div className="gc-msg-images">
                    {msg.images.map((src, i) => (
                      <img key={i} src={src} alt="" className="gc-msg-image" />
                    ))}
                  </div>
                )}
                {!(msg.incomplete && !msg.text.trim()) && (
                <div className={`gc-bubble ${isUser ? "gc-bubble-user" : "gc-bubble-bot"}`}>
                  {isTyping ? (
                    <div className="gc-streaming">
                      {(typingSegs ?? []).map((seg, i) => (
                          <div key={i} className={`gc-seg${i === typingAnimRef.current.idx ? "" : " gc-seg-still"}`}>
                            <MessageBubble message={{ ...msg, text: closePartialMarkdown(seg) }} streaming />
                          </div>
                        ))}
                    </div>
                  ) : isLive ? (
                    // Progressive reveal (desktop-polish): completed
                    // segments land as they finish; the incomplete
                    // tail stays hidden until the turn settles and the
                    // settled bubble replaces this one wholesale.
                    <div className="gc-streaming">
                      {(liveSegs ?? []).map((seg, i) => (
                          <div key={i} className={`gc-seg${i === liveAnimRef.current.idx ? "" : " gc-seg-still"}`}>
                            <MessageBubble message={{ ...msg, text: closePartialMarkdown(seg) }} streaming />
                          </div>
                        ))}
                    </div>
                  ) : (
                    <MessageBubble message={msg} />
                  )}
                </div>
                )}
                {/* P2.3: a partial reply is stamped as such, with the
                    three recovery actions on the latest one. */}
                {msg.incomplete && (
                  <div className="gc-incomplete" role="note">
                    <span>
                      {t(
                        msg.incomplete === "stopped"
                          ? "chat.stoppedIncomplete"
                          : "chat.errorIncomplete",
                      )}
                    </span>
                    {msg.id === lastAssistantId && (
                      <span className="gc-incomplete-actions">
                        <button
                          type="button"
                          onClick={() => void send(t("chat.continuePrompt"))}
                        >
                          {t("chat.continueReply")}
                        </button>
                        <button
                          type="button"
                          onClick={regenerate}
                          disabled={busy}
                        >
                          {t("chat.regenerate")}
                        </button>
                        <button
                          type="button"
                          onClick={() => editPromptFor(msg)}
                        >
                          {t("chat.editPromptAction")}
                        </button>
                      </span>
                    )}
                  </div>
                )}
                <div className="gc-meta">
                  {ts && (
                    <span className="gc-time" title={fullTs}>
                      {ts}
                    </span>
                  )}
                  <div className="gc-actions" role="toolbar" aria-label={t("chat.messageActions")}>
                    <button
                      type="button"
                      className={`gc-action-btn${copied ? " is-copied" : ""}`}
                      onClick={() => void copyText(msg.id, msg.text)}
                      aria-label={copied ? t("chat.copiedMessage") : t("chat.copyMessage")}
                      title={copied ? t("chat.copied") : t("chat.copy")}
                    >
                      {copied ? <Check size={13} /> : <Copy size={13} />}
                    </button>
                    {/* Feedback (like/dislike): only assistant replies
                        with a persisted server id (history rows, h-<n>) —
                        live/local replies have no server identity yet. */}
                    {!isUser && !isTyping && msg.text.trim() && isPersistedDmMessageId(msg.id) && (
                      <MessageFeedbackButtons
                        messageId={msg.id}
                        buttonClassName="gc-action-btn"
                        errorClassName="gc-feedback-error"
                      />
                    )}
                    {isUser && msg.text.trim() && (
                      <button
                        type="button"
                        className="gc-action-btn"
                        onClick={() => editUserMessage(msg.text)}
                        aria-label={t("chat.editMessage")}
                        title={t("chat.editMessage")}
                      >
                        <Pencil size={13} />
                      </button>
                    )}
                    {!isUser && !isTyping && msg.text.trim() && (
                      <MessageSpeakButton text={msg.text} />
                    )}
                    {msg.role === "assistant" && msg.id === lastAssistantId && !isTyping && (
                      <button
                        type="button"
                        className="gc-action-btn"
                        onClick={regenerate}
                        disabled={busy}
                        aria-label={t("chat.regenerateReply")}
                        title={t("chat.regenerate")}
                      >
                        <RotateCcw size={13} />
                      </button>
                    )}
                    {msg.versions && msg.versions.length > 1 && !isTyping && (
                      <span className="gc-version-pager">
                        <button
                          type="button"
                          className="gc-action-btn"
                          onClick={() => setMessageVersion(msg, -1)}
                          disabled={
                            (msg.versionIdx ?? msg.versions.length - 1) <= 0
                          }
                          aria-label={t("chat.prevVersion")}
                        >
                          <ChevronLeft size={13} />
                        </button>
                        <span aria-live="polite">
                          {t("chat.versionOf", {
                            n: (msg.versionIdx ?? msg.versions.length - 1) + 1,
                            m: msg.versions.length,
                          })}
                        </span>
                        <button
                          type="button"
                          className="gc-action-btn"
                          onClick={() => setMessageVersion(msg, 1)}
                          disabled={
                            (msg.versionIdx ?? msg.versions.length - 1) >=
                            msg.versions.length - 1
                          }
                          aria-label={t("chat.nextVersion")}
                        >
                          <ChevronRight size={13} />
                        </button>
                      </span>
                    )}
                  </div>
                </div>
              </div>
            </div>
            {/* Wave 4: approval/consent cards anchored to THIS
                message's turn render in the flow right after it
                (placement re-derived per render — see
                lib/approvalPlacement). */}
            {(pendingPlacement.byMessage.get(msg.id)?.length ?? 0) > 0 && (
              <div className="approval-prompt approval-prompt--flow">
                {renderPendingBucket(
                  pendingPlacement.byMessage.get(msg.id) ?? [],
                  `stack-${msg.id}`,
                )}
              </div>
            )}
            {/* Q11: settled receipts of THIS message's turn render
                right after its pending cards. */}
            {settledPlacement.byMessage.get(msg.id)?.map((s) => (
              <div key={s.id} className="approval-prompt approval-prompt--flow">
                <ApprovalSettledCardView
                  settled={s}
                  botNames={botNames}
                  busy={approvals.busyId === s.id}
                  onDecide={(rec, d) => void approvals.decideSettled(rec, d)}
                />
              </div>
            ))}
            {questionPlacement.byMessage.get(msg.id)?.map((q) => (
              <div key={q.id} className="approval-prompt approval-prompt--flow">
                <ApprovalQuestionCardView
                  question={q}
                  botNames={botNames}
                  busy={approvals.busyId === q.id}
                  onAnswer={(ques, r) => void approvals.answerQuestion(ques, r)}
                  onDecline={(ques) => void approvals.declineQuestion(ques)}
                />
              </div>
            ))}
            {draftPlacement.byMessage.get(msg.id)?.map((d) => (
              <div key={d.id} className="approval-prompt approval-prompt--flow">
                <RoutineDraftCard
                  draft={d}
                  onOpen={(draft) =>
                    activeBotId && openRoutineDraft(activeBotId, draft.id)
                  }
                />
              </div>
            ))}
            </Fragment>
          );
        })}

        {/* No separate thinking row — the streaming message's own avatar
            spins gently and its eyes track the text (Grok style). */}

        {noProvider && (
          <NoProviderCard
            onOpenSettings={onOpenSettings}
            onDismiss={() => setNoProvider(false)}
          />
        )}

        {error && (
          <div className="gc-card gc-card-error" role="alert">
            <p className="gc-card-text">{error}</p>
            <button type="button" className="gc-card-btn" onClick={retryLast}>
              <RotateCcw size={14} /> {t("chat.retry")}
            </button>
          </div>
        )}

        {/* Wave 4: pendings whose turn is not in this transcript
            (channel-/routine-/ticket-born, legacy) render in-flow at
            the current end of the transcript, still inside the
            scroll flow and associated with this bot — never stacked
            at the composer. Needs-human tickets live here too. */}
        {(pendingPlacement.atEnd.length > 0 ||
          questionPlacement.atEnd.length > 0 ||
          approvals.tickets.length > 0 ||
          draftPlacement.atEnd.length > 0 ||
          settledPlacement.atEnd.length > 0) && (
          <div className="approval-prompt approval-prompt--flow">
            {renderPendingBucket(pendingPlacement.atEnd, "stack-end")}
            {questionPlacement.atEnd.map((q) => (
              <ApprovalQuestionCardView
                key={q.id}
                question={q}
                botNames={botNames}
                busy={approvals.busyId === q.id}
                onAnswer={(ques, r) => void approvals.answerQuestion(ques, r)}
                onDecline={(ques) => void approvals.declineQuestion(ques)}
              />
            ))}
            {approvals.tickets.map((tk) => (
              <NeedsHumanTicketCardView
                key={tk.id}
                ticket={tk}
                botNames={botNames}
                busy={approvals.busyId === tk.id}
                onAction={(ticket, a) => void approvals.actOnTicket(ticket, a)}
              />
            ))}
            {draftPlacement.atEnd.map((d) => (
              <RoutineDraftCard
                key={d.id}
                draft={d}
                onOpen={(draft) =>
                  activeBotId && openRoutineDraft(activeBotId, draft.id)
                }
              />
            ))}
            {/* Q11: settled receipts whose turn is not in this
                transcript close out the end area, after tickets
                and drafts. */}
            {settledPlacement.atEnd.map((s) => (
              <ApprovalSettledCardView
                key={s.id}
                settled={s}
                botNames={botNames}
                busy={approvals.busyId === s.id}
                onDecide={(rec, d) => void approvals.decideSettled(rec, d)}
              />
            ))}
          </div>
        )}

        {/* Initiative-lite: the conversation's one proactive
            suggestion card (when the server surfaces one), in-flow
            at the transcript end like the other owner cards. */}
        {initiative.suggestion && (
          <InitiativeSuggestionCard
            suggestion={initiative.suggestion}
            busy={initiative.busy}
            sendBusy={sending}
            onAccept={() => void initiative.accept()}
            onDismiss={() => void initiative.dismiss()}
          />
        )}

        {/* The approvals area (payments-only policy): only the
            decision-failure note; renders nothing at rest. */}
        <ApprovalsEndArea notice={approvals.notice} />

        {/* Q4 follow-up (C-G2): the last turn's browser-action
            ledger from its digest — a quiet collapsed drill-in;
            renders nothing when the turn made no browser actions.
            The refresh key tracks the transcript tail + busy state
            so it refetches when a turn settles, never on a timer. */}
        <LastTurnBrowserActions
          sessionId={sessionIdForBot || sessionId}
          refreshKey={`${messages.length}|${messages[messages.length - 1]?.id ?? ""}|${busy ? "busy" : "idle"}`}
        />

        {/* Bottom sentinel: the scroll machine's pinned signal
            (IntersectionObserver, 120px rootMargin — see useChatScroll). */}
        <div ref={bottomRef} aria-hidden="true" />
      </div>
      </div>
      {!scrollPinned && (
        <button
          type="button"
          className="chat-jump-btn"
          onClick={jumpToLatest}
          aria-label={
            unreadCount > 0
              ? `${t("chat.jumpToLatest")} — ${t("chat.newMessagesAria", { count: unreadCount })}`
              : t("chat.jumpToLatest")
          }
          title={t("chat.jumpToLatest")}
        >
          <ChevronDown size={16} aria-hidden="true" />
          {unreadCount > 0 && (
            <span className="chat-jump-badge" aria-hidden="true">
              {badgeLabel(unreadCount)}
            </span>
          )}
        </button>
      )}
      </div>
      )}

      {/* Wave 1, item 2 — the retired ".gc-sending" strip folded in.
          Audit: for a LOCAL turn the strip could never render (phase
          is seeded "thinking" at send start, so `!phase` was never
          true while busy — 98/98 rig polls showed it absent), but for
          a REMOTE-busy turn (started from a channel/cron/other
          client; this view has no stream, no phase, no live steps)
          it was the only transcript indicator. That case now gets
          the same single indicator as every other turn: the status
          whisper — generic here, because a remote turn reports no
          concrete activity to this view, so it is delayed like every
          generic whisper. Local turns carry their whisper in the
          live row's Thoughts header; this row renders only when no
          local turn is running. */}
      {remoteBusy && !sending && (
        <div className="gc-whisper-row">
          <StatusWhisperLine whisper={deriveWhisper({}, t)} />
        </div>
      )}

      {sessionPlan && sessionPlan.length > 0 && (
        <div className="gc-planbar">
          <PlanCard
            steps={sessionPlan}
            live={sending}
            elapsedMs={sending ? turnElapsed : undefined}
            stalled={stallMs > 60000}
          />
        </div>
      )}


      <div className="gc-composer-wrap">
        <div className="gc-composer-inner">
          {noProvider && <NoProviderBanner onOpenSettings={onOpenSettings} />}
          {attachments.length > 0 && (
            <div className="gc-attachments">
              {attachments.map((a) => (
                <span key={a.id} className="gc-attachment">
                  {a.mime.startsWith("audio/") ? (
                    <Mic size={14} aria-hidden="true" className="gc-attachment-thumb" />
                  ) : isVideoAttachmentMime(a.mime) ? (
                    <video src={a.dataUrl} muted preload="metadata" className="gc-attachment-thumb" />
                  ) : (
                    <img src={a.dataUrl} alt="" className="gc-attachment-thumb" />
                  )}
                  <span className="gc-attachment-name">{a.name}</span>
                  <button
                    type="button"
                    className="gc-attachment-remove"
                    aria-label={a.name}
                    onClick={() =>
                      setAttachments((prev) => prev.filter((x) => x.id !== a.id))
                    }
                  >
                    \u00D7
                  </button>
                </span>
              ))}
            </div>
          )}
          {appFocus && (
            <div className="gc-attachments">
              <span className="gc-attachment" data-testid="app-focus-chip">
                <AtSign size={13} aria-hidden="true" className="gc-attachment-thumb" />
                <span className="gc-attachment-name">
                  {t("chat.appFocusUsing", { name: appFocus.label })}
                </span>
                <button
                  type="button"
                  className="gc-attachment-remove"
                  aria-label={t("chat.appFocusRemove", { name: appFocus.label })}
                  onClick={() => setAppFocus(null)}
                >
                  {"×"}
                </button>
              </span>
            </div>
          )}
          <form
            className={`gc-composer${sentPulse ? " gc-sent" : ""}`}
            onSubmit={(e) => {
              e.preventDefault();
              void send();
            }}
          >
            <div className="gc-input-wrap">
              <textarea
              ref={inputRef}
              className={`gc-input${rotatingPh.fading && !specialtyText ? " ph-fade" : ""}`}
              rows={1}
              value={input}
              onChange={handleInput}
              onSelect={handleSelect}
              onKeyDown={handleKeyDown}
              placeholder={sending ? t("chat.replying") : remoteBusy ? t("chat.agentBusy") : specialtyText ?? (rotatingPh.text || t("chat.placeholder"))}
              aria-label={t("chat.messageInput")}
              role="combobox"
              aria-expanded={appMention !== null && appFiltered.length > 0}
              aria-autocomplete="list"
              aria-controls={appMention ? "dm-app-listbox" : undefined}
              aria-activedescendant={
                appMention && activeAppChoice
                  ? `dm-app-listbox-option-${activeAppChoice.id}`
                  : undefined
              }
            />
            {appMention && appFiltered.length > 0 && (
              <div className="tc-mention-dropdown" role="listbox" id="dm-app-listbox" aria-label={t("chat.appPickerTitle")}>
                <div className="tc-mention-dropdown-title">{t("chat.appPickerTitle")}</div>
                <div className="tc-mention-dropdown-list">
                  {appFiltered.map((choice, i) => (
                    <button
                      key={choice.id}
                      type="button"
                      id={`dm-app-listbox-option-${choice.id}`}
                      role="option"
                      aria-selected={activeAppChoice?.id === choice.id}
                      className={`tc-mention-item${activeAppChoice?.id === choice.id ? " active" : ""}`}
                      onMouseEnter={() => setAppMention({ ...appMention, index: i })}
                      onMouseDown={(e) => {
                        e.preventDefault();
                        pickApp(choice);
                      }}
                    >
                      <span className="tc-mention-item-name">{choice.label}</span>
                    </button>
                  ))}
                </div>
              </div>
            )}
            </div>
            <div className="gc-composer-bar">
              <div className="gc-composer-bar-left">
                <ComposerMenuWithPill />
              </div>
              <div className="gc-composer-bar-right">
                <div className="gc-mode-wrap" ref={modeMenuRef}>
                  {(() => {
                    const modes = [
                      { id: "auto", Icon: Sparkles },
                      { id: "think", Icon: Brain },
                      { id: "deepsearch", Icon: Globe },
                      { id: "harvest", Icon: Flame },
                      { id: "x_live", Icon: Radio },
                      { id: "desktop", Icon: Monitor },
                    ] as const;
                    const active = modes.find((x) => x.id === chatMode) ?? modes[0];
                    const ActiveIcon = active.Icon;
                    return (
                      <>
                        <button
                          type="button"
                          aria-haspopup="menu"
                          aria-expanded={modeMenuOpen}
                          aria-label={t("chat.modeBarLabel")}
                          onClick={() => setModeMenuOpen((v) => !v)}
                          className={`gc-mode-trigger${chatMode !== "auto" ? " is-custom" : ""}`}
                        >
                          <ActiveIcon size={13} aria-hidden="true" />
                          <span>{t(`chat.modes.${chatMode}`)}</span>
                          <ChevronDown size={13} aria-hidden="true" className="opacity-65" />
                        </button>
                        {modeMenuOpen && (
                          <div className="gc-mode-menu" role="menu" aria-label={t("chat.modeBarLabel")}>
                            {modes.map(({ id: m, Icon }) => (
                              <button
                                key={m}
                                type="button"
                                role="menuitemradio"
                                aria-checked={chatMode === m}
                                onClick={() => {
                                  setChatMode(m);
                                  setModeMenuOpen(false);
                                }}
                                className={`gc-mode-item${chatMode === m ? " is-active" : ""}`}
                              >
                                <Icon size={14} aria-hidden="true" />
                                <span className="flex-1">{t(`chat.modes.${m}`)}</span>
                                {chatMode === m && <Check size={13} aria-hidden="true" />}
                              </button>
                            ))}
                          </div>
                        )}
                      </>
                    );
                  })()}
                </div>
                <ComposerMicToggle />
                {busy && (
                  <button
                    type="button"
                    className="gc-send gc-stop"
                    onClick={() => {
                      for (const rt of turnsRef.current.values()) {
                        if (rt.sessionId === (sessionIdForBot || sessionId)) {
                          rt.drain?.stop();
                        }
                      }
                      return void cancelTurn({
                        session_id: (sessionIdForBot || sessionId) ?? undefined,
                      });
                    }}
                    aria-label={t("chat.stop")}
                    title={t("chat.stop")}
                  >
                    <Square size={13} aria-hidden="true" />
                  </button>
                )}
                {(!busy || canSend) && (
                  <button type="submit" className="gc-send" disabled={!canSend} aria-label={t("chat.sendMessage")}>
                    <ArrowUp size={17} strokeWidth={2.3} aria-hidden="true" />
                  </button>
                )}
              </div>
            </div>
          </form>
        </div>
      </div>
      {messages.length === 0 && !sending && !loadingHistory && (
        <OnboardingCards
          onPick={(text) => {
            if (text === null) {
              inputRef.current?.focus();
            } else {
              void send(text);
            }
          }}
        />
      )}
      </div>
      {browserBotId !== null && activeBot && browserBotId === activeBot.id && (
        <BrowserViewPanel
          key={activeBot.id}
          botId={activeBot.id}
          botName={activeBot.name}
          mode={browserMode}
          onModeChange={setBrowserMode}
          onClose={() => setBrowserBotId(null)}
        />
      )}
      {studioOpen && (
        <StudioDrawer
          onClose={() => setStudioOpen(false)}
          onSendToChat={(snippet) => {
            setInput(input ? `${input}\n\n${snippet}` : snippet);
          }}
        />
      )}
      {desktopOpen && (
        <DesktopControlPanel onClose={() => setDesktopOpen(false)} />
      )}
      {voiceModeOpen && (
        <VoiceModeOverlay
          botName={activeBot ? activeBot.name : "Diasi"}
          lastAssistantText={
            [...messages].reverse().find((m) => m.role === "assistant")?.text ?? ""
          }
          lastAssistantId={
            [...messages].reverse().find((m) => m.role === "assistant")?.id ?? null
          }
          busy={busy}
          onSendMessage={(text) => void send(text)}
          onClose={() => setVoiceModeOpen(false)}
        />
      )}
      </div>
    </section>
  );
}
