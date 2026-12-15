/** @vitest-environment jsdom */
/**
 * Parallel-chat (TurnPool) client behavior, against the REAL
 * ChatView + REAL api guards (only the network functions are
 * stubbed, same harness shape as ChatView.dmSession.test.tsx):
 *
 *  - the composer is NOT locked while a turn is in flight: a second
 *    message sends as its own turn (a second postChat call) instead
 *    of no-oping on the old single `sending` flag;
 *  - each in-flight turn renders its own live bubble with its own
 *    Stop button, and that Stop cancels by the turn's `turn_id`
 *    (learned from the first SSE status event) — siblings untouched;
 *  - replies pair with their questions: when turn 2 settles BEFORE
 *    turn 1, its reply lands under question 2, and turn 1's late
 *    reply still lands under question 1 (bubble position + the
 *    turnId/replyTo stamp), never appended at the transcript tail.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import en from "../../public/locales/en.json";
import { LanguageProvider } from "../lib/language";
import type { Bot, ChatReply } from "../lib/types";
import { ChatView } from "./ChatView";

const DIASI: Bot = {
  id: "bot-diasi",
  name: "Diasi",
  description: "",
  system_prompt: "",
  avatar_emoji: "B",
  allowed_tools: [],
  denied_tools: [],
  channel_bindings: [],
  provider_id: null,
  is_active: true,
};

interface Deferred<T> {
  promise: Promise<T>;
  resolve: (v: T) => void;
}
function deferred<T>(): Deferred<T> {
  let resolve!: (v: T) => void;
  const promise = new Promise<T>((r) => {
    resolve = r;
  });
  return { promise, resolve };
}

const mocks = vi.hoisted(() => ({
  postChat: vi.fn(),
  cancelTurn: vi.fn(async () => true),
  never: () => new Promise<never>(() => {}),
}));

vi.mock("../lib/api", async (importOriginal) => {
  const real = await importOriginal<typeof import("../lib/api")>();
  return {
    ...real,
    postChat: mocks.postChat,
    listBotTemplates: vi.fn(async () => []),
    getSessionMessages: vi.fn(async () => []),
    getSessionPlan: vi.fn(async () => null),
    getTurnStatus: vi.fn(mocks.never),
    getBrowserStatus: vi.fn(mocks.never),
    getApprovals: vi.fn(async () => ({
      pending: [],
      grants: [],
      broker_timeout_secs: null,
    })),
    getNeedsHumanTickets: vi.fn(async () => []),
    getAutoReview: vi.fn(async () => null),
    getRoutineDrafts: vi.fn(async () => []),
    listSessions: vi.fn(async () => []),
    compactSession: vi.fn(async () => ({ ok: true })),
    cancelTurn: mocks.cancelTurn,
    setActiveBot: vi.fn(async () => {}),
    getProvidersState: vi.fn(async () => ({ providers: [], active: null })),
    setProviderEffort: vi.fn(async () => {}),
    setProviderModel: vi.fn(async () => {}),
    browserViewUrl: () => "",
    postBrowserViewInput: vi.fn(async () => ({})),
  };
});

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

if (typeof window !== "undefined" && !window.matchMedia) {
  window.matchMedia = ((query: string) => ({
    matches: false,
    media: query,
    onchange: null,
    addEventListener: () => {},
    removeEventListener: () => {},
    addListener: () => {},
    removeListener: () => {},
    dispatchEvent: () => false,
  })) as typeof window.matchMedia;
}
class NoopObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}
(globalThis as Record<string, unknown>).ResizeObserver ??= NoopObserver;
(globalThis as Record<string, unknown>).IntersectionObserver ??= NoopObserver;
if (typeof Element !== "undefined" && !Element.prototype.scrollIntoView) {
  Element.prototype.scrollIntoView = () => {};
}
if (
  typeof Element !== "undefined" &&
  !(Element.prototype as { scrollTo?: unknown }).scrollTo
) {
  (Element.prototype as { scrollTo: () => void }).scrollTo = () => {};
}

function jsonResponse(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

function stubFetch() {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: unknown) => {
      const url = String(input);
      if (url.includes("/locales/")) return jsonResponse(200, en);
      if (url.includes("/api/health")) {
        return jsonResponse(200, { configured: true, status: "ok" });
      }
      return jsonResponse(404, { error: "not found" });
    }),
  );
}

let host: HTMLDivElement;
let root: Root | null = null;

async function flush(times = 8) {
  for (let i = 0; i < times; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 20));
    });
  }
}

async function mount(bots: Bot[]) {
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  await act(async () => {
    root!.render(
      <LanguageProvider>
        <ChatView sessionId={null} onTogglePanel={() => {}} bots={bots} />
      </LanguageProvider>,
    );
  });
  await flush();
}

async function typeAndSend(text: string) {
  const ta = host.querySelector<HTMLTextAreaElement>("textarea.gc-input");
  expect(ta, "composer textarea mounted").not.toBeNull();
  expect(ta!.disabled, "composer must stay enabled while turns fly").toBe(false);
  const setter = Object.getOwnPropertyDescriptor(
    window.HTMLTextAreaElement.prototype,
    "value",
  )!.set!;
  await act(async () => {
    setter.call(ta, text);
    ta!.dispatchEvent(new Event("input", { bubbles: true }));
  });
  const form = host.querySelector<HTMLFormElement>("form.gc-composer");
  expect(form, "composer form mounted").not.toBeNull();
  await act(async () => {
    form!.dispatchEvent(
      new Event("submit", { bubbles: true, cancelable: true }),
    );
  });
  await flush();
}

/** Visible message texts in transcript (DOM) order. */
function transcriptTexts(): string[] {
  return [...host.querySelectorAll(".gc-row .gc-bubble")]
    .map((b) => b.textContent?.trim() ?? "")
    .filter((s) => s.length > 0);
}

function reply(turnId: string, text: string): ChatReply {
  return {
    reply: text,
    session_id: "",
    strategy: "auto",
    errors: {},
    turn_id: turnId,
    seq: 0,
    reply_to: turnId,
  };
}

beforeEach(() => {
  localStorage.clear();
  localStorage.setItem("dias.locale", "en");
  localStorage.setItem("dias.activeBotId", DIASI.id);
  stubFetch();
  mocks.postChat.mockReset();
  mocks.cancelTurn.mockClear();
});

afterEach(async () => {
  if (root) {
    await act(async () => {
      root!.unmount();
    });
    root = null;
  }
  host?.remove();
  vi.unstubAllGlobals();
});

describe("parallel turns (TurnPool client)", () => {
  it("sends a second message while the first turn is still in flight, pairs replies by turn, and stops one turn by turn_id", async () => {
    const d1 = deferred<ChatReply>();
    const d2 = deferred<ChatReply>();
    mocks.postChat
      .mockImplementationOnce(
        (_req: unknown, onStatus?: (s: { phase: string; turn_id?: string }) => void) => {
          onStatus?.({ phase: "thinking", turn_id: "turn-1" });
          return d1.promise;
        },
      )
      .mockImplementationOnce(
        (_req: unknown, onStatus?: (s: { phase: string; turn_id?: string }) => void) => {
          onStatus?.({ phase: "thinking", turn_id: "turn-2" });
          return d2.promise;
        },
      );

    await mount([DIASI]);
    await typeAndSend("question one");
    expect(mocks.postChat).toHaveBeenCalledTimes(1);

    // One live turn → one per-turn Stop, already armed with turn-1.
    const stops1 = host.querySelectorAll<HTMLButtonElement>(".gc-turn-stop");
    expect(stops1.length).toBe(1);
    expect(stops1[0].disabled).toBe(false);

    // The composer is NOT locked: the second message opens turn 2.
    await typeAndSend("question two");
    expect(mocks.postChat).toHaveBeenCalledTimes(2);
    expect(host.querySelectorAll(".gc-turn-stop").length).toBe(2);

    // Per-turn Stop cancels exactly turn 1, by turn_id.
    await act(async () => {
      host.querySelector<HTMLButtonElement>(".gc-turn-stop")!.click();
    });
    expect(mocks.cancelTurn).toHaveBeenCalledTimes(1);
    expect(mocks.cancelTurn).toHaveBeenCalledWith({ turn_id: "turn-1" });

    // Turn 2 settles FIRST: its reply lands under question two while
    // turn 1 is still flying (its live bubble + Stop remain).
    await act(async () => {
      d2.resolve(reply("turn-2", "answer two"));
    });
    await flush();
    expect(transcriptTexts()).toEqual(["question one", "question two", "answer two"]);
    expect(host.querySelectorAll(".gc-turn-stop").length).toBe(1);

    // Turn 1 settles late: its reply pairs back under question one,
    // NOT at the transcript tail.
    await act(async () => {
      d1.resolve(reply("turn-1", "answer one"));
    });
    await flush();
    expect(transcriptTexts()).toEqual([
      "question one",
      "answer one",
      "question two",
      "answer two",
    ]);
    expect(host.querySelectorAll(".gc-turn-stop").length).toBe(0);
  });
});
