import { useState } from "react";
import { ChevronDown, ChevronRight, MessagesSquare } from "lucide-react";
import { apiGetGroupDms } from "../lib/botGroups";
import { formatSmartTime } from "../lib/formatTime";
import { useLanguage } from "../lib/language";

/**
 * Collapsed card for a bot-to-bot DM handoff event in the group transcript
 * (`bot_id === "__dm__"`). Renders as "🤖 A ↔ B đang phối hợp..." and
 * expands on click to show the task, reply and status.
 *
 * The DM id is embedded in the message text as `[dm:<id>]` by the backend;
 * we parse it out and fetch the full DM record on expand.
 */
export function DmHandoffCard({
  groupId,
  message,
}: {
  groupId: string;
  message: { id: string; bot_name: string; text: string; created_at: string };
}) {
  const { t } = useLanguage();
  const [open, setOpen] = useState(false);
  const [dm, setDm] = useState<{
    id: string;
    from_bot_name: string;
    to_bot_name: string;
    task: string;
    context: string;
    reply: string | null;
    status: string;
    depth: number;
  } | null>(null);
  const [loading, setLoading] = useState(false);

  // Backend format: "[dm:<id>] 💬 Private DM (depth N): <task preview>"
  const dmIdMatch = message.text.match(/^\[dm:([^\]]+)\]\s*/);
  const dmId = dmIdMatch?.[1] ?? null;
  const displayText = dmIdMatch
    ? message.text.slice(dmIdMatch[0].length)
    : message.text;
  const ts = formatSmartTime(message.created_at);

  const toggle = () => {
    const next = !open;
    setOpen(next);
    if (next && dmId && !dm && !loading) {
      setLoading(true);
      apiGetGroupDms(groupId)
        .then((dms) => {
          const found = dms.find((d) => d.id === dmId);
          if (found) setDm(found);
        })
        .catch(() => {
          /* non-fatal: keep the preview text */
        })
        .finally(() => setLoading(false));
    }
  };

  const statusLabel =
    dm?.status === "replied"
      ? t("dm.statusReplied")
      : dm?.status === "timeout"
        ? t("dm.statusTimeout")
        : dm?.status === "failed"
          ? t("dm.statusFailed")
          : t("dm.statusPending");

  return (
    <div className="dm-handoff-card" data-testid="dm-handoff-card">
      <button
        type="button"
        className="dm-handoff-toggle"
        onClick={toggle}
        aria-expanded={open}
      >
        <MessagesSquare size={14} aria-hidden="true" />
        <span className="dm-handoff-title">
          🤖 {message.bot_name.replace(/^🤖\s*/, "")} {t("dm.collaborating")}
        </span>
        {ts && <span className="tc-msg-time">{ts}</span>}
        {open ? (
          <ChevronDown size={14} aria-hidden="true" />
        ) : (
          <ChevronRight size={14} aria-hidden="true" />
        )}
      </button>
      {open && (
        <div className="dm-handoff-detail">
          {loading && <div className="dm-handoff-loading">{t("dm.loading")}</div>}
          {dm ? (
            <>
              <div className="dm-handoff-row">
                <span className="dm-handoff-label">{t("dm.task")}</span>
                <span>{dm.task}</span>
              </div>
              {dm.context && (
                <div className="dm-handoff-row">
                  <span className="dm-handoff-label">{t("dm.context")}</span>
                  <span>{dm.context}</span>
                </div>
              )}
              <div className="dm-handoff-row">
                <span className="dm-handoff-label">{t("dm.status")}</span>
                <span className={`dm-status dm-status-${dm.status}`}>
                  {statusLabel}
                </span>
              </div>
              {dm.reply && (
                <div className="dm-handoff-row">
                  <span className="dm-handoff-label">{t("dm.reply")}</span>
                  <span className="dm-handoff-reply">{dm.reply}</span>
                </div>
              )}
              <div className="dm-handoff-meta">
                {t("dm.depth")}: {dm.depth}
              </div>
            </>
          ) : (
            !loading && <div className="dm-handoff-preview">{displayText}</div>
          )}
        </div>
      )}
    </div>
  );
}
