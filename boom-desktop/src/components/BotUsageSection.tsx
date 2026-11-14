import { useCallback, useEffect, useState } from "react";
import { Coins } from "lucide-react";
import { getBotUsage, type BotUsageDetail, type BotUsageWindow } from "../lib/api";
import { useLanguage } from "../lib/language";
import { SkeletonCard } from "./Skeleton";

/**
 * Usage section (Q1 — Grok Bot parity): the owner's per-bot window
 * onto Boom's usage ledger. It reads GET /api/usage/bot, the exact
 * aggregation the bot's own `my_usage` tool reads
 * (`server::usage::bot_usage_detail`), so what the owner sees here
 * and what the bot reports about itself can never drift apart.
 *
 * Placement: per-bot detail lives with the bot (Details tab, right
 * under the Goal panel) — the Settings → Usage screen keeps the
 * all-bots/all-providers aggregate (UsageCost). Same ledger, two
 * scopes; no second accounting path.
 *
 * Costs are list-price ESTIMATES and are labeled as such; a model
 * with no known price shows "no price" instead of a fabricated $0.
 */

const WINDOW_OPTIONS: { key: BotUsageWindow; labelKey: string }[] = [
  { key: "today", labelKey: "botPanel.usage.windowToday" },
  { key: "7d", labelKey: "botPanel.usage.window7d" },
  { key: "30d", labelKey: "botPanel.usage.window30d" },
];

function fmtNum(v: number): string {
  return v.toLocaleString("en-US");
}

function fmtUsd(v: number): string {
  return `$${v.toFixed(v < 10 ? 4 : 2)}`;
}

function fmtPct(share: number): string {
  return `${(share * 100).toFixed(1)}%`;
}

export function BotUsageSection({ botId }: { botId: string }) {
  const { t } = useLanguage();
  const [window, setWindow] = useState<BotUsageWindow>("7d");
  const [data, setData] = useState<BotUsageDetail | null>(null);
  const [loaded, setLoaded] = useState(false);

  const refresh = useCallback(async () => {
    try {
      setData(await getBotUsage(botId, window));
    } catch {
      // Keep prior state on failure — the section snaps back on the
      // next successful read instead of blanking out.
    }
    setLoaded(true);
  }, [botId, window]);

  // Re-seed when the panel switches bots or the window changes.
  useEffect(() => {
    setData(null);
    setLoaded(false);
    void refresh();
  }, [refresh]);

  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">
        <Coins size={14} aria-hidden="true" />
        {t("botPanel.usage.title")}
      </h3>
      <div className="botpanel-card botpanel-card-padded">
        <div className="botpanel-usage-windows" role="group" aria-label={t("botPanel.usage.title")}>
          {WINDOW_OPTIONS.map((w) => (
            <button
              key={w.key}
              type="button"
              className={`botpanel-usage-window${window === w.key ? " active" : ""}`}
              aria-pressed={window === w.key}
              onClick={() => setWindow(w.key)}
            >
              {t(w.labelKey)}
            </button>
          ))}
        </div>

        {!loaded || !data ? (
          <SkeletonCard lines={3} />
        ) : data.turns === 0 ? (
          <p className="botpanel-usage-empty">{t("botPanel.usage.empty")}</p>
        ) : (
          <>
            <div className="botpanel-usage-stats">
              <div>
                <div className="botpanel-usage-stat-value">{fmtNum(data.turns)}</div>
                <div className="botpanel-usage-stat-label">{t("botPanel.usage.turns")}</div>
              </div>
              <div>
                <div className="botpanel-usage-stat-value">{fmtNum(data.input_tokens)}</div>
                <div className="botpanel-usage-stat-label">{t("botPanel.usage.input")}</div>
              </div>
              <div>
                <div className="botpanel-usage-stat-value">{fmtNum(data.output_tokens)}</div>
                <div className="botpanel-usage-stat-label">{t("botPanel.usage.output")}</div>
              </div>
            </div>

            <div className="botpanel-usage-cache">
              <div className="botpanel-usage-cache-head">
                <span className="botpanel-usage-stat-label">{t("botPanel.usage.cacheRead")}</span>
                <span className="botpanel-usage-cache-value">
                  {fmtNum(data.cache_read_tokens)} · {fmtPct(data.cache_read_share)}
                </span>
              </div>
              <div className="botpanel-usage-bar" aria-hidden="true">
                <div
                  className="botpanel-usage-bar-fill"
                  style={{ transform: `scaleX(${Math.min(1, Math.max(0, data.cache_read_share))})` }}
                />
              </div>
            </div>

            <div className="botpanel-usage-cost">
              <span className="botpanel-usage-stat-label">{t("botPanel.usage.estCost")}</span>
              <span className="botpanel-usage-cost-value">
                {data.total_cost_usd !== null ? fmtUsd(data.total_cost_usd) : "—"}
              </span>
            </div>
            <p className="botpanel-usage-note">{t("botPanel.usage.estimateNote")}</p>

            <div className="botpanel-usage-models">
              <div className="botpanel-usage-stat-label">{t("botPanel.usage.perModel")}</div>
              {data.by_model.map((m) => (
                <div className="botpanel-usage-model" key={`${m.provider}/${m.model}`}>
                  <div className="botpanel-usage-model-head">
                    <span className="botpanel-usage-model-name">
                      {m.model}
                      <span className="botpanel-usage-model-provider"> · {m.provider}</span>
                    </span>
                    <span className="botpanel-usage-model-cost">
                      {m.cost_usd !== null ? fmtUsd(m.cost_usd) : t("botPanel.usage.priceUnknown")}
                    </span>
                  </div>
                  <div className="botpanel-usage-model-sub">
                    {fmtNum(m.input_tokens)} {t("botPanel.usage.input")} ·{" "}
                    {fmtNum(m.output_tokens)} {t("botPanel.usage.output")} ·{" "}
                    {fmtPct(m.cache_read_share)} {t("botPanel.usage.cacheRead")}
                  </div>
                </div>
              ))}
            </div>
          </>
        )}
      </div>
    </div>
  );
}
