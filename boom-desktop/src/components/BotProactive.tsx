import { useEffect, useState } from "react";
import { BellRing } from "lucide-react";
import {
  getProactiveSettings,
  setBotProactiveOverride,
  setProactiveSettings,
} from "../lib/api";
import { useLanguage } from "../lib/language";

/**
 * Proactive Messages switches (bot panel): the global default,
 * this bot's override, and the per-bot daily cap. A proactive
 * message is a bot-initiated note in the owner's DM (a finished
 * goal, a park waiting on the owner, a failing routine, a price
 * alert, or the bot's own `notify_owner` note) — it is OFF until
 * the owner opts in, and every message is ledgered server-side.
 *
 * Effective state mirrors the server gate
 * (`proactive::effective_enabled`): the bot's own override wins,
 * else a Super Agent bot is on (the Super package includes
 * proactive messages), else the global default.
 *
 * The section owns its state (seeded from the bot's stored
 * override + the settings route) like BotInitiative does;
 * BotPanel's full-draft save does not carry this field.
 */
export function BotProactive({
  botId,
  initialOverride,
  superAgent,
}: {
  botId: string;
  initialOverride: boolean | null;
  superAgent: boolean;
}) {
  const { t } = useLanguage();
  const [globalEnabled, setGlobalEnabled] = useState<boolean | null>(null);
  const [dailyCap, setDailyCap] = useState<number | null>(null);
  const [capDraft, setCapDraft] = useState("");
  const [override, setOverride] = useState<boolean | null>(initialOverride);
  const [busy, setBusy] = useState<"bot" | "global" | "cap" | null>(null);

  // Re-seed when the panel switches to another bot.
  useEffect(() => {
    setOverride(initialOverride);
  }, [botId, initialOverride]);

  useEffect(() => {
    let live = true;
    getProactiveSettings()
      .then((s) => {
        if (!live) return;
        setGlobalEnabled(s.enabled);
        setDailyCap(s.daily_cap);
        setCapDraft(String(s.daily_cap));
      })
      .catch(() => {
        if (!live) return;
        setGlobalEnabled(false);
        setDailyCap(5);
        setCapDraft("5");
      });
    return () => {
      live = false;
    };
  }, []);

  const effective = override ?? (superAgent ? true : (globalEnabled ?? false));
  const viaSuper = override === null && superAgent;

  const toggleBot = async (checked: boolean) => {
    setBusy("bot");
    try {
      const bot = await setBotProactiveOverride(botId, checked);
      setOverride(bot.proactive_enabled ?? null);
    } catch {
      // Keep the previous state; the checkbox snaps back.
    } finally {
      setBusy(null);
    }
  };

  const resetBot = async () => {
    setBusy("bot");
    try {
      const bot = await setBotProactiveOverride(botId, null);
      setOverride(bot.proactive_enabled ?? null);
    } catch {
      // Keep the previous state.
    } finally {
      setBusy(null);
    }
  };

  const toggleGlobal = async (checked: boolean) => {
    setBusy("global");
    try {
      const s = await setProactiveSettings(checked, dailyCap ?? 5);
      setGlobalEnabled(s.enabled);
      setDailyCap(s.daily_cap);
      setCapDraft(String(s.daily_cap));
    } catch {
      // Keep the previous state.
    } finally {
      setBusy(null);
    }
  };

  const saveCap = async () => {
    const parsed = Number.parseInt(capDraft, 10);
    if (!Number.isFinite(parsed)) {
      setCapDraft(String(dailyCap ?? 5));
      return;
    }
    const clamped = Math.min(50, Math.max(1, parsed));
    setBusy("cap");
    try {
      // The settings PUT replaces the whole config: keep the
      // current global enabled flag, change only the cap.
      const s = await setProactiveSettings(globalEnabled ?? false, clamped);
      setGlobalEnabled(s.enabled);
      setDailyCap(s.daily_cap);
      setCapDraft(String(s.daily_cap));
    } catch {
      // Keep the previous state.
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="botpanel-section" data-testid="bot-proactive">
      <h3 className="botpanel-section-title">
        <BellRing size={14} aria-hidden="true" />
        {t("botPanel.proactive.title")}
      </h3>
      <div className="botpanel-card botpanel-card-padded">
        <p className="botpanel-note">{t("botPanel.proactive.note")}</p>
        <label className="botpanel-checkbox-row">
          <input
            type="checkbox"
            checked={effective}
            disabled={busy !== null || globalEnabled === null}
            onChange={(e) => void toggleBot(e.target.checked)}
          />
          <span>{t("botPanel.proactive.thisBot")}</span>
        </label>
        {override !== null && (
          <div className="botpanel-note">
            {t("botPanel.proactive.overrideNote")}{" "}
            <button
              type="button"
              className="botpanel-pill-btn"
              disabled={busy !== null}
              onClick={() => void resetBot()}
            >
              {t("botPanel.proactive.resetDefault")}
            </button>
          </div>
        )}
        {viaSuper && (
          <p className="botpanel-note">{t("botPanel.proactive.superNote")}</p>
        )}
        <label className="botpanel-checkbox-row">
          <input
            type="checkbox"
            checked={globalEnabled ?? false}
            disabled={busy !== null || globalEnabled === null}
            onChange={(e) => void toggleGlobal(e.target.checked)}
          />
          <span>{t("botPanel.proactive.allBots")}</span>
        </label>
        <div className="botpanel-row">
          <label className="botpanel-field">
            <span className="botpanel-field-label">
              {t("botPanel.proactive.dailyCap")}
            </span>
            <input
              className="botpanel-input"
              type="number"
              min={1}
              max={50}
              value={capDraft}
              disabled={busy !== null || dailyCap === null}
              onChange={(e) => setCapDraft(e.target.value)}
            />
          </label>
          <button
            type="button"
            className="botpanel-pill-btn"
            disabled={
              busy !== null ||
              dailyCap === null ||
              capDraft === String(dailyCap)
            }
            onClick={() => void saveCap()}
          >
            {t("botPanel.proactive.saveCap")}
          </button>
        </div>
      </div>
    </div>
  );
}
