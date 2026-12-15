/** @vitest-environment jsdom */
/**
 * Regression tests for the v0.4.0 field incident (DM session guard):
 *
 * The owner's DM was bricked: the view held a `botmsg_<bot>` session
 * for a bot that no longer existed in the roster (deleted bot / empty
 * roster), so `activeBot` was null — the send went out with the
 * session id but NO bot_id, the server's session guard rejected it
 * (400 "session_id must belong to this bot"), and the API layer
 * mislabeled the HTTP 400 as a backend outage ("Dias backend is not
 * running — restart the app") with the server's raw string appended.
 *
 * Pinned here, against the REAL ChatView + the REAL api error
 * classes/guards (only the network functions are stubbed):
 *  (B) a DM send NEVER carries a `botmsg_` session id without its
 *      bot_id — a stale selection degrades to a bot-less turn;
 *  (B) the healthy path is unchanged: session id + bot_id paired;
 *  (A) an HTTP error from the server renders as a human, localized
 *      chat error — never the outage banner, never the raw string;
 *  (A) a genuine transport failure still renders the outage banner;
 *  (A2) a provider/turn failure renders the classified human message
 *      (account-disabled 403 naming the provider), not the raw blob.
 *
 * On the pre-fix tree this suite fails: the stale send carries
 * `session_id: "botmsg_bot-gone"` with no bot_id, and every rejection
 * renders `err.message` (the outage text / the raw blob) verbatim.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import en from "../../public/locales/en.json";
import { LanguageProvider } from "../lib/language";
import { ApiHttpError, BackendUnreachableError } from "../lib/api";
import type { Bot, ChatReply, ChatRequest } from "../lib/types";
import { ChatView } from "./ChatView";

const GONE_ID = "bot-gone";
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

const mocks = vi.hoisted(() => ({
  postChat: vi.fn(),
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
    cancelTurn: vi.fn(async () => ({})),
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

// jsdom gaps the real ChatView tree touches on mount (same stubs as
// App.openBotDm.test.tsx).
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
  // jsdom has no layout scrolling; ChatView's scroll pin calls it on
  // every send (forcePinOnSend) and the async send dies without it.
  (Element.prototype as { scrollTo: () => void }).scrollTo = () => {};
}

function jsonResponse(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

/** Global fetch: the locale dictionary + ChatView's health pre-flight.
 * Everything else 404s (the api-module functions are stubbed above). */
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

function errorCardText(): string | null {
  return (
    host.querySelector(".gc-card-error .gc-card-text")?.textContent ?? null
  );
}

function enText(key: string, params?: Record<string, string>): string {
  let v: unknown = en;
  for (const part of key.split(".")) {
    v =
      v !== null && typeof v === "object"
        ? (v as Record<string, unknown>)[part]
        : undefined;
  }
  let s = typeof v === "string" ? v : key;
  if (params) {
    for (const [k, val] of Object.entries(params)) {
      s = s.split(`{${k}}`).join(val);
    }
  }
  return s;
}

const OK_REPLY: ChatReply = {
  reply: "chào bạn",
  session_id: "",
  strategy: "auto",
  errors: {},
};

beforeEach(() => {
  localStorage.clear();
  localStorage.setItem("dias.locale", "en");
  stubFetch();
  mocks.postChat.mockReset();
  mocks.postChat.mockResolvedValue(OK_REPLY);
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

describe("DM send session/bot pairing (fix B)", () => {
  it("never sends a botmsg_ session without its bot_id when the selected bot is gone", async () => {
    localStorage.setItem("dias.activeBotId", GONE_ID);
    await mount([]);
    await typeAndSend("xin chào");
    expect(mocks.postChat).toHaveBeenCalledTimes(1);
    const req = mocks.postChat.mock.calls[0][0] as ChatRequest;
    expect(req.session_id).toBeUndefined();
    expect(req.bot_id).toBeUndefined();
  });

  it("keeps the healthy pairing: session_id and bot_id from the same bot", async () => {
    localStorage.setItem("dias.activeBotId", DIASI.id);
    await mount([DIASI]);
    await typeAndSend("xin chào");
    expect(mocks.postChat).toHaveBeenCalledTimes(1);
    const req = mocks.postChat.mock.calls[0][0] as ChatRequest;
    expect(req.session_id).toBe(`botmsg_${DIASI.id}`);
    expect(req.bot_id).toBe(DIASI.id);
  });
});

describe("chat error rendering (fixes A + A2)", () => {
  beforeEach(() => {
    localStorage.setItem("dias.activeBotId", DIASI.id);
  });

  it("renders the session-guard 400 as a human localized error — no outage text, no raw string", async () => {
    mocks.postChat.mockRejectedValue(
      new ApiHttpError(
        400,
        "session_id must belong to this bot",
        "session_bot_mismatch",
      ),
    );
    await mount([DIASI]);
    await typeAndSend("xin chào");
    const card = errorCardText();
    expect(card).toBe(enText("chat.errorSessionMismatch"));
    expect(card).not.toContain("backend is not running");
    expect(card).not.toContain("session_id must belong");
  });

  it("renders an unknown HTTP 500 as a generic human error — no raw server string", async () => {
    mocks.postChat.mockRejectedValue(
      new ApiHttpError(500, "raw internal failure at /home/son/secret.db"),
    );
    await mount([DIASI]);
    await typeAndSend("xin chào");
    const card = errorCardText();
    expect(card).toBe(enText("chat.errorRequestFailed"));
    expect(card).not.toContain("/home/son");
    expect(card).not.toContain("backend is not running");
  });

  it("still renders the outage banner for a genuine transport failure", async () => {
    mocks.postChat.mockRejectedValue(
      new BackendUnreachableError("fetch failed"),
    );
    await mount([DIASI]);
    await typeAndSend("xin chào");
    const card = errorCardText();
    expect(card).toContain("Dias backend is not running");
  });

  it("renders the provider account-disabled 403 (incident #2) as a human message naming the provider", async () => {
    mocks.postChat.mockRejectedValue(
      new Error(
        "Chat thất bại. Chi tiết: chitchat turn failed: LLM call failed: " +
          "LLM API error (HTTP 403): LLM request failed: HTTP 403 Forbidden " +
          "from antigravity for model 'gemini-3.8-flash-tiered': " +
          '{ "error": { "code": 403, "message": "This service has been disabled ' +
          "in this account for violation of Terms of Service. Please submi",
      ),
    );
    await mount([DIASI]);
    await typeAndSend("xin chào");
    const card = errorCardText();
    expect(card).toBe(
      enText("chat.providerError.accountDisabled", {
        provider: "antigravity",
      }),
    );
    expect(card).not.toContain("{");
    expect(card).not.toContain("turn failed");
  });
});
