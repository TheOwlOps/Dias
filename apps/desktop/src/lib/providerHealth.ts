import { useEffect, useRef, useState } from "react";
import { API_BASE, apiAuthHeaders } from "./api";

/**
 * Realtime provider health, read from the core's proxy stats
 * (`GET /api/proxy/stats`). The core already records every provider
 * call's outcome there (calls, errors, last_error, and — since the
 * desktop-polish wave — last_error_ts / last_ok_ts); this module is
 * the missing reader. Presentation only: nothing here changes how
 * calls run, retry, or route.
 *
 * A provider counts as FAILING when its most recent completed call
 * failed: `last_error_ts >= last_ok_ts` with an error on record. A
 * later success flips it back to OK on the next poll — the Settings
 * badge and the header model pill both follow within one interval.
 */

export interface ProviderHealthEntry {
  calls: number;
  errors: number;
  lastError: string | null;
  lastCallTs: number;
  lastErrorTs: number;
  lastOkTs: number;
  quotaSkips: number;
  parked: boolean;
}

export type ProviderHealthMap = Record<string, ProviderHealthEntry>;

export type ProviderHealthState = "failing" | "ok" | "unknown";

export function healthState(
  entry: ProviderHealthEntry | undefined,
): ProviderHealthState {
  if (!entry || entry.calls === 0) return "unknown";
  if (entry.lastError && entry.lastErrorTs >= entry.lastOkTs) return "failing";
  return "ok";
}

/** Wire shape of one provider's stats (snake_case, as the core sends). */
interface RawProviderStats {
  calls?: number;
  errors?: number;
  last_error?: string | null;
  last_call_ts?: number;
  last_error_ts?: number;
  last_ok_ts?: number;
  quota_skips?: number;
  parked?: boolean;
}

interface StatsResponseShape {
  providers?: Record<string, RawProviderStats>;
}

export async function fetchProviderHealth(): Promise<ProviderHealthMap> {
  const res = await fetch(`${API_BASE}/api/proxy/stats`, {
    headers: { ...(await apiAuthHeaders()) },
  });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  const body: unknown = await res.json();
  const providers =
    typeof body === "object" && body !== null
      ? ((body as StatsResponseShape).providers ?? {})
      : {};
  const out: ProviderHealthMap = {};
  for (const [id, raw] of Object.entries(providers)) {
    out[id] = {
      calls: raw.calls ?? 0,
      errors: raw.errors ?? 0,
      lastError: raw.last_error ?? null,
      lastCallTs: raw.last_call_ts ?? 0,
      lastErrorTs: raw.last_error_ts ?? 0,
      lastOkTs: raw.last_ok_ts ?? 0,
      quotaSkips: raw.quota_skips ?? 0,
      parked: raw.parked ?? false,
    };
  }
  return out;
}

/**
 * Poll the health map while the consumer is mounted. Failures are
 * swallowed (the last good map stays on screen) — a stats hiccup must
 * never paint providers as broken.
 */
export function useProviderHealth(pollMs = 5000): ProviderHealthMap {
  const [map, setMap] = useState<ProviderHealthMap>({});
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    let timer: number | undefined;
    const tick = async () => {
      try {
        const next = await fetchProviderHealth();
        if (mounted.current) setMap(next);
      } catch {
        // Keep the previous map; see the doc comment above.
      }
      if (mounted.current) timer = window.setTimeout(tick, pollMs);
    };
    void tick();
    return () => {
      mounted.current = false;
      if (timer !== undefined) window.clearTimeout(timer);
    };
  }, [pollMs]);
  return map;
}

type HealthTranslate = (
  key: string,
  params?: Record<string, string | number>,
) => string;

/**
 * One actionable sentence for a provider's last error. Classifies the
 * raw recorded string by status code / key phrase (the same signals
 * turnErrors.ts uses for the chat card) and NEVER returns the raw
 * string — callers put the raw text in a tooltip for debugging.
 */
export function humanizeProviderError(
  raw: string | null,
  t: HealthTranslate,
): string {
  if (!raw) return t("providers.health.generic");
  const lower = raw.toLowerCase();
  const status = /\b(401|403|404|429|500|502|503|504)\b/.exec(raw)?.[1];
  if (
    status === "429" ||
    lower.includes("quota") ||
    lower.includes("rate limit") ||
    lower.includes("rate_limit") ||
    lower.includes("resource_exhausted")
  ) {
    return t("providers.health.quota");
  }
  if (
    (status === "404" || lower.includes("not found")) &&
    lower.includes("model")
  ) {
    return t("providers.health.model");
  }
  if (
    status === "401" ||
    status === "403" ||
    lower.includes("unauthorized") ||
    lower.includes("invalid api key") ||
    lower.includes("invalid_api_key") ||
    lower.includes("authentication")
  ) {
    return t("providers.health.auth");
  }
  if (
    lower.includes("timeout") ||
    lower.includes("timed out") ||
    lower.includes("connect") ||
    lower.includes("dns") ||
    lower.includes("network") ||
    lower.includes("unreachable")
  ) {
    return t("providers.health.network");
  }
  if (status && status.startsWith("5")) {
    return t("providers.health.server");
  }
  return t("providers.health.generic");
}
