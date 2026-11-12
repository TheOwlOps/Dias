/**
 * Thumbs up/down for one persisted assistant message, wired to
 * lib/feedback (optimistic POST, revert + transient error on failure).
 *
 * Render ONLY for messages with a persisted server id — callers gate
 * on isPersistedDmMessageId / isPersistedGroupMessageId from
 * lib/feedback. The active verdict is emphasized (filled icon +
 * `is-active`, which the chat styles back with var(--fill-active)).
 * Clicking the active verdict again is a no-op: the backend has no
 * clear/delete, so there is no toggle-off to offer.
 */
import { ThumbsDown, ThumbsUp } from "lucide-react";
import { useMessageFeedback, type FeedbackValue } from "../lib/feedback";
import { useLanguage } from "../lib/language";

interface MessageFeedbackButtonsProps {
  messageId: string;
  /** Surface action-button class: "gc-action-btn" (DM) or "msg-action-btn" (group). */
  buttonClassName: string;
  /** Class for the transient save-error text rendered after the buttons. */
  errorClassName: string;
}

export function MessageFeedbackButtons({
  messageId,
  buttonClassName,
  errorClassName,
}: MessageFeedbackButtonsProps) {
  const { t } = useLanguage();
  const { value, setFeedback, saveError } = useMessageFeedback(messageId);
  const renderButton = (verdict: FeedbackValue) => {
    const active = value === verdict;
    const label =
      verdict === "like" ? t("chat.feedbackLike") : t("chat.feedbackDislike");
    const Icon = verdict === "like" ? ThumbsUp : ThumbsDown;
    return (
      <button
        type="button"
        className={`${buttonClassName}${active ? " is-active" : ""}`}
        onClick={() => void setFeedback(verdict)}
        aria-pressed={active}
        aria-label={label}
        title={label}
      >
        <Icon size={13} fill={active ? "currentColor" : "none"} aria-hidden="true" />
      </button>
    );
  };
  return (
    <>
      {renderButton("like")}
      {renderButton("dislike")}
      {saveError && (
        <span className={errorClassName} role="alert">
          {t("chat.feedbackError")}
        </span>
      )}
    </>
  );
}
