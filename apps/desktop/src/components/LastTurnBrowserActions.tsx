/**
 * LastTurnBrowserActions — the browser actions of the session's most
 * recent agent turn, at the end of the direct-chat transcript
 * (Q4 follow-up, C-G2).
 *
 * Core has recorded a per-action ledger since Q4 F5
 * (`TurnDigest.browser_actions`: tool, method, target, outcome,
 * duration_ms, correlation_id — metadata only, never typed text) and
 * serves it at `GET /api/sessions/{id}/last-turn`; this is the first
 * desktop surface that reads it, so the owner can see what the bot's
 * browser actually did — including the timeouts and repeat-refusals
 * the watchdog produced — instead of trusting the bot's prose.
 *
 * Presentation follows the transcript's own drill-in pattern
 * (Thoughts): a quiet disclosure line in the status-whisper voice,
 * collapsed by default, expanding to one row per action. This is an
 * auxiliary evidence surface: no browser actions → renders nothing
 * (no placeholder), and a failed load hides silently — it must never
 * break or block the chat.
 */
import { useEffect, useState } from "react";
import { ChevronDown, Globe } from "lucide-react";
import { getLastTurnDigest, type BrowserActionDigest } from "../lib/api";
import { useLanguage } from "../lib/language";
import "./LastTurnBrowserActions.css";

/** Compact duration: sub-second stays in ms, longer rounds to 0.1s. */
export function formatActionDuration(ms: number): string {
  if (ms < 1000) return `${Math.round(ms)}ms`;
  return `${(ms / 1000).toFixed(1)}s`;
}

function ActionRow({ action }: { action: BrowserActionDigest }) {
  const failed = action.outcome !== "ok";
  return (
    <li className="ltba-row">
      <span className="ltba-action" title={action.tool}>
        {action.method}
      </span>
      {action.target && (
        <span className="ltba-target" title={action.target}>
          {action.target}
        </span>
      )}
      <span className={`ltba-outcome${failed ? " is-failed" : " is-ok"}`}>
        {action.outcome}
      </span>
      {action.duration_ms !== null && (
        <span className="ltba-duration">
          {formatActionDuration(action.duration_ms)}
        </span>
      )}
      {action.correlation_id && (
        <span className="ltba-correlation">{action.correlation_id}</span>
      )}
    </li>
  );
}

interface Props {
  /** The displayed direct-chat session; null/empty renders nothing. */
  sessionId: string | null;
  /**
   * Changes when the transcript settles a new turn (ChatView passes
   * the last message + busy state), so the digest refetches exactly
   * when a fresher last turn can exist — no polling of its own.
   */
  refreshKey: string;
}

export function LastTurnBrowserActions({ sessionId, refreshKey }: Props) {
  const { t } = useLanguage();
  const [actions, setActions] = useState<BrowserActionDigest[]>([]);
  const [open, setOpen] = useState(false);

  useEffect(() => {
    if (!sessionId) {
      setActions([]);
      return;
    }
    let live = true;
    getLastTurnDigest(sessionId)
      .then((digest) => {
        if (live) setActions(digest?.browser_actions ?? []);
      })
      .catch(() => {
        // Auxiliary surface: a failed load hides, never an error card.
        if (live) setActions([]);
      });
    return () => {
      live = false;
    };
  }, [sessionId, refreshKey]);

  if (actions.length === 0) return null;
  return (
    <div className="ltba">
      <button
        type="button"
        className="ltba-toggle"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
      >
        <Globe size={13} aria-hidden="true" />
        <span className="ltba-title">
          {t("chat.browserActionsTitle", { count: actions.length })}
        </span>
        <ChevronDown
          size={13}
          aria-hidden="true"
          className={`ltba-chevron${open ? " is-open" : ""}`}
        />
      </button>
      {open && (
        <ul className="ltba-list">
          {actions.map((a, i) => (
            <ActionRow
              key={`${a.correlation_id ?? "no-id"}-${i}`}
              action={a}
            />
          ))}
        </ul>
      )}
    </div>
  );
}
