import { useEffect, useState } from "react";
import { Lightbulb } from "lucide-react";
import {
  getInitiativeSettings,
  setBotInitiativeOverride,
  setInitiativeSettings,
} from "../lib/api";
import { useLanguage } from "../lib/language";

/**
 * Initiative-lite switches (bot panel): the global default plus
 * this bot's override. Suggestions are OFF until the owner opts
 * in — the feature only ever OFFERS one next step in the chat
 * (from real trouble signals: a failed/interrupted/partial
 * background job, a failing routine); it never acts on its own,
 * and both switches here turn it off completely, in-app.
 *
 * The section owns its state (seeded from the bot's stored
 * override + the settings route) like BotSubagents owns its job
 * list; BotPanel's full-draft save does not carry this field.
 */
export function BotInitiative({
  botId,
  initialOverride,
}: {
  botId: string;
  initialOverride: boolean | null;
}) {
  const { t } = useLanguage();
  const [globalEnabled, setGlobalEnabled] = useState<boolean | null>(null);
  const [override, setOverride] = useState<boolean | null>(initialOverride);
  const [busy, setBusy] = useState<"bot" | "global" | null>(null);

  // Re-seed when the panel switches to another bot.
  useEffect(() => {
    setOverride(initialOverride);
  }, [botId, initialOverride]);

  useEffect(() => {
    let live = true;
    getInitiativeSettings()
      .then((s) => {
        if (live) setGlobalEnabled(s.enabled);
      })
      .catch(() => {
        if (live) setGlobalEnabled(false);
      });
    return () => {
      live = false;
    };
  }, []);

  const effective = override ?? globalEnabled ?? false;

  const toggleBot = async (checked: boolean) => {
    setBusy("bot");
    try {
      const bot = await setBotInitiativeOverride(botId, checked);
      setOverride(bot.initiative_enabled ?? null);
    } catch {
      // Keep the previous state; the checkbox snaps back.
    } finally {
      setBusy(null);
    }
  };

  const resetBot = async () => {
    setBusy("bot");
    try {
      const bot = await setBotInitiativeOverride(botId, null);
      setOverride(bot.initiative_enabled ?? null);
    } catch {
      // Keep the previous state.
    } finally {
      setBusy(null);
    }
  };

  const toggleGlobal = async (checked: boolean) => {
    setBusy("global");
    try {
      const s = await setInitiativeSettings(checked);
      setGlobalEnabled(s.enabled);
    } catch {
      // Keep the previous state.
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="botpanel-section" data-testid="bot-initiative">
      <h3 className="botpanel-section-title">
        <Lightbulb size={14} aria-hidden="true" />
        {t("botPanel.initiative.title")}
      </h3>
      <div className="botpanel-card botpanel-card-padded">
        <p className="botpanel-note">{t("botPanel.initiative.note")}</p>
        <label className="botpanel-checkbox-row">
          <input
            type="checkbox"
            checked={effective}
            disabled={busy !== null || globalEnabled === null}
            onChange={(e) => void toggleBot(e.target.checked)}
          />
          <span>{t("botPanel.initiative.thisBot")}</span>
        </label>
        {override !== null && (
          <div className="botpanel-note">
            {t("botPanel.initiative.overrideNote")}{" "}
            <button
              type="button"
              className="botpanel-pill-btn"
              disabled={busy !== null}
              onClick={() => void resetBot()}
            >
              {t("botPanel.initiative.resetDefault")}
            </button>
          </div>
        )}
        <label className="botpanel-checkbox-row">
          <input
            type="checkbox"
            checked={globalEnabled ?? false}
            disabled={busy !== null || globalEnabled === null}
            onChange={(e) => void toggleGlobal(e.target.checked)}
          />
          <span>{t("botPanel.initiative.allBots")}</span>
        </label>
      </div>
    </div>
  );
}
