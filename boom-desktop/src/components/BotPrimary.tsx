import { useEffect, useState } from "react";
import { clearBotPrimary, listBots, setBotPrimary } from "../lib/api";
import type { Bot } from "../lib/types";
import { useLanguage } from "../lib/language";

/**
 * BotPanel "Primary Bot" section (Primary Bot design §3.1): the ONE
 * place the owner designates the roster's main point of contact.
 *
 * The designation is roster state (`roster.primary_bot_id` on the
 * server), not a bot field: setting it here replaces whichever bot
 * held it before, so after a successful change the whole roster is
 * refetched (`onRosterRefresh`) — the previous primary's badge and
 * status must flip too, which the single-bot `onBotUpdated` refresh
 * cannot do on its own. No bot tool can set or clear this; the
 * owner acts here, in the panel, or not at all.
 */
interface BotPrimaryProps {
  bot: Bot;
  onBotUpdated: (bot: Bot) => void;
  onRosterRefresh?: () => void;
}

export default function BotPrimary({
  bot,
  onBotUpdated,
  onRosterRefresh,
}: BotPrimaryProps) {
  const { t } = useLanguage();
  // Name of the bot currently holding the designation, when it is a
  // DIFFERENT bot (this bot's own status comes from its prop).
  // `null` = none / not loaded yet / load failed (the status then
  // degrades to the "none" wording rather than naming a wrong bot).
  const [otherPrimaryName, setOtherPrimaryName] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void listBots()
      .then((bots) => {
        if (cancelled) return;
        const current = bots.find((b) => b.is_primary && b.id !== bot.id);
        setOtherPrimaryName(current ? current.name : null);
      })
      .catch(() => {
        if (!cancelled) setOtherPrimaryName(null);
      });
    return () => {
      cancelled = true;
    };
  }, [bot.id, bot.is_primary]);

  const isPrimary = bot.is_primary === true;
  const status = isPrimary
    ? t("botPanel.primary.statusIsPrimary")
    : otherPrimaryName
      ? t("botPanel.primary.statusOther", { name: otherPrimaryName })
      : t("botPanel.primary.statusNone");

  const apply = async (makePrimary: boolean) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      const updated = makePrimary
        ? await setBotPrimary(bot.id)
        : await clearBotPrimary(bot.id);
      onBotUpdated(updated);
      // The previous holder (if any) changed state too — refetch
      // the roster so its badge/status flips in the same beat.
      onRosterRefresh?.();
    } catch {
      setError(t("botPanel.primary.error"));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="botpanel-section" data-testid="bot-primary">
      <h3 className="botpanel-section-title">{t("botPanel.primary.title")}</h3>
      <div className="botpanel-card botpanel-card-padded">
        <p className="botpanel-note">{t("botPanel.primary.note")}</p>
        <p className="botpanel-note" role="status">
          {status}
        </p>
        <div>
          {isPrimary ? (
            <button
              type="button"
              className="botpanel-pill-btn"
              disabled={busy}
              onClick={() => void apply(false)}
            >
              {t("botPanel.primary.unset")}
            </button>
          ) : (
            <button
              type="button"
              className="botpanel-pill-btn"
              disabled={busy}
              onClick={() => void apply(true)}
            >
              {t("botPanel.primary.set")}
            </button>
          )}
        </div>
        {error && (
          <p className="botpanel-note" role="alert">
            {error}
          </p>
        )}
      </div>
    </div>
  );
}
