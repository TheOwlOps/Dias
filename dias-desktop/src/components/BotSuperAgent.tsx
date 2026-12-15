import { useEffect, useState } from "react";
import { Sparkles } from "lucide-react";
import { setBotSuperAgent, type SuperAgentView } from "../lib/api";
import type { Bot } from "../lib/types";
import { useLanguage } from "../lib/language";

/**
 * BotPanel "Super Agent" section: the ONE master switch for this
 * bot's full autonomy package — Goal Runner on, proactive
 * suggestions on, and dispatch rights to every external agent the
 * owner has registered. Turning it off removes the whole package
 * (the Goal Runner keeps its budgets, just switched off).
 *
 * The toggle goes through PUT /api/bots/{id}/super-agent, which
 * applies the package server-side and answers with the updated bot
 * plus a view of each layer's live state. The per-layer status
 * lines below read from that view once a toggle has happened;
 * before that they are derived from the bot prop (the package flag
 * for the Goal Runner, which has no field of its own on the bot
 * record, and the bot's stored initiative override). The
 * external-agent count only exists in the view, so that line
 * renders only after a toggle. Owner action only; no bot tool can
 * flip this.
 */
interface BotSuperAgentProps {
  bot: Bot;
  onBotUpdated: (bot: Bot) => void;
}

export default function BotSuperAgent({ bot, onBotUpdated }: BotSuperAgentProps) {
  const { t } = useLanguage();
  const [view, setView] = useState<SuperAgentView | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // The view belongs to the bot it was fetched for — drop it when
  // the panel switches to another bot.
  useEffect(() => {
    setView(null);
    setError(null);
  }, [bot.id]);

  const enabled = bot.super_agent === true;
  const goalRunnerOn = view ? view.goal_runner_enabled : enabled;
  const initiativeOn = view ? view.initiative_enabled : bot.initiative_enabled === true;

  const toggle = async (checked: boolean) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      const resp = await setBotSuperAgent(bot.id, checked);
      setView(resp.superAgent);
      onBotUpdated(resp.bot);
    } catch {
      // The checkbox derives from the bot prop, so it keeps the
      // previous state on its own.
      setError(t("botPanel.superAgent.error"));
    } finally {
      setBusy(false);
    }
  };

  const onOff = (on: boolean) =>
    on ? t("botPanel.superAgent.on") : t("botPanel.superAgent.off");

  return (
    <div className="botpanel-section" data-testid="bot-super-agent">
      <h3 className="botpanel-section-title">
        <Sparkles size={14} aria-hidden="true" />
        {t("botPanel.superAgent.title")}
      </h3>
      <div className="botpanel-card botpanel-card-padded">
        <p className="botpanel-note">{t("botPanel.superAgent.note")}</p>
        <label className="botpanel-checkbox-row">
          <input
            type="checkbox"
            checked={enabled}
            disabled={busy}
            onChange={(e) => void toggle(e.target.checked)}
          />
          <span>{t("botPanel.superAgent.thisBot")}</span>
        </label>
        <p className="botpanel-note">
          {t("botPanel.superAgent.goalRunner")}: {onOff(goalRunnerOn)}
        </p>
        <p className="botpanel-note">
          {t("botPanel.superAgent.initiative")}: {onOff(initiativeOn)}
        </p>
        {view && (
          <p className="botpanel-note">
            {t("botPanel.superAgent.agents", {
              count: view.external_agent_ids.length,
            })}
          </p>
        )}
        {error && (
          <p className="botpanel-note" role="alert">
            {error}
          </p>
        )}
      </div>
    </div>
  );
}
