/**
 * RoutineDraftCard — Wave 4, item 2: a compact in-transcript card
 * for a routine draft the bot staged from a chat turn (Wave 3's
 * `routine_draft` tool).
 *
 * The card CONFIRMS and OPENS — it never creates or saves anything:
 * its one action dispatches `boom:open-routine-draft`, which App
 * turns into "open the BotPanel + load this draft into the Routines
 * editor" (the same signal path Wave 3's auto-open uses). Saving
 * still happens only in the editor, through the pre-existing cron
 * create route — the Wave 3 guards are untouched. The hint line is
 * the editor's own banner string ("Draft from chat — nothing runs
 * until you save"), reused verbatim.
 *
 * Drafts are server state (GET /api/bots/{id}/routine-drafts, polled
 * here on a 5s cadence like App's own draft poll); ChatView places
 * each card by the span rule in lib/approvalPlacement. When the owner
 * saves or discards the draft in the editor it disappears from the
 * list — and from the transcript — on the next poll.
 */
import { useEffect, useState } from "react";
import { CalendarClock } from "lucide-react";
import { useLanguage } from "../lib/language";
import { getRoutineDrafts, type RoutineDraftSummary } from "../lib/api";

const POLL_MS = 5000;

/** The window event the draft card uses to ask App to open the
 *  Routines editor with a draft loaded (detail: {botId, draftId}). */
export const OPEN_ROUTINE_DRAFT_EVENT = "boom:open-routine-draft";

export function openRoutineDraft(botId: string, draftId: string): void {
  window.dispatchEvent(
    new CustomEvent(OPEN_ROUTINE_DRAFT_EVENT, { detail: { botId, draftId } }),
  );
}

/** Poll one bot's staged routine drafts (empty when botId is null). */
export function useRoutineDrafts(botId: string | null): RoutineDraftSummary[] {
  const [drafts, setDrafts] = useState<RoutineDraftSummary[]>([]);
  useEffect(() => {
    if (!botId) {
      setDrafts([]);
      return;
    }
    let alive = true;
    const load = async () => {
      if (typeof document !== "undefined" && document.hidden) return;
      try {
        const d = await getRoutineDrafts(botId);
        if (alive) setDrafts(d);
      } catch {
        /* drafts route unavailable (older core) — no cards */
      }
    };
    void load();
    const iv = window.setInterval(() => void load(), POLL_MS);
    return () => {
      alive = false;
      window.clearInterval(iv);
    };
  }, [botId]);
  return drafts;
}

export function RoutineDraftCard({
  draft,
  onOpen,
}: {
  draft: RoutineDraftSummary;
  /** Opens the staged draft in the Routines editor. Never saves. */
  onOpen: (draft: RoutineDraftSummary) => void;
}) {
  const { t } = useLanguage();
  return (
    <div className="approval-prompt-card routine-draft-card" data-kind="routine-draft">
      <CalendarClock size={15} className="approval-prompt-icon" />
      <div className="approval-prompt-body">
        <div className="approval-prompt-head">
          <span className="approval-prompt-title">
            {t("botPanel.routine.draftFromChat")}
            {draft.name ? ` · ${draft.name}` : ""}
          </span>
        </div>
        {draft.prompt && (
          <div className="approval-prompt-hint">{draft.prompt}</div>
        )}
        <div className="approval-prompt-hint">
          {t("botPanel.routine.draftBanner")}
        </div>
      </div>
      <div className="approval-prompt-actions">
        <button
          type="button"
          className="approval-prompt-allow"
          onClick={() => onOpen(draft)}
        >
          {t("botPanel.routine.draftReview")}
        </button>
      </div>
    </div>
  );
}
