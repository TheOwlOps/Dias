/* Shared helpers for ChatView. */
import { useMemo } from "react";
import { useLanguage } from "../lib/language";

export function uid(): string {
  return typeof crypto !== "undefined" && "randomUUID" in crypto
    ? crypto.randomUUID()
    : `${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

/** Split text into word chunks, keeping trailing whitespace per chunk. */
export function splitWords(text: string): string[] {
  return text.match(/\S+\s*/g) ?? [];
}

/**
 * Plain-text renderer used while an assistant message is "typing".
 * Markdown is applied only after the reveal finishes (via MessageBubble),
 * so partially-revealed markup never renders broken mid-stream.
 */
export function TypingText({ text, wordsShown }: { text: string; wordsShown: number }) {
  const { t } = useLanguage();
  const chunks = useMemo(() => splitWords(text), [text]);
  const visible = chunks.slice(0, wordsShown);
  return (
    <div className="typing-plain" aria-label={t("chat.typingAria")}>
      {visible.map((chunk: string, i: number) =>
        i === visible.length - 1 ? (
          <span key={i} className="typing-word">
            {chunk}
          </span>
        ) : (
          <span key={i}>{chunk}</span>
        ),
      )}
      <span className="typing-caret" aria-hidden="true" />
    </div>
  );
}
