/**
 * Contract tests for lib/loginFlows.ts (BBP P6): the API functions are
 * exercised against a mocked global fetch and pinned to the fixed P6
 * contract (URLs, exact request bodies, response parsing, server error
 * surfacing), and the §6.3 polling engine is driven with fake timers
 * and an injected status fetcher.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { API_BASE, BackendUnreachableError } from "./api";
import {
  getLoginFlows,
  getLoginStatus,
  importFacebookCookies,
  pollLoginStatus,
  setupFacebookPersonal,
  submitLoginStep,
  LOGIN_POLL_TIMEOUT_MS,
  type LoginStatus,
} from "./loginFlows";

const fetchMock = vi.fn();

function jsonResponse(body: unknown, ok = true, status = 200, statusText = "OK"): Response {
  return {
    ok,
    status,
    statusText,
    json: async () => body,
  } as Response;
}

beforeEach(() => {
  fetchMock.mockReset();
  vi.stubGlobal("fetch", fetchMock);
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

const FLOWS_BODY = {
  channels: [
    {
      id: "slack",
      display_name: "Slack",
      unofficial: false,
      flows: [
        {
          id: "token",
          label_i18n: "loginFlow.tokenTitle",
          steps: [
            {
              kind: "external_instructions",
              topic: "create-app",
              steps_i18n: ["loginFlow.instructions.slack.createApp.s1"],
              links: [{ label_i18n: "loginFlow.instructions.slack.link1", url: "https://api.slack.com/apps" }],
            },
            { kind: "user_input", field: "bot_token", input: "secret", label_i18n: "loginFlow.field.botTokenLabel", help_i18n: "loginFlow.field.botTokenHelp", required: true },
            { kind: "display_and_wait", display: "socket_status", poll_interval_ms: 2000 },
          ],
        },
      ],
    },
    {
      id: "whatsapp-personal",
      display_name: "WhatsApp Personal",
      unofficial: true,
      flows: [
        {
          id: "qr",
          label_i18n: "loginFlow.qrTitle",
          steps: [
            { kind: "risk_ack", label_i18n: "whatsappPersonal.riskTitle", help_i18n: "whatsappPersonal.riskWarning", checkbox_i18n: "whatsappPersonal.riskCheckbox" },
            { kind: "display_and_wait", display: "qr_png" },
          ],
        },
        {
          id: "pairing",
          label_i18n: "loginFlow.pairingTitle",
          steps: [
            { kind: "user_input", field: "phone", input: "text", label_i18n: "loginFlow.field.phoneLabel", required: true },
            { kind: "display_and_wait", display: "code" },
          ],
        },
      ],
    },
    {
      id: "facebook-personal",
      display_name: "Facebook Personal",
      unofficial: true,
      flows: [
        {
          id: "cookies",
          label_i18n: "loginFlow.cookiesTitle",
          steps: [
            { kind: "cookies_import", hint_i18n: "loginFlow.cookiesHint", required_cookies: ["c_user", "xs"], server_action: "bridge_import" },
            { kind: "verify" },
          ],
        },
      ],
    },
  ],
};

describe("getLoginFlows", () => {
  it("GETs the contract URL and parses every step kind", async () => {
    fetchMock.mockResolvedValue(jsonResponse(FLOWS_BODY));
    const channels = await getLoginFlows();
    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [url] = fetchMock.mock.calls[0] as [string];
    expect(url).toBe(`${API_BASE}/api/channels/login-flows`);
    expect(channels.map((c) => c.id)).toEqual(["slack", "whatsapp-personal", "facebook-personal"]);
    const slackSteps = channels[0].flows[0].steps;
    expect(slackSteps.map((s) => s.kind)).toEqual([
      "external_instructions",
      "user_input",
      "display_and_wait",
    ]);
    expect(slackSteps[1]).toMatchObject({ field: "bot_token", input: "secret", required: true });
    expect(channels[1].flows[0].steps[0]).toMatchObject({ kind: "risk_ack" });
    expect(channels[2].flows[0].steps[0]).toMatchObject({
      kind: "cookies_import",
      required_cookies: ["c_user", "xs"],
      server_action: "bridge_import",
    });
    expect(channels[2].flows[0].steps[1]).toEqual({ kind: "verify" });
  });

  it("skips unknown future step kinds and degrades unknown display kinds", async () => {
    // Forward-compat (reviewer note): the server passes future step
    // kinds through ({kind:"unknown"} / new kinds) — parsing must
    // skip them, not fail every channel's flows.
    const body = {
      channels: [
        {
          id: "zalo-personal",
          display_name: "Zalo Personal",
          unofficial: true,
          flows: [
            {
              id: "qr",
              label_i18n: "loginFlow.qrTitle",
              steps: [
                { kind: "progress", phase: "start" },
                { kind: "unknown" },
                { kind: "display_and_wait", display: "hologram" },
              ],
            },
          ],
        },
      ],
    };
    fetchMock.mockResolvedValue(jsonResponse(body));
    const channels = await getLoginFlows();
    expect(channels).toHaveLength(1);
    expect(channels[0].flows[0].steps).toEqual([
      { kind: "display_and_wait", display: "socket_status" },
    ]);
  });

  it("surfaces the server's error message on a non-2xx response", async () => {
    fetchMock.mockResolvedValue(jsonResponse({ error: "login flows not wired" }, false, 501, "Not Implemented"));
    await expect(getLoginFlows()).rejects.toBeInstanceOf(BackendUnreachableError);
    await expect(getLoginFlows()).rejects.toThrow(/login flows not wired/);
  });
});

describe("submitLoginStep", () => {
  it("POSTs the exact contract body to the channel URL", async () => {
    fetchMock.mockResolvedValue(jsonResponse({ ok: true, state: "waiting", detail: null }));
    const res = await submitLoginStep("slack", {
      flow_id: "token",
      step_kind: "user_input",
      field: "bot_token",
      values: { bot_token: "xoxb-secret" },
    });
    expect(res).toEqual({ ok: true, state: "waiting", detail: null });
    const [url, init] = fetchMock.mock.calls[0] as [string, RequestInit];
    expect(url).toBe(`${API_BASE}/api/channels/slack/login/submit`);
    expect(init.method).toBe("POST");
    expect(JSON.parse(init.body as string)).toEqual({
      flow_id: "token",
      step_kind: "user_input",
      field: "bot_token",
      values: { bot_token: "xoxb-secret" },
    });
  });
});

describe("getLoginStatus", () => {
  it("parses state, risk flag and each display payload", async () => {
    fetchMock.mockResolvedValue(jsonResponse({
      state: "waiting", risk_acknowledged: true,
      display: { kind: "qr_text", value: "qr-payload" }, detail: null,
    }));
    await expect(getLoginStatus("zalo-personal")).resolves.toEqual({
      state: "waiting", risk_acknowledged: true,
      display: { kind: "qr_text", value: "qr-payload" }, detail: null,
    });
    const [url] = fetchMock.mock.calls[0] as [string];
    expect(url).toBe(`${API_BASE}/api/channels/zalo-personal/login/status`);
  });
});

describe("importFacebookCookies / setupFacebookPersonal", () => {
  it("POSTs { cookies_json } to the fixed facebook-personal cookies URL", async () => {
    fetchMock.mockResolvedValue(jsonResponse({ ok: true, state: "imported", detail: null }));
    const res = await importFacebookCookies('[{"key":"c_user","value":"1"}]');
    expect(res.state).toBe("imported");
    const [url, init] = fetchMock.mock.calls[0] as [string, RequestInit];
    expect(url).toBe(`${API_BASE}/api/channels/facebook-personal/login/cookies`);
    expect(JSON.parse(init.body as string)).toEqual({
      cookies_json: '[{"key":"c_user","value":"1"}]',
    });
  });

  it("POSTs { bot_id, auto_reply } to the setup URL", async () => {
    fetchMock.mockResolvedValue(jsonResponse({ ok: true, bot_id: null, auto_reply: false }));
    await setupFacebookPersonal(null, false);
    const [url, init] = fetchMock.mock.calls[0] as [string, RequestInit];
    expect(url).toBe(`${API_BASE}/api/channels/facebook-personal/setup`);
    expect(JSON.parse(init.body as string)).toEqual({ bot_id: null, auto_reply: false });
  });
});

const WAITING: LoginStatus = { state: "waiting", risk_acknowledged: false, display: null, detail: null };
const CONNECTED: LoginStatus = { state: "connected", risk_acknowledged: false, display: null, detail: null };

describe("pollLoginStatus (§6.3: poll until connected, 5-minute cap)", () => {
  it("polls immediately, then on the interval, and resolves connected", async () => {
    vi.useFakeTimers();
    const seq = [WAITING, WAITING, CONNECTED];
    let i = 0;
    const seen: LoginStatus[] = [];
    const promise = pollLoginStatus("telegram", {
      intervalMs: 2_000,
      fetchStatus: async () => seq[Math.min(i++, seq.length - 1)],
      onStatus: (s) => seen.push(s),
    });
    await vi.advanceTimersByTimeAsync(0);
    expect(i).toBe(1); // immediate first poll
    await vi.advanceTimersByTimeAsync(2_000);
    expect(i).toBe(2);
    await vi.advanceTimersByTimeAsync(2_000);
    await expect(promise).resolves.toBe("connected");
    expect(seen.map((s) => s.state)).toEqual(["waiting", "waiting", "connected"]);
  });

  it("resolves timeout at the cap and never claims connected", async () => {
    vi.useFakeTimers();
    let calls = 0;
    const promise = pollLoginStatus("telegram", {
      intervalMs: 1_000,
      timeoutMs: 5_000,
      fetchStatus: async () => { calls++; return WAITING; },
    });
    await vi.advanceTimersByTimeAsync(60_000);
    await expect(promise).resolves.toBe("timeout");
    expect(calls).toBeGreaterThan(1);
  });

  it("defaults to the 5-minute cap", () => {
    expect(LOGIN_POLL_TIMEOUT_MS).toBe(300_000);
  });

  it("keeps polling through individual fetch failures until the cap", async () => {
    vi.useFakeTimers();
    const errors: unknown[] = [];
    let i = 0;
    const promise = pollLoginStatus("telegram", {
      intervalMs: 1_000,
      timeoutMs: 3_000,
      fetchStatus: async () => {
        i++;
        if (i < 3) throw new Error("backend down");
        return CONNECTED;
      },
      onError: (e) => errors.push(e),
    });
    await vi.advanceTimersByTimeAsync(10_000);
    await expect(promise).resolves.toBe("connected");
    expect(errors).toHaveLength(2);
  });
});
