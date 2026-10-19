import { useCallback, useEffect, useRef, useState } from "react";

/**
 * useDraft — Grok-style per-conversation draft persistence.
 *
 * Saves the composer's text to localStorage (`boom.draft.<sessionId>`,
 * debounced) and restores it when the conversation is revisited.
 * Call `clear()` after a successful send.
 */
const DRAFT_PREFIX = "boom.draft.";
const SAVE_DEBOUNCE_MS = 400;

function draftKey(sessionId: string | null): string {
  return `${DRAFT_PREFIX}${sessionId ?? "default"}`;
}

export function useDraft(sessionId: string | null): {
  draft: string;
  setDraft: (v: string) => void;
  clearDraft: () => void;
} {
  const [draft, setDraftState] = useState("");
  const timer = useRef<number | null>(null);
  const sessionRef = useRef(sessionId);

  // Restore the draft whenever the conversation changes.
  useEffect(() => {
    sessionRef.current = sessionId;
    if (timer.current !== null) {
      window.clearTimeout(timer.current);
      timer.current = null;
    }
    try {
      setDraftState(localStorage.getItem(draftKey(sessionId)) ?? "");
    } catch {
      setDraftState("");
    }
  }, [sessionId]);

  useEffect(
    () => () => {
      if (timer.current !== null) window.clearTimeout(timer.current);
    },
    [],
  );

  const setDraft = useCallback(
    (v: string) => {
      setDraftState(v);
      if (timer.current !== null) window.clearTimeout(timer.current);
      timer.current = window.setTimeout(() => {
        try {
          const key = draftKey(sessionRef.current);
          if (v.trim()) localStorage.setItem(key, v);
          else localStorage.removeItem(key);
        } catch {
          /* storage unavailable — draft just won't persist */
        }
      }, SAVE_DEBOUNCE_MS);
    },
    [],
  );

  const clearDraft = useCallback(() => {
    if (timer.current !== null) {
      window.clearTimeout(timer.current);
      timer.current = null;
    }
    setDraftState("");
    try {
      localStorage.removeItem(draftKey(sessionRef.current));
    } catch {
      /* ignore */
    }
  }, []);

  return { draft, setDraft, clearDraft };
}
