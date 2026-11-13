/**
 * NoProviderGate — the MausBot-pattern no-AI gate (Maus UI census W1).
 *
 * When no AI provider is configured, Boom used to stack TWO near-identical
 * cards (the provider prompt card + an error card repeating the same
 * sentence) — and, in older builds, a toast saying it a third time. The
 * census pattern replaces that with exactly ONE card in the transcript
 * (title + a collapsed Details disclosure + the primary action) plus ONE
 * slim banner above the composer that stays until a provider exists.
 * Both pieces key off the same state in ChatView, so dismissing the card
 * retires the banner too, and a successful send clears both.
 */
import { KeyRound, X } from "lucide-react";

import { useLanguage } from "../lib/language";

interface NoProviderGateProps {
  onOpenSettings?: () => void;
  onDismiss: () => void;
}

export function NoProviderCard({ onOpenSettings, onDismiss }: NoProviderGateProps) {
  const { t } = useLanguage();
  return (
    <div className="gc-card gc-card-provider" role="status">
      <div className="gc-provider-head">
        <KeyRound size={16} aria-hidden="true" style={{ color: "var(--muted)", flexShrink: 0 }} />
        <p className="gc-provider-title">{t("chat.noProvider")}</p>
        <button
          type="button"
          className="gc-card-dismiss"
          onClick={onDismiss}
          aria-label={t("chat.dismissNotification")}
        >
          <X size={14} />
        </button>
      </div>
      <details className="gc-provider-details">
        <summary>{t("chat.details")}</summary>
        <p>{t("chat.noProviderDesc")}</p>
      </details>
      {onOpenSettings && (
        <div className="gc-provider-actions">
          <button type="button" className="gc-card-btn" onClick={onOpenSettings}>
            {t("chat.openSettings")}
          </button>
        </div>
      )}
    </div>
  );
}

export function NoProviderBanner({ onOpenSettings }: { onOpenSettings?: () => void }) {
  const { t } = useLanguage();
  return (
    <div className="gc-provider-banner" role="status">
      <KeyRound size={13} aria-hidden="true" style={{ flexShrink: 0 }} />
      <span className="gc-provider-banner-text">{t("chat.noProviderBanner")}</span>
      {onOpenSettings && (
        <button type="button" className="gc-provider-banner-btn" onClick={onOpenSettings}>
          {t("chat.openSettings")}
        </button>
      )}
    </div>
  );
}
