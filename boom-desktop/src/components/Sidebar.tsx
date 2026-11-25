import { memo, useCallback, useLayoutEffect, useMemo, useState, useRef, useEffect } from "react";
import { PanelLeftClose, PanelLeftOpen, Plug, Plus, Search, Settings, ShieldAlert, Store, Bot as BotIcon, Users, X, Pencil, Crown, Pin, PinOff, Trash2 } from "lucide-react";
import { isOrphanBotId } from "../lib/approvalPlacement";
import type { Bot, BotDraft } from "../lib/types";
import { updateBot, deleteBot, getSidebarOrder, setSidebarOrder, getSidebarPins, setSidebarPins, getApprovals, getNeedsHumanTickets } from "../lib/api";
import { derivePinsAfterDrop, isPinned as botKeyIsPinned, partitionPinned, pinKeyForBot, togglePin } from "../lib/sidebarPins";
import { fetchConnectionStatus, type ConnectionStatus } from "../lib/connectionStatus";
import ConnectorLogo, { GENERIC_CONNECTOR_ICONS, hasConnectorLogo } from "./ConnectorLogo";
import ChannelLogo, { hasChannelLogo } from "./ChannelLogo";
import type { ConnectionsFocus } from "./ConnectionsDialog";
import { CreateBotDialog } from "./CreateBotDialog";
import { type BotGroup, type BotRef, type GroupPreview } from "../lib/botGroups";
import { formatSmartTime } from "../lib/formatTime";
import { MemberAvatarStack } from "./BotGroupManager";
import { ChannelMonitor } from "./ChannelMonitor";
import { BotAvatar } from "./BotAvatar";
import { Skeleton, SkeletonAvatar } from "./Skeleton";
import { BoomiEmptyState } from "./BoomiEmptyState";
import "./Sidebar.css";
import { useLanguage } from "../lib/language";
import { useBotIdentity } from "../lib/botIdentity";

/**
 * Hoisted render constants (perf-sidebar): these style objects and skeleton
 * index lists were previously allocated fresh on every Sidebar render.
 * Hoisting keeps their identity stable across renders; values are unchanged.
 */
const SK_ROW_STYLE: React.CSSProperties = { padding: "8px 12px" };
const SK_META_STYLE: React.CSSProperties = {
  flex: 1,
  minWidth: 0,
  display: "flex",
  flexDirection: "column",
  gap: 8,
};
const SK_STACK_STYLE: React.CSSProperties = { padding: "4px 2px" };
const DELETE_ERROR_STYLE: React.CSSProperties = { color: "#e5484d" };
const GROUP_SKELETON_INDICES = [0, 1] as const;
const BOT_SKELETON_INDICES = [0, 1, 2, 3, 4] as const;
/** Stable fallback for a group missing from the row-data map. */
const EMPTY_MEMBERS: BotRef[] = [];

type SidebarEntry =
  | { key: string; kind: "group"; group: BotGroup }
  | { key: string; kind: "bot"; bot: Bot };

/**
 * Wave 0 trust sweep (item 5): the roster's NEEDS-ATTENTION set —
 * bots with a pending approval (GET /api/approvals, the same snapshot
 * the ApprovalCard polls) or a needs_human ticket (GET /api/tickets,
 * the same surface ApprovalCard renders). No new core endpoint: the
 * sidebar polls the two existing ones and reduces them to bot ids.
 * Exported for tests.
 */
export function buildAttentionBotIds(
  pending: ReadonlyArray<{ bot_id: string | null }>,
  tickets: ReadonlyArray<{ bot_id: string }>,
): Set<string> {
  const out = new Set<string>();
  for (const p of pending) if (p.bot_id) out.add(p.bot_id);
  for (const tk of tickets) if (tk.bot_id) out.add(tk.bot_id);
  return out;
}

/**
 * Wave 4 finisher (review F1): ORPHAN attention — a pending/ticket
 * whose bot_id no roster row can flag (null legacy, "main" bot-less
 * turns, or a bot deleted mid-park; the bucket is
 * `isOrphanBotId` in lib/approvalPlacement.ts). Such decisions render
 * at the end of whichever bot DM the owner opens; this boolean is
 * the roster-level passive signal that one exists at all. Exported
 * for tests.
 */
export function hasOrphanAttention(
  pending: ReadonlyArray<{ bot_id: string | null }>,
  tickets: ReadonlyArray<{ bot_id: string }>,
  rosterBotIds: ReadonlySet<string>,
): boolean {
  for (const p of pending) if (isOrphanBotId(p.bot_id, rosterBotIds)) return true;
  for (const tk of tickets) if (isOrphanBotId(tk.bot_id, rosterBotIds)) return true;
  return false;
}

const EMPTY_ATTENTION: ReadonlySet<string> = new Set();

/**
 * Roster list motion (sidebar smoothness pass): a selection pill
 * that GLIDES to the active row instead of every row cross-fading
 * its own background fill, plus a FLIP pass that slides rows into
 * place on a pure reorder (pin/unpin). Transform/opacity only;
 * the pill is positioned from layout offsets (transform-immune),
 * so the two never corrupt each other. Once the pill has been
 * placed, the list carries `pill-on` and CSS suppresses the rows'
 * own active fill — exactly one paint of the selection. If no
 * active row is measurable (jsdom, empty list), the pill stays
 * invisible and rows keep their own fill: graceful fallback.
 *
 * FLIP discipline: only a pure reorder animates — the key set
 * must be identical before/after (membership changes land in
 * place), and the pass is suspended while a drag is in flight
 * and under prefers-reduced-motion.
 */
function useRosterListMotion(
  listRef: React.RefObject<HTMLElement | null>,
  pillRef: React.RefObject<HTMLDivElement | null>,
  opts: {
    itemEls: (list: HTMLElement) => HTMLElement[];
    activeEl: (list: HTMLElement) => HTMLElement | null;
    flip: boolean;
    suspended: () => boolean;
  },
) {
  const prevTopsRef = useRef<Map<string, number> | null>(null);
  const placedRef = useRef(false);
  const optsRef = useRef(opts);
  optsRef.current = opts;

  // No dep array: positions are re-measured after every commit —
  // roster renders are cheap and this keeps the pill correct
  // across polls, resizes and content swaps without a listener
  // for each source.
  useLayoutEffect(() => {
    const list = listRef.current;
    if (!list) return;
    const { itemEls, activeEl, flip, suspended } = optsRef.current;
    const reduced =
      typeof window !== "undefined" &&
      typeof window.matchMedia === "function" &&
      window.matchMedia("(prefers-reduced-motion: reduce)").matches;

    if (flip) {
      const items = itemEls(list);
      const next = new Map<string, number>();
      for (const el of items) {
        const key = el.dataset.sidebarKey;
        if (key) next.set(key, el.offsetTop);
      }
      const prev = prevTopsRef.current;
      prevTopsRef.current = next;
      if (
        !reduced &&
        !suspended() &&
        prev &&
        prev.size === next.size &&
        [...next.keys()].every((k) => prev.has(k))
      ) {
        const moved: HTMLElement[] = [];
        for (const el of items) {
          const key = el.dataset.sidebarKey;
          if (!key) continue;
          const dy = (prev.get(key) ?? 0) - (next.get(key) ?? 0);
          if (dy === 0) continue;
          el.style.transition = "none";
          el.style.transform = `translateY(${dy}px)`;
          moved.push(el);
        }
        if (moved.length > 0) {
          // Settle pass: one reflow with the inversion applied,
          // then release every row into the same transition.
          void list.offsetHeight;
          for (const el of moved) {
            el.style.transition =
              "transform 240ms cubic-bezier(0.23, 1, 0.32, 1)";
            el.style.transform = "";
          }
          window.setTimeout(() => {
            for (const el of moved) {
              el.style.transition = "";
              el.style.transform = "";
            }
          }, 300);
        }
      }
    }

    const pill = pillRef.current;
    if (!pill) return;
    const active = activeEl(list);
    if (!active) {
      pill.style.opacity = "0";
      return;
    }
    const transform = `translate(${active.offsetLeft}px, ${active.offsetTop}px)`;
    if (!placedRef.current) {
      // First placement lands without a glide from the corner.
      pill.style.transition = "none";
      pill.style.transform = transform;
      pill.style.width = `${active.offsetWidth}px`;
      pill.style.height = `${active.offsetHeight}px`;
      pill.style.opacity = "1";
      void pill.offsetHeight;
      pill.style.transition = "";
      placedRef.current = true;
      list.classList.add("pill-on");
      return;
    }
    pill.style.transform = transform;
    pill.style.width = `${active.offsetWidth}px`;
    pill.style.height = `${active.offsetHeight}px`;
    pill.style.opacity = "1";
  });
}
/** Roster attention poll cadence — slower than the ApprovalCard's own
 *  2s card poll; a roster badge does not need card-level freshness. */
const ATTENTION_POLL_MS = 4000;

export interface SidebarProps {
  collapsed: boolean;
  onToggle(): void;
  /** Teammates, loaded by the parent via listBots(). All bots are online. */
  bots: Bot[];
  /** True while the parent is fetching bots — shows skeleton rows. */
  loadingBots?: boolean;
  activeBotId: string | null;
  onSelectBot(id: string): void;
  /** Bot groups for the "Groups" section, loaded by the parent. */
  groups: BotGroup[];
  /** Last-message previews keyed by group id. */
  groupPreviews: Record<string, GroupPreview>;
  /** True while the parent is fetching groups. */
  loadingGroups?: boolean;
  activeGroupId: string | null;
  onSelectGroup(id: string): void;
  onNewChat(): void;
  onCreateGroup(): void;
  onOpenSettings(): void;
  /** Opens the Marketplace overlay (owned by App). Optional for other call sites. */
  onOpenMarketplace?: () => void;
  /** Opens the Connections dialog (owned by App). Optional for other call sites. */
  onOpenConnections?: (focus?: ConnectionsFocus | null) => void;
  /** Whether the Connections dialog is currently open (App-owned);
   *  the footer strip refetches when it closes. */
  connectionsOpen?: boolean;
  /** Called after a bot is created/renamed/deleted inline — parent refreshes the list.
   *  Receives the new bot's id when a bot was just created (to auto-select it). */
  onBotsChanged(selectBotId?: string): void;
  /** Bots currently mid-turn (reported by ChatView via App). Their rows show
   *  the working presence + avatar motion. Optional — absent means only the
   *  legacy per-bot `working` field is consulted (which the backend never
   *  sets, so rows would never light up). */
  workingBotIds?: ReadonlySet<string>;
}

/** Strip/poll cadence for the Connections footer entry (DESIGN §5.1:
 *  refresh when the dialog closes + a slow 60s poll, visible only). */
const CONNECTIONS_STRIP_POLL_MS = 60_000;
/** Max brand marks shown on the expanded pill before the +N fold. */
const CONNECTIONS_STRIP_MAX_MARKS = 5;

/**
 * Connected-services status for the footer Connections entry.
 * Fetches on mount, refetches when the dialog closes (connects and
 * disconnects happen in there), and polls slowly while the window
 * is visible. Best-effort: a rejected status read degrades to the
 * empty state instead of surfacing as an unhandled rejection (the
 * legs inside fetchConnectionStatus catch their own failures, but
 * its post-Promise.all mapping is not protected).
 */
function useConnectionStatus(connectionsOpen?: boolean): ConnectionStatus | null {
  const [status, setStatus] = useState<ConnectionStatus | null>(null);
  const wasOpenRef = useRef(false);
  useEffect(() => {
    let cancelled = false;
    const load = () => {
      void fetchConnectionStatus()
        .then((s) => {
          if (!cancelled) setStatus(s);
        })
        .catch(() => {
          if (!cancelled) setStatus(null);
        });
    };
    load();
    const id = setInterval(() => {
      if (document.visibilityState === "visible") load();
    }, CONNECTIONS_STRIP_POLL_MS);
    return () => {
      cancelled = true;
      clearInterval(id);
    };
  }, []);
  useEffect(() => {
    if (wasOpenRef.current && !connectionsOpen) {
      void fetchConnectionStatus()
        .then((s) => setStatus(s))
        .catch(() => setStatus(null));
    }
    wasOpenRef.current = !!connectionsOpen;
  }, [connectionsOpen]);
  return status;
}

/** One 16px brand mark for a connected service id, or null when the
 *  id has no renderable mark (the +N fold still counts it). */
function ConnectedMark({ kind, id }: { kind: "connector" | "channel"; id: string }) {
  if (kind === "connector") {
    if (hasConnectorLogo(id)) {
      return <ConnectorLogo connectorId={id} size={16} className="shrink-0" />;
    }
    const GenericIcon = GENERIC_CONNECTOR_ICONS[id];
    if (GenericIcon) {
      return <GenericIcon size={16} className="shrink-0 text-[var(--muted)]" aria-hidden />;
    }
    return null;
  }
  if (hasChannelLogo(id)) {
    return <ChannelLogo channelId={id} size={16} className="shrink-0" />;
  }
  return null;
}

/**
 * Favicon strip on the expanded Connections pill: marks of the
 * connected services — connectors first, then channels — up to 5,
 * the rest folded into a "+N" (DESIGN §5.1). Renders nothing while
 * nothing is connected.
 */
function ConnectionsStrip({ status }: { status: ConnectionStatus | null }) {
  const { t } = useLanguage();
  if (!status) return null;
  const ordered: Array<{ kind: "connector" | "channel"; id: string }> = [
    ...status.connectedConnectorIds.map((id) => ({ kind: "connector" as const, id })),
    ...status.connectedChannelIds.map((id) => ({ kind: "channel" as const, id })),
  ];
  if (ordered.length === 0) return null;
  const shown = ordered.slice(0, CONNECTIONS_STRIP_MAX_MARKS);
  const overflow = ordered.length - shown.length;
  return (
    <span className="connections-strip" role="img" aria-label={t("connections.stripLabel")}>
      {shown.map((s) => (
        <ConnectedMark key={`${s.kind}-${s.id}`} kind={s.kind} id={s.id} />
      ))}
      {overflow > 0 && (
        <span className="connections-strip-overflow">
          {t("connections.moreCount", { count: overflow })}
        </span>
      )}
    </span>
  );
}

/** Inline input row for creating a new bot (VS Code style). Enter = create, Esc = cancel. */
/** Inline input row for renaming a bot. Enter = save, Esc = cancel. */
const RenameRow = memo(function RenameRow({
  bot,
  onDone,
  onCancel,
}: {
  bot: Bot;
  onDone(): void;
  onCancel(): void;
}) {
  const [name, setName] = useState(bot.name);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const { t } = useLanguage();
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    const el = inputRef.current;
    if (el) {
      el.focus();
      el.select();
    }
  }, []);

  const submit = async () => {
    const trimmed = name.trim();
    if (!trimmed || saving) return;
    if (trimmed === bot.name) {
      onCancel();
      return;
    }
    setSaving(true);
    setError(null);
    try {
      const draft: BotDraft = {
        name: trimmed,
        description: bot.description,
        system_prompt: bot.system_prompt,
        avatar_emoji: bot.avatar_emoji,
        allowed_tools: bot.allowed_tools,
        denied_tools: bot.denied_tools,
        channel_bindings: bot.channel_bindings,
      };
      await updateBot(bot.id, draft);
      onDone();
    } catch (err) {
      setError(err instanceof Error ? err.message : t("sidebar.renameFailed"));
      setSaving(false);
    }
  };

  return (
    <div
      className="teammate-item teammate-item-editing"
      role="option"
      aria-selected="false"
      aria-label={t("sidebar.renameNamed", { name: bot.name })}
    >
      <span className="teammate-avatar-wrap">
        <BotAvatar
          botId={bot.id} avatarVariant={bot.avatar_variant} color={bot.avatar_color ?? undefined}
          name={bot.name}
          emoji={bot.avatar_emoji}
          size={40}
          status={bot.is_active ? "online" : "offline"}
        />
      </span>
      <span className="teammate-meta">
        <input
          ref={inputRef}
          value={name}
          onChange={(e) => setName(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              void submit();
            } else if (e.key === "Escape") {
              e.preventDefault();
              onCancel();
            }
          }}
          disabled={saving}
          className="teammate-name-input"
          aria-label={t("sidebar.renameInputAria")}
        />
        {error ? (
          <span className="teammate-inline-error">{error}</span>
        ) : (
          <span className="teammate-preview">{t("sidebar.enterToSave")}</span>
        )}
      </span>
    </div>
  );
});

/**
 * One bot row in the unified sidebar list. Memoized (perf-sidebar) with the
 * default shallow props comparison: every prop is a primitive or a reference
 * passed straight through from Sidebar's own props (`bot`, `onSelect`,
 * `onBotsChanged`), so rows whose bot did not change can bail out when
 * Sidebar re-renders (e.g. on each search keystroke).
 */
const TeammateRow = memo(function TeammateRow({
  bot,
  active,
  onSelect,
  onBotsChanged,
  working: workingProp = false,
  celebrating = false,
  attention = false,
  pinned = false,
  onTogglePin,
}: {
  bot: Bot;
  active: boolean;
  onSelect(id: string): void;
  onBotsChanged(): void;
  /** True while this bot is mid-turn (from the parent's working set). */
  working?: boolean;
  /** True for one short beat right after the bot is created. */
  celebrating?: boolean;
  /** True when the bot is parked waiting on the user (pending
   *  approval or needs_human ticket) — the roster's top-priority
   *  second-line state, ahead of working and the preview. */
  attention?: boolean;
  /** True when this bot is pinned to the top of the sidebar list. */
  pinned?: boolean;
  /** Pin/unpin this bot (right-click menu). */
  onTogglePin?: (botId: string) => void;
}) {
  const [renaming, setRenaming] = useState(false);
  const [confirmingDelete, setConfirmingDelete] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [ctxMenu, setCtxMenu] = useState<{ x: number; y: number } | null>(null);
  const { t } = useLanguage();

  // The right-click menu closes on any outside pointer press or Escape.
  useEffect(() => {
    if (!ctxMenu) return;
    const close = () => setCtxMenu(null);
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setCtxMenu(null);
    };
    window.addEventListener("pointerdown", close);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("pointerdown", close);
      window.removeEventListener("keydown", onKey);
    };
  }, [ctxMenu]);
  // Identity colour scope for this row: the working presence dot and
  // the "working" line read --bot-graphic / --bot-text (Sidebar.css),
  // falling back to --status-working when no bot is the subject.
  const { style: identityStyle } = useBotIdentity(bot.id, bot.avatar_color);
  const online = bot.is_active;
  const preview = (bot.description ?? "").trim() || t("sidebar.noDescription");
  // Working presence: the row shows a "working" subtitle in
  // --status-working while the bot is mid-turn. The parent's working set
  // (reported by ChatView) is the live source; the legacy per-bot field
  // is kept as a fallback — the backend never sets it, so on its own the
  // row would never light up.
  const working =
    workingProp || (bot as { working?: boolean }).working === true;

  // Stable callbacks for the memoized RenameRow: inline closures here would
  // hand it new props on every TeammateRow render and defeat its memo.
  const handleRenameDone = useCallback(() => {
    setRenaming(false);
    onBotsChanged();
  }, [onBotsChanged]);
  const handleRenameCancel = useCallback(() => {
    setRenaming(false);
  }, []);

  if (renaming) {
    return (
      <RenameRow
        bot={bot}
        onDone={handleRenameDone}
        onCancel={handleRenameCancel}
      />
    );
  }

  if (confirmingDelete) {
    return (
      <div
        className="teammate-item teammate-item-danger"
        role="option"
        aria-selected={active}
        aria-label={t("sidebar.confirmDeleteNamed", { name: bot.name })}
      >
        <span className="teammate-meta">
          <span className="teammate-name">{t("common.delete")} "{bot.name}"?</span>
          <span className="teammate-preview">{t("sidebar.cannotUndo")}</span>
          {deleteError && (
            <span className="teammate-preview" style={DELETE_ERROR_STYLE}>
              {deleteError}
            </span>
          )}
        </span>
        <span className="teammate-row-actions">
          <button
            type="button"
            className="teammate-confirm-btn danger"
            disabled={deleting}
            onClick={async () => {
              setDeleting(true);
              setDeleteError(null);
              try {
                await deleteBot(bot.id);
                onBotsChanged();
              } catch (e) {
                setDeleting(false);
                setDeleteError(e instanceof Error ? e.message : String(e));
              }
            }}
          >
            {deleting ? "…" : t("common.delete")}
          </button>
          <button
            type="button"
            className="teammate-confirm-btn"
            disabled={deleting}
            onClick={() => setConfirmingDelete(false)}
          >
            {t("common.cancel")}
          </button>
        </span>
      </div>
    );
  }

  return (
    <div
      className={`teammate-item stagger-item${active ? " active" : ""}`}
      style={identityStyle}
      onClick={() => onSelect(bot.id)}
      onDoubleClick={(e) => {
        e.stopPropagation();
        setRenaming(true);
      }}
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
        // Keep the menu inside the viewport.
        setCtxMenu({
          x: Math.min(e.clientX, window.innerWidth - 184),
          y: Math.min(e.clientY, window.innerHeight - 150),
        });
      }}
      title={`${bot.name} — ${t(online ? "sidebar.online" : "sidebar.offline")}`}
      role="option"
      aria-selected={active}
      tabIndex={0}
      onKeyDown={(e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          onSelect(bot.id);
        } else if (e.key === "F2") {
          e.preventDefault();
          setRenaming(true);
        }
      }}
    >
      <span className="teammate-avatar-wrap">
        <BotAvatar
          botId={bot.id} avatarVariant={bot.avatar_variant} color={bot.avatar_color ?? undefined}
          name={bot.name}
          emoji={bot.avatar_emoji}
          size={40}
          status={celebrating ? "happy" : working ? "working" : online ? "online" : "offline"}
        />
        <span
          className={`teammate-presence${online ? " online" : ""}${working && !attention ? " working" : ""}${attention ? " attention" : ""}`}
          aria-hidden="true"
        />
      </span>
      <span className="teammate-meta">
        <span className="teammate-name-row">
          <span className="teammate-name">{bot.name}</span>
          {/* Primary Bot (design §3.1): display only — the
              designation itself is set in the bot's panel. */}
          {bot.is_primary && (
            <span className="teammate-primary-badge">{t("sidebar.primaryBadge")}</span>
          )}
          {pinned && (
            <Pin size={11} className="teammate-pin-glyph" aria-label={t("sidebar.pinned")} />
          )}
        </span>
        {/* Second-line priority (Wave 0 item 5): (1) needs attention
            — the bot is parked on the user; (2) working; (3) the
            default description preview. A waiting bot must never
            read as merely idle or working. */}
        {attention ? (
          <span key="attention" className="teammate-preview teammate-preview-attention whisper-swap">{t("sidebar.waitingForYou")}</span>
        ) : working ? (
          <span key="working" className="teammate-preview teammate-preview-working whisper-swap">{t("sidebar.working")}</span>
        ) : (
          <span key="preview" className="teammate-preview whisper-swap">{preview}</span>
        )}
      </span>
      <span className="teammate-hover-actions">
        <button
          type="button"
          className="teammate-icon-btn"
          title={t("sidebar.rename")}
          aria-label={t("sidebar.renameNamed", { name: bot.name })}
          onClick={(e) => {
            e.stopPropagation();
            setRenaming(true);
          }}
        >
          <Pencil size={14} />
        </button>
        <button
          type="button"
          className="teammate-icon-btn danger"
          title={t("sidebar.deleteBot")}
          aria-label={t("sidebar.deleteBotNamed", { name: bot.name })}
          onClick={(e) => {
            e.stopPropagation();
            setConfirmingDelete(true);
          }}
        >
          <X size={14} />
        </button>
      </span>
      {ctxMenu && (
        <div
          className="sidebar-ctx-menu"
          style={{ left: ctxMenu.x, top: ctxMenu.y }}
          role="menu"
          onPointerDown={(e) => e.stopPropagation()}
          onClick={(e) => e.stopPropagation()}
        >
          <button
            type="button"
            className="sidebar-ctx-item"
            role="menuitem"
            onClick={() => {
              setCtxMenu(null);
              onTogglePin?.(bot.id);
            }}
          >
            {pinned ? <PinOff size={14} aria-hidden /> : <Pin size={14} aria-hidden />}
            {pinned ? t("sidebar.unpinBot") : t("sidebar.pinBot")}
          </button>
          <button
            type="button"
            className="sidebar-ctx-item"
            role="menuitem"
            onClick={() => {
              setCtxMenu(null);
              setRenaming(true);
            }}
          >
            <Pencil size={14} aria-hidden />
            {t("sidebar.rename")}
          </button>
          <button
            type="button"
            className="sidebar-ctx-item danger"
            role="menuitem"
            onClick={() => {
              setCtxMenu(null);
              setConfirmingDelete(true);
            }}
          >
            <Trash2 size={14} aria-hidden />
            {t("sidebar.deleteBot")}
          </button>
        </div>
      )}
    </div>
  );
});

/**
 * Resolve a group's member bots to BotRefs for MemberAvatarStack.
 * Keeps the full avatar styling fields (avatar_variant + avatar_color) —
 * dropping them made every member fall back to its id-hash avatar instead
 * of the avatar the user actually picked for that bot.
 */
function groupMembers(group: BotGroup, bots: Bot[]): BotRef[] {
  return group.bot_ids
    .map((id) => bots.find((b) => b.id === id))
    .filter((b): b is Bot => b !== undefined)
    .map((b) => ({
      id: b.id,
      name: b.name,
      avatar_emoji: b.avatar_emoji ?? "",
      avatar_variant: b.avatar_variant ?? null,
      avatar_color: b.avatar_color ?? null,
    }));
}

/**
 * One group row in the unified sidebar list. Memoized (perf-sidebar) with
 * the default shallow props comparison: `group` / `preview` are the same
 * object references the parent handed Sidebar (entries are derived from the
 * memoized `filteredGroups`), `active` is a boolean and `onSelect` is
 * Sidebar's `onSelectGroup` prop passed straight through, so unchanged
 * groups bail out when Sidebar re-renders. `members` / `chiefName` are
 * precomputed by Sidebar's groupRowData memo (F8) — the row no longer
 * receives the whole roster, whose identity used to break this memo
 * whenever any bot changed.
 */
const GroupRow = memo(function GroupRow({
  group,
  members,
  chiefName,
  preview,
  active,
  unread = false,
  attention = false,
  onSelect,
}: {
  group: BotGroup;
  members: BotRef[];
  chiefName?: string;
  preview?: GroupPreview;
  active: boolean;
  unread?: boolean;
  /** True when any member bot is parked waiting on the user. */
  attention?: boolean;
  onSelect(id: string): void;
}) {
  const { t } = useLanguage();
  const previewText =
    preview?.kind === "photo"
      ? t("sidebar.photoPreview")
      : preview?.text.trim() ||
        t(group.bot_ids.length === 1 ? "sidebar.memberCountOne" : "sidebar.memberCount", {
          count: group.bot_ids.length,
        });
  const time = preview ? formatSmartTime(preview.created_at) : "";
  const ariaLabel = time
    ? `${group.name} — ${previewText} — ${time}`
    : `${group.name} — ${previewText}`;
  return (
    <button
      type="button"
      className={`teammate-item stagger-item${active ? " active" : ""}${unread ? " has-unread" : ""}`}
      onClick={() => onSelect(group.id)}
      title={group.name}
      role="option"
      aria-selected={active}
      aria-label={ariaLabel}
    >
      <span className="teammate-avatar-wrap">
        <MemberAvatarStack bots={members} size={40} layout="grid" chiefId={group.chief_bot_id ?? undefined} />
      </span>
      <span className="teammate-meta">
        <span className="teammate-name-row">
          <span className="teammate-name">{group.name}</span>
          {chiefName && (
            <span className="teammate-chief-badge" title={t("group.chiefTitle")}>
              <Crown size={10} aria-hidden="true" />
              {chiefName}
            </span>
          )}
          {time && <span className="teammate-time">{time}</span>}
        </span>
        {attention ? (
          <span className="teammate-preview teammate-preview-attention">{t("sidebar.waitingForYou")}</span>
        ) : (
          <span className="teammate-preview">{previewText}</span>
        )}
      </span>
      {unread && <span className="teammate-unread-dot" aria-hidden="true" />}
    </button>
  );
});

export default function Sidebar({
  collapsed,
  onToggle,
  bots,
  loadingBots = false,
  activeBotId,
  onSelectBot,
  groups,
  groupPreviews,
  loadingGroups = false,
  activeGroupId,
  onSelectGroup,
  onNewChat,
  onCreateGroup,
  onOpenSettings,
  onOpenMarketplace,
  onOpenConnections,
  connectionsOpen,
  onBotsChanged,
  workingBotIds,
}: SidebarProps) {
  const [query, setQuery] = useState("");
  const [menuOpen, setMenuOpen] = useState(false);
  const menuRef = useRef<HTMLDivElement>(null);
  /** True while the "new bot" dialog is shown. */
  const { t } = useLanguage();
  // Connected-services status behind the footer Connections entry
  // (favicon strip on the pill, count badge on the collapsed rail).
  const connectionStatus = useConnectionStatus(connectionsOpen);
  const connectedServiceCount = connectionStatus
    ? connectionStatus.connectedConnectorIds.length +
      connectionStatus.connectedChannelIds.length
    : 0;
  const [creatingBot, setCreatingBot] = useState(false);
  // A just-created bot celebrates in the list:
  // its avatar draws from the engine's celebrate pool for one
  // short beat, then falls back to idle. (The pool itself bans
  // bounce/hop, like every automatic pool.)
  const [celebratingId, setCelebratingId] = useState<string | null>(null);
  const celebrateTimer = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (celebrateTimer.current !== null) {
        window.clearTimeout(celebrateTimer.current);
      }
    },
    [],
  );
  // Needs-attention poll (Wave 0 item 5): reuse the exact signals the
  // ApprovalCard surface already polls — GET /api/approvals pendings
  // and GET /api/tickets?state=needs_human — reduced to a bot-id set.
  // Fetched independently so one failing endpoint never hides the
  // other; state only updates when the set actually changes.
  const [attentionBotIds, setAttentionBotIds] = useState<ReadonlySet<string>>(EMPTY_ATTENTION);
  const attentionSigRef = useRef("");
  // Orphan attention (review F1): a waiting decision whose bot_id no
  // roster row can flag ("main" / deleted bot / legacy null). The
  // roster-level line below the search box is its passive signal;
  // the card itself renders at the end of any open bot DM.
  const [orphanAttention, setOrphanAttention] = useState(false);
  const botsRef = useRef(bots);
  botsRef.current = bots;
  useEffect(() => {
    let cancelled = false;
    const poll = async () => {
      if (typeof document !== "undefined" && document.hidden) return;
      let pending: { bot_id: string | null }[] = [];
      let tickets: { bot_id: string }[] = [];
      try {
        pending = (await getApprovals()).pending;
      } catch { /* server not up yet — next poll retries */ }
      try {
        tickets = await getNeedsHumanTickets();
      } catch { /* same */ }
      if (cancelled) return;
      const next = buildAttentionBotIds(pending, tickets);
      setOrphanAttention(
        hasOrphanAttention(
          pending,
          tickets,
          new Set(botsRef.current.map((b) => b.id)),
        ),
      );
      const sig = [...next].sort().join(",");
      if (sig !== attentionSigRef.current) {
        attentionSigRef.current = sig;
        setAttentionBotIds(next);
      }
    };
    void poll();
    const iv = window.setInterval(() => void poll(), ATTENTION_POLL_MS);
    return () => {
      cancelled = true;
      window.clearInterval(iv);
    };
  }, []);

  // Unread tracking for groups (blue unread dot): a group is
  // unread when its latest preview is newer than the last time it was
  // open. First run seeds every current preview as read, so the dots
  // only flag activity from now on.
  const SEEN_KEY = "boom.seenGroups.v1";
  const [seenGroups, setSeenGroups] = useState<Record<string, string>>(() => {
    try {
      return JSON.parse(localStorage.getItem(SEEN_KEY) ?? "null") ?? {};
    } catch {
      return {};
    }
  });
  const seenSeededRef = useRef(false);
  useEffect(() => {
    if (!seenSeededRef.current) {
      seenSeededRef.current = true;
      if (localStorage.getItem(SEEN_KEY) == null) {
        const init: Record<string, string> = {};
        for (const [id, p] of Object.entries(groupPreviews)) init[id] = p.created_at;
        setSeenGroups(init);
        try {
          localStorage.setItem(SEEN_KEY, JSON.stringify(init));
        } catch {}
        return;
      }
    }
    if (activeGroupId) {
      const p = groupPreviews[activeGroupId];
      if (p && seenGroups[activeGroupId] !== p.created_at) {
        const next = { ...seenGroups, [activeGroupId]: p.created_at };
        setSeenGroups(next);
        try {
          localStorage.setItem(SEEN_KEY, JSON.stringify(next));
        } catch {}
      }
    }
  }, [activeGroupId, groupPreviews, seenGroups]);

  /** Start inline bot creation. Expands the sidebar first when collapsed. */
  const startCreatingBot = useCallback(() => {
    if (collapsed) onToggle();
    setCreatingBot(true);
  }, [collapsed, onToggle]);

  // Close menu on outside click / Escape.
  useEffect(() => {
    if (!menuOpen) return;
    const onDown = (e: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) {
        setMenuOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setMenuOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [menuOpen]);

  const closeAnd = useCallback(
    (fn: () => void) => () => {
      setMenuOpen(false);
      fn();
    },
    [],
  );

  const toggleMenu = useCallback(() => setMenuOpen((v) => !v), []);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return bots;
    return bots.filter(
      (b) =>
        b.name.toLowerCase().includes(q) ||
        (b.description ?? "").toLowerCase().includes(q)
    );
  }, [bots, query]);

  const filteredGroups = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return groups;
    return groups.filter((g) => g.name.toLowerCase().includes(q));
  }, [groups, query]);

  // Unified sidebar ordering: ONE list for groups + bots.
  // Dragging a row reorders it; the order persists server-side
  // (GET/PUT /api/sidebar/order). Disabled while searching.
  const [savedOrder, setSavedOrder] = useState<string[]>([]);
  const [dragKey, setDragKey] = useState<string | null>(null);
  const [dragOrder, setDragOrder] = useState<string[] | null>(null);
  const dragOrderRef = useRef<string[] | null>(null);
  const dragInfoRef = useRef<{ key: string; startY: number; moved: boolean } | null>(null);
  const suppressClickRef = useRef(0);
  const dragEnabled = query.trim() === "";

  useEffect(() => {
    let cancelled = false;
    void getSidebarOrder().then((order) => {
      if (!cancelled) setSavedOrder(order);
    });
    return () => {
      cancelled = true;
    };
  }, []);

  // Sidebar pins ("bot:<id>", in pin order) persist server-side
  // alongside the order. Pinned bots float to the top of the ONE
  // list — position plus a small glyph, no section header.
  const [pins, setPins] = useState<string[]>([]);

  useEffect(() => {
    let cancelled = false;
    void getSidebarPins().then((loaded) => {
      if (!cancelled) setPins(loaded);
    });
    return () => {
      cancelled = true;
    };
  }, []);

  const handleTogglePin = useCallback((botId: string) => {
    setPins((prev) => {
      const next = togglePin(prev, pinKeyForBot(botId));
      void setSidebarPins(next);
      return next;
    });
  }, []);

  const baseEntries = useMemo<SidebarEntry[]>(
    () => [
      ...filteredGroups.map((g): SidebarEntry => ({ key: `group:${g.id}`, kind: "group", group: g })),
      ...filtered.map((b): SidebarEntry => ({ key: `bot:${b.id}`, kind: "bot", bot: b })),
    ],
    [filteredGroups, filtered],
  );

  // F8 (perf-sidebar-audit): per-group member refs + chief name,
  // computed once here instead of inside every row from the whole
  // roster. A signature cache keeps the SAME members array identity
  // across recomputes while nothing about the members changed, so
  // GroupRow's memo survives roster refreshes that don't touch it.
  const rowDataCacheRef = useRef(
    new Map<string, { sig: string; data: { members: BotRef[]; chiefName?: string } }>(),
  );
  const groupRowData = useMemo(() => {
    const cache = rowDataCacheRef.current;
    const out = new Map<string, { members: BotRef[]; chiefName?: string }>();
    for (const g of groups) {
      const memberBots = g.bot_ids
        .map((id) => bots.find((b) => b.id === id))
        .filter((b): b is Bot => b !== undefined);
      const chiefBot = g.chief_bot_id
        ? bots.find((b) => b.id === g.chief_bot_id)
        : undefined;
      const sig =
        memberBots
          .map(
            (b) =>
              `${b.id}|${b.name}|${b.avatar_emoji ?? ""}|${b.avatar_variant ?? ""}|${b.avatar_color ?? ""}`,
          )
          .join(";") + `#${chiefBot?.name ?? ""}`;
      const hit = cache.get(g.id);
      if (hit && hit.sig === sig) {
        out.set(g.id, hit.data);
        continue;
      }
      const data = {
        members: groupMembers(g, bots),
        chiefName: chiefBot?.name,
      };
      cache.set(g.id, { sig, data });
      out.set(g.id, data);
    }
    return out;
  }, [groups, bots]);

  const orderedEntries = useMemo(() => {
    const order = dragOrder ?? savedOrder;
    let sorted = baseEntries;
    if (order.length > 0) {
      const pos = new Map(order.map((k, i) => [k, i] as const));
      sorted = [...baseEntries].sort(
        (a, b) =>
          (pos.get(a.key) ?? Number.MAX_SAFE_INTEGER) -
          (pos.get(b.key) ?? Number.MAX_SAFE_INTEGER),
      );
    }
    // While dragging, the drag list already encodes every row's
    // position — partitioning would snap the dragged bot back into
    // the pin zone mid-drag. At rest, pinned bots float to the top.
    return dragOrder ? sorted : partitionPinned(sorted, pins);
  }, [baseEntries, savedOrder, dragOrder, pins]);

  // Roster list motion: glide pill + pin FLIP for the expanded
  // list; glide pill only for the two collapsed rails (the rail
  // never reorders — pins do not partition it).
  const listRef = useRef<HTMLElement | null>(null);
  const listPillRef = useRef<HTMLDivElement | null>(null);
  const botsRailRef = useRef<HTMLDivElement | null>(null);
  const botsRailPillRef = useRef<HTMLDivElement | null>(null);
  const groupsRailRef = useRef<HTMLDivElement | null>(null);
  const groupsRailPillRef = useRef<HTMLDivElement | null>(null);
  useRosterListMotion(listRef, listPillRef, {
    itemEls: (list) => [...list.querySelectorAll<HTMLElement>("[data-sidebar-key]")],
    activeEl: (list) =>
      list
        .querySelector(".teammate-item.active")
        ?.closest<HTMLElement>("[data-sidebar-key]") ?? null,
    flip: true,
    suspended: () => dragInfoRef.current != null || dragOrderRef.current != null,
  });
  useRosterListMotion(botsRailRef, botsRailPillRef, {
    itemEls: () => [],
    activeEl: (list) => list.querySelector<HTMLElement>(".teammate-rail-item.active"),
    flip: false,
    suspended: () => false,
  });
  useRosterListMotion(groupsRailRef, groupsRailPillRef, {
    itemEls: () => [],
    activeEl: (list) => list.querySelector<HTMLElement>(".teammate-rail-item.active"),
    flip: false,
    suspended: () => false,
  });

  // Unread predicate — the single source both the group rows and the
  // "More unread" pill read: a group is unread when its latest preview is
  // newer than the last time it was open (and it is not the open one).
  // Bots carry no preview/last-activity data in the sidebar payload, so
  // unread stays group-only, as before.
  const isGroupUnread = useCallback(
    (id: string) =>
      id !== activeGroupId &&
      !!groupPreviews[id] &&
      groupPreviews[id].created_at > (seenGroups[id] ?? ""),
    [activeGroupId, groupPreviews, seenGroups],
  );
  const unreadGroupCount = useMemo(
    () =>
      orderedEntries.reduce(
        (n, e) => (e.kind === "group" && isGroupUnread(e.group.id) ? n + 1 : n),
        0,
      ),
    [orderedEntries, isGroupUnread],
  );
  const firstUnreadGroupId = useMemo(() => {
    for (const e of orderedEntries) {
      if (e.kind === "group" && isGroupUnread(e.group.id)) return e.group.id;
    }
    return null;
  }, [orderedEntries, isGroupUnread]);

  const beginDrag = useCallback((e: React.PointerEvent, key: string) => {
    if (e.button !== 0) return;
    if ((e.target as HTMLElement).closest("input, textarea, select, [contenteditable]")) return;
    dragInfoRef.current = { key, startY: e.clientY, moved: false };
    const move = (ev: PointerEvent) => {
      const info = dragInfoRef.current;
      if (!info) return;
      if (!info.moved && Math.abs(ev.clientY - info.startY) < 4) return;
      info.moved = true;
      setDragKey(info.key);
      const el = document
        .elementFromPoint(ev.clientX, ev.clientY)
        ?.closest?.("[data-sidebar-key]") as HTMLElement | null;
      const overKey = el?.dataset.sidebarKey;
      if (!overKey || overKey === info.key) return;
      const cur = dragOrderRef.current ?? orderedEntries.map((x) => x.key);
      const from = cur.indexOf(info.key);
      const to = cur.indexOf(overKey);
      if (from < 0 || to < 0) return;
      const next = [...cur];
      next.splice(from, 1);
      next.splice(to, 0, info.key);
      dragOrderRef.current = next;
      setDragOrder(next);
    };
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      const info = dragInfoRef.current;
      dragInfoRef.current = null;
      if (info?.moved) {
        suppressClickRef.current = Date.now();
        const finalOrder = dragOrderRef.current;
        if (finalOrder) {
          setSavedOrder(finalOrder);
          void setSidebarOrder(finalOrder);
          // Dropping a bot into the pin zone pins it; dropping a
          // pinned bot below the zone unpins it (see sidebarPins).
          const draggedKey = info.key;
          setPins((prev) => {
            const next = derivePinsAfterDrop(finalOrder, prev, draggedKey);
            if (next.join("\n") !== prev.join("\n")) {
              void setSidebarPins(next);
            }
            return next;
          });
        }
      }
      dragOrderRef.current = null;
      setDragOrder(null);
      setDragKey(null);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
  }, [orderedEntries]);

  const onRowClickCapture = useCallback((e: React.MouseEvent) => {
    if (Date.now() - suppressClickRef.current < 250) {
      e.preventDefault();
      e.stopPropagation();
    }
  }, []);

  // Stable handlers handed to child components / the search input
  // (perf-sidebar): inline closures here would create new prop identities on
  // every Sidebar render. Bodies are identical to the previous inline ones.
  const handleQueryChange = useCallback(
    (e: React.ChangeEvent<HTMLInputElement>) => setQuery(e.target.value),
    [],
  );
  const handleBotCreated = useCallback(
    (bot: Bot) => {
      setCreatingBot(false);
      setCelebratingId(bot.id);
      if (celebrateTimer.current !== null) {
        window.clearTimeout(celebrateTimer.current);
      }
      celebrateTimer.current = window.setTimeout(
        () => setCelebratingId(null),
        2800,
      );
      onBotsChanged(bot.id);
    },
    [onBotsChanged],
  );
  const handleCreateBotCancel = useCallback(() => setCreatingBot(false), []);

  if (collapsed) {
    return (
      <aside className="sidebar sidebar-collapsed" role="navigation" aria-label={t("sidebar.collapsedLabel")}>
        <button className="icon-btn" onClick={onToggle} title={t("sidebar.expandSidebar")} aria-label={t("sidebar.expandSidebar")}>
          <PanelLeftOpen size={18} />
        </button>
        <div className="relative" ref={menuRef}>
          <button className="icon-btn accent" onClick={toggleMenu} title={t("sidebar.create")} aria-label={t("sidebar.createNew")} aria-haspopup="menu" aria-expanded={menuOpen}>
            <Plus size={18} />
          </button>
          {menuOpen && (
            <div role="menu" className="menu-pop-in absolute left-0 top-full z-50 mt-1 w-44 overflow-hidden rounded-lg border border-[var(--border)] bg-[var(--surface)] shadow-xl">
              <button type="button" role="menuitem" onClick={closeAnd(startCreatingBot)} className="flex w-full items-center gap-2.5 px-3 py-2 text-left text-sm text-[var(--text)] hover:bg-[var(--surface-2)]">
                <BotIcon size={15} className="shrink-0 text-[var(--muted)]" />
                {t("sidebar.createBot")}
              </button>
              <button type="button" role="menuitem" onClick={closeAnd(onCreateGroup)} className="flex w-full items-center gap-2.5 px-3 py-2 text-left text-sm text-[var(--text)] hover:bg-[var(--surface-2)]">
                <Users size={15} className="shrink-0 text-[var(--muted)]" />
                {t("sidebar.createGroup")}
              </button>
            </div>
          )}
        </div>
        <div ref={botsRailRef} className="teammate-rail" aria-label={t("sidebar.teammates")}>
          <div ref={botsRailPillRef} className="sidebar-select-pill sidebar-select-pill-rail" aria-hidden="true" />
          {filtered.map((b) => (
            <button
              key={b.id}
              type="button"
              className={`teammate-rail-item${b.id === activeBotId ? " active" : ""}`}
              onClick={() => onSelectBot(b.id)}
              title={`${b.name} — ${b.is_active ? "Online" : "Offline"}`}
              aria-label={b.name}
            >
              <BotAvatar
                botId={b.id} avatarVariant={b.avatar_variant} color={b.avatar_color ?? undefined}
                name={b.name}
                emoji={b.avatar_emoji}
                size={36}
                status={celebratingId === b.id ? "happy" : workingBotIds?.has(b.id) ? "working" : b.is_active ? "online" : "offline"}
              />
              {attentionBotIds.has(b.id) && (
                <span className="teammate-rail-attention" aria-hidden="true" />
              )}
            </button>
          ))}
        </div>
        {filteredGroups.length > 0 && (
          <div ref={groupsRailRef} className="teammate-rail" aria-label={t("sidebar.groups")}>
            <div ref={groupsRailPillRef} className="sidebar-select-pill sidebar-select-pill-rail" aria-hidden="true" />
            {filteredGroups.map((g) => (
              <button
                key={g.id}
                type="button"
                className={`teammate-rail-item${g.id === activeGroupId ? " active" : ""}`}
                onClick={() => onSelectGroup(g.id)}
                title={g.name}
                aria-label={g.name}
              >
                <MemberAvatarStack bots={groupRowData.get(g.id)?.members ?? EMPTY_MEMBERS} size={36} layout="grid" chiefId={g.chief_bot_id ?? undefined} />
              </button>
            ))}
          </div>
        )}
        <div className="sidebar-collapsed-spacer" />
        {onOpenConnections && (
          // Arrow-wrapped like the Marketplace button below: passing
          // the handler directly would hand it the click MouseEvent
          // as its first argument.
          <button className="icon-btn connections-rail-btn" onClick={() => onOpenConnections()} title={t("connections.title")} aria-label={t("connections.title")}>
            <Plug size={18} />
            {connectedServiceCount > 0 && (
              <span className="connections-count-badge" aria-hidden="true">
                {connectedServiceCount}
              </span>
            )}
          </button>
        )}
        {onOpenMarketplace && (
          // Wrapped in an arrow on purpose: passing the handler
          // directly would hand it the click MouseEvent as its first
          // argument (the blank-Marketplace defect — App's opener
          // also validates, this keeps the call shape honest).
          <button className="icon-btn" onClick={() => onOpenMarketplace()} title={t("marketplace.open")} aria-label={t("marketplace.open")}>
            <Store size={18} />
          </button>
        )}
        <button className="icon-btn" onClick={onOpenSettings} title={t("sidebar.settings")} aria-label={t("sidebar.openSettings")}>
          <Settings size={18} />
        </button>
        <ChannelMonitor compact />
      </aside>
    );
  }

  return (
    <aside className="sidebar" role="navigation" aria-label={t("sidebar.teammates")}>
      {/* P3.3: the sidebar header is a Tauri drag region (deep — static
          children drag; every interactive child opts out with "false"). */}
      <div className="sidebar-header" data-tauri-drag-region="deep">
        <div className="sidebar-header-actions">
          <div className="relative sidebar-create-wrap" ref={menuRef}>
            {/* UI Slim S3 (G10, owner override): the create affordance is
                a bare "+" ghost icon button — no slab, no label on the
                face. It opens the SAME create menu (bot / group) as
                before; the tooltip + aria-label carry the "Create bot"
                copy for discoverability. */}
            <button type="button" data-tauri-drag-region="false" className="sidebar-create-plus-btn" onClick={toggleMenu} title={t("sidebar.createBot")} aria-label={t("sidebar.createBot")} aria-haspopup="menu" aria-expanded={menuOpen}>
              <Plus size={16} aria-hidden="true" />
            </button>
            {menuOpen && (
              <div role="menu" data-tauri-drag-region="false" className="menu-pop-in absolute left-0 top-full z-50 mt-1 w-44 overflow-hidden rounded-lg border border-[var(--border)] bg-[var(--surface)] shadow-xl">
                <button type="button" data-tauri-drag-region="false" role="menuitem" onClick={closeAnd(startCreatingBot)} className="flex w-full items-center gap-2.5 px-3 py-2 text-left text-sm text-[var(--text)] hover:bg-[var(--surface-2)]">
                  <BotIcon size={15} className="shrink-0 text-[var(--muted)]" />
                  {t("sidebar.createBot")}
                </button>
                <button type="button" data-tauri-drag-region="false" role="menuitem" onClick={closeAnd(onCreateGroup)} className="flex w-full items-center gap-2.5 px-3 py-2 text-left text-sm text-[var(--text)] hover:bg-[var(--surface-2)]">
                  <Users size={15} className="shrink-0 text-[var(--muted)]" />
                  {t("sidebar.createGroup")}
                </button>
              </div>
            )}
          </div>
          <button className="icon-btn" data-tauri-drag-region="false" onClick={onToggle} title={t("sidebar.collapseSidebar")} aria-label={t("sidebar.collapseSidebar")}>
            <PanelLeftClose size={18} />
          </button>
        </div>
      </div>

      <div className="sidebar-search">
        <Search size={15} className="sidebar-search-icon" aria-hidden="true" />
        <input
          type="search"
          value={query}
          onChange={handleQueryChange}
          placeholder={t("sidebar.search")}
          aria-label={t("sidebar.searchAria")}
        />
      </div>

      {orphanAttention && (
        <div className="sidebar-orphan-attention" role="status">
          <ShieldAlert size={13} aria-hidden="true" />
          <span>{t("sidebar.waitingForYou")}</span>
        </div>
      )}

      <nav ref={listRef} className="teammate-list" role="listbox" aria-label={t("sidebar.chats")} aria-busy={loadingBots || loadingGroups}>
        <div ref={listPillRef} className="sidebar-select-pill" aria-hidden="true" />
        {/* "More unread" pill: jumps to the first conversation
            with unread activity in the current list order. */}
        {unreadGroupCount > 0 && firstUnreadGroupId && (
          <button
            type="button"
            className="sidebar-more-unread"
            onClick={() => onSelectGroup(firstUnreadGroupId)}
          >
            {t("sidebar.moreUnread")}
          </button>
        )}
        {/* Groups first, then individual bots — one unified list. */}
        {/* Group skeleton only while groups are loading AND no group data yet —
            existing entries must never vanish just because a source reloads. */}
        {loadingGroups &&
          filteredGroups.length === 0 &&
          GROUP_SKELETON_INDICES.map((i) => (
            <div key={`gsk-${i}`} className="sk-row" style={SK_ROW_STYLE} aria-hidden="true">
              <SkeletonAvatar size={40} />
              <div style={SK_META_STYLE}>
                <Skeleton width="55%" height={13} />
                <Skeleton width="85%" height={11} />
              </div>
            </div>
          ))}

        {/* Always render whatever entries we already have: gating this on
            both loadings hid existing groups whenever bots were still
            loading (and vice versa). Skeletons below cover the gaps. */}
        {orderedEntries.map((e) => (
            <div
              key={e.key}
              data-sidebar-key={e.key}
              className={dragKey === e.key ? "sidebar-dragging" : undefined}
              onPointerDown={dragEnabled ? (ev) => beginDrag(ev, e.key) : undefined}
              onClickCapture={onRowClickCapture}
            >
              {e.kind === "group" ? (
                <GroupRow
                  group={e.group}
                  members={groupRowData.get(e.group.id)?.members ?? EMPTY_MEMBERS}
                  chiefName={groupRowData.get(e.group.id)?.chiefName}
                  preview={groupPreviews[e.group.id]}
                  active={e.group.id === activeGroupId}
                  unread={isGroupUnread(e.group.id)}
                  attention={e.group.bot_ids.some((id) => attentionBotIds.has(id))}
                  onSelect={onSelectGroup}
                />
              ) : (
                <TeammateRow
                  bot={e.bot}
                  active={e.bot.id === activeBotId}
                  onSelect={onSelectBot}
                  onBotsChanged={onBotsChanged}
                  working={workingBotIds?.has(e.bot.id) ?? false}
                  celebrating={celebratingId === e.bot.id}
                  attention={attentionBotIds.has(e.bot.id)}
                  pinned={botKeyIsPinned(pins, e.key)}
                  onTogglePin={handleTogglePin}
                />
              )}
            </div>
          ))}
        {loadingBots && filtered.length === 0 && (
          <div
            className="sk-stack"
            style={SK_STACK_STYLE}
            role="status"
            aria-label={t("sidebar.loadingTeammates")}
          >
            {BOT_SKELETON_INDICES.map((i) => (
              <div
                key={i}
                className="sk-row"
                style={SK_ROW_STYLE}
                aria-hidden="true"
              >
                <SkeletonAvatar size={40} />
                <div style={SK_META_STYLE}>
                  <Skeleton width="55%" height={13} />
                  <Skeleton width="85%" height={11} />
                </div>
              </div>
            ))}
          </div>
        )}

        {/* Empty only when BOTH sources settled and the unified list
            (groups + bots) is truly empty — a group alone is not empty. */}
        {!loadingBots && !loadingGroups && orderedEntries.length === 0 && (
          <BoomiEmptyState
            animation="sleeping"
            size={48}
            className="py-6"
            title={query.trim() ? t("sidebar.noMatchingTeammates") : t("sidebar.noTeammates")}
            description={
              query.trim()
                ? undefined
                : t("sidebar.noTeammatesDesc")
            }
            actionLabel={query.trim() ? undefined : t("sidebar.startChatting")}
            onAction={query.trim() ? undefined : onNewChat}
          />
        )}

        {creatingBot && (
          <CreateBotDialog
            onCreated={handleBotCreated}
            onCancel={handleCreateBotCancel}
          />
        )}

      </nav>


      <footer className="sidebar-footer">
        {onOpenConnections && (
          <button type="button" className="settings-btn" onClick={() => onOpenConnections()} aria-label={t("connections.title")}>
            <Plug size={18} aria-hidden="true" />
            <span>{t("connections.title")}</span>
            <ConnectionsStrip status={connectionStatus} />
          </button>
        )}
        {onOpenMarketplace && (
          <button type="button" className="settings-btn" onClick={() => onOpenMarketplace()} aria-label={t("marketplace.open")}>
            <Store size={18} aria-hidden="true" />
            <span>{t("marketplace.title")}</span>
          </button>
        )}
        <button type="button" className="settings-btn" onClick={onOpenSettings} aria-label={t("sidebar.openSettings")}>
          <Settings size={18} aria-hidden="true" />
          <span>{t("sidebar.settings")}</span>
        </button>
        <ChannelMonitor compact />
      </footer>
    </aside>
  );
}
