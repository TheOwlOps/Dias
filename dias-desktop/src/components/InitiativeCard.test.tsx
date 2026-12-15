/** @vitest-environment jsdom */
/**
 * Initiative-lite suggestion card — UI contract tests.
 *
 * The fixture IS the core contract of GET /api/bots/{id}/initiative:
 * `{enabled, suggestion}` where the suggestion carries the exact
 * prompt Accept sends as a normal turn. The harness below wires the
 * card exactly like ChatView does (hook + card), with fetch stubbed.
 * Rendered without a LanguageProvider, so labels assert as i18n keys.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  InitiativeSuggestionCard,
  useInitiativeSuggestion,
} from "./InitiativeCard";
import type { InitiativeSuggestion } from "../lib/api";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

const SUGGESTION: InitiativeSuggestion = {
  id: "init_abc",
  bot_id: "bot-1",
  session_id: "botmsg_bot-1",
  kind: "job_failed",
  title: "Background job failed: Audit the logs",
  detail: "disk full",
  prompt: "The background job failed. Please investigate.",
  created_at: 1000,
  status: "pending",
};

let surfaceFixture: unknown = { ok: true, enabled: true, suggestion: SUGGESTION };
let decideCalls: string[] = [];

function installFetch() {
  decideCalls = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: unknown, init?: { method?: string }) => {
      const u = String(url);
      if (u.includes("/initiative/") && init?.method === "POST") {
        decideCalls.push(u);
        return {
          ok: true,
          status: 200,
          json: async () => ({ ok: true, suggestion: SUGGESTION }),
        };
      }
      if (u.includes("/initiative")) {
        return { ok: true, status: 200, json: async () => surfaceFixture };
      }
      throw new Error(`unexpected fetch ${u}`);
    }),
  );
}

let container: HTMLDivElement;
let root: Root;
let acceptedPrompts: string[] = [];

function Harness() {
  const surface = useInitiativeSuggestion("bot-1", "botmsg_bot-1", (prompt) => {
    acceptedPrompts.push(prompt);
  });
  if (!surface.suggestion) return <div>no card</div>;
  return (
    <InitiativeSuggestionCard
      suggestion={surface.suggestion}
      busy={surface.busy}
      sendBusy={false}
      onAccept={() => void surface.accept()}
      onDismiss={() => void surface.dismiss()}
    />
  );
}

async function renderHarness() {
  acceptedPrompts = [];
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root.render(<Harness />);
  });
  // The api layer hops through the macrotask queue (auth headers +
  // fetch timeout plumbing, slowest on the first call), so flush a
  // real timer tick inside act — microtask-only flushes race it
  // (same pattern as McpSection.test.tsx).
  await act(async () => {
    await new Promise((r) => setTimeout(r, 25));
  });
}

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
  vi.unstubAllGlobals();
});

function buttonByText(text: string): HTMLButtonElement {
  const btn = Array.from(container.querySelectorAll("button")).find((b) =>
    b.textContent?.includes(text),
  );
  expect(btn, `button containing ${text}`).toBeTruthy();
  return btn as HTMLButtonElement;
}

describe("InitiativeSuggestion surface", () => {
  it("renders the card with label, title and detail when one is pending", async () => {
    surfaceFixture = { ok: true, enabled: true, suggestion: SUGGESTION };
    installFetch();
    await renderHarness();
    const text = container.textContent ?? "";
    expect(text).toContain("initiative.cardLabel");
    expect(text).toContain("Background job failed: Audit the logs");
    expect(text).toContain("disk full");
    expect(text).toContain("initiative.accept");
    expect(text).toContain("initiative.dismiss");
  });

  it("renders nothing when suggestions are disabled for the bot", async () => {
    surfaceFixture = { ok: true, enabled: false, suggestion: null };
    installFetch();
    await renderHarness();
    expect(container.textContent).toContain("no card");
  });

  it("Accept records the decision, then hands the prompt to the send path", async () => {
    surfaceFixture = { ok: true, enabled: true, suggestion: SUGGESTION };
    installFetch();
    await renderHarness();
    await act(async () => {
      buttonByText("initiative.accept").dispatchEvent(
        new MouseEvent("click", { bubbles: true }),
      );
    });
    await act(async () => {});
    expect(decideCalls.some((u) => u.endsWith("/initiative/init_abc/accept"))).toBe(
      true,
    );
    // The prompt rides the normal turn path — the hook only hands
    // it to the chat's send callback, verbatim.
    expect(acceptedPrompts).toEqual([SUGGESTION.prompt]);
    expect(container.textContent).toContain("no card");
  });

  it("Dismiss records the dismissal and does NOT send anything", async () => {
    surfaceFixture = { ok: true, enabled: true, suggestion: SUGGESTION };
    installFetch();
    await renderHarness();
    await act(async () => {
      buttonByText("initiative.dismiss").dispatchEvent(
        new MouseEvent("click", { bubbles: true }),
      );
    });
    await act(async () => {});
    expect(
      decideCalls.some((u) => u.endsWith("/initiative/init_abc/dismiss")),
    ).toBe(true);
    expect(acceptedPrompts).toEqual([]);
    expect(container.textContent).toContain("no card");
  });

  it("Accept is disabled while a turn is already sending", async () => {
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
      root.render(
        <InitiativeSuggestionCard
          suggestion={SUGGESTION}
          busy={false}
          sendBusy={true}
          onAccept={() => {}}
          onDismiss={() => {}}
        />,
      );
    });
    expect(buttonByText("initiative.accept").disabled).toBe(true);
    expect(buttonByText("initiative.dismiss").disabled).toBe(false);
  });
});
