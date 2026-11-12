/**
 * GroupDecisionPointer — Wave 2, item 5: no approval/secret/draft
 * cards inside groups (GrokBot's group rule). The group view renders
 * NO ApprovalCard; when a member bot has a pending decision, this
 * compact transcript-adjacent line names the bot in plain language
 * and points to where the decision lives — the bot's own DM, where
 * the full ApprovalCard renders.
 *
 * Why this is safe (traced, not assumed): ApprovalCard polls
 * GET /api/approvals and GET /api/tickets?state=needs_human GLOBALLY
 * — no bot or session filter — and ChatView mounts it unconditionally,
 * so every class of group-born pending (broker park, consent park,
 * Auto Review annotation riding a broker pending, needs-human ticket)
 * is rendered AND decidable from the parked bot's DM (decisions post
 * by pending/ticket id, not by surface). Auto Review's first-enable
 * section lives inside ApprovalCard and likewise stays reachable in
 * the DM. The sidebar roster independently flags the same bots via
 * its needs-attention poll, so a waiting bot is visible even with the
 * group closed. This component only READS the same two endpoints to
 * name the waiting member bots; it never decides anything.
 */
import { useEffect, useState } from "react";
import { ShieldAlert } from "lucide-react";
import { getApprovals, getNeedsHumanTickets } from "../lib/api";
import { useLanguage } from "../lib/language";

/** Same cadence as ApprovalCard's own poll. */
const POLL_MS = 2000;

export function GroupDecisionPointer({
  members,
  onOpenBot,
}: {
  members: ReadonlyArray<{ id: string; name: string }>;
  /** Navigate to a bot's DM (where its ApprovalCard lives). */
  onOpenBot?: (botId: string) => void;
}) {
  const { t } = useLanguage();
  const [waitingIds, setWaitingIds] = useState<ReadonlySet<string>>(new Set());
  const memberKey = members.map((m) => m.id).join(",");

  useEffect(() => {
    let alive = true;
    const memberIds = new Set(memberKey ? memberKey.split(",") : []);
    if (memberIds.size === 0) {
      setWaitingIds(new Set());
      return;
    }
    const poll = async () => {
      if (typeof document !== "undefined" && document.hidden) return;
      const ids = new Set<string>();
      // Fetched independently, mirroring ApprovalCard/Sidebar: one
      // failing endpoint never hides the other signal.
      try {
        const snap = await getApprovals();
        for (const p of snap.pending) {
          if (p.bot_id && memberIds.has(p.bot_id)) ids.add(p.bot_id);
        }
      } catch {
        /* server not up yet — the next poll retries */
      }
      try {
        const tickets = await getNeedsHumanTickets();
        for (const tk of tickets) {
          if (memberIds.has(tk.bot_id)) ids.add(tk.bot_id);
        }
      } catch {
        /* tickets route unavailable (older server) — approvals still work */
      }
      if (!alive) return;
      setWaitingIds((prev) => {
        const same =
          prev.size === ids.size && [...ids].every((id) => prev.has(id));
        return same ? prev : ids;
      });
    };
    void poll();
    const iv = window.setInterval(() => void poll(), POLL_MS);
    return () => {
      alive = false;
      window.clearInterval(iv);
    };
  }, [memberKey]);

  const waiting = members.filter((m) => waitingIds.has(m.id));
  if (waiting.length === 0) return null;

  return (
    <div className="group-decision-stack">
      {waiting.map((m) => {
        const label = t("group.decisionWaiting", { name: m.name });
        return onOpenBot ? (
          <button
            key={m.id}
            type="button"
            className="group-decision-line"
            onClick={() => onOpenBot(m.id)}
          >
            <ShieldAlert size={13} aria-hidden="true" />
            <span>{label}</span>
          </button>
        ) : (
          <div key={m.id} className="group-decision-line" role="status">
            <ShieldAlert size={13} aria-hidden="true" />
            <span>{label}</span>
          </div>
        );
      })}
    </div>
  );
}
