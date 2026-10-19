import { useCallback, useEffect, useState } from "react";
import { Coins, Loader2 } from "lucide-react";
import { API_BASE } from "../lib/api";
import { useLanguage } from "../lib/language";
import ProviderLogo from "./ProviderLogo";

interface ProviderUsage {
  provider: string;
  model: string;
  input_tokens: number;
  output_tokens: number;
  turns: number;
  cost_usd: number | null;
}

interface UsageSummary {
  by_provider: ProviderUsage[];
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

export function UsageCost() {
  const { t } = useLanguage();
  const [days, setDays] = useState<number>(30);
  const [summary, setSummary] = useState<UsageSummary | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async (d: number) => {
    setLoading(true);
    setError(null);
    try {
      const res = await fetch(`${API_BASE}/api/usage/summary?days=${d}`);
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const body = (await res.json()) as UsageSummary;
      setSummary(body);
    } catch (e) {
      setError(e instanceof Error ? e.message : "load failed");
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load(days);
  }, [days, load]);

  return (
    <div className="space-y-4">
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
                {fmtUsd(summary.total_cost_usd)}
              </div>
            </div>
            <div className="rounded-xl border border-[var(--border)] bg-[var(--surface)] p-3">
              <div className="text-[11px] uppercase tracking-wide text-[var(--muted)]">
                {t("usage.totalTokens")}
              </div>
              <div className="mt-1 text-xl font-semibold text-[var(--text)]">
                {fmtNum(summary.total_input_tokens + summary.total_output_tokens)}
              </div>
            </div>
            <div className="rounded-xl border border-[var(--border)] bg-[var(--surface)] p-3">
              <div className="text-[11px] uppercase tracking-wide text-[var(--muted)]">
                {t("usage.totalTurns")}
              </div>
              <div className="mt-1 text-xl font-semibold text-[var(--text)]">
                {fmtNum(summary.total_turns)}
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
