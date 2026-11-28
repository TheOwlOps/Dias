/**
 * Unit tests for the realtime provider-health reader (desktop-polish):
 * the state rule (most recent completed call failed ⇒ failing, a later
 * success ⇒ ok) and the one-sentence error humanizer.
 */
import { describe, expect, it } from "vitest";
import {
  healthState,
  humanizeProviderError,
  type ProviderHealthEntry,
} from "./providerHealth";

const t = (key: string) => key;

function entry(patch: Partial<ProviderHealthEntry>): ProviderHealthEntry {
  return {
    calls: 0,
    errors: 0,
    lastError: null,
    lastCallTs: 0,
    lastErrorTs: 0,
    lastOkTs: 0,
    quotaSkips: 0,
    parked: false,
    ...patch,
  };
}

describe("healthState", () => {
  it("is unknown with no entry or no calls", () => {
    expect(healthState(undefined)).toBe("unknown");
    expect(healthState(entry({}))).toBe("unknown");
  });

  it("is failing when the latest completed call failed", () => {
    expect(
      healthState(
        entry({ calls: 3, errors: 1, lastError: "HTTP 401", lastErrorTs: 200, lastOkTs: 100 }),
      ),
    ).toBe("failing");
  });

  it("recovers to ok after a later success", () => {
    expect(
      healthState(
        entry({ calls: 4, errors: 1, lastError: "HTTP 401", lastErrorTs: 200, lastOkTs: 300 }),
      ),
    ).toBe("ok");
  });

  it("is ok when calls succeeded and no error is on record", () => {
    expect(healthState(entry({ calls: 2, lastOkTs: 100 }))).toBe("ok");
  });
});

describe("humanizeProviderError", () => {
  it("maps 401/403 to the key-check sentence", () => {
    expect(humanizeProviderError("LLM API error (HTTP 401): bad key", t)).toBe(
      "providers.health.auth",
    );
    expect(humanizeProviderError("403 Forbidden", t)).toBe("providers.health.auth");
  });

  it("maps 429 and quota phrasing to the quota sentence", () => {
    expect(humanizeProviderError("HTTP 429 too many requests", t)).toBe(
      "providers.health.quota",
    );
    expect(humanizeProviderError("quota exceeded for this plan", t)).toBe(
      "providers.health.quota",
    );
  });

  it("maps a model 404 to the model sentence, other 5xx to server", () => {
    expect(humanizeProviderError("404: model 'x' not found", t)).toBe(
      "providers.health.model",
    );
    expect(humanizeProviderError("HTTP 503 from upstream", t)).toBe(
      "providers.health.server",
    );
  });

  it("maps transport failures to the network sentence", () => {
    expect(humanizeProviderError("request timed out after 180s", t)).toBe(
      "providers.health.network",
    );
  });

  it("never echoes the raw string for unclassified errors", () => {
    const raw = "weird vendor blob {secret-looking-payload}";
    expect(humanizeProviderError(raw, t)).toBe("providers.health.generic");
    expect(humanizeProviderError(null, t)).toBe("providers.health.generic");
  });
});
