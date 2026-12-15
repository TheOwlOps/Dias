/** @vitest-environment jsdom */
/**
 * Q4 follow-up (C-G2) — LastTurnBrowserActions: the desktop's first
 * reader of `GET /api/sessions/{id}/last-turn`. Pins:
 *
 * - a digest WITH browser_actions renders the collapsed drill-in;
 *   expanding shows one row per action with method, target, outcome
 *   chip, compact duration and correlation id, and a failed outcome
 *   is marked (is-failed) while "ok" is not;
 * - a null digest (no recorded agent turn) renders nothing;
 * - a digest without browser_actions renders nothing (no placeholder);
 * - a failed fetch renders nothing and does not throw — the surface
 *   is auxiliary and must never break the chat.
 *
 * Rendered without a LanguageProvider, so the title is its i18n key.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { getApiToken, parseLastTurnDigest } from "../lib/api";
import { LastTurnBrowserActions } from "./LastTurnBrowserActions";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let container: HTMLDivElement;
let root: Root;
let lastTurnBody: unknown = { ok: true, session_id: "sess-1", digest: null };
let fetchMode: "ok" | "http-error" | "reject" = "ok";

function installFetch() {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: unknown) => {
      const u = String(url);
      if (fetchMode === "reject") throw new Error("network down");
      if (u.includes("/last-turn")) {
        if (fetchMode === "http-error") {
          return { ok: false, status: 500, json: async () => ({ error: "dias" }) };
        }
        return { ok: true, json: async () => lastTurnBody };
      }
      return { ok: true, json: async () => ({}) };
    }),
  );
}

const DIGEST = {
  session_id: "sess-1",
  ts: 1_700_000_000,
  success: false,
  stop_reason: "ok",
  steps: 3,
  tools_used: [{ name: "browser_click", count: 2 }],
  files_touched: [],
  urls_fetched: [],
  errors: [],
  subagents: 0,
  browser_actions: [
    {
      tool: "browser_open",
      method: "open",
      target: "https://example.com/",
      outcome: "ok",
      duration_ms: 812,
      correlation_id: "browser-rpc-3",
    },
    {
      tool: "browser_click",
      method: "click",
      target: "button|Do nothing",
      outcome: "ACTION_TIMEOUT",
      duration_ms: 10059,
      correlation_id: "browser-rpc-20",
    },
    {
      tool: "browser_snapshot",
      method: "snapshot",
      outcome: "ok",
    },
  ],
};

beforeEach(async () => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  lastTurnBody = { ok: true, session_id: "sess-1", digest: null };
  fetchMode = "ok";
  installFetch();
  // Warm the lazy Tauri import behind apiAuthHeaders (the
  // BotPanel.q3ui.test.tsx pattern).
  await getApiToken();
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

async function render() {
  await act(async () => {
    root.render(
      <LastTurnBrowserActions sessionId="sess-1" refreshKey="3|m3|idle" />,
    );
  });
}

describe("LastTurnBrowserActions (Q4 follow-up, C-G2)", () => {
  it("renders the collapsed drill-in, expanding to one row per action", async () => {
    lastTurnBody = { ok: true, session_id: "sess-1", digest: DIGEST };
    await render();

    // Collapsed by default (Thoughts drill-in pattern): the toggle is
    // there, the rows are not.
    const toggle = container.querySelector<HTMLButtonElement>(".ltba-toggle");
    expect(toggle).not.toBeNull();
    expect(toggle?.getAttribute("aria-expanded")).toBe("false");
    expect(container.textContent ?? "").toContain("chat.browserActionsTitle");
    expect(container.querySelectorAll(".ltba-row")).toHaveLength(0);

    await act(async () => toggle?.click());

    const rows = container.querySelectorAll(".ltba-row");
    expect(rows).toHaveLength(3);
    const text = container.textContent ?? "";
    expect(text).toContain("open");
    expect(text).toContain("https://example.com/");
    expect(text).toContain("click");
    expect(text).toContain("button|Do nothing");
    expect(text).toContain("ACTION_TIMEOUT");
    expect(text).toContain("812ms");
    expect(text).toContain("10.1s");
    expect(text).toContain("browser-rpc-3");
    expect(text).toContain("browser-rpc-20");

    // The timeout outcome is highlighted; the ok outcome is neutral.
    const chips = container.querySelectorAll(".ltba-outcome");
    expect(chips[0]?.className).toContain("is-ok");
    expect(chips[0]?.className).not.toContain("is-failed");
    expect(chips[1]?.className).toContain("is-failed");
    // The snapshot row carries no target/duration/correlation spans.
    expect(rows[2]?.querySelector(".ltba-target")).toBeNull();
    expect(rows[2]?.querySelector(".ltba-duration")).toBeNull();
    expect(rows[2]?.querySelector(".ltba-correlation")).toBeNull();
  });

  it("renders nothing when the session has no recorded digest", async () => {
    lastTurnBody = { ok: true, session_id: "sess-1", digest: null };
    await render();
    expect(container.innerHTML).toBe("");
  });

  it("renders nothing when the digest has no browser actions", async () => {
    const { browser_actions: _omit, ...noActions } = DIGEST;
    lastTurnBody = { ok: true, session_id: "sess-1", digest: noActions };
    await render();
    expect(container.innerHTML).toBe("");
  });

  it("renders nothing and does not throw on an HTTP error", async () => {
    fetchMode = "http-error";
    await render();
    expect(container.innerHTML).toBe("");
  });

  it("renders nothing and does not throw on a transport failure", async () => {
    fetchMode = "reject";
    await render();
    expect(container.innerHTML).toBe("");
  });
});

describe("parseLastTurnDigest", () => {
  it("maps absent optional action fields to null and a missing list to []", () => {
    const parsed = parseLastTurnDigest({
      ok: true,
      session_id: "sess-1",
      digest: {
        session_id: "sess-1",
        ts: 5,
        success: true,
        stop_reason: "ok",
        steps: 1,
        tools_used: [],
        files_touched: [],
        urls_fetched: [],
        errors: [],
        subagents: 0,
        browser_actions: [{ tool: "browser_open", method: "open", outcome: "ok" }],
      },
    });
    expect(parsed?.browser_actions).toEqual([
      {
        tool: "browser_open",
        method: "open",
        target: null,
        outcome: "ok",
        duration_ms: null,
        correlation_id: null,
      },
    ]);
    expect(
      parseLastTurnDigest({ ok: true, session_id: "s", digest: null }),
    ).toBeNull();
  });
});
