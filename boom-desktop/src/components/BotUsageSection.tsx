import { useCallback, useEffect, useRef, useState } from "react";
import { Coins } from "lucide-react";
import { getBotUsage, type BotUsageDetail, type BotUsageWindow } from "../lib/api";
import { useLanguage } from "../lib/language";
import { useTweenedNumber } from "../lib/useTweenedNumber";
import { SkeletonCard } from "./Skeleton";

/**
 * Usage section: the owner's per-bot window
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
 *
 * Liveliness: while the bot works, the section shows a live
 * indicator in the bot's identity colour, polls the ledger every
 * 5s, and refreshes the moment the turn ends (App reports the
 * working edge through BotPanel's `working` prop). The ledger
 * records one row per COMPLETED turn — there is no per-step usage
 * event — so figures move at per-turn granularity and only ever
 * show real recorded numbers: refreshes keep the current figures
 * on screen and tween them to the new totals, never a skeleton
 * flash and never an interpolated count.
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

/** One model's share of the window's total tokens (input + output
 *  across all models in the same ledger response) — the width of
 *  its share bar. Real ledger numbers only; 0 when there are none. */
function modelTokenShare(
  byModel: BotUsageDetail["by_model"],
  m: BotUsageDetail["by_model"][number],
): number {
  const total = byModel.reduce((s, x) => s + x.input_tokens + x.output_tokens, 0);
  if (total <= 0) return 0;
  return Math.min(1, Math.max(0, (m.input_tokens + m.output_tokens) / total));
}

export function BotUsageSection({
  botId,
  working = false,
}: {
  botId: string;
  /** True while THIS bot is mid-turn (App's turn-active signal via
   *  BotPanel). Drives the live indicator, the working poll and the
   *  refresh on turn end. */
  working?: boolean;
}) {
  const { t } = useLanguage();
  const [window, setWindow] = useState<BotUsageWindow>("7d");
  const [data, setData] = useState<BotUsageDetail | null>(null);
  const [loaded, setLoaded] = useState(false);
  /** The bot+window the current `data` belongs to — refreshes for
   *  the same key keep figures on screen; a key change re-seeds. */
  const dataKeyRef = useRef<string | null>(null);

  const refresh = useCallback(async () => {
    try {
      const next = await getBotUsage(botId, window);
      setData(next);
      dataKeyRef.current = `${botId}|${window}`;
    } catch {
      // Keep prior state on failure — the section snaps back on the
      // next successful read instead of blanking out.
    }
    setLoaded(true);
  }, [botId, window]);

  // Re-seed when the panel switches bots or the window changes
  // (figures from another bot/window would be wrong numbers, so
  // they clear); same-key refreshes below never blank the section.
  useEffect(() => {
    if (dataKeyRef.current !== `${botId}|${window}`) {
      setData(null);
      setLoaded(false);
    }
    void refresh();
  }, [refresh, botId, window]);

  // Turn end for this bot: the ledger row lands with the turn, so
  // refresh immediately on the working → idle edge.
  const wasWorkingRef = useRef(false);
  useEffect(() => {
    if (wasWorkingRef.current && !working) void refresh();
    wasWorkingRef.current = working;
  }, [working, refresh]);

  // While the bot works, poll modestly so completed sub-turns (and
  // other surfaces' turns for this bot) surface without waiting
  // for the panel to be reopened. Stops on unmount / turn end.
  useEffect(() => {
    if (!working) return;
    const id = setInterval(() => void refresh(), 5000);
    return () => clearInterval(id);
  }, [working, refresh]);

  // Displayed figures tween toward the latest ledger totals.
  const turns = useTweenedNumber(data?.turns ?? 0);
  const inputTokens = useTweenedNumber(data?.input_tokens ?? 0);
  const outputTokens = useTweenedNumber(data?.output_tokens ?? 0);
  const cacheReadTokens = useTweenedNumber(data?.cache_read_tokens ?? 0);
  const cacheShare = useTweenedNumber(data?.cache_read_share ?? 0);
  const costUsd = useTweenedNumber(data?.total_cost_usd ?? 0);

  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">
        <Coins size={14} aria-hidden="true" />
        {t("botPanel.usage.title")}
        {working && (
          <span className="botpanel-usage-live">
            <span className="botpanel-usage-live-dot" aria-hidden="true" />
            {t("botPanel.usage.live")}
          </span>
        )}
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
                <div className="botpanel-usage-stat-value">{fmtNum(Math.round(turns))}</div>
                <div className="botpanel-usage-stat-label">{t("botPanel.usage.turns")}</div>
              </div>
              <div>
                <div className="botpanel-usage-stat-value">{fmtNum(Math.round(inputTokens))}</div>
                <div className="botpanel-usage-stat-label">{t("botPanel.usage.input")}</div>
              </div>
              <div>
                <div className="botpanel-usage-stat-value">{fmtNum(Math.round(outputTokens))}</div>
                <div className="botpanel-usage-stat-label">{t("botPanel.usage.output")}</div>
              </div>
            </div>

            <div className="botpanel-usage-cache">
              <div className="botpanel-usage-cache-head">
                <span className="botpanel-usage-stat-label">{t("botPanel.usage.cacheRead")}</span>
                <span className="botpanel-usage-cache-value">
                  {fmtNum(Math.round(cacheReadTokens))} · {fmtPct(cacheShare)}
                </span>
              </div>
              <div className="botpanel-usage-bar" aria-hidden="true">
                <div
                  className="botpanel-usage-bar-fill"
                  style={{ transform: `scaleX(${Math.min(1, Math.max(0, cacheShare))})` }}
                />
              </div>
            </div>

            <div className="botpanel-usage-cost">
              <span className="botpanel-usage-stat-label">{t("botPanel.usage.estCost")}</span>
              <span className="botpanel-usage-cost-value">
                {data.total_cost_usd !== null ? fmtUsd(costUsd) : "—"}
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
                  <div className="botpanel-usage-model-bar" aria-hidden="true">
                    <div
                      className="botpanel-usage-model-bar-fill"
                      style={{
                        transform: `scaleX(${modelTokenShare(data.by_model, m)})`,
                      }}
                    />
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
