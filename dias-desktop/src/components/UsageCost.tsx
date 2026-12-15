import { useCallback, useEffect, useRef, useState } from "react";
import { ChevronDown, Coins, Loader2 } from "lucide-react";
import { API_BASE, apiAuthHeaders } from "../lib/api";
import { useLanguage } from "../lib/language";
import { useTweenedNumber } from "../lib/useTweenedNumber";
import ProviderLogo from "./ProviderLogo";

interface ProviderUsage {
  provider: string;
  model: string;
  input_tokens: number;
  output_tokens: number;
  turns: number;
  cost_usd: number | null;
}

interface BotUsage {
  bot_id: string;
  bot_name: string | null;
  input_tokens: number;
  output_tokens: number;
  turns: number;
  cost_usd: number | null;
}

interface UsageSummary {
  by_provider: ProviderUsage[];
  by_bot: BotUsage[];
  total_input_tokens: number;
  total_output_tokens: number;
  total_turns: number;
  total_cost_usd: number;
  pricing_as_of: number | null;
}

const DAY_OPTIONS = [7, 30, 0] as const;

function fmtUsd(v: number): string {
  return `$${v.toFixed(v < 10 ? 4 : 2)}`;
}

function fmtNum(v: number): string {
  return v.toLocaleString("en-US");
}

function fmtDate(ts: number): string {
  try {
    return new Date(ts * 1000).toLocaleDateString();
  } catch {
    return "";
  }
}

interface PlanWindowDto {
  key: string;
  used_percent: number;
  resets_at?: number | null;
  window_minutes?: number | null;
}

interface PlanModelDto {
  model: string;
  remaining_percent: number;
  resets_at?: string | null;
}

interface PlanDto {
  provider_id: string;
  source: string;
  updated_at: number;
  windows: PlanWindowDto[];
  models: PlanModelDto[];
  error?: string | null;
  email?: string | null;
}

const PLAN_NAMES: Record<string, string> = {
  "codex-oauth": "Codex (ChatGPT OAuth)",
  "claude-oauth": "Claude (OAuth)",
  "gemini-oauth": "Gemini (Google OAuth)",
  antigravity: "Antigravity (Google OAuth)",
};

function fmtResetIn(resetsAt: number, t: (k: string) => string): string {
  const diff = resetsAt - Math.floor(Date.now() / 1000);
  if (diff <= 0) return "";
  const d = Math.floor(diff / 86400);
  const h = Math.floor((diff % 86400) / 3600);
  const m = Math.floor((diff % 3600) / 60);
  const parts = d > 0 ? `${d}d ${h}h` : h > 0 ? `${h}h ${m}m` : `${m}m`;
  return `${t("usage.planResetIn")} ${parts}`;
}

function barColor(pct: number): string {
  return pct >= 90 ? "bg-red-500" : pct >= 70 ? "bg-amber-500" : "bg-emerald-500";
}

/**
 * Real subscription-plan usage, reported by the providers themselves
 * (response headers for Codex/Claude, the quota API for Gemini /
 * Antigravity) — NOT the local token estimate below. Renders nothing
 * when no subscription provider has data yet.
 */
function PlanUsage({
  refreshNonce = 0,
  anyBotWorking = false,
}: {
  refreshNonce?: number;
  anyBotWorking?: boolean;
}) {
  const { t } = useLanguage();
  const [plans, setPlans] = useState<PlanDto[]>([]);
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({});
  const [showAllModels, setShowAllModels] = useState<Record<string, boolean>>({});

  const load = useCallback(async () => {
    try {
      const res = await fetch(`${API_BASE}/api/usage/plan`, {
        headers: { ...(await apiAuthHeaders()) },
      });
      if (!res.ok) return;
      const body = (await res.json()) as { plans?: PlanDto[] };
      if (Array.isArray(body.plans)) setPlans(body.plans);
    } catch {
      // Plan usage is additive — the cost ledger below still works.
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  // Same liveliness contract as the ledger below: refresh on a
  // turn end, poll modestly while any bot works.
  const nonceRef = useRef(refreshNonce);
  useEffect(() => {
    if (nonceRef.current === refreshNonce) return;
    nonceRef.current = refreshNonce;
    void load();
  }, [refreshNonce, load]);

  useEffect(() => {
    if (!anyBotWorking) return;
    const id = setInterval(() => void load(), 10000);
    return () => clearInterval(id);
  }, [anyBotWorking, load]);

  if (plans.length === 0) return null;

  const windowLabel = (key: string): string =>
    key === "session_5h"
      ? t("usage.planSession5h")
      : key === "week_7d"
        ? t("usage.planWeek7d")
        : key === "week_opus"
          ? t("usage.planWeekOpus")
          : key === "week_sonnet"
            ? t("usage.planWeekSonnet")
            : key;

  return (
    <div className="space-y-2">
      <h4 className="text-xs font-semibold uppercase tracking-wide text-[var(--muted)]">
        {t("usage.planTitle")}
      </h4>
      {plans.map((plan) => (
        <div
          key={plan.provider_id}
          className="rounded-xl border border-[var(--border)] bg-[var(--surface)] p-3"
        >
          <button
            type="button"
            onClick={() =>
              setCollapsed((prev) => ({
                ...prev,
                [plan.provider_id]: !prev[plan.provider_id],
              }))
            }
            aria-expanded={!collapsed[plan.provider_id]}
            className="flex w-full items-start gap-2 text-left"
          >
            <span className="min-w-0 flex-1">
              <span className="block text-[13px] font-medium text-[var(--text)]">
                {PLAN_NAMES[plan.provider_id] ?? plan.provider_id}
              </span>
              {plan.email && (
                <span className="block truncate text-xs text-[var(--muted)]">
                  {plan.email}
                </span>
              )}
            </span>
            <ChevronDown
              aria-hidden="true"
              className={`mt-0.5 h-4 w-4 shrink-0 text-[var(--muted)] transition-transform ${
                collapsed[plan.provider_id] ? "-rotate-90" : ""
              }`}
            />
          </button>
          {!collapsed[plan.provider_id] && plan.error ? (
            <p className="text-xs text-[var(--muted)]">{plan.error}</p>
          ) : !collapsed[plan.provider_id] ? (
            <div className="mt-2 space-y-2">
              {plan.windows.map((w) => (
                <div key={w.key}>
                  <div className="flex items-baseline justify-between text-xs">
                    <span className="text-[var(--muted)]">{windowLabel(w.key)}</span>
                    <span className="text-[var(--text)]">
                      {Math.round(w.used_percent)}%
                      {w.resets_at ? (
                        <span className="ml-2 text-[var(--muted)]">
                          {fmtResetIn(w.resets_at, t)}
                        </span>
                      ) : null}
                    </span>
                  </div>
                  <div className="mt-1 h-1 overflow-hidden rounded-full bg-[var(--surface-2)]">
                    <div
                      className={`h-full w-full origin-left rounded-full ${barColor(w.used_percent)}`}
                      style={{
                        transform: `scaleX(${Math.min(100, Math.max(0, w.used_percent)) / 100})`,
                        transition: "transform var(--motion-panel)",
                      }}
                    />
                  </div>
                </div>
              ))}
              <div className="grid grid-cols-1 gap-x-4 gap-y-1 min-[560px]:grid-cols-2">
                {(showAllModels[plan.provider_id]
                  ? plan.models
                  : plan.models.slice(0, 8)
                )
                  .slice()
                  .sort((a, b) => a.remaining_percent - b.remaining_percent)
                  .map((m) => (
                    <div key={m.model} className="flex items-center gap-2 text-[11px]">
                      <span
                        className="min-w-0 flex-1 truncate font-mono text-[var(--muted)]"
                        title={m.model}
                      >
                        {m.model}
                      </span>
                      <span className="h-1 w-14 shrink-0 overflow-hidden rounded-full bg-[var(--surface-2)]">
                        <span
                          className={`block h-full w-full origin-left rounded-full ${barColor(100 - m.remaining_percent)}`}
                          style={{
                            transform: `scaleX(${Math.min(100, Math.max(0, m.remaining_percent)) / 100})`,
                            transition: "transform var(--motion-panel)",
                          }}
                        />
                      </span>
                      <span className="w-8 shrink-0 text-right tabular-nums text-[var(--text)]">
                        {Math.round(m.remaining_percent)}%
                      </span>
                    </div>
                  ))}
              </div>
              {plan.models.length > 8 && (
                <button
                  type="button"
                  onClick={() =>
                    setShowAllModels((prev) => ({
                      ...prev,
                      [plan.provider_id]: !prev[plan.provider_id],
                    }))
                  }
                  className="text-xs font-medium text-[var(--muted)] hover:text-[var(--text)]"
                >
                  {showAllModels[plan.provider_id]
                    ? t("usage.planCollapse")
                    : `${t("usage.planShowAll")} (${plan.models.length})`}
                </button>
              )}
            </div>
          ) : null}
        </div>
      ))}
    </div>
  );
}

export function UsageCost({
  refreshNonce = 0,
  anyBotWorking = false,
}: {
  /** Bumped by App on every bot turn end (via SettingsModal). */
  refreshNonce?: number;
  /** True while any bot is mid-turn (via SettingsModal). */
  anyBotWorking?: boolean;
} = {}) {
  const { t } = useLanguage();
  const [days, setDays] = useState<number>(30);
  const [summary, setSummary] = useState<UsageSummary | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  /**
   * Foreground loads (mount, range switch) show the loading state
   * and surface errors. Background loads (turn end, working poll)
   * keep the current figures on screen and fail silently — the
   * numbers tween to the new totals when the read lands. Only real
   * ledger figures are ever shown; the ledger records one row per
   * completed turn, so refresh granularity is per-turn.
   */
  const load = useCallback(async (d: number, background = false) => {
    if (!background) {
      setLoading(true);
      setError(null);
    }
    try {
      const res = await fetch(`${API_BASE}/api/usage/summary?days=${d}`, {
        headers: { ...(await apiAuthHeaders()) },
      });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const body = (await res.json()) as UsageSummary;
      setSummary(body);
      if (background) setError(null);
    } catch (e) {
      if (!background) {
        setError(e instanceof Error ? e.message : "load failed");
      }
    } finally {
      if (!background) setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load(days);
  }, [days, load]);

  // A bot's turn just ended — its ledger row has landed; refresh.
  const nonceRef = useRef(refreshNonce);
  useEffect(() => {
    if (nonceRef.current === refreshNonce) return;
    nonceRef.current = refreshNonce;
    void load(days, true);
  }, [refreshNonce, days, load]);

  // While any bot works, poll modestly so the totals stay current
  // without waiting for the screen to be reopened.
  useEffect(() => {
    if (!anyBotWorking) return;
    const id = setInterval(() => void load(days, true), 10000);
    return () => clearInterval(id);
  }, [anyBotWorking, days, load]);

  // Headline figures tween toward the latest totals.
  const totalCost = useTweenedNumber(summary?.total_cost_usd ?? 0);
  const totalTokens = useTweenedNumber(
    (summary?.total_input_tokens ?? 0) + (summary?.total_output_tokens ?? 0),
  );
  const totalTurns = useTweenedNumber(summary?.total_turns ?? 0);

  return (
    <div className="space-y-4">
      <PlanUsage refreshNonce={refreshNonce} anyBotWorking={anyBotWorking} />
      <div className="flex items-center justify-between">
        <div className="flex items-center gap-2">
          <Coins className="h-4 w-4 text-[var(--muted)]" aria-hidden="true" />
          <h3 className="text-sm font-semibold text-[var(--text)]">
            {t("usage.title")}
          </h3>
        </div>
        <div
          className="flex rounded-lg border border-[var(--border)] bg-[var(--surface)] p-0.5"
          role="group"
          aria-label={t("usage.range")}
        >
          {DAY_OPTIONS.map((d) => (
            <button
              key={d}
              type="button"
              onClick={() => setDays(d)}
              className={`rounded-md px-2.5 py-1 text-xs font-medium transition-colors ${
                days === d
                  ? "bg-[var(--surface-2)] text-[var(--text)]"
                  : "text-[var(--muted)] hover:text-[var(--text)]"
              }`}
            >
              {d === 0 ? t("usage.allTime") : `${d} ${t("usage.daysSuffix")}`}
            </button>
          ))}
        </div>
      </div>

      {loading && (
        <div className="flex items-center gap-2 text-sm text-[var(--muted)]">
          <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
          {t("usage.loading")}
        </div>
      )}

      {error && (
        <p className="rounded-lg border border-[var(--border)] bg-[var(--surface)] px-3 py-2 text-xs text-[var(--text)]">
          {error}
        </p>
      )}

      {!loading && !error && summary && (
        <>
          <div className="grid grid-cols-3 gap-2">
            <div className="rounded-xl border border-[var(--border)] bg-[var(--surface)] p-3">
              <div className="text-[11px] uppercase tracking-wide text-[var(--muted)]">
                {t("usage.totalCost")}
              </div>
              <div className="mt-1 text-xl font-semibold text-[var(--text)]">
                {fmtUsd(totalCost)}
              </div>
            </div>
            <div className="rounded-xl border border-[var(--border)] bg-[var(--surface)] p-3">
              <div className="text-[11px] uppercase tracking-wide text-[var(--muted)]">
                {t("usage.totalTokens")}
              </div>
              <div className="mt-1 text-xl font-semibold text-[var(--text)]">
                {fmtNum(Math.round(totalTokens))}
              </div>
            </div>
            <div className="rounded-xl border border-[var(--border)] bg-[var(--surface)] p-3">
              <div className="text-[11px] uppercase tracking-wide text-[var(--muted)]">
                {t("usage.totalTurns")}
              </div>
              <div className="mt-1 text-xl font-semibold text-[var(--text)]">
                {fmtNum(Math.round(totalTurns))}
              </div>
            </div>
          </div>

          {summary.by_provider.length === 0 ? (
            <p className="text-sm text-[var(--muted)]">{t("usage.empty")}</p>
          ) : (
            <ul className="space-y-2">
              {summary.by_provider.map((p) => (
                <li
                  key={`${p.provider}:${p.model}`}
                  className="flex items-center gap-3 rounded-xl border border-[var(--border)] bg-[var(--surface)] px-3 py-2.5"
                >
                  <ProviderLogo
                    providerId={p.provider}
                    size={18}
                    colored
                    className="shrink-0"
                  />
                  <div className="min-w-0 flex-1">
                    <div className="truncate text-[13px] font-medium text-[var(--text)]">
                      {p.model}
                    </div>
                    <div className="text-[11px] text-[var(--muted)]">
                      {`${t("usage.in")}: ${fmtNum(p.input_tokens)} · ${t("usage.out")}: ${fmtNum(p.output_tokens)} · ${p.turns} ${t("usage.turnsSuffix")}`}
                    </div>
                  </div>
                  <div className="shrink-0 text-right">
                    <div className="text-sm font-semibold text-[var(--text)]">
                      {p.cost_usd == null ? "—" : fmtUsd(p.cost_usd)}
                    </div>
                    {p.cost_usd == null && (
                      <div className="text-[10px] text-[var(--muted)]">
                        {t("usage.priceUnknown")}
                      </div>
                    )}
                  </div>
                </li>
              ))}
            </ul>
          )}

          {summary.by_bot && summary.by_bot.length > 0 && (
            <>
              <h4 className="pt-2 text-sm font-medium text-[var(--text)]">
                {t("usage.byBotTitle")}
              </h4>
              <ul className="space-y-2">
                {summary.by_bot.map((b) => (
                  <li
                    key={b.bot_id}
                    className="flex items-center gap-3 rounded-xl border border-[var(--border)] bg-[var(--surface)] px-3 py-2.5"
                  >
                    <div className="min-w-0 flex-1">
                      <div className="truncate text-[13px] font-medium text-[var(--text)]">
                        {b.bot_name ?? b.bot_id}
                      </div>
                      <div className="text-[11px] text-[var(--muted)]">
                        {`${t("usage.in")}: ${fmtNum(b.input_tokens)} · ${t("usage.out")}: ${fmtNum(b.output_tokens)} · ${b.turns} ${t("usage.turnsSuffix")}`}
                      </div>
                    </div>
                    <div className="shrink-0 text-right">
                      <div className="text-sm font-semibold text-[var(--text)]">
                        {b.cost_usd == null ? "—" : fmtUsd(b.cost_usd)}
                      </div>
                      {b.cost_usd == null && (
                        <div className="text-[10px] text-[var(--muted)]">
                          {t("usage.priceUnknown")}
                        </div>
                      )}
                    </div>
                  </li>
                ))}
              </ul>
            </>
          )}

          <p className="text-[11px] text-[var(--muted)]">
            {summary.pricing_as_of
              ? `${t("usage.pricingNotePrefix")} ${fmtDate(summary.pricing_as_of)}`
              : t("usage.pricingUnavailable")}
          </p>
        </>
      )}
    </div>
  );
}
