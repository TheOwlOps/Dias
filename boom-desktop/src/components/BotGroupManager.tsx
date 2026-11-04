/**
 * BotGroupManager — create and manage groups of bots, and message them.
 *
 * A bot group is a named set of bots that can be addressed together:
 * sending a message to a group fans out to every member, and replies
 * are shown per bot. Groups are conversation spaces where multiple
 * bot personas can weigh in on the same thread.
 *
 * Endpoints (backed by the gateway bot-groups routes):
 *   POST   /api/bot-groups               {name, bot_ids[]} -> 201 {ok, group}
 *   GET    /api/bot-groups               -> {groups: [...], count}
 *   GET    /api/bot-groups/:id           -> {ok, group, messages: [...]}
 *   DELETE /api/bot-groups/:id           -> {ok: true}
 *   POST   /api/bot-groups/:id/bots      {bot_id} -> {ok, group}
 *   DELETE /api/bot-groups/:id/bots/:bot -> {ok, group}
 *   POST   /api/bot-groups/:id/message   {text, from_bot_id?} -> {ok, replies: [...]}
 *
 * All responses are validated at runtime (unknown + narrowing, same pattern
 * as BotManager / lib/api.ts); malformed shapes throw instead of rendering
 * garbage.
 */
import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import {
  ChevronLeft,
  ChevronRight,
  MessageSquare,
  Plus,
  RefreshCw,
  Search,
  Send,
  Trash2,
  UserMinus,
  UserPlus,
  Users,
  X,
} from "lucide-react";
import { formatFullTime, formatSmartTime } from "../lib/formatTime";
import {
  type BotGroup,
  type BotRef,
  type GroupMessage,
  type GroupReply,
  getGroups,
  getBotsRef,
  apiCreateGroup,
  apiGetGroupDetail,
  apiDeleteGroup,
  apiAddBotToGroup,
  apiRemoveBotFromGroup,
  apiMessageGroup,
  apiSetGroupChief,
} from "../lib/botGroups";
import { BoomiEmptyState } from "./BoomiEmptyState";
import { BotAvatar } from "./BotAvatar";
import { ChiefPicker } from "./group-create/ChiefPicker";
import { GroupCreatePreview } from "./group-create/GroupCreatePreview";
import { useLanguage } from "../lib/language";
import { groupWizardValidity } from "../lib/groupWizard";

/* ------------------------------------------------------------ shared modal */

const inputCls =
  "w-full rounded border border-[var(--border)] bg-[var(--bg)] px-3 py-2 text-sm text-[var(--text)] placeholder:text-[var(--muted)] focus:border-[var(--muted)] focus:outline-none";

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
  // Exit motion (Grok-smooth, Son 2026-10-26): closes the shell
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

/* ---------------------------------------------------------- new group modal */

export function NewGroupModal({
  bots,
  onClose,
  onCreated,
}: {
  bots: BotRef[];
  onClose(): void;
  onCreated(group: BotGroup): void;
}) {
  const { t } = useLanguage();
  const stepKeys = [
    "group.create.stepMembers",
    "group.create.stepName",
    "group.create.stepChief",
    "group.create.stepReview",
  ] as const;
  const [step, setStep] = useState(0);
  const [name, setName] = useState("");
  const [selected, setSelected] = useState<string[]>([]);
  const [chiefId, setChiefId] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [showNameError, setShowNameError] = useState(false);
  const [phase, setPhase] = useState<"idle" | "creating" | "setting-chief">("idle");
  const [formError, setFormError] = useState<string | null>(null);
  const [chiefError, setChiefError] = useState<string | null>(null);
  // W7 (wave-2 a11y): on a step change, land focus inside the new step
  // instead of letting it fall to <body> when the old step unmounts
  // (e.g. Enter in the name field). Steps with their own autoFocus
  // (the name input) keep it — the effect only rescues lost focus or
  // focus left outside the step body.
  const stepBodyRef = useRef<HTMLDivElement>(null);
  const firstStepRender = useRef(true);
  useEffect(() => {
    if (firstStepRender.current) {
      firstStepRender.current = false;
      return;
    }
    const root = stepBodyRef.current;
    if (!root) return;
    const active = document.activeElement;
    if (active && active !== document.body && root.contains(active)) return;
    const target =
      root.querySelector<HTMLElement>(
        'input[type="radio"]:checked, [role="radio"][aria-checked="true"]',
      ) ??
      root.querySelector<HTMLElement>('input, [role="radio"], button') ??
      root;
    target.focus({ preventScroll: true });
  }, [step ]);
  const createdGroupRef = useRef<BotGroup | null>(null);
  const inFlightRef = useRef(false);
  const nameInputId = useId();
  const nameErrorId = useId();

  const saving = phase !== "idle";
  // While a submit is in flight the wizard locks itself: backdrop clicks,
  // the X and Cancel all route through this guard instead of closing.
  const handleClose = useCallback(() => {
    if (!saving) onClose();
  }, [saving, onClose]);

  // Chief invariant: the chief is always a selected member. The default is
  // the first selected bot; deselecting the chief falls back to the new
  // first selection, and an empty selection clears the chief (which then
  // blocks Next on the chief step and submit on the review step).
  useEffect(() => {
    setChiefId((prev) => {
      if (selected.length === 0) return null;
      if (prev !== null && selected.includes(prev)) return prev;
      return selected[0];
    });
  }, [selected]);

  const selectedBots = useMemo(
    () =>
      selected
        .map((id) => bots.find((b) => b.id === id))
        .filter((b): b is BotRef => b !== undefined),
    [selected, bots],
  );

  const filteredBots = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return bots;
    return bots.filter((b) => b.name.toLowerCase().includes(q));
  }, [bots, query]);

  const { atCap, nameValid, membersValid, chiefValid, canProceed, canSubmit } =
    groupWizardValidity({ step, name, selected, chiefId });

  const toggle = (botId: string) => {
    setSelected((prev) => {
      if (prev.includes(botId)) return prev.filter((b) => b !== botId);
      // A group holds at most 6 bots (backend enforces the same rule).
      if (prev.length >= 6) return prev;
      return [...prev, botId];
    });
  };

  const goNext = () => {
    if (saving) return;
    if (step === 1 && !nameValid) {
      setShowNameError(true);
      return;
    }
    if (!canProceed) return;
    setStep((s) => Math.min(s + 1, 3));
  };

  const goBack = () => {
    if (saving) return;
    setStep((s) => Math.max(s - 1, 0));
  };

  const handleEditJump = (target: "members" | "name" | "chief") => {
    if (saving) return;
    setStep(target === "members" ? 0 : target === "name" ? 1 : 2);
  };

  // Submit from the review step. The POST runs at most once: the created
  // group is kept in createdGroupRef, so a failed chief PUT can be retried
  // (PUT only) or skipped (finish with the server's default chief) without
  // ever creating a duplicate group.
  const create = async () => {
    if (inFlightRef.current) return;
    if (createdGroupRef.current) return;
    if (!canSubmit) return;
    setFormError(null);
    setChiefError(null);
    inFlightRef.current = true;
    setPhase("creating");
    try {
      // Selection order is meaningful downstream — never sorted.
      const group = await apiCreateGroup(name.trim(), selected);
      createdGroupRef.current = group;
      if (chiefId !== null && chiefId !== group.chief_bot_id) {
        setPhase("setting-chief");
        try {
          const updated = await apiSetGroupChief(group.id, chiefId);
          onCreated(updated);
        } catch {
          setChiefError(t("group.setChiefFailed"));
        }
      } else {
        onCreated(group);
      }
    } catch (err) {
      setFormError(err instanceof Error ? err.message : t("group.createFailed"));
    } finally {
      inFlightRef.current = false;
      setPhase("idle");
    }
  };

  const retrySetChief = async () => {
    const group = createdGroupRef.current;
    if (!group || chiefId === null || inFlightRef.current) return;
    setChiefError(null);
    inFlightRef.current = true;
    setPhase("setting-chief");
    try {
      const updated = await apiSetGroupChief(group.id, chiefId);
      onCreated(updated);
    } catch {
      setChiefError(t("group.setChiefFailed"));
    } finally {
      inFlightRef.current = false;
      setPhase("idle");
    }
  };

  const continueWithDefaultChief = () => {
    const group = createdGroupRef.current;
    if (group) onCreated(group);
  };

  return (
    <ModalShell label={t("group.newBotGroup")} maxWidth="max-w-2xl" onClose={handleClose}>
      <div className="mb-4 flex flex-wrap items-center justify-between gap-2">
        <h3 className="min-w-0 flex-1 font-semibold text-[var(--text)]">{t("group.newBotGroup")}</h3>
        <button
          onClick={handleClose}
          disabled={saving}
          aria-label={t("group.close")}
          className="shrink-0 text-[var(--muted)] hover:text-[var(--text)] disabled:opacity-50"
        >
          <X size={18} />
        </button>
      </div>

      <ol className="mb-5 flex flex-wrap items-center gap-x-2 gap-y-1" aria-label={t("group.newBotGroup")}>
        {stepKeys.map((key, i) => (
          <li
            key={key}
            aria-current={i === step ? "step" : undefined}
            className="flex items-center gap-2"
          >
            <span
              className={`flex items-center gap-1.5 text-xs ${
                i === step
                  ? "font-semibold text-[var(--text)]"
                  : "text-[var(--muted)]"
              }`}
            >
              <span
                aria-hidden="true"
                className={`flex h-5 w-5 items-center justify-center rounded-full border text-[11px] ${
                  i === step
                    ? "border-[var(--text)] bg-[var(--surface-2)]"
                    : "border-[var(--border)]"
                }`}
              >
                {i + 1}
              </span>
              {t(key)}
            </span>
            {i < stepKeys.length - 1 && (
              <ChevronRight size={12} aria-hidden="true" className="text-[var(--muted)]" />
            )}
          </li>
        ))}
      </ol>

      {/* Announce step changes to screen readers (the stepper only
          flips aria-current silently otherwise). */}
      <div className="sr-only" role="status">
        {t(stepKeys[step ])}
      </div>

      {step === 0 && (
        <div className="mb-4" ref={stepBodyRef} tabIndex={-1}>
          <div className="mb-1 flex items-center justify-between gap-2">
            <span className="text-xs text-[var(--muted)]">
              {t("group.members")} ({selected.length}/6)
            </span>
            {selected.length > 0 && (
              <button
                type="button"
                onClick={() => setSelected([])}
                disabled={saving}
                aria-label={t("group.create.clearSelection")}
                title={t("group.create.clearSelection")}
                className="rounded p-1 text-[var(--muted)] hover:bg-[var(--surface-2)] hover:text-[var(--text)] disabled:opacity-50"
              >
                <X size={14} />
              </button>
            )}
          </div>
          <p className="mb-2 text-xs text-[var(--muted)]">
            {t("group.selectedCount", { count: selected.length })} — {t("group.sizeRule")}
          </p>
          {bots.length < 2 ? (
            <p className="rounded border border-[var(--border)] px-3 py-3 text-sm italic text-[var(--muted)]">
              {t("group.noBotsYet")}
            </p>
          ) : (
            <>
              <div className="relative mb-2">
                <Search
                  size={14}
                  aria-hidden="true"
                  className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 text-[var(--muted)]"
                />
                <input
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  placeholder={t("common.search")}
                  aria-label={t("common.search")}
                  autoFocus
                  disabled={saving}
                  className={`${inputCls} pl-8`}
                />
              </div>
              <div className="max-h-56 overflow-y-auto rounded border border-[var(--border)]">
                <ul className="divide-y divide-[var(--border)]">
                  {filteredBots.map((b) => {
                    const checked = selected.includes(b.id);
                    const disabled = saving || (!checked && atCap);
                    return (
                      <li key={b.id}>
                        <label
                          className={`flex items-center gap-3 px-3 py-2 ${
                            disabled
                              ? "cursor-not-allowed opacity-50"
                              : "cursor-pointer hover:bg-[color-mix(in_srgb,var(--surface-2)_50%,transparent)]"
                          }`}
                        >
                          <input
                            type="checkbox"
                            checked={checked}
                            disabled={disabled}
                            onChange={() => toggle(b.id)}
                            className="h-4 w-4 accent-[var(--muted)]"
                          />
                          <BotAvatar botId={b.id} avatarVariant={b.avatar_variant} color={b.avatar_color ?? undefined} name={b.name} emoji={b.avatar_emoji} size={24} status="idle" />
                          <span className="text-sm text-[var(--text)]">{b.name}</span>
                        </label>
                      </li>
                    );
                  })}
                </ul>
                {filteredBots.length === 0 && (
                  <p className="px-3 py-3 text-sm italic text-[var(--muted)]">
                    {t("group.create.noBotMatches")}
                  </p>
                )}
              </div>
              {atCap && (
                <p className="mt-2 text-xs text-[var(--muted)]">{t("group.sizeRule")}</p>
              )}
            </>
          )}
        </div>
      )}

      {step === 1 && (
        <div className="mb-4" ref={stepBodyRef} tabIndex={-1}>
          <label htmlFor={nameInputId} className="mb-1 block text-xs text-[var(--muted)]">
            {t("group.groupName")}
          </label>
          <input
            id={nameInputId}
            value={name}
            onChange={(e) => {
              setName(e.target.value);
              if (e.target.value.trim()) setShowNameError(false);
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                goNext();
              }
            }}
            placeholder={t("group.groupNamePlaceholder")}
            autoFocus
            disabled={saving}
            aria-invalid={showNameError && !nameValid ? true : undefined}
            aria-describedby={showNameError && !nameValid ? nameErrorId : undefined}
            className={inputCls}
          />
          {showNameError && !nameValid && (
            <p id={nameErrorId} role="alert" className="mt-2 text-sm text-[var(--text)]">
              {t("group.nameRequired")}
            </p>
          )}
        </div>
      )}

      {step === 2 && (
        <div className="mb-4" ref={stepBodyRef} tabIndex={-1}>
          <ChiefPicker
            members={selectedBots}
            value={chiefId}
            onChange={setChiefId}
            disabled={saving}
          />
        </div>
      )}

      {step === 3 && (
        <div className="mb-4" ref={stepBodyRef} tabIndex={-1}>
          <GroupCreatePreview
            name={name}
            members={selectedBots}
            chiefId={chiefId}
            onEdit={saving || chiefError ? undefined : handleEditJump}
          />
          {formError && (
            <p
              role="alert"
              className="mt-3 rounded border border-[var(--border)] bg-[color-mix(in_srgb,var(--bg)_50%,transparent)] px-3 py-2 text-sm text-[var(--text)]"
            >
              {formError}
            </p>
          )}
          {chiefError && (
            <div className="mt-3">
              <p
                role="alert"
                className="rounded border border-[var(--border)] bg-[color-mix(in_srgb,var(--bg)_50%,transparent)] px-3 py-2 text-sm text-[var(--text)]"
              >
                {chiefError}
              </p>
              <div className="mt-2 flex flex-wrap justify-end gap-2">
                <button
                  type="button"
                  onClick={continueWithDefaultChief}
                  disabled={saving}
                  className="rounded border border-[var(--border)] px-3 py-1.5 text-sm text-[var(--text)] hover:bg-[var(--surface-2)] disabled:opacity-50"
                >
                  {t("group.createGroup")}
                </button>
                <button
                  type="button"
                  onClick={() => void retrySetChief()}
                  disabled={saving}
                  className="rounded bg-[var(--accent)] px-3 py-1.5 text-sm text-[var(--bg)] hover:bg-[var(--accent-hover)] disabled:opacity-50"
                >
                  {t("common.retry")}
                </button>
              </div>
            </div>
          )}
        </div>
      )}

      <div className="flex items-center justify-between gap-2">
        <div>
          {step > 0 && (
            <button
              type="button"
              onClick={goBack}
              disabled={saving}
              className="flex items-center gap-1 rounded border border-[var(--border)] px-3 py-1.5 text-sm text-[var(--text)] hover:bg-[var(--surface-2)] disabled:opacity-50"
            >
              <ChevronLeft size={14} aria-hidden="true" />
              {t("setup.back")}
            </button>
          )}
        </div>
        <div className="flex gap-2">
          <button
            type="button"
            onClick={handleClose}
            disabled={saving}
            className="rounded border border-[var(--border)] px-3 py-1.5 text-sm text-[var(--text)] hover:bg-[var(--surface-2)] disabled:opacity-50"
          >
            {t("group.cancel")}
          </button>
          {step < 3 ? (
            <button
              type="button"
              onClick={goNext}
              disabled={saving || !canProceed}
              className="flex items-center gap-1 rounded bg-[var(--accent)] px-3 py-1.5 text-sm text-[var(--bg)] hover:bg-[var(--accent-hover)] disabled:opacity-50"
            >
              {t(stepKeys[step + 1])}
              <ChevronRight size={14} aria-hidden="true" />
            </button>
          ) : (
            !chiefError && (
              <button
                type="button"
                onClick={() => void create()}
                disabled={saving || !canSubmit}
                className="rounded bg-[var(--accent)] px-3 py-1.5 text-sm text-[var(--bg)] hover:bg-[var(--accent-hover)] disabled:opacity-50"
              >
                {saving
                  ? phase === "setting-chief"
                    ? t("group.saving")
                    : t("group.creating")
                  : t("group.createGroup")}
              </button>
            )
          )}
        </div>
      </div>
    </ModalShell>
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
  onNew,
  onDeleted,
}: {
  groups: BotGroup[];
  bots: BotRef[];
  loading: boolean;
  error: string | null;
  onReload(): void;
  onOpen(id: string): void;
  onNew(): void;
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
      <button
        onClick={onNew}
        className="flex shrink-0 items-center gap-1.5 rounded bg-[var(--accent)] px-3 py-2 text-sm text-[var(--bg)] hover:bg-[var(--accent-hover)]"
      >
        <Plus size={14} /> {t("group.newGroup")}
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
          actionLabel={`＋ ${t("group.newGroup")}`}
          onAction={onNew}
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
  const [input, setInput] = useState("");
  const [fromBotId, setFromBotId] = useState("");
  const [sending, setSending] = useState(false);
  const [sendError, setSendError] = useState<string | null>(null);
  const [addBotId, setAddBotId] = useState("");
  const [adding, setAdding] = useState(false);
  const [removingId, setRemovingId] = useState<string | null>(null);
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

  const send = async () => {
    setSendError(null);
    const text = input.trim();
    if (!text || sending) return;
    setSending(true);
    try {
      const replies = await apiMessageGroup(groupId, text, fromBotId || undefined);
      const now = new Date().toISOString();
      const userEntry: GroupMessage = {
        id: `local-${Date.now()}`,
        bot_id: fromBotId,
        bot_name: fromBotId ? (botById.get(fromBotId)?.name ?? "You") : "You",
        text,
        created_at: now,
        reactions: [],
      };
      const replyEntries: GroupMessage[] = replies.map((r, i) => ({
        id: `reply-${Date.now()}-${i}`,
        bot_id: r.bot_id,
        bot_name: r.bot_name,
        text: r.reply,
        created_at: now,
        reactions: [],
      }));
      setMessages((prev) => [...prev, userEntry, ...replyEntries]);
      setInput("");
    } catch (err) {
      setSendError(err instanceof Error ? err.message : t("group.sendFailed"));
    } finally {
      setSending(false);
    }
  };

  const addBot = async () => {
    if (!addBotId || adding) return;
    setAdding(true);
    try {
      const updated = await apiAddBotToGroup(groupId, addBotId);
      setGroup(updated);
      setAddBotId("");
    } catch (err) {
      setError(err instanceof Error ? err.message : t("group.addBotFailed"));
    } finally {
      setAdding(false);
    }
  };

  const removeBot = async (botId: string) => {
    if (removingId) return;
    setRemovingId(botId);
    try {
      const updated = await apiRemoveBotFromGroup(groupId, botId);
      setGroup(updated);
      if (fromBotId === botId) setFromBotId("");
    } catch (err) {
      setError(err instanceof Error ? err.message : t("group.removeBotFailed"));
    } finally {
      setRemovingId(null);
    }
  };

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
  const addableBots = bots.filter((b) => !group.bot_ids.includes(b.id));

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
                <button
                  onClick={() => void removeBot(m.id)}
                  disabled={removingId !== null}
                  aria-label={t("group.removeFromGroupAria", { name: m.name })}
                  title={t("group.removeFromGroupAria", { name: m.name })}
                  className="shrink-0 rounded p-1 text-[var(--muted)] hover:bg-[color-mix(in_srgb,var(--bg)_50%,transparent)] disabled:opacity-50"
                >
                  {removingId === m.id ? (
                    <RefreshCw size={14} className="animate-spin" />
                  ) : (
                    <UserMinus size={14} />
                  )}
                </button>
              </li>
            ))}
          </ul>
        )}
        {addableBots.length > 0 && (
          <div className="flex flex-wrap gap-2">
            <select
              value={addBotId}
              onChange={(e) => setAddBotId(e.target.value)}
              aria-label={t("group.botToAdd")}
              className="min-w-0 flex-1 basis-40 rounded border border-[var(--border)] bg-[var(--bg)] px-2 py-1.5 text-sm text-[var(--text)]"
            >
              <option value="">{t("group.addABot")}</option>
              {addableBots.map((b) => (
                <option key={b.id} value={b.id}>
                  {b.name}
                </option>
              ))}
            </select>
            <button
              onClick={() => void addBot()}
              disabled={!addBotId || adding}
              className="flex shrink-0 items-center gap-1 rounded bg-[var(--accent)] px-3 py-1.5 text-sm text-[var(--bg)] hover:bg-[var(--accent-hover)] disabled:opacity-50"
            >
              {adding ? t("group.adding") : (
                <>
                  <UserPlus size={14} /> {t("group.add")}
                </>
              )}
            </button>
          </div>
        )}
      </div>

      {/* Messages */}
      <div className="mb-4 max-h-[40vh] min-h-40 min-w-0 overflow-y-auto rounded-lg border border-[var(--border)] bg-[var(--surface)] p-3">
        {messages.length === 0 ? (
          <div className="flex h-40 flex-col items-center justify-center text-center">
            <MessageSquare size={24} className="mb-2 text-[var(--muted)]" />
            <p className="text-sm text-[var(--muted)]">{t("group.noMessagesYet")}</p>
            <p className="mt-1 text-xs text-[var(--muted)]">
              {t("group.sayHelloHint")}
            </p>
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

      {/* Composer */}
      {sendError && (
        <p className="mb-2 rounded border border-[var(--border)] bg-[color-mix(in_srgb,var(--bg)_50%,transparent)] px-3 py-2 text-sm text-[var(--text)]">
          {sendError}
        </p>
      )}
      <div className="flex flex-wrap gap-2">
        {members.length > 0 && (
          <select
            value={fromBotId}
            onChange={(e) => setFromBotId(e.target.value)}
            aria-label={t("group.sendAs")}
            title={t("group.sendAsTitle")}
            className="w-full min-w-0 max-w-full rounded border border-[var(--border)] bg-[var(--bg)] px-2 py-2 text-sm text-[var(--text)] sm:w-auto sm:max-w-36"
          >
            <option value="">{t("group.everyone")}</option>
            {members.map((m) => (
              <option key={m.id} value={m.id}>
                {t("group.sendAsOptionNamed", { name: m.name })}
              </option>
            ))}
          </select>
        )}
        <input
          value={input}
          onChange={(e) => setInput(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") void send();
          }}
          placeholder={t("group.messageToGroup", { name: group.name })}
          aria-label={t("group.messageTheGroup")}
          className="min-w-0 flex-1 basis-40 rounded border border-[var(--border)] bg-[var(--bg)] px-3 py-2 text-sm text-[var(--text)] placeholder:text-[var(--muted)]"
        />
        <button
          onClick={() => void send()}
          disabled={sending || !input.trim()}
          aria-label={t("group.sendMessage")}
          className="shrink-0 rounded bg-[var(--accent)] px-3 py-2 text-sm text-[var(--bg)] hover:bg-[var(--accent-hover)] disabled:opacity-50"
        >
          {sending ? <RefreshCw size={16} className="animate-spin" /> : <Send size={16} />}
        </button>
      </div>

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
  const [creating, setCreating] = useState(false);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const [g, b] = await Promise.all([getGroups(), getBotsRef()]);
      setGroups(g);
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

  const handleCreated = (group: BotGroup) => {
    setGroups((prev) => [...prev, group]);
    setCreating(false);
    setOpenId(group.id);
  };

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
          onNew={() => setCreating(true)}
          onDeleted={handleDeleted}
        />
      )}

      {creating && (
        <NewGroupModal bots={bots} onClose={() => setCreating(false)} onCreated={handleCreated} />
      )}
    </div>
  );
}
