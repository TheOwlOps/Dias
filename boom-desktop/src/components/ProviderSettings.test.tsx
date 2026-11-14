/** @vitest-environment jsdom */
/**
 * Component tests for the rebuilt ProviderSettings console
 * (list–detail, vendor grouping, segmented access methods).
 * Mounted in jsdom with fetch mocked per-route. Rendered without a
 * LanguageProvider: the context default `t` returns the i18n key
 * itself, so visible text is asserted by key — plus real payload
 * text (backend messages, model ids), which is language-independent.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn(async (_url: string) => {}),
}));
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

import { ProviderSettings } from "./ProviderSettings";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

/* ---------------- fixtures ---------------------------------------- */

interface MetaPartial {
  models?: string[];
  needs_key?: boolean;
  has_key?: boolean;
  key_hint?: string | null;
  saved_model?: string | null;
  saved_base_url?: string | null;
  show_base_url?: boolean;
  default_base_url?: string;
}

function meta(id: string, name: string, p: MetaPartial = {}) {
  return {
    id,
    name,
    models: p.models ?? [],
    needs_key: p.needs_key ?? true,
    default_base_url: p.default_base_url ?? "",
    show_base_url: p.show_base_url ?? false,
    allow_custom_model: true,
    has_key: p.has_key ?? false,
    key_hint: p.key_hint ?? null,
    effort: null,
    saved_model: p.saved_model ?? null,
    saved_base_url: p.saved_base_url ?? null,
    models_source: "static",
  };
}

function fixtureProviders() {
  return [
    meta("openai", "OpenAI", {
      models: ["gpt-5.5", "gpt-4o"],
      has_key: true,
      key_hint: "••••1234",
      saved_model: "gpt-5.5",
    }),
    meta("codex-oauth", "Codex (ChatGPT OAuth)", {
      models: ["gpt-5.5"],
      needs_key: false,
    }),
    meta("anthropic", "Anthropic", { models: ["claude-sonnet-5-5"] }),
    meta("claude-oauth", "Claude (OAuth)", {
      models: ["claude-sonnet-5-5"],
      needs_key: false,
      has_key: true,
      saved_model: "claude-sonnet-5-5",
    }),
    meta("google", "Google (Gemini)", { models: ["gemini-3.1-pro"] }),
    meta("gemini-oauth", "Gemini (Google OAuth)", {
      models: ["gemini-3.8-flash"],
      needs_key: false,
    }),
    meta("antigravity", "Antigravity (Google OAuth)", {
      models: ["gemini-3-flash"],
      needs_key: false,
    }),
    meta("xai", "xAI (Grok)", { models: ["grok-4.7"] }),
    meta("deepseek", "DeepSeek", {
      models: ["deepseek-chat"],
      has_key: true,
      key_hint: "••••9999",
      saved_model: "deepseek-chat",
    }),
    meta("ollama", "Ollama (local)", {
      models: ["llama3.3"],
      needs_key: false,
      show_base_url: true,
      default_base_url: "http://localhost:11434/v1",
    }),
    meta("custom", "Custom (OpenAI-compatible)", {
      models: [],
      show_base_url: true,
    }),
  ];
}

/* ---------------- fetch mock -------------------------------------- */

interface MockRes {
  ok: boolean;
  status: number;
  json: () => Promise<unknown>;
}
function jsonRes(body: unknown, status = 200): MockRes {
  return { ok: status >= 200 && status < 300, status, json: async () => body };
}

let providersResponder: () => Promise<MockRes>;
let testResponder: () => Promise<MockRes>;
const configCalls: Array<Record<string, unknown>> = [];
const testConfigCalls: Array<Record<string, unknown>> = [];

const fetchMock = vi.fn(async (input: unknown, init?: { method?: string; body?: string }) => {
  const url = String(input);
  if (url.endsWith("/api/providers/ollama/status")) {
    return jsonRes({ running: true, models: ["llama3.3"] });
  }
  if (url.endsWith("/api/providers/config")) {
    configCalls.push(JSON.parse(init?.body ?? "{}") as Record<string, unknown>);
    return jsonRes({ ok: true });
  }
  if (url.endsWith("/api/providers/test-config")) {
    testConfigCalls.push(JSON.parse(init?.body ?? "{}") as Record<string, unknown>);
    return testResponder();
  }
  if (url.endsWith("/api/providers/test")) return testResponder();
  if (/\/api\/providers\/[^/]+\/models$/.test(url)) {
    return jsonRes({ source: "static", models: [] });
  }
  if (/\/api\/oauth\/[^/]+\/status$/.test(url)) {
    return jsonRes({ connected: false });
  }
  if (url.endsWith("/api/providers")) return providersResponder();
  throw new Error(`unexpected fetch: ${url}`);
});

/* ---------------- mount helpers ----------------------------------- */

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  fetchMock.mockClear();
  configCalls.length = 0;
  testConfigCalls.length = 0;
  providersResponder = async () =>
    jsonRes({ providers: fixtureProviders(), active: "claude-oauth" });
  testResponder = async () => jsonRes({ ok: true, message: "backend says hello OK" });
  vi.stubGlobal("fetch", fetchMock);
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
  vi.unstubAllGlobals();
});

async function mount() {
  await act(async () => {
    root.render(<ProviderSettings />);
  });
  await flush();
}

async function flush(times = 4) {
  for (let i = 0; i < times; i++) {
    await act(async () => {});
  }
}

function text(): string {
  return container.textContent ?? "";
}

function vendorButton(name: string): HTMLButtonElement {
  const btn = [...container.querySelectorAll("button")].find(
    (b) => (b.getAttribute("aria-label") ?? "") === `${name} providers.settingsAria`,
  );
  if (!btn) throw new Error(`vendor row not found: ${name} (page: ${text()})`);
  return btn as HTMLButtonElement;
}

function vendorRowText(name: string): string {
  return vendorButton(name).textContent ?? "";
}

function buttonByExactText(label: string): HTMLButtonElement {
  const btn = [...container.querySelectorAll("button")].find(
    (b) => (b.textContent ?? "").trim() === label,
  );
  if (!btn) throw new Error(`button not found: ${label} (page: ${text()})`);
  return btn as HTMLButtonElement;
}

async function click(el: HTMLElement) {
  await act(async () => {
    el.click();
  });
  await flush();
}

async function typeInto(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(
    window.HTMLInputElement.prototype,
    "value",
  )?.set;
  await act(async () => {
    setter?.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await flush();
}

function searchInput(): HTMLInputElement {
  const el = container.querySelector('input[type="search"]');
  if (!el) throw new Error("search input missing");
  return el as HTMLInputElement;
}

/* ---------------- vendor list + badges ---------------------------- */

describe("ProviderSettings — vendor list", () => {
  it("renders 7 vendor rows (paired OAuth ids hidden), alphabetically, with stored-state badges", async () => {
    await mount();
    // Wait for the vendor list's REAL settle condition instead of
    // trusting mount()'s fixed act() flushes: the console's load
    // chain starts with apiAuthHeaders() → getApiToken(), whose
    // dynamic import('@tauri-apps/api/core') resolves on a
    // macrotask in this environment — microtask flushes can never
    // drain it, so the first test in this file asserted against a
    // list whose fetch had not even started (rows: 0). waitFor
    // polls the actual DOM condition; the assertions below are
    // unchanged.
    const vendorRows = () =>
      [...container.querySelectorAll("button")].filter((b) =>
        (b.getAttribute("aria-label") ?? "").endsWith("providers.settingsAria"),
      );
    await vi.waitFor(() => expect(vendorRows()).toHaveLength(7), {
      timeout: 5_000,
      interval: 20,
    });
    const rows = vendorRows();
    expect(rows).toHaveLength(7);
    const names = rows.map((r) => r.getAttribute("aria-label"));
    expect(names).toEqual([
      "Anthropic providers.settingsAria",
      "Custom (OpenAI-compatible) providers.settingsAria",
      "DeepSeek providers.settingsAria",
      "Google (Gemini) providers.settingsAria",
      "Ollama (local) providers.settingsAria",
      "OpenAI providers.settingsAria",
      "xAI (Grok) providers.settingsAria",
    ]);
    // Badges come from stored state only.
    expect(vendorRowText("OpenAI")).toContain("providers.keySaved");
    expect(vendorRowText("DeepSeek")).toContain("providers.keySaved");
    expect(vendorRowText("Anthropic")).toContain("providers.connected");
    expect(vendorRowText("xAI (Grok)")).toContain("providers.notConfigured");
    // Active (via the claude-oauth method) rides on the Anthropic row.
    expect(vendorRowText("Anthropic")).toContain("providers.active");
    expect(vendorRowText("OpenAI")).not.toContain("providers.active");
    // Caption = saved model.
    expect(vendorRowText("OpenAI")).toContain("gpt-5.5");
    // Header summary + save-activates disclosure are present.
    expect(text()).toContain("providers.configuredOf");
    expect(text()).toContain("providers.saveActivatesHint");
  });

  it("defaults to the active vendor and its active (OAuth) method", async () => {
    await mount();
    // Anthropic is active via claude-oauth; the OAuth pane renders.
    expect(text()).toContain("claude-oauth");
    expect(text()).toContain("oauth.signInWithClaude");
  });
});

/* ---------------- search + filters -------------------------------- */

describe("ProviderSettings — search and filter chips", () => {
  it("search matches model ids as well as vendor names", async () => {
    await mount();
    await typeInto(searchInput(), "gpt-4o");
    expect(() => vendorButton("OpenAI")).not.toThrow();
    expect(container.textContent).not.toContain("DeepSeek providers.settingsAria");
    await typeInto(searchInput(), "zzz-no-match");
    expect(text()).toContain("providers.noMatches");
  });

  it("filter chips narrow the list by configured state", async () => {
    await mount();
    const chip = [...container.querySelectorAll("button")].find(
      (b) =>
        (b.textContent ?? "").trim() === "providers.notConfigured" &&
        b.hasAttribute("aria-pressed"),
    );
    if (!chip) throw new Error("notConfigured chip missing");
    await click(chip as HTMLButtonElement);
    expect(() => vendorButton("xAI (Grok)")).not.toThrow();
    expect(container.textContent).not.toContain("OpenAI providers.settingsAria");
    expect(container.textContent).not.toContain("DeepSeek providers.settingsAria");
  });
});

/* ---------------- segmented access methods ------------------------ */

describe("ProviderSettings — access-method segments", () => {
  it("OpenAI switches between the API-key form and the OAuth pane — only one at a time", async () => {
    await mount();
    await click(vendorButton("OpenAI"));
    // Default method = the configured key method.
    const keyInput = container.querySelector('input[id="openai-key"]');
    expect(keyInput).not.toBeNull();
    expect(text()).not.toContain("oauth.signInWithChatGPT");

    await click(buttonByExactText("providers.methodOAuth"));
    expect(container.querySelector('input[id="openai-key"]')).toBeNull();
    expect(text()).toContain("oauth.signInWithChatGPT");
    expect(text()).toContain("codex-oauth");

    await click(buttonByExactText("providers.apiKey"));
    expect(container.querySelector('input[id="openai-key"]')).not.toBeNull();
    expect(text()).not.toContain("oauth.signInWithChatGPT");
  });

  it("Google exposes three segments; Antigravity shows its note and the Google sign-in", async () => {
    await mount();
    await click(vendorButton("Google (Gemini)"));
    const segments = [...container.querySelectorAll('[role="radio"]')].map((b) =>
      (b.textContent ?? "").trim(),
    );
    expect(segments).toEqual([
      "providers.apiKey",
      "providers.methodOAuth",
      "Antigravity",
    ]);
    await click(buttonByExactText("Antigravity"));
    expect(text()).toContain("providers.antigravityNote");
    expect(text()).toContain("providers.connectWithGoogle");
    expect(text()).toContain("antigravity");
  });
});

/* ---------------- save / test flows ------------------------------- */

describe("ProviderSettings — save and test", () => {
  it("save flow: dirty state, POST body, saved tick, save-activates caption", async () => {
    await mount();
    await click(vendorButton("OpenAI"));
    expect(text()).toContain("providers.saveActivatesHint");
    const keyInput = container.querySelector('input[id="openai-key"]') as HTMLInputElement;
    await typeInto(keyInput, "sk-brand-new");
    expect(text()).toContain("providers.unsavedChanges");

    await click(buttonByExactText("providers.save"));
    expect(configCalls).toHaveLength(1);
    expect(configCalls[0].provider_id).toBe("openai");
    expect(configCalls[0].api_key).toBe("sk-brand-new");
    expect(text()).toContain("settings.saved");
    expect(text()).toContain("providers.savedSuccess");
  });

  it("test pass renders the pill and the full backend message", async () => {
    await mount();
    await click(vendorButton("OpenAI"));
    await click(buttonByExactText("providers.test"));
    expect(text()).toContain("providers.connected");
    expect(text()).toContain("backend says hello OK");
  });

  it("test failure renders the FULL backend message (not truncated)", async () => {
    const longMessage =
      "Authentication failed: the API key provided was rejected by the provider (invalid_api_key) — check the key and try again, detail 0123456789";
    testResponder = async () => jsonRes({ ok: false, message: longMessage });
    await mount();
    await click(vendorButton("OpenAI"));
    await click(buttonByExactText("providers.test"));
    expect(text()).toContain("providers.failed");
    expect(text()).toContain(longMessage);
  });

  it("test is a dry run on success: probes the form values, NEVER saves", async () => {
    await mount();
    await click(vendorButton("OpenAI"));
    const keyInput = container.querySelector('input[id="openai-key"]') as HTMLInputElement;
    await typeInto(keyInput, "sk-candidate");
    await click(buttonByExactText("providers.test"));
    expect(text()).toContain("providers.connected");
    // The probe hit the dry-run endpoint carrying the FORM values…
    expect(testConfigCalls).toHaveLength(1);
    expect(testConfigCalls[0].provider_id).toBe("openai");
    expect(testConfigCalls[0].api_key).toBe("sk-candidate");
    // …and Save was never called, so the active provider cannot move.
    expect(configCalls).toHaveLength(0);
  });

  it("test is a dry run on FAILURE too: a failed probe NEVER saves", async () => {
    // Regression for the demo-film bug: a failed test used to save
    // first, which flipped the active provider to the broken vendor.
    testResponder = async () =>
      jsonRes({ ok: false, message: "authentication failed (HTTP 401): check the API key" });
    await mount();
    await click(vendorButton("OpenAI"));
    const keyInput = container.querySelector('input[id="openai-key"]') as HTMLInputElement;
    await typeInto(keyInput, "sk-bogus");
    await click(buttonByExactText("providers.test"));
    expect(text()).toContain("providers.failed");
    expect(testConfigCalls).toHaveLength(1);
    expect(testConfigCalls[0].api_key).toBe("sk-bogus");
    expect(configCalls).toHaveLength(0);
  });
});

/* ---------------- load states ------------------------------------- */

describe("ProviderSettings — load states", () => {
  it("load error shows a Retry button that recovers", async () => {
    let fail = true;
    providersResponder = async () => {
      if (fail) throw new Error("boom backend down");
      return jsonRes({ providers: fixtureProviders(), active: null });
    };
    await mount();
    expect(text()).toContain("providers.loadFailed");
    fail = false;
    await click(buttonByExactText("common.retry"));
    expect(() => vendorButton("OpenAI")).not.toThrow();
  });

  it("empty registry renders the empty state", async () => {
    providersResponder = async () => jsonRes({ providers: [], active: null });
    await mount();
    expect(text()).toContain("providers.emptyTitle");
    expect(text()).toContain("providers.emptyHint");
  });
});

/* ---------------- compact band (560–899px) ------------------------ */

describe("ProviderSettings — compact layout", () => {
  let originalClientWidth: PropertyDescriptor | undefined;

  beforeEach(() => {
    originalClientWidth = Object.getOwnPropertyDescriptor(
      window.HTMLElement.prototype,
      "clientWidth",
    );
    Object.defineProperty(window.HTMLElement.prototype, "clientWidth", {
      configurable: true,
      get() {
        return 700;
      },
    });
  });

  afterEach(() => {
    if (originalClientWidth) {
      Object.defineProperty(
        window.HTMLElement.prototype,
        "clientWidth",
        originalClientWidth,
      );
    } else {
      delete (window.HTMLElement.prototype as { clientWidth?: unknown })
        .clientWidth;
    }
  });

  it("renders row badges as dot + sr-only label so vendor names keep their width", async () => {
    await mount();
    const row = vendorButton("xAI (Grok)");
    // The badge wording is still present, but visually hidden in the row…
    const sr = row.querySelector(".sr-only");
    expect(sr?.textContent).toBe("providers.notConfigured");
    // …while the vendor name itself stays fully in the row text.
    expect(row.textContent).toContain("xAI (Grok)");
    // The detail header keeps the full visible badge for the selected vendor.
    await click(row);
    const detailBadge = [...container.querySelectorAll("span")].filter(
      (s) => s.textContent === "providers.notConfigured" && !s.querySelector(".sr-only"),
    );
    expect(detailBadge.length).toBeGreaterThan(0);
  });
});

/* ---------------- drill-in (<560px) ------------------------------- */

describe("ProviderSettings — drill-in layout", () => {
  let originalClientWidth: PropertyDescriptor | undefined;

  beforeEach(() => {
    originalClientWidth = Object.getOwnPropertyDescriptor(
      window.HTMLElement.prototype,
      "clientWidth",
    );
    Object.defineProperty(window.HTMLElement.prototype, "clientWidth", {
      configurable: true,
      get() {
        return 400;
      },
    });
  });

  afterEach(() => {
    if (originalClientWidth) {
      Object.defineProperty(
        window.HTMLElement.prototype,
        "clientWidth",
        originalClientWidth,
      );
    } else {
      delete (window.HTMLElement.prototype as { clientWidth?: unknown })
        .clientWidth;
    }
  });

  it("lands on the list, opens detail on tap, and Back returns to the list", async () => {
    await mount();
    // List is the landing step: no Back row, no detail form yet visible
    // (the detail pane is hidden in drill mode until a tap).
    expect(text()).not.toContain("providers.backToList");
    await click(vendorButton("OpenAI"));
    expect(text()).toContain("providers.backToList");
    expect(container.querySelector('input[id="openai-key"]')).not.toBeNull();
    await click(buttonByExactText("providers.backToList"));
    expect(text()).not.toContain("providers.backToList");
    expect(() => vendorButton("DeepSeek")).not.toThrow();
  });
});
