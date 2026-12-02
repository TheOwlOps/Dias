/** @vitest-environment jsdom */
/**
 * Deal Watcher (BotPriceWatches) — drop-percent contract (Q17).
 *
 * An unseen alert whose old/new prices make a real drop shows the
 * rounded percent next to the dropped line, through the
 * `botPanel.priceWatches.dropPct` key ("−{pct}%"). An alert with
 * no old price shows no percent — the surface never invents one.
 * Rendered inside a LanguageProvider fed a stub locale dict so the
 * `{pct}` interpolation is exercised for real.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { getApiToken } from "../lib/api";
import { LanguageProvider } from "../lib/language";
import { BotPriceWatches } from "./BotPanel";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

const NOW = Math.floor(Date.now() / 1000);

const LOCALE_DICT = {
  botPanel: {
    priceWatches: {
      title: "Price watches",
      empty: "No price watches yet",
      dropped: "Price dropped: {old} → {new}",
      dropPct: "−{pct}%",
      markSeen: "Mark as seen",
      lastPrice: "Last price {price}",
      target: "Target {price}",
      lastChecked: "Checked {when}",
    },
  },
};

let container: HTMLDivElement;
let root: Root;
let alerts: unknown[] = [];
let watches: unknown[] = [];

function installFetch() {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: unknown) => {
      const u = String(url);
      if (u.includes("/locales/")) {
        return { ok: true, json: async () => LOCALE_DICT };
      }
      if (u.includes("/price-watches")) {
        return { ok: true, json: async () => ({ watches, alerts }) };
      }
      return { ok: true, json: async () => ({}) };
    }),
  );
}

async function flush() {
  await act(async () => {
    await new Promise((r) => setTimeout(r, 25));
  });
}

async function renderSection() {
  await act(async () => {
    root.render(
      <LanguageProvider>
        <BotPriceWatches botId="bot-1" />
      </LanguageProvider>,
    );
  });
  // Locale dict + price-watches body both land via fetch; flush
  // twice so both have resolved before asserting.
  await flush();
  await flush();
}

beforeEach(async () => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  alerts = [];
  watches = [];
  installFetch();
  await getApiToken();
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

describe("BotPriceWatches drop percent", () => {
  it("shows the rounded percent drop next to the dropped line", async () => {
    alerts = [
      {
        id: "alert-1",
        watch_id: "watch-1",
        url: "https://example.com/widget",
        note: "Widget",
        old_price: 100,
        new_price: 80,
        target_price: null,
        currency: "USD",
        created_at: NOW - 60,
        seen: false,
      },
    ];
    watches = [
      {
        id: "watch-1",
        url: "https://example.com/widget",
        note: "Widget",
        created_at: NOW - 3600,
        last_checked_at: NOW - 60,
        last_price: 80,
        last_currency: "USD",
        last_status: "ok",
        last_error: null,
        target_price: null,
      },
    ];
    await renderSection();
    const text = container.textContent ?? "";
    expect(text).toContain("Price dropped: 100 USD → 80 USD");
    const pct = container.querySelector(".botpanel-price-drop-pct");
    expect(pct?.textContent).toBe("−20%");
    // The watch row itself is unchanged: last price, no percent.
    expect(text).toContain("Last price 80 USD");
  });

  it("shows no percent when the alert has no old price", async () => {
    alerts = [
      {
        id: "alert-2",
        watch_id: "watch-2",
        url: "https://example.com/gadget",
        note: "Gadget",
        old_price: null,
        new_price: 80,
        target_price: null,
        currency: "USD",
        created_at: NOW - 60,
        seen: false,
      },
    ];
    await renderSection();
    expect(container.textContent).toContain("Price dropped:");
    expect(container.querySelector(".botpanel-price-drop-pct")).toBeNull();
  });
});
