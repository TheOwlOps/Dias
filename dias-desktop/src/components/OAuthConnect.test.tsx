/** @vitest-environment jsdom */
/**
 * Interactive tests for OAuthConnect (OAuth sign-in polish), mounted
 * in jsdom with fetch mocked per-route and fake timers driving the
 * 2s status poll. The Tauri opener is mocked (vi.mock) so no real
 * browser opens, and src/lib/notify is mocked so toast calls can be
 * asserted. Rendered without a LanguageProvider: the context default
 * `t` returns the i18n key itself, so visible text is asserted by
 * key — plus the REAL reason detail (HTTP status, server error text,
 * network message), which the component appends outside the key.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const openerMocks = vi.hoisted(() => ({
  openUrl: vi.fn(async (_url: string) => {}),
}));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: openerMocks.openUrl }));
vi.mock("../lib/notify", () => ({
  notify: {
    error: vi.fn(),
    success: vi.fn(),
    info: vi.fn(),
    warning: vi.fn(),
    errorWithAction: vi.fn(),
    promise: vi.fn(),
    dismiss: vi.fn(),
  },
}));

import { notify } from "../lib/notify";
import { OAuthConnect } from "./OAuthConnect";

const mockNotifyError = vi.mocked(notify.error);

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

/* ---------------- fetch mock ---------------------------------------------- */

interface MockRes {
  ok: boolean;
  status: number;
  json: () => Promise<unknown>;
}

function jsonRes(body: unknown, status = 200): MockRes {
  return {
    ok: status >= 200 && status < 300,
    status,
    json: async () => body,
  };
}

type Responder = () => Promise<MockRes>;

let statusResponder: Responder;
let authUrlResponder: Responder;
let disconnectResponder: Responder;

const fetchMock = vi.fn(async (input: unknown) => {
  const url = String(input);
  if (url.endsWith("/auth-url")) return authUrlResponder();
  if (url.endsWith("/status")) return statusResponder();
  if (url.endsWith("/disconnect")) return disconnectResponder();
  throw new Error(`unexpected fetch: ${url}`);
});

const DISCONNECTED = { connected: false };
const CONNECTED = { connected: true, email: "user@example.com" };

/* ---------------- mount helpers -------------------------------------------- */

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.useFakeTimers();
  fetchMock.mockClear();
  openerMocks.openUrl.mockClear();
  mockNotifyError.mockClear();
  statusResponder = async () => jsonRes(DISCONNECTED);
  authUrlResponder = async () => jsonRes({ url: "https://auth.example/login" });
  disconnectResponder = async () => jsonRes({ ok: true });
  vi.stubGlobal("fetch", fetchMock);
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => { root.unmount(); });
  container.remove();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

async function mount(providerId = "codex-oauth", providerName = "Codex (OAuth)") {
  await act(async () => {
    root.render(
      <OAuthConnect
        providerId={providerId}
        providerName={providerName}
        labelCls="lbl"
        inputCls="inp"
      />,
    );
  });
  // Await the initial status probe settling (the `loading` phase
  // ending) before any assertion. The probe is async, and the FIRST
  // mount in this file also pays the one-time dynamic
  // import("@tauri-apps/api/core") inside lib/api's getApiToken()
  // (its promise is module-level cached, so later mounts settle
  // fast). That import is real wall-clock async work through the
  // module loader: a bounded loop of microtask flushes races it and
  // loses ~50% of the time under load (the first polling test then
  // asserted against a still-`loading` component, and a test whose
  // mount gave up early left the token promise pending for the
  // NEXT test's mount to pay). Wait on the real settle condition
  // instead — vi.waitFor polls on real time (and nudges fake time,
  // harmless here: the probe runs no timers). If a probe never
  // settled, waitFor times out and the test fails as before.
  await vi.waitFor(
    () => {
      expect(text()).not.toContain("common.loading");
    },
    { timeout: 5_000, interval: 20 },
  );
}

/** Flush pending microtasks (fetch resolutions) without moving time. */
async function flush() {
  await act(async () => {});
}

async function advance(ms: number) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms); });
}

function text(): string {
  return container.textContent ?? "";
}

function buttonByText(label: string): HTMLButtonElement {
  const btn = [...container.querySelectorAll("button")].find(
    (b) => (b.textContent ?? "").trim() === label,
  );
  if (!btn) throw new Error(`button not found: ${label} (page: ${text()})`);
  return btn as HTMLButtonElement;
}

async function click(el: HTMLElement) {
  await act(async () => { el.click(); });
}

/* ---------------- (a) waiting -> connected --------------------------------- */

describe("OAuthConnect — polling", () => {
  it("(a) waiting -> connected: status flipping on a later poll renders the email", async () => {
    let statusCalls = 0;
    statusResponder = async () => {
      statusCalls++;
      // Call 1 is the initial probe, call 2 the first poll (still
      // disconnected), call 3 the second poll (connected).
      return jsonRes(statusCalls >= 3 ? CONNECTED : DISCONNECTED);
    };
    await mount("codex-oauth");
    expect(text()).toContain("oauth.signInWithChatGPT");

    await click(buttonByText("oauth.signInWithChatGPT"));
    await flush();
    expect(openerMocks.openUrl).toHaveBeenCalledWith("https://auth.example/login");
    expect(text()).toContain("oauth.waitingTitle");
    expect(text()).toContain("oauth.waitingHint");

    await advance(2000);
    expect(text()).toContain("oauth.waitingTitle");
    expect(text()).not.toContain("user@example.com");

    await advance(2000);
    expect(text()).toContain("user@example.com");
    expect(text()).toContain("providers.disconnect");
    expect(text()).not.toContain("oauth.waitingTitle");
    expect(mockNotifyError).not.toHaveBeenCalled();
  });

  it("(b) waiting -> timeout: exhausting the 90-poll budget shows the timeout reason + Retry", async () => {
    let statusCalls = 0;
    statusResponder = async () => {
      statusCalls++;
      return jsonRes(DISCONNECTED);
    };
    await mount("claude-oauth");
    await click(buttonByText("oauth.signInWithClaude"));
    await flush();
    expect(text()).toContain("oauth.waitingTitle");

    await advance(90 * 2000);
    await flush();
    // 1 initial probe + exactly the 90-iteration poll budget.
    expect(statusCalls).toBe(91);
    expect(text()).toContain("oauth.timedOut");
    expect(text()).not.toContain("oauth.waitingTitle");
    expect(buttonByText("common.retry")).toBeTruthy();
  });

  it("(f) 3 consecutive poll failures -> error with the real reason; single failures keep waiting", async () => {
    let statusCalls = 0;
    statusResponder = async () => {
      statusCalls++;
      if (statusCalls === 1) return jsonRes(DISCONNECTED); // initial probe
      throw new Error("net down");
    };
    await mount("codex-oauth");
    await click(buttonByText("oauth.signInWithChatGPT"));
    await flush();

    await advance(2000); // failure 1
    expect(text()).toContain("oauth.waitingTitle");
    await advance(2000); // failure 2
    expect(text()).toContain("oauth.waitingTitle");
    await advance(2000); // failure 3 -> error
    expect(text()).toContain("oauth.errorStatusCheck");
    expect(text()).toContain("net down");
    expect(buttonByText("common.retry")).toBeTruthy();
    expect(mockNotifyError).toHaveBeenCalledTimes(1);
    expect(String(mockNotifyError.mock.calls[0][0])).toContain("net down");
  });

  it("(g) Cancel during waiting returns to disconnected silently (no error, no toast)", async () => {
    await mount("codex-oauth");
    await click(buttonByText("oauth.signInWithChatGPT"));
    await flush();
    expect(text()).toContain("oauth.waitingTitle");

    await click(buttonByText("providers.cancel"));
    expect(text()).toContain("oauth.signInWithChatGPT");
    expect(text()).not.toContain("oauth.waitingTitle");
    expect(mockNotifyError).not.toHaveBeenCalled();

    // The stale poll loop wakes up later and must not resurrect waiting.
    await advance(6000);
    expect(text()).toContain("oauth.signInWithChatGPT");
    expect(mockNotifyError).not.toHaveBeenCalled();
  });
});

/* ---------------- (c) auth-url failure -------------------------------------- */

describe("OAuthConnect — auth-url failure", () => {
  it("(c) HTTP 500 from auth-url renders the reason in the DOM and fires notify.error", async () => {
    authUrlResponder = async () => jsonRes({ error: "provider exploded" }, 500);
    await mount("codex-oauth");
    await click(buttonByText("oauth.signInWithChatGPT"));
    await flush();

    expect(text()).toContain("oauth.errorHttp");
    expect(text()).toContain("HTTP 500");
    expect(text()).toContain("provider exploded");
    expect(buttonByText("common.retry")).toBeTruthy();
    expect(mockNotifyError).toHaveBeenCalledTimes(1);
    const reason = String(mockNotifyError.mock.calls[0][0]);
    expect(reason).toContain("HTTP 500");
    expect(reason).toContain("provider exploded");
    // The browser was never opened for a failed auth-url fetch.
    expect(openerMocks.openUrl).not.toHaveBeenCalled();
  });

  it("(c2) a network throw from auth-url renders its message and fires notify.error", async () => {
    authUrlResponder = async () => {
      throw new Error("socket refused");
    };
    await mount("gemini-oauth");
    await click(buttonByText("providers.connectWithGoogle"));
    await flush();

    expect(text()).toContain("oauth.errorNetwork");
    expect(text()).toContain("socket refused");
    expect(mockNotifyError).toHaveBeenCalledTimes(1);
  });
});

/* ---------------- (d) disconnect -------------------------------------------- */

describe("OAuthConnect — disconnect", () => {
  it("(d) connected -> Disconnect -> sign-in button is back", async () => {
    statusResponder = async () => jsonRes(CONNECTED);
    await mount("codex-oauth");
    expect(text()).toContain("user@example.com");

    await click(buttonByText("providers.disconnect"));
    await flush();
    expect(text()).toContain("oauth.signInWithChatGPT");
    expect(text()).not.toContain("user@example.com");
    expect(mockNotifyError).not.toHaveBeenCalled();
  });

  it("(d2) disconnect failure renders the error and STAYS connected", async () => {
    statusResponder = async () => jsonRes(CONNECTED);
    disconnectResponder = async () => jsonRes({ error: "session locked" }, 500);
    await mount("codex-oauth");
    expect(text()).toContain("user@example.com");

    await click(buttonByText("providers.disconnect"));
    await flush();
    expect(text()).toContain("oauth.errorDisconnect");
    expect(text()).toContain("HTTP 500");
    expect(text()).toContain("session locked");
    // Still connected: email + Disconnect remain.
    expect(text()).toContain("user@example.com");
    expect(buttonByText("providers.disconnect")).toBeTruthy();
    expect(mockNotifyError).toHaveBeenCalledTimes(1);
  });
});

/* ---------------- (e) vendor sign-in labels ---------------------------------- */

describe("OAuthConnect — vendor sign-in buttons", () => {
  it("(e) antigravity gets the Google button", async () => {
    await mount("antigravity", "Antigravity");
    expect(buttonByText("providers.connectWithGoogle")).toBeTruthy();
  });

  it("(e) gemini-oauth gets the Google button", async () => {
    await mount("gemini-oauth", "Gemini (OAuth)");
    expect(buttonByText("providers.connectWithGoogle")).toBeTruthy();
  });

  it("(e) codex-oauth gets the ChatGPT label + provider logo", async () => {
    await mount("codex-oauth");
    const btn = buttonByText("oauth.signInWithChatGPT");
    expect(btn.querySelector("svg")).not.toBeNull();
  });

  it("(e) claude-oauth gets the Claude label + provider logo", async () => {
    await mount("claude-oauth", "Claude (OAuth)");
    const btn = buttonByText("oauth.signInWithClaude");
    expect(btn.querySelector("svg")).not.toBeNull();
  });
});
