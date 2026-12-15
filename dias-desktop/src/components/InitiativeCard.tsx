import { useCallback, useEffect, useRef, useState } from "react";
import { Check, Lightbulb, X } from "lucide-react";
import {
  decideInitiativeSuggestion,
  getInitiativeSuggestion,
  type InitiativeSuggestion,
} from "../lib/api";
import { useLanguage } from "../lib/language";
import "./InitiativeCard.css";

/**
 * Initiative-lite suggestion card: ONE proactive next-step offer in
 * a bot's DM transcript, grown server-side only from durable
 * trouble signals (a failed/interrupted/partial background job, a
 * failing routine), at most one per conversation per day-part.
 *
 * The card itself never runs anything. Accept records the decision
 * server-side and then hands the suggestion's prompt to the chat's
 * ordinary send path — the accepted suggestion becomes a completely
 * normal turn (payment-shaped work still parks for approval).
 * Dismiss records the dismissal; the server never offers the same
 * source event again.
 */

const POLL_MS = 10_000;

export interface InitiativeSurface {
  suggestion: InitiativeSuggestion | null;
  busy: boolean;
  accept: () => Promise<void>;
  dismiss: () => Promise<void>;
}

export function useInitiativeSuggestion(
  botId: string | null,
  sessionId: string,
  onAcceptPrompt: (prompt: string) => void,
): InitiativeSurface {
  const [suggestion, setSuggestion] = useState<InitiativeSuggestion | null>(null);
  const [busy, setBusy] = useState(false);
  /** Latest accept callback (avoids re-arming the poll on re-renders). */
  const acceptRef = useRef(onAcceptPrompt);
  acceptRef.current = onAcceptPrompt;
  /** Scope the poll + decisions apply to; stale responses are dropped. */
  const scopeRef = useRef<string>("");
  scopeRef.current = botId && sessionId ? `${botId}${sessionId}` : "";

  const refresh = useCallback(async () => {
    if (typeof document !== "undefined" && document.hidden) return;
    if (!botId || !sessionId) {
      setSuggestion(null);
      return;
    }
    const scope = `${botId}${sessionId}`;
    try {
      const surface = await getInitiativeSuggestion(botId, sessionId);
      if (scopeRef.current !== scope) return;
      setSuggestion(surface.enabled ? surface.suggestion : null);
    } catch {
      // A failed poll keeps whatever card is already on screen;
      // the next poll retries.
    }
  }, [botId, sessionId]);

  useEffect(() => {
    setSuggestion(null);
    void refresh();
    const iv = window.setInterval(() => void refresh(), POLL_MS);
    return () => window.clearInterval(iv);
  }, [refresh]);

  const decide = useCallback(
    async (decision: "accept" | "dismiss") => {
      if (!botId || !suggestion || busy) return;
      setBusy(true);
      try {
        await decideInitiativeSuggestion(botId, suggestion.id, decision);
        const prompt = suggestion.prompt;
        setSuggestion(null);
        if (decision === "accept") acceptRef.current(prompt);
      } catch {
        // Keep the card so the owner can retry the decision.
      } finally {
        setBusy(false);
      }
    },
    [botId, suggestion, busy],
  );

  return {
    suggestion,
    busy,
    accept: useCallback(() => decide("accept"), [decide]),
    dismiss: useCallback(() => decide("dismiss"), [decide]),
  };
}

export function InitiativeSuggestionCard({
  suggestion,
  busy,
  sendBusy,
  onAccept,
  onDismiss,
}: {
  suggestion: InitiativeSuggestion;
  busy: boolean;
  /** A turn is already running: Accept waits (it sends a new turn). */
  sendBusy: boolean;
  onAccept: () => void;
  onDismiss: () => void;
}) {
  const { t } = useLanguage();
  return (
    <div className="initiative-card" data-testid="initiative-card">
      <div className="initiative-card-label">
        <Lightbulb size={13} aria-hidden />
        <span>{t("initiative.cardLabel")}</span>
      </div>
      <div className="initiative-card-title">{suggestion.title}</div>
      {suggestion.detail && (
        <div className="initiative-card-detail">{suggestion.detail}</div>
      )}
      <div className="initiative-card-actions">
        <button
          type="button"
          className="initiative-card-btn initiative-card-btn--accept"
          onClick={onAccept}
          disabled={busy || sendBusy}
        >
          <Check size={14} aria-hidden /> {t("initiative.accept")}
        </button>
        <button
          type="button"
          className="initiative-card-btn"
          onClick={onDismiss}
          disabled={busy}
        >
          <X size={14} aria-hidden /> {t("initiative.dismiss")}
        </button>
      </div>
    </div>
  );
}
