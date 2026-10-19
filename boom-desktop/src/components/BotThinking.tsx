/**
 * BotThinking — playful "bot is working" indicator for the bubble chat.
 *
 * Shows the bot avatar doing a happy bounce (CSS), three dancing dots,
 * and a rotating Vietnamese status line that gets funnier the longer
 * the wait: "Để em nghĩ chút..." → "Đang lục tung dữ liệu..." → ...
 *
 * Backend phases (when the SSE stream reports them) map to their own
 * lines; otherwise the elapsed-time rotation keeps things lively.
 * Monochrome, respects prefers-reduced-motion (see grokchat.css).
 */

import { useEffect, useState } from "react";
import { BoomiAvatar } from "./BoomiAvatar";
import { BotAvatar } from "./BotAvatar";
import { useLanguage } from "../lib/language";

/** Backend phase → playful status line keys (resolved via t() in the component). */
const PHASE_LINE_KEYS: Record<string, string[]> = {
  thinking: ["chat.thinking1", "chat.thinking2", "chat.thinking3"],
  reasoning: ["chat.reasoning1", "chat.reasoning2"],
  tool_call: ["chat.toolCall1", "chat.toolCall2"],
  searching: ["chat.searching1", "chat.searching2"],
  writing: ["chat.writing1", "chat.writing2"],
};

/** Fallback rotation when the backend only says "thinking" (or nothing). */
const FALLBACK_LINE_KEYS = [
  "chat.thinking1",
  "chat.searching1",
  "chat.fallback3",
  "chat.fallback4",
];

const ROTATE_MS = 4500;

interface BotThinkingProps {
  /** Backend phase string (e.g. "thinking"); defaults to elapsed rotation. */
  phase?: string | null;
  botId?: string | null;
  botName?: string | null;
  botEmoji?: string | null;
  botAvatarVariant?: string | null;
}

export function BotThinking({ phase, botId, botName, botEmoji, botAvatarVariant }: BotThinkingProps) {
  const { t } = useLanguage();
  const [tick, setTick] = useState(0);

  useEffect(() => {
    if (
      typeof window !== "undefined" &&
      window.matchMedia("(prefers-reduced-motion: reduce)").matches
    ) {
      return; // static first line, no rotation
    }
    const timer = window.setInterval(() => setTick((t) => t + 1), ROTATE_MS);
    return () => window.clearInterval(timer);
  }, []);

  const keys =
    (phase && PHASE_LINE_KEYS[phase]) ||
    (phase && phase !== "thinking" ? [`${t("chat.doingPhase")} ${phase}…`] : null) ||
    FALLBACK_LINE_KEYS;
  const line = keys[tick % keys.length];
  // Keys that are already literal fallback lines (unknown-phase template)
  // pass through; translation keys are resolved with t().
  const text = line.startsWith("chat.") ? t(line) : line;

  return (
    <div className="gc-row gc-row-bot">
      {/* Avatar-as-status (Grok style): the avatar itself shows the bot is
          working — purple ring + bounce, no generic spinner. Hover reveals
          the current action as text via the title tooltip. */}
      <div
        className="gc-avatar gc-avatar-thinking gc-avatar-working"
        aria-hidden="true"
        title={text}
      >
        {botId ? (
          <BotAvatar
            botId={botId}
            avatarVariant={botAvatarVariant}
            name={botName ?? "Bot"}
            emoji={botEmoji ?? undefined}
            size={34}
            status="thinking"
          />
        ) : (
          <BoomiAvatar size={34} status="thinking" alt={t("chat.boomiThinkingAlt")} />
        )}
      </div>
      <div className="gc-main">
        <div className="gc-thinking-bubble" role="status" aria-live="polite">
          <span className="gc-dots" aria-hidden="true">
            <span />
            <span />
            <span />
          </span>
          <span className="gc-thinking-label" key={line}>
            {text}
          </span>
        </div>
      </div>
    </div>
  );
}
