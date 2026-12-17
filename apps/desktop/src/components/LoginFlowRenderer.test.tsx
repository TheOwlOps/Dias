/** @vitest-environment jsdom */
/**
 * Interactive tests for LoginFlowRenderer (BBP P6), mounted in jsdom
 * with the loginFlows API module mocked. The real pollLoginStatus
 * engine is reused (only its transport functions are mocked, and the
 * renderer passes the mocked getLoginStatus into it explicitly), and
 * `qrcode` is stubbed to a deterministic SVG.
 *
 * Rendered without a LanguageProvider: the context default `t` returns
 * the i18n key itself, so visible text is asserted by key.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../lib/loginFlows", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../lib/loginFlows")>();
  return {
    ...actual,
    getLoginStatus: vi.fn(),
    submitLoginStep: vi.fn(),
    importFacebookCookies: vi.fn(),
    setupFacebookPersonal: vi.fn(),
  };
});
vi.mock("qrcode", () => ({
  toString: vi.fn(async () => '<svg data-qr="stub"></svg>'),
}));

import {
  getLoginStatus,
  importFacebookCookies,
  setupFacebookPersonal,
  submitLoginStep,
  type LoginFlow,
  type LoginStatus,
} from "../lib/loginFlows";
import { LoginFlowRenderer } from "./LoginFlowRenderer";

const mockStatus = vi.mocked(getLoginStatus);
const mockSubmit = vi.mocked(submitLoginStep);
const mockImport = vi.mocked(importFacebookCookies);
const mockSetup = vi.mocked(setupFacebookPersonal);

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const WAITING: LoginStatus = { state: "waiting", risk_acknowledged: false, display: null, detail: null };
const CONNECTED: LoginStatus = { state: "connected", risk_acknowledged: false, display: null, detail: null };

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.useRealTimers();
  mockStatus.mockReset();
  mockSubmit.mockReset();
  mockImport.mockReset();
  mockSetup.mockReset();
  mockStatus.mockResolvedValue(WAITING);
  mockSubmit.mockResolvedValue({ ok: true, state: "waiting", detail: null });
  mockImport.mockResolvedValue({ ok: true, state: "imported", detail: null });
  mockSetup.mockResolvedValue({ ok: true });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => { root.unmount(); });
  container.remove();
  vi.useRealTimers();
});

async function mount(ui: React.ReactNode) {
  await act(async () => { root.render(ui); });
}

function renderRenderer(props: Partial<Parameters<typeof LoginFlowRenderer>[0]> = {}) {
  return mount(
    <LoginFlowRenderer
      channelId="telegram"
      displayName="Telegram"
      flows={[TOKEN_FLOW]}
      onClose={() => {}}
      onChanged={() => {}}
      {...props}
    />,
  );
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

async function setValue(el: HTMLInputElement | HTMLTextAreaElement, value: string) {
  const proto = el instanceof HTMLTextAreaElement
    ? window.HTMLTextAreaElement.prototype
    : window.HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, "value")!.set!;
  await act(async () => {
    setter.call(el, value);
    el.dispatchEvent(new window.Event("input", { bubbles: true }));
  });
}

/* ---------------- Fixtures ------------------------------------------------ */

const TOKEN_FLOW: LoginFlow = {
  id: "token",
  label_i18n: "loginFlow.tokenTitle",
  steps: [
    { kind: "user_input", field: "token", input: "secret", label_i18n: "loginFlow.field.tokenLabel", help_i18n: "loginFlow.field.tokenHelp", required: true },
    { kind: "verify" },
  ],
};

const SLACK_FLOW: LoginFlow = {
  id: "token",
  label_i18n: "loginFlow.tokenTitle",
  steps: [
    {
      kind: "external_instructions", topic: "create-app",
      steps_i18n: [
        "loginFlow.instructions.slack.createApp.s1",
        "loginFlow.instructions.slack.createApp.s2",
      ],
      links: [{ label_i18n: "loginFlow.instructions.slack.link1", url: "https://api.slack.com/apps" }],
    },
    { kind: "user_input", field: "bot_token", input: "secret", label_i18n: "loginFlow.field.botTokenLabel", required: true },
  ],
};

const WA_QR_FLOW: LoginFlow = {
  id: "qr",
  label_i18n: "loginFlow.qrTitle",
  steps: [
    { kind: "risk_ack", label_i18n: "whatsappPersonal.riskTitle", help_i18n: "whatsappPersonal.riskWarning", checkbox_i18n: "whatsappPersonal.riskCheckbox" },
    { kind: "display_and_wait", display: "qr_png", poll_interval_ms: 2_000 },
  ],
};

const FB_COOKIES_FLOW: LoginFlow = {
  id: "cookies",
  label_i18n: "loginFlow.cookiesTitle",
  steps: [
    { kind: "cookies_import", hint_i18n: "loginFlow.cookiesHint", required_cookies: ["c_user", "xs"], server_action: "bridge_import" },
    { kind: "verify" },
  ],
};

/* ---------------- Flow chooser + step rendering ---------------------------- */

describe("LoginFlowRenderer — flow selection and step kinds", () => {
  it("shows a chooser with both flow labels when a channel has >1 flow", async () => {
    await renderRenderer({ flows: [TOKEN_FLOW, WA_QR_FLOW] });
    expect(text()).toContain("loginFlow.ui.chooseFlow");
    expect(text()).toContain("loginFlow.tokenTitle");
    expect(text()).toContain("loginFlow.qrTitle");
    // Choosing the token flow goes straight into its first step.
    await click(buttonByText("loginFlow.tokenTitle"));
    expect(container.querySelector('input[type="password"]')).not.toBeNull();
  });

  it("goes straight into the single flow when there is exactly one", async () => {
    await renderRenderer();
    expect(text()).not.toContain("loginFlow.ui.chooseFlow");
    const input = container.querySelector("input")!;
    expect(input.getAttribute("type")).toBe("password"); // secret -> password
    expect(text()).toContain("loginFlow.field.tokenLabel");
    expect(text()).toContain("loginFlow.field.tokenHelp");
  });

  it("renders external_instructions as an ordered list with external links, Done advances", async () => {
    await renderRenderer({ channelId: "slack", displayName: "Slack", flows: [SLACK_FLOW] });
    const items = container.querySelectorAll("ol li");
    expect(items).toHaveLength(2);
    expect(items[0].textContent).toBe("loginFlow.instructions.slack.createApp.s1");
    const link = container.querySelector("a")!;
    expect(link.getAttribute("href")).toBe("https://api.slack.com/apps");
    expect(link.getAttribute("target")).toBe("_blank");
    expect(link.textContent).toContain("loginFlow.instructions.slack.link1");
    await click(buttonByText("loginFlow.ui.doneThis"));
    expect(text()).toContain("loginFlow.field.botTokenLabel");
  });

  it("renders a text input for input:'text' steps", async () => {
    const phoneFlow: LoginFlow = {
      id: "pairing", label_i18n: "loginFlow.pairingTitle",
      steps: [{ kind: "user_input", field: "phone", input: "text", label_i18n: "loginFlow.field.phoneLabel", required: true }],
    };
    await renderRenderer({ flows: [phoneFlow] });
    expect(container.querySelector("input")!.getAttribute("type")).toBe("text");
  });
});

/* ---------------- user_input submit ---------------------------------------- */

describe("LoginFlowRenderer — user_input submit", () => {
  it("posts the contract body and advances on ok", async () => {
    await renderRenderer();
    await setValue(container.querySelector("input")!, "secret-123");
    await click(buttonByText("loginFlow.ui.submit"));
    expect(mockSubmit).toHaveBeenCalledTimes(1);
    expect(mockSubmit).toHaveBeenCalledWith("telegram", {
      flow_id: "token",
      step_kind: "user_input",
      field: "token",
      values: { token: "secret-123" },
    });
    // Advanced to the verify step.
    expect(text()).toContain("loginFlow.ui.checkNow");
  });

  it("blocks an empty required field without calling the API", async () => {
    await renderRenderer();
    await click(buttonByText("loginFlow.ui.submit"));
    expect(mockSubmit).not.toHaveBeenCalled();
    expect(text()).toContain("loginFlow.ui.required");
  });

  it("shows the server detail inline on !ok and stays on the step", async () => {
    mockSubmit.mockResolvedValue({ ok: false, state: "error", detail: "bad token, try again" });
    await renderRenderer();
    await setValue(container.querySelector("input")!, "nope");
    await click(buttonByText("loginFlow.ui.submit"));
    expect(text()).toContain("bad token, try again");
    expect(container.querySelector("input")).not.toBeNull();
    expect(text()).not.toContain("loginFlow.ui.checkNow");
  });
});

/* ---------------- risk_ack --------------------------------------------------- */

describe("LoginFlowRenderer — risk_ack", () => {
  it("is pre-completed when the status says acknowledged; Continue submits nothing", async () => {
    mockStatus.mockResolvedValue({ ...WAITING, risk_acknowledged: true });
    await renderRenderer({ channelId: "whatsapp-personal", displayName: "WhatsApp Personal", flows: [WA_QR_FLOW] });
    expect(text()).toContain("loginFlow.ui.ackRecorded");
    await click(buttonByText("loginFlow.ui.ackContinue"));
    expect(mockSubmit).not.toHaveBeenCalled();
    // Advanced to the display_and_wait step (honest waiting text, no QR yet).
    expect(text()).toContain("loginFlow.ui.waitingQr");
  });

  it("keeps Continue disabled until checked, then submits acknowledged:true", async () => {
    mockStatus.mockResolvedValue({ ...WAITING, risk_acknowledged: false });
    await renderRenderer({ channelId: "whatsapp-personal", displayName: "WhatsApp Personal", flows: [WA_QR_FLOW] });
    const cont = buttonByText("loginFlow.ui.ackContinue");
    expect(cont.disabled).toBe(true);
    const checkbox = container.querySelector<HTMLElement>('input[type="checkbox"]')!;
    await click(checkbox);
    expect(buttonByText("loginFlow.ui.ackContinue").disabled).toBe(false);
    await click(buttonByText("loginFlow.ui.ackContinue"));
    expect(mockSubmit).toHaveBeenCalledWith("whatsapp-personal", {
      flow_id: "qr",
      step_kind: "risk_ack",
      values: { acknowledged: true },
    });
    expect(text()).toContain("loginFlow.ui.waitingQr");
  });
});

/* ---------------- display_and_wait ------------------------------------------- */

describe("LoginFlowRenderer — display_and_wait polling", () => {
  it("polls until connected and completes (onChanged fired)", async () => {
    vi.useFakeTimers();
    const seq: LoginStatus[] = [WAITING, WAITING, CONNECTED];
    let i = 0;
    mockStatus.mockImplementation(async () => seq[Math.min(i++, seq.length - 1)]);
    const onChanged = vi.fn();
    const flow: LoginFlow = {
      id: "qr", label_i18n: "loginFlow.qrTitle",
      steps: [{ kind: "display_and_wait", display: "qr_png", poll_interval_ms: 2_000 }],
    };
    await renderRenderer({ flows: [flow], onChanged });
    // No display payload yet -> honest waiting text, never a fake QR.
    expect(text()).toContain("loginFlow.ui.waitingQr");
    expect(container.querySelector("img")).toBeNull();
    await act(async () => { await vi.advanceTimersByTimeAsync(2_000); });
    expect(text()).not.toContain("loginFlow.ui.connected");
    await act(async () => { await vi.advanceTimersByTimeAsync(2_000); });
    expect(text()).toContain("loginFlow.ui.connected");
    expect(onChanged).toHaveBeenCalledTimes(1);
  });

  it("renders the qr_png asset from the status display payload", async () => {
    mockStatus.mockResolvedValue({
      ...WAITING,
      display: { kind: "qr_png", asset_url: "http://localhost:18080/assets/qr.png" },
    });
    const flow: LoginFlow = {
      id: "qr", label_i18n: "loginFlow.qrTitle",
      steps: [{ kind: "display_and_wait", display: "qr_png", poll_interval_ms: 60_000 }],
    };
    await renderRenderer({ flows: [flow] });
    expect(container.querySelector("img")!.getAttribute("src")).toBe("http://localhost:18080/assets/qr.png");
  });

  it("renders qr_text as a real QR SVG via the qrcode package", async () => {
    mockStatus.mockResolvedValue({ ...WAITING, display: { kind: "qr_text", value: "hello-qr" } });
    const flow: LoginFlow = {
      id: "qr", label_i18n: "loginFlow.qrTitle",
      steps: [{ kind: "display_and_wait", display: "qr_text", poll_interval_ms: 60_000 }],
    };
    await renderRenderer({ channelId: "zalo-personal", displayName: "Zalo Personal", flows: [flow] });
    expect(container.querySelector('[data-testid="qr-text-svg"]')!.innerHTML).toContain('data-qr="stub"');
  });

  it("renders invite_url as a read-only input plus an open link", async () => {
    mockStatus.mockResolvedValue({
      ...WAITING,
      display: { kind: "invite_url", value: "https://discord.com/oauth2/authorize?client_id=1" },
    });
    const flow: LoginFlow = {
      id: "token", label_i18n: "loginFlow.tokenTitle",
      steps: [{ kind: "display_and_wait", display: "invite_url", poll_interval_ms: 60_000 }],
    };
    await renderRenderer({ channelId: "discord", displayName: "Discord", flows: [flow] });
    const input = container.querySelector("input")!;
    expect((input as HTMLInputElement).value).toBe("https://discord.com/oauth2/authorize?client_id=1");
    expect(input.hasAttribute("readonly")).toBe(true);
    const anchor = [...container.querySelectorAll("a")].find((a) => a.textContent?.includes("loginFlow.ui.openLink"));
    expect(anchor!.getAttribute("href")).toBe("https://discord.com/oauth2/authorize?client_id=1");
  });

  it("times out at 5 minutes with a Retry button that restarts polling", async () => {
    vi.useFakeTimers();
    mockStatus.mockResolvedValue(WAITING);
    const flow: LoginFlow = {
      id: "qr", label_i18n: "loginFlow.qrTitle",
      steps: [{ kind: "display_and_wait", display: "qr_png", poll_interval_ms: 2_000 }],
    };
    await renderRenderer({ flows: [flow] });
    await act(async () => { await vi.advanceTimersByTimeAsync(300_000); });
    expect(text()).toContain("loginFlow.ui.timeout");
    expect(text()).not.toContain("loginFlow.ui.connected");
    // Retry restarts polling; now the bridge connects.
    mockStatus.mockResolvedValue(CONNECTED);
    await click(buttonByText("loginFlow.ui.retry"));
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    expect(text()).toContain("loginFlow.ui.connected");
  });
});

/* ---------------- cookies_import ---------------------------------------------- */

describe("LoginFlowRenderer — cookies_import", () => {
  it("renders the unavailable reason and NO form when server_action is unavailable", async () => {
    const flow: LoginFlow = {
      id: "cookies", label_i18n: "loginFlow.cookiesTitle",
      steps: [{
        kind: "cookies_import", hint_i18n: "loginFlow.cookiesHint",
        required_cookies: ["c_user", "xs"], server_action: "unavailable",
        unavailable_reason_i18n: "loginFlow.cookiesUnavailable",
      }],
    };
    await renderRenderer({ channelId: "facebook-personal", displayName: "Facebook Personal", flows: [flow] });
    expect(text()).toContain("loginFlow.cookiesUnavailable");
    expect(container.querySelector("textarea")).toBeNull();
    expect([...container.querySelectorAll("button")].some(
      (b) => (b.textContent ?? "").includes("loginFlow.ui.submit"),
    )).toBe(false);
  });

  it("submits pasted cookies via importFacebookCookies and advances on imported", async () => {
    await renderRenderer({ channelId: "facebook-personal", displayName: "Facebook Personal", flows: [FB_COOKIES_FLOW] });
    expect(text()).toContain("loginFlow.cookiesHint");
    expect(text()).toContain("c_user, xs");
    await setValue(container.querySelector("textarea")!, '[{"key":"c_user","value":"42"}]');
    await click(buttonByText("loginFlow.ui.submit"));
    expect(mockImport).toHaveBeenCalledTimes(1);
    expect(mockImport).toHaveBeenCalledWith('[{"key":"c_user","value":"42"}]');
    expect(text()).toContain("loginFlow.ui.checkNow"); // verify step
  });

  it("shows the rejection detail inline on rejected", async () => {
    mockImport.mockResolvedValue({ ok: false, state: "rejected", detail: "missing xs cookie" });
    await renderRenderer({ channelId: "facebook-personal", displayName: "Facebook Personal", flows: [FB_COOKIES_FLOW] });
    await setValue(container.querySelector("textarea")!, "[]");
    await click(buttonByText("loginFlow.ui.submit"));
    expect(text()).toContain("missing xs cookie");
    expect(container.querySelector("textarea")).not.toBeNull();
  });
});

/* ---------------- verify + facebook setup-on-connected ------------------------- */

describe("LoginFlowRenderer — verify and completion", () => {
  it("verify: Check now stays with a note while waiting, completes when connected", async () => {
    mockStatus.mockResolvedValue({ ...WAITING, detail: null });
    const flow: LoginFlow = {
      id: "external", label_i18n: "loginFlow.externalTitle",
      steps: [{ kind: "verify" }],
    };
    const onChanged = vi.fn();
    await renderRenderer({ flows: [flow], onChanged });
    await click(buttonByText("loginFlow.ui.checkNow"));
    expect(text()).toContain("loginFlow.ui.notYet");
    expect(onChanged).not.toHaveBeenCalled();
    mockStatus.mockResolvedValue(CONNECTED);
    await click(buttonByText("loginFlow.ui.checkNow"));
    expect(text()).toContain("loginFlow.ui.connected");
    expect(onChanged).toHaveBeenCalledTimes(1);
    // Not facebook-personal: setup must NOT be called.
    expect(mockSetup).not.toHaveBeenCalled();
  });

  it("facebook-personal: reaching connected calls setupFacebookPersonal(null, false) exactly once", async () => {
    mockStatus.mockResolvedValue(CONNECTED);
    const flow: LoginFlow = {
      id: "cookies", label_i18n: "loginFlow.cookiesTitle",
      steps: [{ kind: "verify" }],
    };
    await renderRenderer({ channelId: "facebook-personal", displayName: "Facebook Personal", flows: [flow] });
    await click(buttonByText("loginFlow.ui.checkNow"));
    expect(text()).toContain("loginFlow.ui.connected");
    expect(mockSetup).toHaveBeenCalledTimes(1);
    expect(mockSetup).toHaveBeenCalledWith(null, false);
  });

  it("facebook-personal: a setup failure is shown inline but the connected state stands", async () => {
    mockStatus.mockResolvedValue(CONNECTED);
    mockSetup.mockRejectedValue(new Error("setup route 500"));
    const flow: LoginFlow = {
      id: "cookies", label_i18n: "loginFlow.cookiesTitle",
      steps: [{ kind: "verify" }],
    };
    await renderRenderer({ channelId: "facebook-personal", displayName: "Facebook Personal", flows: [flow] });
    await click(buttonByText("loginFlow.ui.checkNow"));
    expect(text()).toContain("loginFlow.ui.connected");
    // Bare-context t returns the key un-interpolated (house test pattern);
    // the key's presence proves the setup error is rendered inline, with
    // the real message interpolated by the LanguageProvider in the app.
    expect(text()).toContain("loginFlow.ui.facebookSetupFailed");
    expect(mockSetup).toHaveBeenCalledTimes(1);
  });
});
