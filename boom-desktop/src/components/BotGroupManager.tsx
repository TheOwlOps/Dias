/**
 * BotGroupManager — shared group pieces for the desktop UI.
 *
 * Group sunset: groups are read-only and can no longer be created, so
 * this module no longer carries a create flow or a group composer.
 * What remains is on real execution paths: the DeleteGroupModal and
 * MemberAvatarStack (used by GroupChatView, the Sidebar and
 * GroupOnboardingEmpty) plus a read-only list/detail manager that
 * shows group history and still allows deleting a group.
 *
 * Endpoints (backed by the gateway bot-groups routes):
 *   GET    /api/bot-groups               -> {groups: [...], count}
 *   GET    /api/bot-groups/:id           -> {ok, group, messages: [...]}
 *   DELETE /api/bot-groups/:id           -> {ok: true}
 *
 * All responses are validated at runtime (unknown + narrowing, same pattern
 * as BotManager / lib/api.ts); malformed shapes throw instead of rendering
 * garbage.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ChevronLeft,
  MessageSquare,
  RefreshCw,
  Trash2,
  Users,
} from "lucide-react";
import { formatFullTime, formatSmartTime } from "../lib/formatTime";
import {
  type BotGroup,
  type BotRef,
  type GroupMessage,
  getGroups,
  getBotsRef,
  apiGetGroupDetail,
  apiDeleteGroup,
} from "../lib/botGroups";
import { BoomiEmptyState } from "./BoomiEmptyState";
import { BotAvatar } from "./BotAvatar";
import { useLanguage } from "../lib/language";

/* ------------------------------------------------------------ shared modal */

const FOCUSABLE_SELECTOR =
  'a[href], button:not([disabled]), textarea:not([disabled]), input:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])';

function ModalShell({
  label,
  maxWidth,
  onClose,
  children,
}: {
  label: string;
  maxWidth: string;
  onClose(): void;
  children: React.ReactNode;
}) {
  const panelRef = useRef<HTMLDivElement>(null);
  // Callers pass inline onClose closures whose identity changes on every
  // render; keep the latest one in a ref so the mount-only focus effect
  // below does not re-run (and steal focus) on re-renders.
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  // Exit motion: closes the shell
  // itself owns (overlay click, Escape) play a 140ms fade-out
  // before the caller's onClose unmounts the modal. Entrance is
  // the shared .fade-in / .dialog-pop-in pair (<=180ms, no bounce).
  const [closing, setClosing] = useState(false);
  const closeTimer = useRef<number | null>(null);
  const requestClose = () => {
    if (closing) return;
    setClosing(true);
    closeTimer.current = window.setTimeout(() => onCloseRef.current(), 140);
  };
  const requestCloseRef = useRef(requestClose);
  requestCloseRef.current = requestClose;
  useEffect(
    () => () => {
      if (closeTimer.current !== null) window.clearTimeout(closeTimer.current);
    },
    [],
  );
  // Capture the element that opened the modal during the first render —
  // before the DOM commits. Reading document.activeElement inside the
  // effect instead would be too late for children with autoFocus (the
  // focus would already have moved into the dialog, and that in-dialog
  // element would be mistaken for the opener to restore focus to).
  const [previouslyFocused] = useState<HTMLElement | null>(() =>
    document.activeElement instanceof HTMLElement ? document.activeElement : null,
  );

  useEffect(() => {
    const panel = panelRef.current;
    if (!panel) return;

    // Visibility is not filtered via offsetParent/getClientRects: those
    // are null/empty for fixed-position ancestors and under jsdom, which
    // would wrongly drop every focusable element in the dialog.
    const getFocusable = () =>
      Array.from(panel.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR)).filter(
        (el) =>
          !el.hasAttribute("hidden") &&
          !(el instanceof HTMLInputElement && el.type === "hidden"),
      );

    // Initial focus: keep focus that is already inside the dialog (e.g. an
    // autoFocus input in the child), otherwise focus the first focusable
    // element, falling back to the panel container itself.
    if (!panel.contains(document.activeElement)) {
      const focusable = getFocusable();
      (focusable[0] ?? panel).focus();
    }

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        requestCloseRef.current();
        return;
      }
      if (e.key !== "Tab") return;
      const focusable = getFocusable();
      if (focusable.length === 0) {
        e.preventDefault();
        panel.focus();
        return;
      }
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      const active = document.activeElement;
      if (e.shiftKey) {
        if (active === first || !panel.contains(active)) {
          e.preventDefault();
          last.focus();
        }
      } else if (active === last || !panel.contains(active)) {
        e.preventDefault();
        first.focus();
      }
    };
    document.addEventListener("keydown", onKeyDown, true);

    return () => {
      document.removeEventListener("keydown", onKeyDown, true);
      // Restore focus to the element that opened the modal, if it is
      // still in the document and was not itself inside the dialog.
      if (previouslyFocused && previouslyFocused.isConnected && !panel.contains(previouslyFocused)) {
        previouslyFocused.focus();
      }
    };
  }, []);

  return (
    <div
      className={`fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4 ${closing ? "fade-out" : "fade-in"}`}
      onClick={requestClose}
      role="dialog"
      aria-modal="true"
      aria-label={label}
    >
      <div
        ref={panelRef}
        tabIndex={-1}
        className={`mx-auto max-h-[90vh] w-full min-w-0 overflow-y-auto rounded-[var(--radius-modal)] bg-[var(--surface)] p-4 sm:p-5 ${maxWidth} ${closing ? "dialog-pop-out" : "dialog-pop-in"}`}
        onClick={(e) => e.stopPropagation()}
      >
        {children}
      </div>
    </div>
  );
}

/* -------------------------------------------------------- delete group modal */

export function DeleteGroupModal({
  group,
  onClose,
  onDeleted,
}: {
  group: BotGroup;
  onClose(): void;
  onDeleted(id: string): void;
}) {
  const { t } = useLanguage();
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);

  const confirm = async () => {
    setDeleteError(null);
    setDeleting(true);
    try {
      await apiDeleteGroup(group.id);
      onDeleted(group.id);
    } catch (err) {
      setDeleteError(err instanceof Error ? err.message : t("group.deleteFailed"));
    } finally {
      setDeleting(false);
    }
  };

  return (
    <ModalShell label={t("group.deleteGroupNamed", { name: group.name })} maxWidth="max-w-sm" onClose={onClose}>
      <h3 className="mb-2 break-words font-semibold text-[var(--text)]">{t("group.deleteGroupQuestion")}</h3>
      <p className="mb-3 break-words text-sm text-[var(--muted)]">
        {t("group.deleteGroupConfirm", { name: group.name })}
      </p>
      {deleteError && (
        <p role="alert" className="mb-3 rounded border border-[var(--border)] bg-[color-mix(in_srgb,var(--bg)_50%,transparent)] px-3 py-2 text-sm text-[var(--text)]">
          {deleteError}
        </p>
      )}
      <div className="flex flex-wrap justify-end gap-2">
        <button
          onClick={onClose}
          disabled={deleting}
          className="rounded border border-[var(--border)] px-3 py-1.5 text-sm text-[var(--text)] hover:bg-[var(--surface-2)] disabled:opacity-50"
        >
          {t("group.cancel")}
        </button>
        <button
          onClick={() => void confirm()}
          disabled={deleting}
          className="rounded bg-[var(--muted)] px-3 py-1.5 text-sm text-[var(--bg)] hover:bg-[color-mix(in_srgb,var(--muted)_70%,var(--text))] disabled:opacity-50"
        >
          {deleting ? t("group.deleting") : t("group.delete")}
        </button>
      </div>
    </ModalShell>
  );
}

/* ------------------------------------------------------------------ avatar */

export function MemberAvatarStack({
  bots,
  size = 28,
  max = 5,
  chiefId,
  layout = "overlap",
}: {
  bots: BotRef[];
  size?: number;
  max?: number;
  chiefId?: string | null;
  layout?: "overlap" | "grid";
}) {
  // Stable chief-first ordering: move only the chief to the front and keep
  // the relative order of every other member. Without a (found) chief the
  // original `bots` order — and reference — is kept untouched.
  const chiefIndex = chiefId ? bots.findIndex((b) => b.id === chiefId) : -1;
  const ordered =
    chiefIndex > 0
      ? [bots[chiefIndex], ...bots.slice(0, chiefIndex), ...bots.slice(chiefIndex + 1)]
      : bots;
  // Real member names only; an empty list yields an empty label.
  const label = ordered.map((b) => b.name).join(", ");

  if (layout === "grid") {
    const cellSize = Math.floor(size / 2) - 1;
    const hasOverflow = ordered.length > 4;
    // Overflow calculation: only the first 3 members are shown as avatars
    // and the 4th cell is the badge, so the badge counts every member not
    // shown as an avatar: extra = ordered.length - 3
    // (e.g. 6 members -> 3 avatars + a "+3" badge cell).
    const gridShown = hasOverflow ? ordered.slice(0, 3) : ordered.slice(0, 4);
    const gridExtra = hasOverflow ? ordered.length - 3 : 0;
    return (
      <div
        role="img"
        title={label}
        aria-label={label}
        className="grid shrink-0"
        style={{
          width: size,
          height: size,
          gridTemplateColumns: `repeat(2, ${cellSize}px)`,
          gridTemplateRows: `repeat(2, ${cellSize}px)`,
          gap: 2,
        }}
      >
        {gridShown.map((b) => (
          <span key={b.id} className="flex items-center justify-center overflow-hidden rounded-full">
            <BotAvatar botId={b.id} avatarVariant={b.avatar_variant} color={b.avatar_color ?? undefined} name={b.name} emoji={b.avatar_emoji} size={cellSize} status="idle" />
          </span>
        ))}
        {hasOverflow && (
          <span
            aria-hidden="true"
            className="flex items-center justify-center rounded-full bg-[var(--surface-2)] text-[var(--text)]"
            style={{ width: cellSize, height: cellSize, fontSize: 10 }}
          >
            +{gridExtra}
          </span>
        )}
      </div>
    );
  }

  const shown = ordered.slice(0, max);
  const extra = ordered.length - shown.length;
  return (
    <div role="img" title={label} aria-label={label} className="flex items-center">
      {shown.map((b, i) => (
        <span key={b.id} className="rounded-full ring-2 ring-[var(--surface)]" style={{ marginLeft: i === 0 ? 0 : -8 }}>
          <BotAvatar botId={b.id} avatarVariant={b.avatar_variant} color={b.avatar_color ?? undefined} name={b.name} emoji={b.avatar_emoji} size={size} status="idle" />
        </span>
      ))}
      {extra > 0 && (
        <span
          aria-hidden="true"
          className="flex items-center justify-center rounded-full bg-[var(--surface-2)] text-xs text-[var(--text)] ring-2 ring-[var(--surface)]"
          style={{ width: size, height: size, marginLeft: -8 }}
        >
          +{extra}
        </span>
      )}
    </div>
  );
}

/* --------------------------------------------------------------- group list */

function GroupListView({
  groups,
  bots,
  loading,
  error,
  onReload,
  onOpen,
  onDeleted,
}: {
  groups: BotGroup[];
  bots: BotRef[];
  loading: boolean;
  error: string | null;
  onReload(): void;
  onOpen(id: string): void;
  onDeleted(id: string): void;
}) {
  const { t } = useLanguage();
  const [confirmDelete, setConfirmDelete] = useState<BotGroup | null>(null);
  const botById = useMemo(() => new Map(bots.map((b) => [b.id, b])), [bots]);

  const header = (
    <div className="mb-4 flex flex-wrap items-center gap-2">
      <div className="flex min-w-0 flex-1 items-center gap-2 text-[var(--muted)]">
        <Users size={16} className="shrink-0" />
        <span className="min-w-0 break-words text-sm">
          {groups.length === 0
            ? t("group.noGroups")
            : t(groups.length === 1 ? "group.groupCountOne" : "group.groupCount", {
                count: groups.length,
              })}
        </span>
      </div>
      <button
        onClick={onReload}
        aria-label={t("group.reloadGroups")}
        className="shrink-0 rounded border border-[var(--border)] px-2.5 py-2 text-[var(--text)] hover:bg-[var(--surface-2)]"
      >
        <RefreshCw size={14} />
      </button>
    </div>
  );

  if (loading) {
    return (
      <div className="min-w-0">
        {header}
        <div className="grid grid-cols-1 gap-4 md:grid-cols-2">
          {Array.from({ length: 4 }, (_, i) => (
            <div key={i} className="animate-pulse rounded-lg border border-[var(--border)] bg-[var(--surface)] p-4">
              <div className="mb-2 h-4 w-1/2 rounded bg-[var(--surface-2)]" />
              <div className="h-7 w-24 rounded bg-[var(--surface-2)]" />
            </div>
          ))}
        </div>
      </div>
    );
  }

  return (
    <div className="min-w-0">
      {header}

      {error && (
        <div className="mb-4 flex flex-wrap items-center justify-between gap-2 rounded border border-[var(--border)] bg-[color-mix(in_srgb,var(--bg)_50%,transparent)] px-3 py-2">
          <p className="min-w-0 flex-1 break-words text-sm text-[var(--text)]">{error}</p>
          <button
            onClick={onReload}
            className="shrink-0 rounded border border-[var(--border)] px-2.5 py-1 text-xs text-[var(--text)] hover:bg-[color-mix(in_srgb,var(--surface)_50%,transparent)]"
          >
            {t("group.retry")}
          </button>
        </div>
      )}

      {groups.length === 0 ? (
        <BoomiEmptyState
          animation="sleeping"
          title={t("group.noBotGroupsYet")}
          description={t("group.noBotGroupsDesc")}
        />
      ) : (
        <div className="grid grid-cols-1 gap-4 md:grid-cols-2">
          {groups.map((g) => {
            const members = g.bot_ids
              .map((id) => botById.get(id))
              .filter((b): b is BotRef => b !== undefined);
            return (
              <article
                key={g.id}
                className="min-w-0 cursor-pointer rounded-lg border border-[var(--border)] bg-[var(--surface)] p-4 hover:bg-[color-mix(in_srgb,var(--surface-2)_40%,transparent)]"
                onClick={() => onOpen(g.id)}
                role="button"
                tabIndex={0}
                onKeyDown={(e) => {
                  if (e.key === "Enter") onOpen(g.id);
                }}
                aria-label={t("group.openGroupNamed", { name: g.name })}
              >
                <div className="mb-2 flex items-start justify-between gap-2">
                  <h3 className="min-w-0 flex-1 break-words font-semibold text-[var(--text)]">{g.name}</h3>
                  <button
                    onClick={(e) => {
                      e.stopPropagation();
                      setConfirmDelete(g);
                    }}
                    aria-label={t("group.deleteGroupNamed", { name: g.name })}
                    title={t("group.deleteGroup")}
                    className="shrink-0 rounded p-1 text-[var(--muted)] hover:bg-[color-mix(in_srgb,var(--bg)_50%,transparent)]"
                  >
                    <Trash2 size={14} />
                  </button>
                </div>
                <div className="mb-3 flex flex-wrap items-center gap-3">
                  <MemberAvatarStack bots={members} />
                  <span className="min-w-0 break-words text-xs text-[var(--muted)]">
                    {t(g.bot_ids.length === 1 ? "group.memberCountOne" : "group.memberCount", {
                      count: g.bot_ids.length,
                    })}
                  </span>
                </div>
                <p className="text-xs text-[var(--muted)]" title={formatFullTime(g.created_at)}>
                  {t("group.created")} {formatSmartTime(g.created_at) || "—"}
                </p>
              </article>
            );
          })}
        </div>
      )}

      {confirmDelete && (
        <DeleteGroupModal
          group={confirmDelete}
          onClose={() => setConfirmDelete(null)}
          onDeleted={(id) => {
            setConfirmDelete(null);
            onDeleted(id);
          }}
        />
      )}
    </div>
  );
}

/* -------------------------------------------------------------- group detail */

function GroupDetailView({
  groupId,
  bots,
  onBack,
  onGroupDeleted,
}: {
  groupId: string;
  bots: BotRef[];
  onBack(): void;
  onGroupDeleted(id: string): void;
}) {
  const { t } = useLanguage();
  const [group, setGroup] = useState<BotGroup | null>(null);
  const [messages, setMessages] = useState<GroupMessage[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const bottomRef = useRef<HTMLDivElement>(null);
  const firstRender = useRef(true);

  const botById = useMemo(() => new Map(bots.map((b) => [b.id, b])), [bots]);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const detail = await apiGetGroupDetail(groupId);
      setGroup(detail.group);
      setMessages(detail.messages);
    } catch (err) {
      setError(err instanceof Error ? err.message : t("group.loadFailed"));
    } finally {
      setLoading(false);
    }
  }, [groupId, t]);

  useEffect(() => {
    void load();
  }, [load]);

  // Scroll to bottom on new messages (skip the initial load scroll jump).
  useEffect(() => {
    if (firstRender.current) {
      firstRender.current = false;
      return;
    }
    bottomRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [messages]);

  if (loading) {
    return (
      <div className="min-w-0 animate-pulse">
        <div className="mb-4 h-5 w-40 max-w-full rounded bg-[var(--surface-2)]" />
        <div className="space-y-2">
          {[0, 1, 2].map((i) => (
            <div key={i} className="h-12 w-3/4 rounded-lg bg-[var(--surface-2)]" />
          ))}
        </div>
      </div>
    );
  }

  if (error || !group) {
    return (
      <div className="min-w-0">
        <button
          onClick={onBack}
          className="mb-4 flex flex-wrap items-center gap-1 text-sm text-[var(--muted)] hover:text-[var(--text)]"
        >
          <ChevronLeft size={16} /> {t("group.backToGroups")}
        </button>
        <div className="rounded border border-[var(--border)] bg-[color-mix(in_srgb,var(--bg)_50%,transparent)] px-3 py-4 text-center">
          <p className="mb-2 break-words text-sm text-[var(--text)]">{error ?? t("group.notFound")}</p>
          <button
            onClick={() => void load()}
            className="rounded border border-[var(--border)] px-3 py-1.5 text-xs text-[var(--text)] hover:bg-[color-mix(in_srgb,var(--surface)_50%,transparent)]"
          >
            {t("group.retry")}
          </button>
        </div>
      </div>
    );
  }

  const members = group.bot_ids
    .map((id) => botById.get(id))
    .filter((b): b is BotRef => b !== undefined);

  return (
    <div className="min-w-0">
      {/* Header */}
      <div className="mb-4 flex flex-wrap items-center gap-2">
        <button
          onClick={onBack}
          aria-label={t("group.backToGroups")}
          className="shrink-0 rounded border border-[var(--border)] p-1.5 text-[var(--text)] hover:bg-[var(--surface-2)]"
        >
          <ChevronLeft size={16} />
        </button>
        <div className="min-w-0 flex-1">
          <h3 className="break-words font-semibold text-[var(--text)]">{group.name}</h3>
          <p className="break-words text-xs text-[var(--muted)]">
            {t(group.bot_ids.length === 1 ? "group.memberCountOne" : "group.memberCount", {
              count: group.bot_ids.length,
            })}
            {group.created_at && (
              <span title={formatFullTime(group.created_at)}>
                {" "}· {t("group.created")} {formatSmartTime(group.created_at) || "—"}
              </span>
            )}
          </p>
        </div>
        <button
          onClick={() => setConfirmDelete(true)}
          aria-label={t("group.deleteGroupNamed", { name: group.name })}
          title={t("group.deleteGroup")}
          className="shrink-0 rounded border border-[var(--border)] px-2.5 py-1.5 text-xs text-[var(--muted)] hover:bg-[color-mix(in_srgb,var(--bg)_50%,transparent)]"
        >
          <Trash2 size={12} />
        </button>
      </div>

      {/* Members */}
      <div className="mb-4 min-w-0 rounded-lg border border-[var(--border)] bg-[var(--surface)] p-3">
        <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
          <span className="min-w-0 break-words text-xs font-medium text-[var(--muted)]">{t("group.members").toUpperCase()}</span>
        </div>
        {members.length === 0 ? (
          <p className="mb-2 text-sm italic text-[var(--muted)]">{t("group.noMembersYet")}</p>
        ) : (
          <ul className="mb-2 space-y-1">
            {members.map((m) => (
              <li key={m.id} className="flex min-w-0 items-center gap-2">
                <BotAvatar botId={m.id} avatarVariant={m.avatar_variant} color={m.avatar_color ?? undefined} name={m.name} emoji={m.avatar_emoji} size={28} status="idle" />
                <span className="min-w-0 flex-1 break-words text-sm text-[var(--text)]">{m.name}</span>
              </li>
            ))}
          </ul>
        )}
      </div>

      {/* Messages */}
      <div className="mb-4 max-h-[40vh] min-h-40 min-w-0 overflow-y-auto rounded-lg border border-[var(--border)] bg-[var(--surface)] p-3">
        {messages.length === 0 ? (
          <div className="flex h-40 flex-col items-center justify-center text-center">
            <MessageSquare size={24} className="mb-2 text-[var(--muted)]" />
            <p className="text-sm text-[var(--muted)]">{t("group.noMessagesYet")}</p>
          </div>
        ) : (
          <ul className="space-y-3">
            {messages.map((m) => {
              const isYou = m.bot_id === "";
              const ref = botById.get(m.bot_id);
              return (
                <li key={m.id} className={`flex min-w-0 gap-2 ${isYou ? "flex-row-reverse" : ""}`}>                  {!isYou && (
                    <BotAvatar
                      botId={m.bot_id} avatarVariant={ref?.avatar_variant} color={ref?.avatar_color ?? undefined}
                      name={m.bot_name}
                      emoji={ref?.avatar_emoji}
                      size={28}
                      status="idle"
                    />
                  )}
                  <div className={`min-w-0 max-w-[85%] sm:max-w-[80%] ${isYou ? "text-right" : ""}`}>
                    <div className="mb-0.5 break-words text-xs text-[var(--muted)]" title={formatFullTime(m.created_at)}>
                      {isYou ? t("group.you") : m.bot_name}
                      {formatSmartTime(m.created_at) && ` · ${formatSmartTime(m.created_at)}`}
                    </div>
                    <div
                      className={`inline-block rounded-lg px-3 py-2 text-sm ${
                        isYou
                          ? "bg-[var(--accent)] text-[var(--bg)]"
                          : "bg-[var(--surface-2)] text-[var(--text)]"
                      }`}
                    >
                      <p className="whitespace-pre-wrap break-words">{m.text}</p>
                    </div>
                  </div>
                </li>
              );
            })}
            <div ref={bottomRef} />
          </ul>
        )}
      </div>

      {/* Group sunset: no composer — the group is read-only history. */}
      <p className="rounded border border-[var(--border)] bg-[var(--surface)] px-3 py-2 text-sm text-[var(--muted)]" role="note">
        {t("group.readOnly.banner")}
      </p>

      {confirmDelete && (
        <DeleteGroupModal
          group={group}
          onClose={() => setConfirmDelete(false)}
          onDeleted={(id) => {
            setConfirmDelete(false);
            onGroupDeleted(id);
          }}
        />
      )}
    </div>
  );
}

/* --------------------------------------------------------------- root manager */

/** Bot group manager: list of groups + per-group detail view. */
export default function BotGroupManager() {
  const [groups, setGroups] = useState<BotGroup[]>([]);
  const [bots, setBots] = useState<BotRef[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [openId, setOpenId] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const [g, b] = await Promise.all([getGroups(), getBotsRef()]);
      // Hidden groups (group sunset) stay out of this list too.
      setGroups(g.filter((x) => !x.hidden));
      setBots(b);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load bot groups");
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const handleDeleted = (id: string) => {
    setGroups((prev) => prev.filter((g) => g.id !== id));
    setOpenId((prev) => (prev === id ? null : prev));
  };

  return (
    <div className="min-w-0">
      {openId ? (
        <GroupDetailView
          groupId={openId}
          bots={bots}
          onBack={() => {
            setOpenId(null);
            void load();
          }}
          onGroupDeleted={handleDeleted}
        />
      ) : (
        <GroupListView
          groups={groups}
          bots={bots}
          loading={loading}
          error={error}
          onReload={() => void load()}
          onOpen={setOpenId}
          onDeleted={handleDeleted}
        />
      )}
    </div>
  );
}
