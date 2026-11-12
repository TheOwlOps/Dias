/** @vitest-environment jsdom */
/**
 * BotAdmissionDecisions raw-internal leak (bughunt 2026-11-05).
 *
 * The admission decisions list rendered the server's snake_case
 * reason code verbatim (not_on_allowlist, mode_off, bot_sender, …
 * — the closed set written by crates/boom-core admission.rs) and a
 * truncated raw ticket_id ("tkt_…12 chars…"). Both are internal
 * identifiers/codes, the Wave 0 leak class. The decision itself was
 * already localized (botPanel.admission.decision.*); the reason was
 * not.
 *
 * Pins: known reason codes render through botPanel.admission.
 * reason.* keys, an unknown code degrades to the generic key, the
 * raw code never appears, and no ticket id is rendered.
 *
 * Rendered without a LanguageProvider, so labels are i18n keys.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { getApiToken } from "../lib/api";
import { BotAdmissionDecisions } from "./BotPanel";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let container: HTMLDivElement;
let root: Root;
let decisions: unknown[] = [];

function installFetch() {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: unknown) => {
      const u = String(url);
      if (u.includes("/admission/decisions")) {
        return { ok: true, json: async () => ({ decisions }) };
      }
      return { ok: true, json: async () => ({}) };
    }),
  );
}

async function render() {
  await act(async () => {
    root.render(<BotAdmissionDecisions botId="bot-1" />);
  });
}

beforeEach(async () => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  decisions = [];
  installFetch();
  // apiAuthHeaders lazily imports the Tauri API once per session;
  // warm it so the mount→fetch flow stays within act flushes (the
  // BotPanel.routines.test.tsx pattern).
  await getApiToken();
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const NOW = Math.floor(Date.now() / 1000);

function decision(over: Record<string, unknown>) {
  return {
    ts: NOW - 60,
    source: "channel_message",
    channel: "telegram",
    sender: "@alice",
    sender_kind: "human",
    decision: "ignored",
    reason: "not_on_allowlist",
    job_id: null,
    ticket_id: "tkt_0123456789abcdefSECRET",
    ...over,
  };
}

describe("BotAdmissionDecisions", () => {
  it("renders the localized reason phrase, never the snake_case code or ticket id", async () => {
    decisions = [decision({})];
    await render();
    const text = container.textContent ?? "";
    expect(text).toContain("botPanel.admission.decision.ignored");
    expect(text).toContain("botPanel.admission.reason.notOnAllowlist");
    expect(text).not.toContain("not_on_allowlist");
    expect(text).not.toContain("tkt_0123456789");
    expect(text).not.toContain("tkt_0123456789abcdefSECRET");
  });

  it("an unknown reason code degrades to the generic phrase, never the raw code", async () => {
    decisions = [decision({ reason: "some_future_code" })];
    await render();
    const text = container.textContent ?? "";
    expect(text).toContain("botPanel.admission.reason.unknown");
    expect(text).not.toContain("some_future_code");
  });
});
