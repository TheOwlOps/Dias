/**
 * GroupChatView — full-page chat for a bot group.
 *
 * Renders in the main view (like ChatView) when a group is selected in the
 * sidebar. Wave 2: the transcript rides the DM document skin (gc- rows on a
 * 720px column, borderless bot documents) with a speaker header per message
 * (avatar + name + chief/synthesis badges); the header and the docked
 * composer keep their group-specific chrome.
 *
 * GROUP SUNSET: groups are read-only. The view is a history surface —
 * a fixed banner offers the two ways forward (continue 1:1 with a
 * member bot, or hide the group from the sidebar), the composer is
 * disabled, and member/chief administration is gone. The send
 * pipeline below is kept but unreachable in practice: send() refuses
 * while the composer is disabled, and the server refuses mutations
 * with `group_read_only` anyway.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AtSign,
  ChevronDown,
  Crown,
  Download,
  EyeOff,
  ImagePlus,
  Lock,
  ArrowLeft,
  MessageSquareReply,
  MessagesSquare,
  Reply,
  Square,
  Monitor,
  PanelRight,
  RefreshCw,
  SendHorizonal,
  Trash2,
  User,
  X,
} from "lucide-react";
import { formatFullTime, formatSmartTime, sameLocalDay } from "../lib/formatTime";
import { GroupDecisionPointer } from "./GroupDecisionPointer";
import { BrowserViewPanel } from "./BrowserViewPanel";
import { getBrowserStatus, cancelTurn, getTurnStatus, isAgentBusyError } from "../lib/api";
import { TurnRevalidator, reconcileGroupMessages } from "../lib/turnRevalidation";
import { useRotatingPlaceholder } from "../lib/rotatingPlaceholder";
import { useViewSwitchIn } from "../lib/motion/react";
import { parseSlashCommand, GROUP_SLASH_COMMANDS } from "../lib/slashCommands";
import { deriveGroupAudience, audienceHasIgnoredMentions } from "../lib/groupAudience";
import { humanizeRailText } from "../lib/groupRailText";
import { useLanguage } from "../lib/language";
import {
  type BotGroup,
  type BotRef,
  type GroupMessage,
  type MessageReaction,
  apiGetGroupDetail,
  apiDeleteGroup,
  apiContinueWithBot,
  apiSetGroupHidden,
  isGroupReadOnlyError,
  apiMessageGroup,
  apiMessageGroupStream,
  adoptServerIds,
  type GroupStreamStatus,
  apiToggleReaction,
  apiClearGroupMessages,
  findMentions,
  getBotsRef,
} from "../lib/botGroups";
import { BotAvatar } from "./BotAvatar";
import { MessageFeedbackButtons } from "./MessageFeedbackButtons";
import { isPersistedGroupMessageId } from "../lib/feedback";
import { closePartialMarkdown, splitRevealedSegments } from "./chatHelpers";
import { useChatScroll } from "../lib/useChatScroll";
import { usePrefersReducedMotion } from "../lib/usePrefersReducedMotion";
import {
  botIdentityVars,
  resolveBotIdentity,
  useAppTheme,
  type BotIdentity,
} from "../lib/botIdentity";
import {
  anchorDelta,
  badgeLabel,
  captureAnchor,
  distanceFromBottom,
  isPinnedDistance,
  type ScrollSnapshot,
} from "../lib/scrollMachine";
import { GroupOnboardingEmpty } from "./GroupOnboardingEmpty";
import { DeleteGroupModal, MemberAvatarStack } from "./BotGroupManager";
import { DmHandoffCard } from "./DmHandoffCard";
import { DaySeparator } from "./DaySeparator";
import { HeaderModelPill } from "./ComposerMenu";
import type { SettingsSection } from "./SettingsModal";
import type { ThoughtStep } from "../lib/types";
import { deriveWhisper } from "./statusWhisper";
import { StatusWhisperLine } from "./StatusWhisper";
import { useDraft } from "../lib/drafts";
import {
  QUICK_EMOJIS,
  MentionDropdown,
  GroupMessageBody,
  GroupVoiceMemos,
  GroupMessageStreamExtras,
  getMentionQuery,
  filterMentionMembers,
  clampMentionIndex,
  isCoordinationMessage,
  parseHandoffNotice,
} from "./GroupMessageParts";
import "../styles/effects.css";
import "../styles/teamchat.css";

type Props = {
  groupId: string;
  /** Deselect the group (back to the 1:1 chat view). */
  onClose(): void;
  /** Called after the group is deleted. */
  onDeleted(id: string): void;
  /** Refresh the sidebar group list (member changes, renames…). */
  onChanged?(): void;
  /** Open a member bot's DM — where its approval/consent decisions
   *  live (Wave 2, item 5: groups render no decision cards). */
  onOpenBot?(botId: string): void;
  /** W7: the header model pill's "Manage AI accounts" footer. */
  onOpenSettingsSection?(section: SettingsSection): void;
};

const MAX_INPUT_PX = 200;
/** Video mimes the core's attachment validation accepts; the core
 * splits the wire attachment array by mime (images to vision,
 * videos to a stored file for `video_analyze`). */
const VIDEO_ATTACHMENT_MIMES = ["video/mp4", "video/webm", "video/quicktime"];

function isVideoAttachmentMime(mime: string): boolean {
  return VIDEO_ATTACHMENT_MIMES.includes(mime);
}

/**
 * Effective mime for a picked file: trust `File.type` when it is an
 * image or one of the accepted video mimes; otherwise infer from
 * the extension, because some platforms report e.g. `.mov` files
 * with an empty or generic mime. Returns null for anything that is
 * neither an accepted image nor video.
 */
function effectiveAttachmentMime(file: File): string | null {
  const type = file.type.trim().toLowerCase();
  if (type.startsWith("image/") || isVideoAttachmentMime(type)) return type;
  const name = file.name.toLowerCase();
  if (name.endsWith(".mp4")) return "video/mp4";
  if (name.endsWith(".webm")) return "video/webm";
  if (name.endsWith(".mov")) return "video/quicktime";
  if (name.endsWith(".png")) return "image/png";
  if (name.endsWith(".jpg") || name.endsWith(".jpeg")) return "image/jpeg";
  if (name.endsWith(".webp")) return "image/webp";
  if (name.endsWith(".gif")) return "image/gif";
  return null;
}


function uid(): string {
  return typeof crypto !== "undefined" && "randomUUID" in crypto
    ? crypto.randomUUID()
    : `${Date.now()}-${Math.random().toString(36).slice(2)}`;
}


/** Wave S1 (G2): the group inspector is CLOSED by default at every
 * width; its open state is persisted per group (same localStorage
 * pattern as the per-group scroll snapshot, `boom.scrollpos.group:`).
 * No stored value — or an unreadable one — means closed. */
const INSPECTOR_OPEN_PREFIX = "boom.groupInspectorOpen:";
function readInspectorOpen(groupId: string): boolean {
  try {
    return window.localStorage.getItem(INSPECTOR_OPEN_PREFIX + groupId) === "true";
  } catch {
    return false;
  }
}
function writeInspectorOpen(groupId: string, open: boolean): void {
  try {
    window.localStorage.setItem(INSPECTOR_OPEN_PREFIX + groupId, open ? "true" : "false");
  } catch {
    /* storage unavailable — state still works in memory */
  }
}

export default function GroupChatView({ groupId, onClose, onDeleted, onChanged, onOpenBot, onOpenSettingsSection }: Props) {
  const { t } = useLanguage();
  const [group, setGroup] = useState<BotGroup | null>(null);
  const [bots, setBots] = useState<BotRef[]>([]);
  const [messages, setMessages] = useState<GroupMessage[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  // Per-conversation draft, keyed by group.
  const { draft: input, setDraft: setInput, clearDraft } = useDraft(`group:${groupId}`);
  const [fromBotId, setFromBotId] = useState("");
  const [sending, setSending] = useState(false);
  // Remote-busy: a turn for THIS group is running server-side but was
  // not started by this view instance (sent, then the user switched
  // away and back mid-flight; or started from a channel). Tracked by
  // the TurnRevalidator effect below; the composer treats
  // `sending || remoteBusy` as busy.
  const [remoteBusy, setRemoteBusy] = useState(false);
  const remoteBusyRef = useRef(false);
  const setRemoteBusyBoth = useCallback((v: boolean) => {
    remoteBusyRef.current = v;
    setRemoteBusy(v);
  }, []);
  const revalidatorRef = useRef<TurnRevalidator | null>(null);
  const busy = sending || remoteBusy;
  // Mirror of `sending` for the revalidator's local-turn check.
  const sendingRef = useRef(false);
  useEffect(() => {
    sendingRef.current = sending;
  }, [sending]);
  // Image attachments for the next group message: member bots receive
  // them in their turns (backend validates + forwards), and the local
  // bubble renders them from the data URLs.
  const [attachments, setAttachments] = useState<
    { id: string; name: string; mime: string; dataUrl: string }[]
  >([]);
  const attachInputRef = useRef<HTMLInputElement>(null);
  const addImageFiles = useCallback(
    (files: File[]) => {
      const MAX_ATTACHMENT_BYTES = 8 * 1024 * 1024;
      for (const file of files) {
        const mime = effectiveAttachmentMime(file);
        if (!mime) continue;
        const isVideo = isVideoAttachmentMime(mime);
        if (file.size > MAX_ATTACHMENT_BYTES) {
          setSendError(t(isVideo ? "composer.videoTooLarge" : "composer.imageTooLarge"));
          continue;
        }
        const reader = new FileReader();
        reader.onload = () => {
          setAttachments((prev) => {
            const sameKind = prev.filter((a) =>
              isVideo ? isVideoAttachmentMime(a.mime) : a.mime.startsWith("image/"),
            );
            if (sameKind.length >= 4) {
              setSendError(t(isVideo ? "composer.tooManyVideos" : "composer.tooManyImages"));
              return prev;
            }
            return [
              ...prev,
              { id: uid(), name: file.name, mime, dataUrl: String(reader.result) },
            ];
          });
        };
        reader.readAsDataURL(file);
      }
    },
    [t],
  );
  /** Brief "sent" bounce on the composer (see .gc-sent in micro-interactions.css). */
  const [sentPulse, setSentPulse] = useState(false);
  const placeholderIdeas = [
    t("group.ph1"),
    t("group.ph2"),
    t("group.ph3"),
    t("group.ph4"),
  ];
  const rotatingPh = useRotatingPlaceholder(
    placeholderIdeas,
    !sending && input.trim() === "",
  );
  const [sendError, setSendError] = useState<string | null>(null);
  const [membersOpen, setMembersOpenState] = useState(() =>
    readInspectorOpen(groupId),
  );
  /** Every inspector open/close goes through here so the per-group
   * persisted state (Wave S1, G2) always matches what's on screen. */
  const setMembersOpen = useCallback(
    (update: boolean | ((prev: boolean) => boolean)) => {
      setMembersOpenState((prev) => {
        const next =
          typeof update === "function"
            ? (update as (prev: boolean) => boolean)(prev)
            : update;
        writeInspectorOpen(groupId, next);
        return next;
      });
    },
    [groupId],
  );
  // Drawer-mode accessibility (wave-2 I3): at <=1180px the inspector
  // becomes an overlay drawer. When it opens, focus moves to its close
  // button; Escape closes it (unless the mention listbox is up — that
  // Escape belongs to the composer); closing returns focus to the
  // header toggle. At desktop widths the panel is static layout and
  // none of this applies. The drawer stays non-modal (no trap).
  const membersToggleRef = useRef<HTMLButtonElement | null>(null);
  /** Live browser screen (Bot Browser v2): which member's browser is on
   *  screen, its size mode, and which member is browsing right now. */
  const [browserBotId, setBrowserBotId] = useState<string | null>(null);
  const [browserMode, setBrowserMode] = useState<"side" | "takeover">("side");
  const [browsingBotId, setBrowsingBotId] = useState<string | null>(null);
  const inspectorCloseRef = useRef<HTMLButtonElement | null>(null);
  const drawerOpenRef = useRef(false);
  useEffect(() => {
    const drawer =
      typeof window !== "undefined" && window.innerWidth <= 1180;
    if (membersOpen && drawer) {
      drawerOpenRef.current = true;
      inspectorCloseRef.current?.focus();
      const onKey = (e: KeyboardEvent) => {
        if (
          e.key === "Escape" &&
          !document.getElementById("group-mention-listbox")
        ) {
          e.preventDefault();
          setMembersOpen(false);
        }
      };
      document.addEventListener("keydown", onKey);
      return () => document.removeEventListener("keydown", onKey);
    }
    if (!membersOpen && drawerOpenRef.current) {
      drawerOpenRef.current = false;
      membersToggleRef.current?.focus();
    }
  }, [membersOpen]);
  const [confirmDelete, setConfirmDelete] = useState(false);
  // Group sunset: the read-only banner's two actions + the notice
  // shown when a leftover control hits the server's group_read_only
  // refusal.
  const [continueOpen, setContinueOpen] = useState(false);
  const [continuingId, setContinuingId] = useState<string | null>(null);
  const [hiding, setHiding] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const showReadOnlyNotice = useCallback(() => {
    setNotice(t("group.readOnly.notice"));
  }, [t]);
  // @mention autocomplete: null when closed.
  const [mention, setMention] = useState<{ query: string; start: number; index: number } | null>(null);
  // Names of bots currently replying (for the typing indicator).
  const [replyingNames, setReplyingNames] = useState<string[]>([]);
  // Live per-bot stream rows for the in-flight turn: while a bot
  // works, its row shows the status whisper derived from its real
  // activity (`activity` = its latest phase step; plan lives in
  // `plan`) plus its completed answer segments as they land
  // (desktop-polish progressive reveal); the full text lands as one
  // block when the bot's own turn ends (`done`, set by the bot_done
  // phase) while teammates keep working.
  const [streamBots, setStreamBots] = useState<
    { bot_id: string; bot_name: string; text: string; narration: string; thought: string; plan: { text: string; status: string; error?: string }[]; mood: string; done: boolean; activity: ThoughtStep | null }[]
  >([]);
  // Reply/quote target.
  const [replyTo, setReplyTo] = useState<{ id: string; botName: string; text: string } | null>(null);
  // Thread view: when set, the stream shows only the root
  // message and everything chained under it via reply_to_id.
  const [threadRootId, setThreadRootId] = useState<string | null>(null);
  const messageById = useMemo(
    () => new Map(messages.map((m) => [m.id, m])),
    [messages],
  );
  const threadIds = useMemo(() => {
    if (!threadRootId) return null;
    const ids = new Set<string>([threadRootId]);
    let grew = true;
    while (grew) {
      grew = false;
      for (const m of messages) {
        if (m.reply_to_id && ids.has(m.reply_to_id) && !ids.has(m.id)) {
          ids.add(m.id);
          grew = true;
        }
      }
    }
    return ids;
  }, [messages, threadRootId]);
  const visibleMessages = threadIds
    ? messages.filter((m) => threadIds.has(m.id))
    : messages;
  const threadRoot = threadRootId ? messageById.get(threadRootId) : undefined;
  const rootOf = useCallback(
    (m: GroupMessage): string => {
      let cur = m;
      const seen = new Set<string>();
      while (
        cur.reply_to_id &&
        messageById.has(cur.reply_to_id) &&
        !seen.has(cur.id)
      ) {
        seen.add(cur.id);
        cur = messageById.get(cur.reply_to_id)!;
      }
      return cur.id;
    },
    [messageById],
  );

  const listRef = useRef<HTMLDivElement>(null);
  // View-switch entrances via the motion engine (P4), mirroring
  // ChatView: root on view swap, column on group switch.
  const viewRootRef = useViewSwitchIn<HTMLElement>();
  const columnSwitchRef = useViewSwitchIn<HTMLDivElement>();
  const bottomRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLTextAreaElement>(null);

  // Pinned/detached scroll machine (P2.1, shared with ChatView via
  // lib/useChatScroll). The group list has no single content wrapper
  // for a ResizeObserver, so growth is followed via followIfPinned
  // effects below. While detached the viewport never moves; arrivals
  // feed the jump-to-latest badge and the "Unread" hairline.
  const reducedMotion = usePrefersReducedMotion();
  const {
    pinned: scrollPinned,
    unreadCount,
    firstUnreadId,
    onScroll: chatOnScroll,
    notifyAppended,
    followIfPinned,
    jumpToLatest,
    forcePinOnSend,
    setPinned: setScrollPinned,
  } = useChatScroll({
    scrollRef: listRef,
    sentinelRef: bottomRef,
    conversationKey: `group:${groupId}`,
    reducedMotion,
  });

  // Wave 2, item 2: unseen INTER-BOT traffic, derived from the same
  // unread machinery as the plain "Unread" hairline (useChatScroll's
  // firstUnreadId): every coordination record (bot-to-bot DM rows,
  // live handoff notices) at or after the first unread message. The
  // first one earns the NEW-coordination divider; the count feeds the
  // relay pill that jumps a detached reader straight to it.
  const unseenCoordination = useMemo(() => {
    if (!firstUnreadId) return { firstId: null as string | null, count: 0 };
    const start = messages.findIndex((m) => m.id === firstUnreadId);
    if (start < 0) return { firstId: null as string | null, count: 0 };
    const unseen = messages.slice(start).filter(isCoordinationMessage);
    return { firstId: unseen[0]?.id ?? null, count: unseen.length };
  }, [messages, firstUnreadId]);
  const jumpToCoordination = useCallback(() => {
    const id = unseenCoordination.firstId;
    if (!id || !listRef.current) return;
    listRef.current
      .querySelector(`[data-mid="${CSS.escape(id)}"]`)
      ?.scrollIntoView({
        block: "center",
        behavior: reducedMotion ? "auto" : "smooth",
      });
  }, [unseenCoordination.firstId, reducedMotion]);

  useEffect(() => {
    notifyAppended(messages.map((m) => m.id));
  }, [messages, notifyAppended]);

  /* Restore-by-identity (P2.12), same contract as the DM view:
   * {anchorMessageId, offsetPx, pinned} in localStorage per group. */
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
        `boom.scrollpos.${key}`,
        JSON.stringify(snap),
      );
    } catch {
      /* storage unavailable — restore is best-effort */
    }
  }, []);

  // Header Export — download the loaded group
  // transcript as Markdown (the blob pattern from ShareTemplateDialog).
  // DM-handoff marker rows are skipped: their text is a card marker,
  // not conversation content.
  const exportTranscript = useCallback(() => {
    const rows = messages.filter((m) => m.bot_id !== "__dm__" && !m.dm_id);
    if (rows.length === 0) return;
    const lines = [
      `# ${group?.name ?? "Group"}`,
      "",
      ...rows.map((m) => {
        const who = m.bot_id === "" ? t("group.you") : m.bot_name;
        const when = formatFullTime(m.created_at);
        return `## ${who}${when ? ` — ${when}` : ""}\n\n${m.text}\n`;
      }),
    ];
    const blob = new Blob([lines.join("\n")], { type: "text/markdown;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `${(group?.name ?? "group").replace(/[^\p{L}\p{N}-]+/gu, "-")}-transcript.md`;
    a.click();
    URL.revokeObjectURL(url);
  }, [messages, group, t]);

  const handleScroll = useCallback(() => {
    chatOnScroll();
    if (saveRafRef.current === null) {
      saveRafRef.current = window.requestAnimationFrame(() => {
        saveRafRef.current = null;
        saveScrollSnapshot(prevScrollKeyRef.current);
      });
    }
  }, [chatOnScroll, saveScrollSnapshot]);

  // Apply a pending restore once the group's messages rendered.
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
    if (!row) return; // messages not rendered yet — a later commit retries
    const listRect = el.getBoundingClientRect();
    const top = row.getBoundingClientRect().top - listRect.top;
    el.scrollTop += anchorDelta(top, snap.offsetPx);
    setScrollPinned(false);
    pendingSnapRef.current = null;
    setRestoringScroll(false);
  }, [messages, groupId, setScrollPinned]);

  // (Wave 1: the group-turn clock went with the aggregation line it
  // fed — see the transcript render below.)
  // Set when the user pressed Stop: the resolve path then preserves
  // the bots' partial streams as stamped messages (P2.3).
  const stopRequestedRef = useRef(false);
  // Generation guard (A4-H2): bumped on every group switch; load()
  // and send() capture it at start and drop their late completions
  // when it has moved on, instead of appending the old group's
  // replies into the new group's transcript.
  const groupGenRef = useRef(0);

  const botById = useMemo(() => new Map(bots.map((b) => [b.id, b])), [bots]);
  // Identity colours for group members (design §2.2): speaker names
  // render in the bot's text tint, member rows scope --bot-* vars.
  // Resolved once per roster + theme; unknown ids (a bot removed
  // from the roster) still resolve from their id hash.
  const appTheme = useAppTheme();
  const identityByBot = useMemo(() => {
    const map = new Map<string, BotIdentity>();
    for (const b of bots) {
      map.set(b.id, resolveBotIdentity(b.id, b.avatar_color, appTheme));
    }
    return map;
  }, [bots, appTheme]);
  const identityFor = useCallback(
    (botId: string): BotIdentity =>
      identityByBot.get(botId) ??
      resolveBotIdentity(botId, botById.get(botId)?.avatar_color, appTheme),
    [identityByBot, botById, appTheme],
  );
  // Display names for the approval cards: the card labels a pending
  // with the bot's NAME resolved from this list — never the raw id.
  const botNames = useMemo(() => new Map(bots.map((b) => [b.id, b.name])), [bots]);
  // LIVE COORDINATION rail labels (Wave 0 trust sweep): the rail is a
  // summary surface, so its lines are humanized — no raw OS paths or
  // raw bot ids (see lib/groupRailText). Message bodies in the
  // transcript itself are NOT touched.
  const railLabels = useMemo(
    () => ({ workspace: t("group.railWorkspace"), bot: t("group.railBot"), botNames }),
    [t, botNames],
  );

  const load = useCallback(async () => {
    // A4-H2: capture the generation — if the user switches groups
    // while this load is in flight, its results belong to the old
    // group and must not land (nor clear the new load's spinner).
    const gen = groupGenRef.current;
    setLoading(true);
    setError(null);
    try {
      const [detail, refs] = await Promise.all([apiGetGroupDetail(groupId), getBotsRef()]);
      if (gen !== groupGenRef.current) return;
      setGroup(detail.group);
      setMessages(detail.messages);
      setBots(refs);
    } catch (err) {
      if (gen !== groupGenRef.current) return;
      setError(err instanceof Error ? err.message : t("group.loadFailed"));
    } finally {
      if (gen === groupGenRef.current) setLoading(false);
    }
  }, [groupId, t]);

  useEffect(() => {
    // A4-H2: a new group generation begins — in-flight load()/send()
    // completions from the previous group are now stale.
    groupGenRef.current += 1;
    // A4-H2/A4-H4: reset ALL per-group turn + composer state. The old
    // code reset only messages/input, so a thread view, a reply
    // quote, staged images, a send error or a live stream from group
    // A leaked into group B (blank transcript, cross-group sends).
    setSending(false);
    setRemoteBusyBoth(false);
    setStreamBots([]);
    setReplyingNames([]);
    setReplyTo(null);
    setThreadRootId(null);
    setAttachments([]);
    setSendError(null);
    setBrowserBotId(null);
    setMention(null);
    setNotice(null);
    setContinueOpen(false);
    // Scroll restore (P2.12): stash the outgoing group's position
    // (DOM still shows it), arm the incoming group's saved position.
    saveScrollSnapshot(prevScrollKeyRef.current);
    prevScrollKeyRef.current = `group:${groupId}`;
    let snap: ScrollSnapshot | null = null;
    try {
      const raw = window.localStorage.getItem(
        `boom.scrollpos.group:${groupId}`,
      );
      if (raw) snap = JSON.parse(raw) as ScrollSnapshot;
    } catch {
      /* a corrupt snapshot just means "open at the bottom" */
    }
    pendingSnapRef.current = snap && !snap.pinned ? snap : null;
    setRestoringScroll(pendingSnapRef.current !== null);
    setMessages([]);
    setGroup(null);
    setError(null);
    setInput("");
    setFromBotId("");
    setMembersOpenState(readInspectorOpen(groupId));
    void load();
    // saveScrollSnapshot is a stable useCallback declared with the
    // scroll wiring above; listed deps stay as the original effect's.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [groupId, load]);

  // Turn revalidation (remote-busy): on entry — and lightly while
  // this view stays open — ask the server whether a turn is running
  // for THIS group. A running turn flips the composer into its busy
  // presentation (disabled, stop wired to the group's cancel); while
  // busy, the group detail is polled so replies persisted by the
  // remote turn render in place when they land; when the turn
  // clears, a final refetch settles the transcript. Keyed to the
  // displayed group only: switching stops this revalidator, and the
  // generation guard makes any in-flight refetch a no-op afterwards.
  useEffect(() => {
    const gid = groupId;
    let alive = true;
    const refetchMessages = async () => {
      const genAtStart = groupGenRef.current;
      const detail = await apiGetGroupDetail(gid);
      if (!alive || genAtStart !== groupGenRef.current) return;
      setGroup(detail.group);
      // Bug A7: reconcile, don't wholesale-replace — stopped/error
      // partials and slash/system entries exist only on the client
      // (by design) and vanished on every remote-busy refetch cycle.
      setMessages((prev) => reconcileGroupMessages(prev, detail.messages));
    };
    const rv = new TurnRevalidator({
      fetchStatus: async () => (await getTurnStatus({ group_id: gid })).running,
      refetchMessages,
      onBusyChange: (b) => {
        if (alive) setRemoteBusyBoth(b);
      },
      isLocalTurnActive: () => sendingRef.current,
    });
    revalidatorRef.current = rv;
    rv.start();
    return () => {
      alive = false;
      rv.stop();
      if (revalidatorRef.current === rv) revalidatorRef.current = null;
    };
  }, [groupId, setRemoteBusyBoth]);

  // Follow growth only while pinned (the machine owns the position;
  // a detached reader is never yanked — P2.1).
  useEffect(() => {
    followIfPinned();
  }, [messages.length, sending, followIfPinned]);

  // While bots stream, their bubbles grow in place — pin instantly.
  useEffect(() => {
    if (streamBots.length > 0) followIfPinned();
  }, [streamBots, followIfPinned]);

  const autoresize = useCallback((el: HTMLTextAreaElement) => {
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, MAX_INPUT_PX)}px`;
    // Wave S2 (G8): same pill geometry as the DM composer — one line
    // keeps the 22px radius; once the text wraps, the pill squares
    // off to the 18px multi-line radius (.tc-composer.is-multi).
    el.closest(".tc-composer")?.classList.toggle("is-multi", el.scrollHeight > 34);
  }, []);

  // Re-measure AFTER React commits the current value. The direct
  // autoresize() calls (send, group switch) run in the same tick as
  // setInput(""), so they still measure the pre-clear long text and
  // pin the composer at its old height — the box stayed ballooned
  // for the whole turn after sending. Keyed on
  // the input value, this effect always measures what's actually
  // in the box, so the composer shrinks back the moment it empties.
  useEffect(() => {
    if (inputRef.current) autoresize(inputRef.current);
  }, [input, autoresize]);

  const members = useMemo(
    () =>
      (group?.bot_ids ?? [])
        .map((id) => botById.get(id))
        .filter((b): b is BotRef => b !== undefined),
    [group, botById],
  );
  const chief = useMemo(
    () => members.find((m) => m.id === group?.chief_bot_id) ?? null,
    [group?.chief_bot_id, members],
  );
  const workingBotIds = useMemo(
    () => new Set(streamBots.map((b) => b.bot_id)),
    [streamBots],
  );
  // Group sunset — continue 1:1 with a member bot: the server opens
  // (or creates) the DM session and seeds it with the group's
  // context; navigation reuses the app's open-DM path (onOpenBot).
  const continueWithBot = useCallback(
    async (botId: string) => {
      if (continuingId) return;
      setContinuingId(botId);
      try {
        const result = await apiContinueWithBot(groupId, botId);
        setContinueOpen(false);
        onOpenBot?.(result.bot_id);
      } catch (err) {
        if (isGroupReadOnlyError(err)) showReadOnlyNotice();
        else setNotice(err instanceof Error ? err.message : t("group.readOnly.notice"));
      } finally {
        setContinuingId(null);
      }
    },
    [continuingId, groupId, onOpenBot, showReadOnlyNotice, t],
  );

  // Group sunset — hide this group from the sidebar, then leave the
  // (now unlisted) group view for the main roster view.
  const hideFromSidebar = useCallback(async () => {
    if (hiding) return;
    setHiding(true);
    try {
      await apiSetGroupHidden(groupId, true);
      onChanged?.();
      onClose();
    } catch (err) {
      if (isGroupReadOnlyError(err)) showReadOnlyNotice();
      else setNotice(err instanceof Error ? err.message : t("group.readOnly.notice"));
    } finally {
      setHiding(false);
    }
  }, [groupId, hiding, onChanged, onClose, showReadOnlyNotice, t]);

  const send = useCallback(async () => {
    // Group sunset: groups are read-only and the composer textarea
    // is disabled, so a submit can only arrive programmatically —
    // refuse it here too (the server would answer group_read_only).
    if (inputRef.current?.disabled) return;
    const text = input.trim();
    if ((!text && attachments.length === 0) || sending || remoteBusyRef.current) return;
    const sentAttachments = attachments;
    setSendError(null);

    // Slash commands are handled locally, never sent to the bots.
    const cmd = parseSlashCommand(text);
    if (cmd) {
      setInput("");
      const sysEntry = (text: string): GroupMessage => ({
        id: `sys-${Date.now()}`,
        bot_id: "system",
        bot_name: "System",
        text,
        created_at: new Date().toISOString(),
        reactions: [],
      });
      if (cmd.name === "help") {
        const lines = GROUP_SLASH_COMMANDS.map(
          (c) => "`" + t(c.usageKey) + "` \u2014 " + t(c.descKey),
        );
        setMessages((prev) => [
          ...prev,
          sysEntry(t("slash.helpTitle") + "\n" + lines.join("\n")),
        ]);
      } else if (cmd.name === "new" || cmd.name === "clear") {
        // Real clear: wipe the group's history on the server, not just
        // the local list (the old behavior resurfaced every message on
        // reload).
        void apiClearGroupMessages(groupId)
          .then(() => {
            setMessages([]);
            // The sidebar preview reads the group's last message —
            // without this it keeps showing the wiped text.
            onChanged?.();
          })
          .catch(() => {
            setMessages((prev) => [...prev, sysEntry(t("slash.clearFailed"))]);
          });
      } else {
        setMessages((prev) => [...prev, sysEntry(t("slash.unknown"))]);
      }
      return;
    }
    setSending(true);
    // A4-H2: capture the group generation — if the user switches
    // groups mid-turn, this turn's stream events and settle appends
    // are dropped instead of landing in the new group's transcript.
    const gen = groupGenRef.current;
    stopRequestedRef.current = false;
    setSentPulse(true);
    window.setTimeout(() => setSentPulse(false), 320);
    setMention(null);
    // Who was @mentioned? Shown in the typing indicator; the backend
    // routes the turn straight to them.
    const mentioned = findMentions(text, members);
    setReplyingNames(mentioned.map((m) => m.name));
    // Reply/quote: prefix the quoted message as a markdown blockquote so
    // it persists in the log and the bots see the context.
    // Threading is structured now: the message carries reply_to_id
    // and the server gives the bots the parent context + renders the
    // quote chip — the old quote-prefix inside the text is gone.
    const fullText = text;
    const sendReplyToId = replyTo?.id ?? threadRootId ?? undefined;
    const nowIso = new Date().toISOString();
    const userEntry: GroupMessage = {
      id: uid(),
      bot_id: fromBotId,
      bot_name: fromBotId ? (botById.get(fromBotId)?.name ?? "") : "You",
      text: fullText,
      created_at: nowIso,
      reactions: [],
      reply_to_id: sendReplyToId,
      images:
        sentAttachments.length > 0 ? sentAttachments.map((a) => a.dataUrl) : undefined,
    };
    setMessages((prev) => [...prev, userEntry]);
    // Sending force-pins (P2.1).
    forcePinOnSend();
    setAttachments([]);
    clearDraft();
    setReplyTo(null);
    if (inputRef.current) autoresize(inputRef.current);
    // Live per-bot buffers for this turn, flushed to state per frame.
    const buffers = new Map<
      string,
      { bot_name: string; text: string; narration: string; thought: string; plan: { text: string; status: string; error?: string }[]; mood: string; done: boolean; activity: ThoughtStep | null }
    >();
    let streamRaf: number | null = null;
    const flushStreams = () => {
      streamRaf = null;
      if (gen !== groupGenRef.current) return; // A4-H2: stale turn
      setStreamBots(
        [...buffers.entries()].map(([bot_id, b]) => ({ bot_id, ...b })),
      );
    };
    const scheduleFlush = () => {
      if (streamRaf === null) streamRaf = window.requestAnimationFrame(flushStreams);
    };
    const bufFor = (st: GroupStreamStatus) => {
      const id = st.bot_id ?? "unknown";
      let b = buffers.get(id);
      if (!b) {
        b = { bot_name: st.bot_name ?? "Bot", text: "", narration: "", thought: "", plan: [], mood: "thinking", done: false, activity: null };
        buffers.set(id, b);
        setReplyingNames((prev) =>
          prev.includes(b!.bot_name) ? prev : [...prev, b!.bot_name],
        );
      }
      if (st.bot_name) b.bot_name = st.bot_name;
      return b;
    };
    const onStatus = (st: GroupStreamStatus) => {
      // A4-H2: stale turn (group switched mid-flight) — no handoff
      // entries, no stream bubbles in the new group.
      if (gen !== groupGenRef.current) return;
      if (st.phase === "handoff") {
        // A bot visibly handed work to a teammate.
        setMessages((prev) => [
          ...prev,
          {
            id: uid(),
            bot_id: "system",
            bot_name: "System",
            text: `\u{1F91D} ${st.detail ?? ""}`,
            created_at: new Date().toISOString(),
            reactions: [],
          },
        ]);
        return;
      }
      if (!st.bot_id) return;
      const b = bufFor(st);
      if (st.phase === "plan" && st.detail) {
        try {
          const parsed = JSON.parse(st.detail) as { text: string; status: string; error?: string }[];
          if (Array.isArray(parsed)) b.plan = parsed;
        } catch {
          // Malformed plan payload: keep the previous checklist.
        }
        scheduleFlush();
      } else if (st.phase === "reasoning_token" && st.detail) {
        // Keep the tail of the bot's thinking for its bubble.
        b.thought = (b.thought + st.detail).slice(-1500);
        scheduleFlush();
      } else if (st.phase === "token" && st.detail) {
        b.text += st.detail;
        if (b.mood !== "speaking") {
          b.mood = "speaking";
          // Tokens flowing = the bot is writing its answer (the text
          // itself stays hidden until its block lands at bot_done).
          b.activity = { phase: "writing", atMs: 0 };
        }
        scheduleFlush();
      } else if (st.phase === "segment_end") {
        const said = b.text.trim();
        if (said) b.narration = b.narration ? `${b.narration}\n\n${said}` : said;
        b.text = "";
        scheduleFlush();
      } else if (st.phase === "tool_call" || st.phase === "searching") {
        b.mood = "working";
        // The whisper's tier-2 source: the tool phase + its detail
        // (tool name at the head — statusWhisper.toolNameFromDetail).
        b.activity = { phase: st.phase, atMs: 0, detail: st.detail };
        scheduleFlush();
      } else if (st.phase === "thinking" || st.phase === "reasoning") {
        if (b.mood !== "speaking") {
          b.mood = "thinking";
          b.activity = { phase: st.phase, atMs: 0 };
        }
        scheduleFlush();
      } else if (st.phase === "bot_done") {
        b.mood = "happy";
        // The bot's turn is complete: stop its streaming caret (the
        // bubble itself stays until the whole turn resolves).
        b.done = true;
        scheduleFlush();
      }
    };
    try {
      const result = await apiMessageGroupStream(
        groupId,
        fullText,
        fromBotId || undefined,
        onStatus,
        sentAttachments.some(
          (a) => a.mime.startsWith("image/") || isVideoAttachmentMime(a.mime),
        )
          ? sentAttachments
              .filter(
                (a) => a.mime.startsWith("image/") || isVideoAttachmentMime(a.mime),
              )
              .map((a) =>
                isVideoAttachmentMime(a.mime)
                  ? {
                      mime: a.mime,
                      data_base64: a.dataUrl.split(",")[1] ?? "",
                      name: a.name,
                    }
                  : {
                      mime: a.mime,
                      data_base64: a.dataUrl.split(",")[1] ?? "",
                    },
              )
          : undefined,
        sendReplyToId,
      );
      // A4-H2: the group switched mid-turn — these replies belong to
      // the old group (they are persisted there); drop every append.
      if (gen !== groupGenRef.current) return;
      if (streamRaf !== null) window.cancelAnimationFrame(streamRaf);
      setStreamBots([]);
      // Snapshot each bot's live stream buffer into its persisted-shape
      // entry before the buffers are dropped: the plan/thought/narration
      // the user just watched would otherwise vanish at the end of the
      // turn and only come back on the next reload (which re-reads the
      // same fields from the persisted messages). Plan statuses are
      // narrowed to the persisted union, unknown ones become "pending"
      // (streamfe-design §2.3, persist-design §1.2). The union includes
      // the harness-recorded "failed", and a step's recorded reason
      // rides along in the snapshot below — narrowing either away
      // would silently rewrite a failed step into an untouched-looking
      // one at settle time.
      const PLAN_STATUSES = ["pending", "in_progress", "blocked", "done", "failed"] as const;
      const streamSnapshot = (botId: string) => {
        const buf = buffers.get(botId);
        if (!buf) return {};
        return {
          plan: buf.plan.length
            ? buf.plan.map((s) => ({
                text: s.text,
                status: (PLAN_STATUSES as readonly string[]).includes(s.status)
                  ? (s.status as (typeof PLAN_STATUSES)[number])
                  : ("pending" as const),
                ...(s.error ? { error: s.error } : {}),
              }))
            : undefined,
          thought: buf.thought || undefined,
          narration: buf.narration || undefined,
        };
      };
      const replyEntries: GroupMessage[] = result.replies.map((r) => ({
        id: uid(),
        bot_id: r.bot_id,
        bot_name: r.bot_name,
        text: r.reply,
        created_at: new Date().toISOString(),
        reactions: [],
        ...streamSnapshot(r.bot_id),
      }));
      // The chief's consolidated answer closes the turn (chief flow).
      if (
        result.chief &&
        !replyEntries.some(
          (e) => e.bot_id === result.chief!.bot_id && e.text === result.chief!.reply,
        )
      ) {
        replyEntries.push({
          id: uid(),
          bot_id: result.chief.bot_id,
          bot_name: result.chief.bot_name,
          text: result.chief.reply,
          created_at: new Date().toISOString(),
          reactions: [],
          ...streamSnapshot(result.chief.bot_id),
          // The badge follows only the explicit synthesis marker — the
          // chief flow's `delegated`, surfaced on the parsed result as
          // chief.synthesis — never bot_id === chief_bot_id, which also
          // matches the chief's direct, non-synthesis replies
          // (streamfe-design §2.3).
          synthesis: result.chief.synthesis,
        });
      }
      // Bot-to-bot DMs from this turn, as expandable handoff cards in
      // the exact transcript format the backend persists.
      const dmEntries: GroupMessage[] = result.newDms.map((d) => ({
        id: uid(),
        bot_id: "__dm__",
        bot_name: `\u{1F916} ${d.from_bot_name} \u2192 ${d.to_bot_name}`,
        text: `[dm:${d.id}] \u{1F4AC} Private DM (depth ${d.depth}): ${d.task.slice(0, 120)}`,
        created_at: new Date().toISOString(),
        reactions: [],
        dm_id: d.id,
      }));
      // P2.3: when the user stopped the turn, a bot whose partial
      // stream never became a settled reply (the backend filters
      // cancelled entries out of the result) keeps its text —
      // stamped incomplete instead of vanishing.
      const stoppedEntries: GroupMessage[] = [];
      if (stopRequestedRef.current) {
        const settledIds = new Set(replyEntries.map((e) => e.bot_id));
        for (const [botId, buf] of buffers) {
          if (settledIds.has(botId)) continue;
          const text = [buf.narration, buf.text]
            .filter((s) => s.trim())
            .join("\n\n");
          if (!text.trim()) continue;
          stoppedEntries.push({
            id: uid(),
            bot_id: botId,
            bot_name: buf.bot_name,
            text,
            created_at: new Date().toISOString(),
            reactions: [],
            ...streamSnapshot(botId),
            stopped: true,
          });
        }
      }
      setMessages((prev) => [
        ...prev,
        ...replyEntries,
        ...dmEntries,
        ...stoppedEntries,
      ]);
      onChanged?.();
      // A4-H3: the entries above carry fabricated local ids (the
      // message endpoint's reply JSON has no id — the backend's
      // persist_reply discards the persisted row), but reactions and
      // threading are keyed by the SERVER id. Reconcile against a
      // fresh detail fetch: this turn's tail adopts the server's
      // ids, so reactions work and replies join their thread without
      // waiting for a reload. Best-effort — on failure the local ids
      // stay until the next full load.
      void (async () => {
        try {
          const detail = await apiGetGroupDetail(groupId);
          if (gen !== groupGenRef.current) return;
          setMessages((prev) => {
            const start = prev.findIndex((m) => m.id === userEntry.id);
            if (start < 0) return prev;
            return adoptServerIds(prev, detail.messages, start);
          });
        } catch {
          /* fabricated ids remain until the next load() */
        }
      })();
    } catch (err) {
      if (streamRaf !== null) window.cancelAnimationFrame(streamRaf);
      // Busy rejection (429 "agent busy"): a turn is ALREADY running
      // for this group server-side — the group is working, not dead.
      // The optimistic user entry was never persisted (the turn lock
      // is taken before the incoming message is stored), so it comes
      // back out; the view enters remote-busy mode and the
      // revalidator polls the turn to completion, rendering its
      // replies in place. No error card.
      if (gen === groupGenRef.current && isAgentBusyError(err)) {
        setMessages((prev) => prev.filter((m) => m.id !== userEntry.id));
        // Bug A2: the revalidator OWNS the busy flag (see ChatView) —
        // setting the view flag directly here wedged the composer
        // busy forever when the turn ended before the status landed.
        if (revalidatorRef.current) {
          void revalidatorRef.current.noteExternalBusy();
        } else {
          setRemoteBusyBoth(true);
        }
        return;
      }
      // A4-H2: a stale turn's failure must not stamp the new group.
      if (gen === groupGenRef.current) {
        setStreamBots([]);
        // P2.3: an error mid-stream preserves whatever the bots had
        // already streamed, stamped as interrupted (the text is the
        // essential part; plan/thought snapshots are a settle-path
        // nicety that does not apply here).
        const partialEntries: GroupMessage[] = [];
        for (const [botId, buf] of buffers) {
          const text = [buf.narration, buf.text]
            .filter((s) => s.trim())
            .join("\n\n");
          if (!text.trim()) continue;
          partialEntries.push({
            id: uid(),
            bot_id: botId,
            bot_name: buf.bot_name,
            text,
            created_at: new Date().toISOString(),
            reactions: [],
            stopped: true,
          });
        }
        if (partialEntries.length > 0) {
          setMessages((prev) => [...prev, ...partialEntries]);
        }
        setSendError(err instanceof Error ? err.message : t("group.sendFailed"));
      }
    } finally {
      // A4-H2: when the turn went stale, the switch effect already
      // reset the new group's turn state — don't clobber it.
      if (gen === groupGenRef.current) {
        setSending(false);
        setReplyingNames([]);
      }
    }
  }, [input, sending, groupId, fromBotId, botById, members, replyTo, threadRootId, autoresize, onChanged, t, clearDraft, attachments, forcePinOnSend]);

  // `/` global shortcut → focus the composer (via boom:focus-composer).
  useEffect(() => {
    const focus = () => inputRef.current?.focus();
    window.addEventListener("boom:focus-composer", focus);
    return () => window.removeEventListener("boom:focus-composer", focus);
  }, []);

  // When the draft is restored (group switch), resize the textarea to fit.
  useEffect(() => {
    if (inputRef.current) autoresize(inputRef.current);
  }, [groupId, autoresize]);

  /** Insert the chosen member's @name at the mention position. */
  const insertMention = useCallback(
    (member: BotRef) => {
      setMention((prev) => {
        if (!prev) return prev;
        const el = inputRef.current;
        const caret = el?.selectionStart ?? input.length;
        const before = input.slice(0, prev.start);
        const after = input.slice(caret);
        const next = `${before}@${member.name} ${after}`;
        setInput(next);
        // Restore caret right after the inserted mention.
        requestAnimationFrame(() => {
          if (inputRef.current) {
            const pos = before.length + member.name.length + 2;
            inputRef.current.setSelectionRange(pos, pos);
            inputRef.current.focus();
            autoresize(inputRef.current);
          }
        });
        return null;
      });
    },
    [input, autoresize],
  );

  // The filtered + clamped mention list, shared by the keyboard
  // handler, the dropdown and the textarea's aria-activedescendant —
  // one source of truth so they can never disagree about which bot is
  // highlighted (the keyboard handler used to run its own inline
  // filter with an unclamped index: it could insert a different bot
  // than the one announced, or fall through to send() — wave-2 M5).
  const mentionFiltered = mention ? filterMentionMembers(members, mention.query) : [];
  const activeMention =
    mention && mentionFiltered.length > 0
      ? mentionFiltered[clampMentionIndex(mention.index, mentionFiltered.length)]
      : undefined;

  const handleKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    // Mention dropdown navigation takes over Enter/Tab/Escape/Arrows.
    if (mention) {
      const len = mentionFiltered.length;
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        if (len > 0) {
          const cur = clampMentionIndex(mention.index, len);
          const next =
            e.key === "ArrowDown" ? (cur + 1) % len : (cur - 1 + len) % len;
          setMention({ ...mention, index: next });
        }
        return;
      }
      if (e.key === "Enter" || e.key === "Tab") {
        e.preventDefault();
        if (activeMention) {
          insertMention(activeMention);
        } else {
          // Picker open but nothing matches: dismiss it — never fall
          // through to send() with the unfinished "@…" text.
          setMention(null);
        }
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        setMention(null);
        return;
      }
    }
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      void send();
    }
  };

  // Detect an @query before the caret and sync the picker. Runs on
  // typing AND on caret moves, so clicking back into an "@..." also
  // reopens the suggestions.
  const syncMention = (value: string, caret: number) => {
    const found = getMentionQuery(value, caret);
    if (found && members.length > 0) {
      // A query ending in whitespace whose trimmed text is exactly a
      // member's name is a COMPLETED mention, not a picker to (re)open:
      // after insertMention restores the caret behind "@Name ", the
      // select event lands here and the query regex (which allows
      // spaces) matched the finished token again — the dropdown
      // reopened and never closed (wave-2 baseline bug B).
      const trimmed = found.query.trim().toLowerCase();
      if (
        /\s$/.test(found.query) &&
        members.some((m) => m.name.toLowerCase() === trimmed)
      ) {
        setMention(null);
        return;
      }
      setMention((prev) => ({
        query: found.query,
        start: found.start,
        // Reset highlight when the query text changes.
        index: prev && prev.query === found.query ? prev.index : 0,
      }));
    } else {
      setMention(null);
    }
  };

  const handleInput = (e: React.ChangeEvent<HTMLTextAreaElement>) => {
    const next = e.target.value;
    setInput(next);
    autoresize(e.target);
    syncMention(next, e.target.selectionStart ?? next.length);
  };

  const handleSelect = (e: React.SyntheticEvent<HTMLTextAreaElement>) => {
    const el = e.currentTarget;
    syncMention(el.value, el.selectionStart ?? el.value.length);
  };

  const toggleReaction = useCallback(
    async (messageId: string, emoji: string) => {
      try {
        const reactions = await apiToggleReaction(groupId, messageId, emoji);
        setMessages((prev) =>
          prev.map((m) => (m.id === messageId ? { ...m, reactions } : m)),
        );
      } catch (err) {
        // Reaction failure is non-fatal; the message stays as-is. In
        // the read-only era the server refuses with group_read_only —
        // surface the localized notice instead of failing silently.
        if (isGroupReadOnlyError(err)) showReadOnlyNotice();
      }
    },
    [groupId, showReadOnlyNotice],
  );

  // Replying would feed the (disabled) composer, so the reply action
  // now just explains the read-only state.
  const startReply = useCallback(() => {
    showReadOnlyNotice();
  }, [showReadOnlyNotice]);

  // Who will actually receive the current draft, mirroring the backend's
  // dispatch order (send-as fan-out > @mentions > chief triage). Shown as
  // a hint above the composer so routing is never a surprise.
  const audience = useMemo(
    () =>
      deriveGroupAudience({
        fromBotId: fromBotId || null,
        text: input,
        members,
        chiefBotId: group?.chief_bot_id,
      }),
    [fromBotId, input, members, group],
  );
  const audienceHint =
    !input.trim() && !fromBotId
      ? null
      : audience.kind === "chief"
        ? t("group.audienceChief").replace("{name}", audience.chief.name)
        : audience.kind === "mentions"
          ? t("group.audienceMentions").replace(
              "{names}",
              audience.targets.map((x) => x.name).join(", "),
            )
          : audience.kind === "fanout"
            ? t("group.audienceFanout")
            : null;
  // Memoised: without this, audienceHasIgnoredMentions (and its
  // findMentions scan, in the fan-out branch) re-ran on every render —
  // including every streamed-frame flush — even when audience/input/
  // members were unchanged.
  // Status level: watch member browsers so the header Monitor button
  // can show a dot while any member is browsing. Opening the panel is
  // the user's call (ambient signal, deliberate access).
  const memberIdsKey = members.map((m) => m.id).join(",");
  useEffect(() => {
    if (!memberIdsKey) return;
    const ids = memberIdsKey.split(",");
    let cancelled = false;
    const pollBrowser = async () => {
      try {
        const status = await getBrowserStatus();
        if (cancelled) return;
        const entry =
          status.bots.find(
            (b) => ids.includes(b.bot_id) && b.tier !== "cold" && !!b.last_url,
          ) ?? null;
        setBrowsingBotId(entry?.bot_id ?? null);
      } catch {
        // Browser pool is optional; silence is fine.
      }
    };
    void pollBrowser();
    const timer = setInterval(() => void pollBrowser(), 8000);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [memberIdsKey]);

  const mentionsIgnored = useMemo(
    () => audienceHasIgnoredMentions(audience, input, members),
    [audience, input, members],
  );

  return (
    <section ref={viewRootRef} className="chat-view group-view relative" aria-label={`${t("group.chat")} ${group?.name ?? ""}`}>
      {/* Command header: identity, coordinator and live mission state. */}
      {/* P3.3: Tauri drag region (deep — avatar stack + name/status stay
          drag-enabled; interactive children opt out with "false"). */}
      <header className="tc-header group-command-header" data-tauri-drag-region="deep">
        <div className="group-command-identity">
          <div className="group-command-avatar">
            <MemberAvatarStack bots={members} size={38} chiefId={group?.chief_bot_id ?? undefined} />
          </div>
          <div className="tc-header-meta group-command-meta">
            <div className="group-command-title-row">
              <div className="tc-header-name">{group?.name ?? "Group"}</div>
              {chief && (
                <span className="group-chief-pill" title={t("group.chiefTitle")}>
                  <Crown size={11} aria-hidden="true" /> {chief.name}
                </span>
              )}
            </div>
            <div className="tc-header-status">
              <span className={`tc-online-dot${busy || streamBots.length > 0 ? " is-live" : ""}`} aria-hidden="true" />
              <span>
                {t("group.teamWorkspace")} ·{" "}
                {t(members.length === 1 ? "group.memberCountOne" : "group.memberCount", {
                  count: members.length,
                })}
              </span>
              {(busy || streamBots.length > 0) && (
                <span className="group-live-label">
                  {t("group.workingCount", {
                    count: streamBots.length || replyingNames.length,
                  })}
                </span>
              )}
            </div>
          </div>
        </div>
        <div className="group-command-actions">
          {/* UI Slim S3 (G14): the header model pill — the group's
              acting model is the active provider's (the group view's
              BotRef carries no per-bot pin), same switcher as the DM. */}
          <HeaderModelPill
            onManageAccounts={() => onOpenSettingsSection?.("providers")}
          />
          {/* UI Slim S3 (G11): the mission status pill is gone from the
              header — it duplicated the inspector's Live status
              verbatim. Live status now lives in the inspector (opened
              via Members below); the header keeps avatar stack + name
              + chief pill + Monitor/Members/trash (+ the model pill). */}
          <button data-tauri-drag-region="false"
            type="button"
            onClick={() => {
              const target = browsingBotId ?? group?.chief_bot_id ?? members[0]?.id;
              if (!target) return;
              if (browserBotId !== null) {
                setBrowserBotId(null);
              } else {
                setBrowserMode("side");
                setBrowserBotId(target);
              }
            }}
            aria-pressed={browserBotId !== null}
            aria-label={t("browserView.title")}
            title={t("browserView.title")}
            className="group-header-icon-button"
          >
            <span className="relative inline-flex">
              <Monitor size={16} aria-hidden="true" />
              {browsingBotId && browserBotId === null && (
                <span className="absolute -right-1 -top-1 h-2 w-2 rounded-full bg-emerald-400" aria-hidden="true" />
              )}
            </span>
          </button>
          <button data-tauri-drag-region="false"
            type="button"
            onClick={exportTranscript}
            disabled={messages.length === 0}
            aria-label={t("group.exportTranscript")}
            title={t("group.exportTranscript")}
            className="group-header-icon-button"
          >
            <Download size={16} aria-hidden="true" />
          </button>
          <button data-tauri-drag-region="false"
            type="button"
            ref={membersToggleRef}
            onClick={() => setMembersOpen((v) => !v)}
            aria-expanded={membersOpen}
            aria-label={t("group.toggleMembersPanel")}
            className={`group-header-button group-members-pill${membersOpen ? " is-active" : ""}`}
          >
            <PanelRight size={14} aria-hidden="true" />
            <span>{t("group.members")}</span>
            <span aria-hidden="true">·</span>
            <span>{members.length}</span>
          </button>
          <button data-tauri-drag-region="false"
            type="button"
            onClick={() => setConfirmDelete(true)}
            aria-label={t("group.deleteGroup")}
            title={t("group.deleteGroup")}
            className="group-header-icon-button"
          >
            <Trash2 size={16} aria-hidden="true" />
          </button>
        </div>
      </header>

      <div className="group-workspace">
        <div className="group-conversation">
      {/* Group sunset: fixed read-only banner with the two ways
          forward — continue 1:1 with a member bot, or hide the
          group from the sidebar. */}
      <div className="group-readonly-banner" role="note">
        <Lock size={14} aria-hidden="true" className="group-readonly-banner-icon" />
        <span className="group-readonly-banner-text">{t("group.readOnly.banner")}</span>
        <span className="group-readonly-banner-actions">
          <button
            type="button"
            className="group-readonly-banner-btn is-primary"
            onClick={() => setContinueOpen(true)}
          >
            {t("group.readOnly.continueWithBot")}
          </button>
          <button
            type="button"
            className="group-readonly-banner-btn"
            onClick={() => void hideFromSidebar()}
            disabled={hiding}
          >
            <EyeOff size={13} aria-hidden="true" />
            {t("group.readOnly.hideFromSidebar")}
          </button>
        </span>
      </div>
      {notice && (
        <div className="group-readonly-notice" role="status">
          <span>{notice}</span>
          <button
            type="button"
            className="group-readonly-notice-close"
            aria-label={t("group.close")}
            onClick={() => setNotice(null)}
          >
            <X size={13} aria-hidden="true" />
          </button>
        </div>
      )}
      {/* Messages. */}
      <div className="chat-scroll-anchor">
      <div className="chat-messages group-doc-list" ref={listRef} onScroll={handleScroll} role="log" aria-live="polite" aria-label={t("group.groupMessages")} style={restoringScroll ? { visibility: "hidden" } : undefined}>
        <div key={groupId} ref={columnSwitchRef} className="gc-column group-doc-column">
        {threadRootId && (
          <div className="group-thread-bar">
            <button
              type="button"
              className="group-thread-back"
              onClick={() => setThreadRootId(null)}
            >
              <ArrowLeft size={13} aria-hidden="true" />
              {t("group.backToGroup")}
            </button>
            <span className="group-thread-title">
              {t("group.thread")}
              {threadRoot
                ? ` · ${threadRoot.bot_id === "" ? t("group.you") : threadRoot.bot_name}`
                : ""}
            </span>
          </div>
        )}
        {loading && (
          <div role="status" aria-busy="true" aria-label={t("group.loadingMessages")}>
            {[0, 1, 2].map((i) => (
              <div key={i} className="gc-row gc-row-bot" aria-hidden="true">
                <div className="gc-avatar"><div className="h-[34px] w-[34px] animate-pulse rounded-full bg-[var(--surface-2)]" /></div>
                <div className="gc-main" style={{ gap: 8 }}>
                  <div className="h-3 w-24 animate-pulse rounded bg-[var(--surface-2)]" />
                  <div className="h-10 w-3/4 animate-pulse rounded bg-[var(--surface-2)]" />
                </div>
              </div>
            ))}
          </div>
        )}

        {!loading && error && (
          <div className="error-card" role="alert">
            <p className="error-text">{error}</p>
            <button type="button" className="retry-button" onClick={() => void load()}>
              <RefreshCw size={14} /> {t("group.retry")}
            </button>
          </div>
        )}

        {!loading && !error && messages.length === 0 && (
          <GroupOnboardingEmpty
            variant="empty-chat"
            groupName={group?.name}
            members={members}
            chiefBotId={group?.chief_bot_id}
            botCount={members.length}
          />
        )}

        {!loading && !error && visibleMessages.map((m, msgIdx) => {
          // Centered day stamp when the local
          // calendar day changes between consecutive visible messages.
          // Rendered as the row's first child in every branch below.
          const msgTs = Date.parse(m.created_at);
          const prevMsgTs =
            msgIdx > 0 ? Date.parse(visibleMessages[msgIdx - 1].created_at) : Number.NaN;
          const showDaySep =
            Number.isFinite(msgTs) &&
            msgTs > 0 &&
            (msgIdx === 0 || !sameLocalDay(prevMsgTs, msgTs));
          const daySep = showDaySep ? <DaySeparator ts={msgTs} /> : null;
          // DM handoff events render as a collapsed card, not a chat
          // bubble. Discriminator: the persisted `dm_id` field, or the
          // legacy "__dm__" marker row (persist-design §5). The card is
          // fed from the persisted message itself (not live turn state),
          // so it renders identically after a reload; when only `dm_id`
          // survived, the marker the card parses is rebuilt from it.
          if (m.bot_id === "__dm__" || m.dm_id) {
            return (
              <div key={m.id} data-mid={m.id} className="msg-row">
                {m.id === unseenCoordination.firstId ? (
                  <div className="chat-unread-divider group-coord-divider" role="separator">
                    {t("group.newCoordination")}
                  </div>
                ) : (
                  m.id === firstUnreadId && (
                    <div className="chat-unread-divider" role="separator">
                      {t("chat.unreadDivider")}
                    </div>
                  )
                )}
                {daySep}
                <DmHandoffCard
                  groupId={groupId}
                  message={
                    m.dm_id && !m.text.startsWith("[dm:")
                      ? { ...m, text: `[dm:${m.dm_id}] ${m.text}` }
                      : m
                  }
                />
              </div>
            );
          }
          // System entries (SSE handoff notices, local slash-command
          // output) are notices, not a bot speaking: no avatar, no name
          // header, no reply/reaction toolbar (streamfe-design §3.2).
          if (m.bot_id === "system") {
            const handoff = parseHandoffNotice(m.text);
            return (
              <div key={m.id} data-mid={m.id} className="msg-row">
                {m.id === unseenCoordination.firstId ? (
                  <div className="chat-unread-divider group-coord-divider" role="separator">
                    {t("group.newCoordination")}
                  </div>
                ) : (
                  m.id === firstUnreadId && (
                    <div className="chat-unread-divider" role="separator">
                      {t("chat.unreadDivider")}
                    </div>
                  )
                )}
                {daySep}
                {handoff ? (
                  <div className="group-coord-row" role="note">
                    <MessagesSquare size={13} aria-hidden="true" />
                    <span className="group-coord-text">
                      {t("group.coordinationMessaged", handoff)}
                    </span>
                    {formatSmartTime(m.created_at) && (
                      <span className="group-time" title={formatFullTime(m.created_at)}>
                        {formatSmartTime(m.created_at)}
                      </span>
                    )}
                  </div>
                ) : (
                  <div className="group-notice-row" role="note">
                    <GroupMessageBody text={m.text} members={members} markdown />
                  </div>
                )}
              </div>
            );
          }
          const isYou = m.bot_id === "";
          const ref = botById.get(m.bot_id);
          const ts = formatSmartTime(m.created_at);
          const fullTs = formatFullTime(m.created_at);
          const targetName = isYou ? t("group.you") : m.bot_name;
          // Wave S4 (G13): a row continuing the previous row's sender
          // (no card/system row and no unread divider between) joins
          // its same-sender stack — CSS pulls it up to the 4px
          // in-stack gap. Attribution is untouched: bot rows keep
          // their speaker head either way.
          const prevMsg = msgIdx > 0 ? visibleMessages[msgIdx - 1] : undefined;
          const stacked =
            !!prevMsg &&
            !showDaySep &&
            prevMsg.bot_id === m.bot_id &&
            prevMsg.bot_id !== "__dm__" &&
            !prevMsg.dm_id &&
            m.id !== firstUnreadId &&
            m.id !== unseenCoordination.firstId;
          return (
            <div key={m.id} data-mid={m.id} className={`msg-row${isYou ? " msg-row--you" : ""}${stacked ? " msg-row--stacked" : ""}`}>
              {m.id === firstUnreadId && (
                <div className="chat-unread-divider" role="separator">
                  {t("chat.unreadDivider")}
                </div>
              )}
              {daySep}
              {/* Hover actions: reply + quick reactions. */}
              <div className="msg-actions" role="toolbar" aria-label={t("group.messageActions")}>
                <button
                  type="button"
                  className="msg-action-btn"
                  title={t("group.replyToNamed", { name: targetName })}
                  aria-label={t("group.replyToNamed", { name: targetName })}
                  onClick={() => startReply()}
                >
                  <MessageSquareReply size={13} />
                </button>
                {QUICK_EMOJIS.slice(0, 3).map((emoji) => (
                  <button
                    key={emoji}
                    type="button"
                    className="msg-action-btn group-emoji-btn"
                    title={t("group.reactWithEmoji", { emoji })}
                    aria-label={t("group.reactWithEmoji", { emoji })}
                    onClick={() => void toggleReaction(m.id, emoji)}
                  >
                    {emoji}
                  </button>
                ))}
                {/* Feedback (like/dislike): only bot replies whose id
                    is a persisted server id (bmsg_…, adopted by
                    adoptServerIds or loaded from detail) — local uid()
                    rows have no server identity yet. */}
                {!isYou &&
                  m.bot_id !== "system" &&
                  m.bot_id !== "__dm__" &&
                  !m.stopped &&
                  isPersistedGroupMessageId(m.id) && (
                    <MessageFeedbackButtons
                      messageId={m.id}
                      buttonClassName="msg-action-btn"
                      errorClassName="msg-feedback-error"
                    />
                  )}
              </div>
              <div className={`msg-appear gc-row ${isYou ? "gc-row-user" : "gc-row-bot"}`}>
                {!isYou && (
                  <div className="gc-avatar">
                    <BotAvatar
                      botId={m.bot_id} avatarVariant={ref?.avatar_variant} color={ref?.avatar_color ?? undefined}
                      name={m.bot_name}
                      emoji={ref?.avatar_emoji}
                      size={34}
                      status="online"
                    />
                  </div>
                )}
                <div className="gc-main">
                  <div className="group-speaker-head">
                    <span
                      className="group-speaker-name"
                      style={
                        !isYou && m.bot_id !== "system" && m.bot_id !== "__dm__"
                          ? { color: identityFor(m.bot_id).text }
                          : undefined
                      }
                    >
                      {isYou ? t("group.you") : m.bot_name}
                    </span>
                    {!isYou && group?.chief_bot_id === m.bot_id && (
                      <span className="group-chief-badge" title={t("group.chiefTitle")}>
                        <Crown size={10} aria-hidden="true" /> {t("group.chief")}
                      </span>
                    )}
                    {m.synthesis === true && (
                      <span className="group-synthesis-badge" title={t("group.synthesis")}>
                        <Crown size={10} aria-hidden="true" /> {t("group.synthesis")}
                      </span>
                    )}
                    {ts && (
                      <span className="group-speaker-time" title={fullTs} aria-label={`${t("group.sentAt")} ${fullTs}`}>
                        {ts}
                      </span>
                    )}
                  </div>
                  <div className={`gc-bubble ${isYou ? "gc-bubble-user" : "gc-bubble-bot"}`}>
                    {/* Persisted stream trace of the turn that produced
                        this message, in the live bubble's order
                        (plan → thought → narration → text) so the layout
                        does not jump when the stream bubble is replaced
                        by the persisted message (streamfe-design §2.1). */}
                    {!isYou && (m.plan?.length || m.thought || m.narration) ? (
                      <GroupMessageStreamExtras message={m} />
                    ) : null}
                    {m.reply_to_id && messageById.has(m.reply_to_id) && (
                      <button
                        type="button"
                        className="group-reply-chip"
                        onClick={() => setThreadRootId(rootOf(m))}
                      >
                        <Reply size={11} aria-hidden="true" />
                        <span>
                          {messageById.get(m.reply_to_id)!.bot_id === ""
                            ? t("group.you")
                            : messageById.get(m.reply_to_id)!.bot_name}
                          :{" "}
                          {messageById
                            .get(m.reply_to_id)!
                            .text.replace(/\n/g, " ")
                            .slice(0, 80)}
                        </span>
                      </button>
                    )}
                    <GroupVoiceMemos attachments={m.attachments} />
                    <GroupMessageBody text={m.text} members={members} markdown={!isYou} />
                    {m.stopped && (
                      <div className="gc-incomplete">
                        {t("chat.stoppedIncomplete")}
                      </div>
                    )}
                    {m.images && m.images.length > 0 && (
                      <div className="mt-1.5 flex flex-wrap gap-1.5">
                        {m.images.map((src, i) => (
                          <img
                            key={i}
                            src={src}
                            alt=""
                            className="max-h-48 rounded-lg border border-[var(--border)]"
                          />
                        ))}
                      </div>
                    )}
                  </div>
                  {m.reactions.length > 0 && (
                    <div className="group-reactions" aria-label={t("group.reactions")}>
                      {m.reactions.map((r) => (
                        <button
                          key={r.emoji}
                          type="button"
                          className={`group-reaction-chip${r.reacted ? " reacted" : ""}`}
                          title={r.reacted ? t("group.removeReaction") : t("group.addReaction")}
                          onClick={() => void toggleReaction(m.id, r.emoji)}
                        >
                          <span aria-hidden="true">{r.emoji}</span>
                          <span className="group-reaction-count">{r.count}</span>
                        </button>
                      ))}
                    </div>
                  )}
                </div>
              </div>
            </div>
          );
        })}

        {streamBots.map((b) => {
          const ref = botById.get(b.bot_id);
          return (
            <div key={b.bot_id} className="msg-row">
              <div className="msg-appear gc-row gc-row-bot">
                <div
                  className={`gc-avatar${
                    !b.done && (b.mood === "working" || b.mood === "thinking")
                      ? " gc-avatar-working"
                      : !b.done && (b.mood === "speaking" || b.mood === "streaming")
                        ? " gc-avatar-speaking"
                        : ""
                  }`}
                >
                  <BotAvatar
                    botId={b.bot_id}
                    avatarVariant={ref?.avatar_variant}
                    color={ref?.avatar_color ?? undefined}
                    name={b.bot_name}
                    emoji={ref?.avatar_emoji}
                    size={34}
                    status={b.mood as React.ComponentProps<typeof BotAvatar>["status"]}
                  />
                </div>
                <div className="gc-main">
                  <div className="group-speaker-head">
                    <span
                      className="group-speaker-name"
                      style={{ color: identityFor(b.bot_id).text }}
                    >
                      {b.bot_name}
                    </span>
                    {group?.chief_bot_id === b.bot_id && (
                      <span className="group-chief-badge" title={t("group.chiefTitle")}>
                        <Crown size={10} aria-hidden="true" /> {t("group.chief")}
                      </span>
                    )}
                  </div>
                  <div className="gc-bubble gc-bubble-bot">
                    {(() => {
                      // Live row: the status whisper (plan step →
                      // current tool → generic-delayed, the shared
                      // statusWhisper derivation) PLUS the bot's
                      // completed answer segments as they land
                      // (desktop-polish — the Wave 1 no-live-text rule
                      // is reverted here as in ChatView: only safely
                      // complete blocks render, the partial tail stays
                      // hidden). The full buffered answer (sealed
                      // narration + final text) still lands as one
                      // block when the bot's own turn ends (bot_done);
                      // the persisted reply replaces the row at group
                      // settle, as before. Thought stays off the live
                      // row entirely (it remains on the persisted
                      // message as an extra).
                      const full = [b.narration, b.text]
                        .filter((s2) => s2.trim())
                        .join("\n\n");
                      const clean = full.replace(/\[HANDOFF:@[^\]]+\]\s*/g, "");
                      if (b.done) {
                        return clean ? (
                          <GroupMessageBody
                            text={closePartialMarkdown(clean)}
                            members={members}
                            markdown
                          />
                        ) : null;
                      }
                      const whisper = deriveWhisper(
                        {
                          plan: b.plan,
                          steps: b.activity ? [b.activity] : [],
                        },
                        t,
                      );
                      const doneCount = b.plan.filter(
                        (s2) => s2.status === "done",
                      ).length;
                      const liveSegs = splitRevealedSegments(clean).revealed;
                      return (
                        <>
                          <StatusWhisperLine
                            whisper={whisper}
                            count={
                              b.plan.length > 0
                                ? `${doneCount}/${b.plan.length}`
                                : undefined
                            }
                          />
                          {liveSegs.length > 0 && (
                            <div className="gc-streaming">
                              {liveSegs.map((seg, i) => (
                                <GroupMessageBody
                                  key={i}
                                  text={closePartialMarkdown(seg)}
                                  members={members}
                                  markdown
                                />
                              ))}
                            </div>
                          )}
                        </>
                      );
                    })()}
                  </div>
                </div>
              </div>
            </div>
          );
        })}

        {sending && streamBots.length === 0 && (
          <div className="gc-row gc-row-bot">
            {/* Wave 1: the pre-stream row carries the same single
                indicator as the per-bot stream rows — the status
                whisper. When the user @mentioned specific bots the
                backend routes straight to them, so naming them is a
                specific (immediate) status; otherwise the generic
                group phrase, delayed like every generic whisper.
                (Replaces the ThinkingDots bouncing-dot row.) */}
            <div className="gc-avatar" aria-hidden="true">
              <MemberAvatarStack bots={members} size={34} />
            </div>
            <div className="gc-main">
              <div className="group-speaker-head">
                <span className="group-speaker-name">{group?.name ?? "Group"}</span>
              </div>
              <StatusWhisperLine
                whisper={
                  replyingNames.length > 0
                    ? {
                        text: `${replyingNames.map((n) => `@${n}`).join(", ")} ${
                          replyingNames.length === 1
                            ? t("group.typingOne")
                            : t("group.typingMany")
                        }`,
                        specific: true,
                      }
                    : { text: t("group.typingDefault"), specific: false }
                }
              />
            </div>
          </div>
        )}

        <div ref={bottomRef} aria-hidden="true" />
        </div>
      </div>
      {!scrollPinned && unseenCoordination.count > 0 && (
        <button
          type="button"
          className="group-relay-pill"
          onClick={jumpToCoordination}
          aria-label={t("group.relayCoordination", { count: unseenCoordination.count })}
          title={t("group.relayCoordination", { count: unseenCoordination.count })}
        >
          <MessagesSquare size={13} aria-hidden="true" />
          <span>{t("group.relayCoordination", { count: unseenCoordination.count })}</span>
        </button>
      )}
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

      {sendError && (
        <div className="mx-4 mb-2 rounded border border-[var(--border)] bg-[var(--surface)] px-3 py-2 text-sm text-[var(--text)]" role="alert">
          {sendError}
        </div>
      )}

      {/* Wave 1, item 2: the P2.4 aggregation line ("N bots working…"
          for ≥3 bots past 10s) is REMOVED — it was a second working
          indicator stacked on top of the per-bot whispers. The
          transcript now has exactly one indicator family: each
          working bot's own status whisper row. */}

      {/* NO approval/secret/draft cards inside the group
          (the group rule). A member bot parked on a
          broker/consent decision or a needs-human ticket gets ONE
          compact pointer line naming the bot; the decision itself
          lives in that bot's DM, whose ApprovalCard polls the same
          endpoints globally and decides by id — see
          GroupDecisionPointer for the reachability trace. */}
      <GroupDecisionPointer members={members} onOpenBot={onOpenBot} />

      {/* Composer: reply quote bar + send-as selector + pill input + @mention popup. */}

      <div className="tc-composer-wrap">
        {audienceHint && (
          <div className="group-audience-hint" role="status">
            <SendHorizonal size={12} aria-hidden="true" />
            <span>{audienceHint}</span>
            {mentionsIgnored && (
              <span className="group-audience-warning">{t("group.audienceIgnoredMentions")}</span>
            )}
          </div>
        )}
        {replyTo && (
          <div className="group-quote-bar" role="note" aria-label={t("group.replyingToLabel")}>
            <div className="group-quote-bar-main">
              <span className="group-quote-bar-label">{t("group.replyingTo")} {replyTo.botName}</span>
              <span className="group-quote-bar-text">
                {replyTo.text.replace(/\n/g, " ").slice(0, 120)}
                {replyTo.text.length > 120 ? "…" : ""}
              </span>
            </div>
            <button
              type="button"
              className="group-quote-bar-close"
              aria-label={t("group.cancelReply")}
              onClick={() => setReplyTo(null)}
            >
              <X size={14} />
            </button>
          </div>
        )}
      {attachments.length > 0 && (
        <div className="gc-attachments">
          {attachments.map((a) => (
            <span key={a.id} className="gc-attachment">
              {isVideoAttachmentMime(a.mime) ? (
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
                ×
              </button>
            </span>
          ))}
        </div>
      )}
      <form
        className={`tc-composer${sentPulse ? " gc-sent" : ""}`}
        onSubmit={(e) => {
          e.preventDefault();
          void send();
        }}
      >
        <input
          ref={attachInputRef}
          type="file"
          className="hidden"
          multiple
          accept="image/png,image/jpeg,image/webp,image/gif,video/mp4,video/webm,video/quicktime,.mp4,.webm,.mov"
          onChange={(e) => {
            const files = Array.from(e.target.files ?? []);
            e.target.value = "";
            if (files.length > 0) addImageFiles(files);
          }}
        />
        <button
          type="button"
          className="flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-[var(--surface-2)] text-[var(--muted)] hover:text-[var(--text)]"
          aria-label={t("composer.addFile")}
          title={t("composer.addFile")}
          onClick={() => attachInputRef.current?.click()}
          disabled
        >
          <ImagePlus size={18} aria-hidden="true" />
        </button>
        <div className="tc-input-wrap">
          <textarea
            ref={inputRef}
            className={`tc-input${rotatingPh.fading ? " ph-fade" : ""}`}
            rows={1}
            value={input}
            onChange={handleInput}
            onSelect={handleSelect}
            onKeyDown={handleKeyDown}
            placeholder={t("group.readOnly.composerNote")}
            disabled
            aria-label={t("group.messageInput")}
            role="combobox"
            aria-expanded={activeMention !== undefined}
            aria-autocomplete="list"
            aria-controls={activeMention ? "group-mention-listbox" : undefined}
            aria-activedescendant={
              mention && activeMention ? `group-mention-listbox-option-${activeMention.id}` : undefined
            }
          />
          {mention && (
            <MentionDropdown
              members={members}
              query={mention.query}
              selectedIndex={clampMentionIndex(
                mention.index,
                Math.max(mentionFiltered.length, 1),
              )}
              chiefId={group?.chief_bot_id}
              onSelect={insertMention}
              onHover={(i) => setMention({ ...mention, index: i })}
            />
          )}
        </div>
        {busy ? (
          <button
            type="button"
            className="tc-send tc-stop"
            onClick={() => {
              // Bug A9: mark the turn user-stopped ONLY when the
              // server actually signalled a turn — setting the flag
              // unconditionally mislabeled turns whose cancel landed
              // in the startup window (cancelled: false) and stamped
              // their partials as stopped at settle time.
              void cancelTurn({ group_id: groupId }).then((cancelled) => {
                if (cancelled) stopRequestedRef.current = true;
              });
            }}
            aria-label={t("chat.stop")}
            title={t("chat.stop")}
          >
            <Square size={14} aria-hidden="true" />
          </button>
        ) : (
          <button type="submit" className="tc-send" disabled aria-label={t("group.sendMessage")}>
            <SendHorizonal size={18} />
          </button>
        )}
      </form>
      </div>

        </div>

        {browserBotId !== null && (
          <BrowserViewPanel
            key={browserBotId}
            botId={browserBotId}
            botName={members.find((m) => m.id === browserBotId)?.name ?? browserBotId}
            mode={browserMode}
            onModeChange={setBrowserMode}
            onClose={() => setBrowserBotId(null)}
          />
        )}

        {membersOpen && group && (
          <aside className="group-inspector" aria-label={t("group.overviewTitle")}>
            <div className="group-inspector-head">
              <div>
                <div className="group-inspector-eyebrow">{t("group.teamWorkspace")}</div>
                <h2>{t("group.overviewTitle")}</h2>
              </div>
              <button
                type="button"
                ref={inspectorCloseRef}
                className="group-inspector-close"
                onClick={() => setMembersOpen(false)}
                aria-label={t("group.close")}
                title={t("group.close")}
              >
                <X size={15} aria-hidden="true" />
              </button>
            </div>

            <section className="group-live-status" aria-label={t("group.liveStatus")}>
              <div className="group-inspector-section-head">
                <h3>{t("group.liveStatus")}</h3>
                <span className={`group-live-count${streamBots.length > 0 ? " is-live" : ""}`}>
                  <span aria-hidden="true" /> {t("group.activeCount", { count: streamBots.length })}
                </span>
              </div>
              <div className="group-live-status-line">
                <span className="group-live-orb" aria-hidden="true" />
                <span>{busy || streamBots.length > 0 ? t("group.missionWorking") : t("group.missionReady")}</span>
              </div>
              {chief && (
                <div className="group-coordinator">
                  <BotAvatar
                    botId={chief.id}
                    avatarVariant={chief.avatar_variant}
                    color={chief.avatar_color ?? undefined}
                    name={chief.name}
                    emoji={chief.avatar_emoji}
                    size={38}
                    status={workingBotIds.has(chief.id) ? "working" : "idle"}
                  />
                  <div className="group-coordinator-main">
                    <span>{t("group.chief")}</span>
                    <strong>{chief.name}</strong>
                  </div>
                  <button
                    type="button"
                    className="group-mention-button"
                    onClick={showReadOnlyNotice}
                    title={t("group.mentionChief")}
                  >
                    <AtSign size={13} aria-hidden="true" /> {t("group.mentionChief")}
                  </button>
                </div>
              )}
              {streamBots.length > 0 && (
                <div className="group-live-list">
                  {streamBots.map((b) => {
                    const done = b.plan.filter((s) => s.status === "done").length;
                    return (
                      <div key={b.bot_id} className="group-live-row">
                        <BotAvatar
                          botId={b.bot_id}
                          avatarVariant={botById.get(b.bot_id)?.avatar_variant}
                          color={botById.get(b.bot_id)?.avatar_color ?? undefined}
                          name={b.bot_name}
                          emoji={botById.get(b.bot_id)?.avatar_emoji}
                          size={28}
                          status={b.mood as React.ComponentProps<typeof BotAvatar>["status"]}
                        />
                        <div>
                          <strong>{b.bot_name}</strong>
                          <span>
                            {b.plan.length > 0
                              ? `${done}/${b.plan.length} · ${humanizeRailText(b.narration || b.text || t("group.workingNow"), railLabels).replace(/\n/g, " ").slice(0, 72)}`
                              : humanizeRailText(b.narration || b.text || t("group.workingNow"), railLabels).replace(/\n/g, " ").slice(0, 72)}
                          </span>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
              {streamBots.length === 0 && (
                <p className="group-live-idle">{t("group.nobodyWorking")}</p>
              )}
            </section>

            <section className="group-inspector-section" aria-label={t("group.members")}>
              <div className="group-inspector-section-head">
                <h3>{t("group.members")}</h3>
                <span>{members.length}/6</span>
              </div>
              {members.length === 0 ? (
                <p className="group-inspector-empty">{t("group.noMembersYet")}</p>
              ) : (
                <ul className="group-member-list">
                  {members.map((m) => {
                    const working = workingBotIds.has(m.id);
                    return (
                      <li
                        key={m.id}
                        className={`group-member-row${working ? " is-working" : ""}`}
                        style={botIdentityVars(identityFor(m.id))}
                      >
                        <BotAvatar
                          botId={m.id}
                          avatarVariant={m.avatar_variant}
                          color={m.avatar_color ?? undefined}
                          name={m.name}
                          emoji={m.avatar_emoji}
                          size={36}
                          status={working ? "working" : "idle"}
                        />
                        <div className="group-member-main">
                          <div className="group-member-name-row">
                            <span style={{ color: identityFor(m.id).text }}>{m.name}</span>
                            {group.chief_bot_id === m.id && (
                              <span className="group-chief-badge" title={t("group.chiefTitle")}>
                                <Crown size={10} aria-hidden="true" /> {t("group.chief")}
                              </span>
                            )}
                          </div>
                          <span className="group-member-state">
                            {working ? t("group.workingNow") : t("group.ready")}
                          </span>
                        </div>
                        {/* Read-only: the only per-member action left
                            is mentioning, which now just explains the
                            read-only state. Chief/remove administration
                            is gone with the sunset. */}
                        <div className="group-member-actions">
                          <button
                            type="button"
                            onClick={showReadOnlyNotice}
                            aria-label={t("group.mentionBotNamed", { name: m.name })}
                            title={t("group.mentionBotNamed", { name: m.name })}
                          >
                            <AtSign size={14} aria-hidden="true" />
                          </button>
                        </div>
                      </li>
                    );
                  })}
                </ul>
              )}
            </section>

          </aside>
        )}
      </div>

      {continueOpen && (
        <div
          className="group-continue-overlay fade-in"
          role="dialog"
          aria-modal="true"
          aria-label={t("group.readOnly.pickerTitle")}
          onClick={() => setContinueOpen(false)}
        >
          <div className="group-continue-panel dialog-pop-in" onClick={(e) => e.stopPropagation()}>
            <div className="group-continue-head">
              <h3>{t("group.readOnly.pickerTitle")}</h3>
              <button
                type="button"
                className="group-continue-close"
                aria-label={t("group.close")}
                onClick={() => setContinueOpen(false)}
              >
                <X size={15} aria-hidden="true" />
              </button>
            </div>
            <p className="group-continue-hint">{t("group.readOnly.pickerHint")}</p>
            {notice && (
              <p className="group-continue-error" role="alert">{notice}</p>
            )}
            <ul className="group-continue-list">
              {members.map((m) => (
                <li key={m.id}>
                  <button
                    type="button"
                    className="group-continue-item"
                    disabled={continuingId !== null}
                    onClick={() => void continueWithBot(m.id)}
                  >
                    <BotAvatar
                      botId={m.id}
                      avatarVariant={m.avatar_variant}
                      color={m.avatar_color ?? undefined}
                      name={m.name}
                      emoji={m.avatar_emoji}
                      size={32}
                      status="idle"
                    />
                    <span className="group-continue-name">{m.name}</span>
                    {group?.chief_bot_id === m.id && (
                      <span className="group-chief-badge" title={t("group.chiefTitle")}>
                        <Crown size={10} aria-hidden="true" /> {t("group.chief")}
                      </span>
                    )}
                    {continuingId === m.id && (
                      <RefreshCw size={14} className="animate-spin" aria-hidden="true" />
                    )}
                  </button>
                </li>
              ))}
            </ul>
          </div>
        </div>
      )}

      {confirmDelete && group && (
        <DeleteGroupModal
          group={group}
          onClose={() => setConfirmDelete(false)}
          onDeleted={(id) => {
            setConfirmDelete(false);
            onDeleted(id);
          }}
        />
      )}
    </section>
  );
}

