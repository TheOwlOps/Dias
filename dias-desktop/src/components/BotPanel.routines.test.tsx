/** @vitest-environment jsdom */
/**
 * Event-triggered routines (channel_message / webhook) — UI contract
 * tests. The core side is built in parallel against the same contract;
 * these fixtures ARE the contract shapes:
 *
 * - Job JSON gains optional `trigger`; `schedule` may be null;
 *   `next_run_at` is 0 for triggered jobs.
 * - The CREATE response's job object additionally carries
 *   `webhook_secret` (plaintext, only ever in that one response).
 * - Triggered job views include `rate_limit {min_interval_secs,
 *   max_per_hour}`.
 * - Webhook URL = {API_BASE}/api/routines/webhook/{token}.
 *
 * Rendered without a LanguageProvider, so labels are i18n keys; the
 * helper tests below use the real en dict + `interpolate` for the
 * human-readable strings.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import en from "../../public/locales/en.json";
import { getApiToken } from "../lib/api";
import { interpolate } from "../lib/language";
import {
  BotRoutines,
  buildRoutineCreateBody,
  isValidLocationTrigger,
  routineDisplayState,
  routineDraftToForm,
  routineHistorySourceLabel,
  routineRateLimitText,
  routineTriggerSummary,
  routineWebhookUrl,
  type CronJobView,
  type RoutineCreateInput,
  type RoutineDraft,
} from "./BotPanel";

/* getOsLocation is the one api function the location form calls
 * directly; keep every other api export real (getApiToken warm-up
 * below relies on the real module). */
const apiMocks = vi.hoisted(() => ({ getOsLocation: vi.fn() }));
vi.mock("../lib/api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../lib/api")>();
  return { ...actual, getOsLocation: apiMocks.getOsLocation };
});

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

/** Real English translator over the shipped en.json. */
function enT(key: string, params?: Record<string, string | number>): string {
  const node = key
    .split(".")
    .reduce<unknown>(
      (acc, part) =>
        acc && typeof acc === "object" ? (acc as Record<string, unknown>)[part] : undefined,
      en,
    );
  return interpolate(typeof node === "string" ? node : key, params);
}

const RATE = { min_interval_secs: 60, max_per_hour: 20 };

const SCHEDULE_JOB: CronJobView = {
  id: "job-sched",
  name: "Morning check",
  prompt: "Check prices",
  schedule: { kind: "daily_at", time: "09:00" },
  enabled: true,
  next_run_at: 1893456000,
  last_run_at: null,
};

const CHANNEL_JOB: CronJobView = {
  id: "job-chan",
  name: "Deploy watcher",
  prompt: "Run the deploy checklist",
  schedule: null,
  trigger: {
    kind: "channel_message",
    channel: "telegram",
    chat_id: "-100123",
    sender: "@alice",
    keyword: "deploy",
    allow_bot_messages: false,
  },
  rate_limit: RATE,
  enabled: true,
  next_run_at: 0,
  last_run_at: null,
};

const WEBHOOK_TOKEN = "abc123def456";
const WEBHOOK_SECRET = "s3cr3t-plain-text";
const WEBHOOK_JOB: CronJobView = {
  id: "job-hook",
  name: "CI hook",
  prompt: "Summarize the build",
  schedule: null,
  trigger: { kind: "webhook", token: WEBHOOK_TOKEN },
  rate_limit: RATE,
  enabled: true,
  next_run_at: 0,
  last_run_at: null,
};

const baseInput = (over: Partial<RoutineCreateInput>): RoutineCreateInput => ({
  name: "",
  prompt: "Do the thing",
  triggerKind: "schedule",
  preset: "daily",
  time: "09:00",
  weekdays: [1],
  minutes: 30,
  channel: "",
  chatId: "",
  sender: "",
  keyword: "",
  emailAccount: "",
  emailFrom: "",
  emailSubject: "",
  webUrl: "",
  webOnlyMain: true,
  locationPlaceName: "",
  locationLat: 0,
  locationLon: 0,
  locationRadiusM: 200,
  locationOn: "arrive",
  allowBotMessages: false,
  ...over,
});

describe("buildRoutineCreateBody", () => {
  it("RT-01: channel body carries every set filter and no schedule key", () => {
    const body = buildRoutineCreateBody(
      baseInput({
        name: "Deploy watcher",
        triggerKind: "channel",
        channel: "telegram",
        chatId: " -100123 ",
        sender: "@alice",
        keyword: "deploy",
        allowBotMessages: true,
      }),
    );
    expect(body).toEqual({
      name: "Deploy watcher",
      prompt: "Do the thing",
      trigger: {
        kind: "channel_message",
        channel: "telegram",
        chat_id: "-100123",
        sender: "@alice",
        keyword: "deploy",
        allow_bot_messages: true,
      },
    });
    expect(body).not.toHaveProperty("schedule");
  });

  it("RT-02: channel body omits blank optional filters", () => {
    const body = buildRoutineCreateBody(
      baseInput({ triggerKind: "channel", channel: "telegram" }),
    );
    expect(body.trigger).toEqual({
      kind: "channel_message",
      channel: "telegram",
      allow_bot_messages: false,
    });
    expect(body).not.toHaveProperty("name");
    expect(body).not.toHaveProperty("schedule");
  });

  it("RT-03: webhook body sends only the kind — the core mints token + secret", () => {
    const body = buildRoutineCreateBody(baseInput({ triggerKind: "webhook" }));
    expect(body.trigger).toEqual({ kind: "webhook" });
    expect(body).not.toHaveProperty("schedule");
  });

  it("RT-03b: accept_mode rides along only for triggered kinds, only when non-default", () => {
    expect(
      buildRoutineCreateBody(baseInput({ triggerKind: "webhook", acceptMode: "observe" })),
    ).toMatchObject({ accept_mode: "observe" });
    expect(
      buildRoutineCreateBody(baseInput({ triggerKind: "channel", acceptMode: "off" })),
    ).toMatchObject({ accept_mode: "off" });
    // Default auto → omitted (the core defaults it server-side).
    expect(buildRoutineCreateBody(baseInput({ triggerKind: "webhook" }))).not.toHaveProperty(
      "accept_mode",
    );
    expect(
      buildRoutineCreateBody(baseInput({ triggerKind: "webhook", acceptMode: "auto" })),
    ).not.toHaveProperty("accept_mode");
    // Schedule jobs never carry it (the core rejects it there).
    expect(
      buildRoutineCreateBody(baseInput({ acceptMode: "observe" })),
    ).not.toHaveProperty("accept_mode");
  });

  it("RT-08: email body carries only the set filters and no schedule key", () => {
    const body = buildRoutineCreateBody(
      baseInput({
        triggerKind: "email",
        emailAccount: " me@gmail.com ",
        emailFrom: "@github.com",
        emailSubject: "invoice",
        allowBotMessages: true,
      }),
    );
    expect(body.trigger).toEqual({
      kind: "email",
      account: "me@gmail.com",
      from_contains: "@github.com",
      subject_contains: "invoice",
      allow_bot_messages: true,
    });
    expect(body).not.toHaveProperty("schedule");
    // All filters blank → only the kind + the bot-message flag.
    expect(buildRoutineCreateBody(baseInput({ triggerKind: "email" })).trigger).toEqual({
      kind: "email",
      allow_bot_messages: false,
    });
    // Accept mode composes for email like the other triggered kinds.
    expect(
      buildRoutineCreateBody(baseInput({ triggerKind: "email", acceptMode: "observe" })),
    ).toMatchObject({ accept_mode: "observe" });
  });

  it("RT-04: schedule body is exactly the pre-feature shape", () => {
    expect(buildRoutineCreateBody(baseInput({}))).toEqual({
      prompt: "Do the thing",
      schedule: { kind: "daily_at", time: "09:00" },
    });
    expect(
      buildRoutineCreateBody(baseInput({ preset: "every", minutes: 45 })).schedule,
    ).toEqual({ kind: "every_minutes", minutes: 45 });
    expect(
      buildRoutineCreateBody(baseInput({ preset: "weekly", weekdays: [5, 2] })).schedule,
    ).toEqual({ kind: "weekly_at", weekdays: [2, 5], time: "09:00" });
  });
});

describe("trigger view helpers", () => {
  it("RT-05: channel summary includes only the filters actually set", () => {
    expect(routineTriggerSummary(CHANNEL_JOB, enT)).toBe(
      'Channel: telegram · chat -100123 · from @alice · keyword "deploy"',
    );
    const bare: CronJobView = {
      ...CHANNEL_JOB,
      trigger: { kind: "channel_message", channel: "telegram", allow_bot_messages: false },
    };
    expect(routineTriggerSummary(bare, enT)).toBe("Channel: telegram");
  });

  it("RT-06: webhook summary, URL, and schedule-job nulls", () => {
    expect(routineTriggerSummary(WEBHOOK_JOB, enT)).toBe("Webhook");
    expect(routineWebhookUrl(WEBHOOK_JOB)).toMatch(
      new RegExp(`/api/routines/webhook/${WEBHOOK_TOKEN}$`),
    );
    expect(routineTriggerSummary(SCHEDULE_JOB, enT)).toBeNull();
    expect(routineWebhookUrl(CHANNEL_JOB)).toBeNull();
    expect(routineWebhookUrl(SCHEDULE_JOB)).toBeNull();
  });

  it("RT-09: email summary lists the set filters; history source labels email runs", () => {
    const job: CronJobView = {
      ...CHANNEL_JOB,
      trigger: {
        kind: "email",
        account: "me@gmail.com",
        from_contains: "@github.com",
        subject_contains: "invoice",
        allow_bot_messages: false,
      },
    };
    expect(routineTriggerSummary(job, enT)).toBe(
      'Email · account me@gmail.com · from contains "@github.com" · subject contains "invoice"',
    );
    const bare: CronJobView = {
      ...CHANNEL_JOB,
      trigger: { kind: "email", allow_bot_messages: false },
    };
    expect(routineTriggerSummary(bare, enT)).toBe("Email");
    expect(routineRateLimitText(job, enT)).toBe("max 20/hour · min 60s between runs");
    expect(routineHistorySourceLabel({ at: 1, status: "ok", trigger_source: "email" }, enT)).toBe(
      "Email",
    );
  });

  it("RT-10: web_change body carries BOTH the trigger and the schedule (check interval)", () => {
    const body = buildRoutineCreateBody(
      baseInput({
        triggerKind: "web_change",
        preset: "every",
        minutes: 45,
        webUrl: " https://example.com/prices ",
        webOnlyMain: false,
      }),
    );
    expect(body.trigger).toEqual({
      kind: "web_change",
      url: "https://example.com/prices",
      only_main_content: false,
    });
    // Unlike every other trigger kind, the schedule DOES ride
    // along: it is the check interval.
    expect(body.schedule).toEqual({ kind: "every_minutes", minutes: 45 });
    expect(
      buildRoutineCreateBody(baseInput({ triggerKind: "web_change", acceptMode: "observe" })),
    ).toMatchObject({ accept_mode: "observe" });
  });

  it("RT-11: web_change summary shows the watched URL; history labels web runs", () => {
    const job: CronJobView = {
      ...CHANNEL_JOB,
      trigger: {
        kind: "web_change",
        url: "https://example.com/prices",
        only_main_content: true,
      },
    };
    expect(routineTriggerSummary(job, enT)).toBe(
      "Web watch · https://example.com/prices",
    );
    expect(
      routineHistorySourceLabel({ at: 1, status: "ok", trigger_source: "web_change" }, enT),
    ).toBe("Web page changed");
  });

  it("RT-07: rate-limit text comes from the view's rate_limit", () => {
    expect(routineRateLimitText(CHANNEL_JOB, enT)).toBe(
      "max 20/hour · min 60s between runs",
    );
    expect(routineRateLimitText(WEBHOOK_JOB, enT)).toBe(
      "max 20/hour · min 60s between runs",
    );
    expect(routineRateLimitText(SCHEDULE_JOB, enT)).toBeNull();
    expect(routineRateLimitText({ ...CHANNEL_JOB, rate_limit: null }, enT)).toBeNull();
  });
});

describe("location trigger (geofence routines)", () => {
  it("RT-12: location body carries the geofence trigger and NO schedule key", () => {
    const body = buildRoutineCreateBody(
      baseInput({
        triggerKind: "location",
        locationPlaceName: " Office ",
        locationLat: 21.027763,
        locationLon: 105.83416,
        locationRadiusM: 200,
        locationOn: "arrive",
      }),
    );
    expect(body.trigger).toEqual({
      kind: "location",
      place_name: "Office",
      lat: 21.027763,
      lon: 105.83416,
      radius_m: 200,
      on: "arrive",
    });
    expect(body).not.toHaveProperty("schedule");
    // Leave direction + accept mode compose like other triggered kinds.
    const leave = buildRoutineCreateBody(
      baseInput({
        triggerKind: "location",
        locationPlaceName: "Home",
        locationLat: 10.762622,
        locationLon: 106.660172,
        locationRadiusM: 500,
        locationOn: "leave",
        acceptMode: "observe",
      }),
    );
    expect(leave.trigger).toMatchObject({ kind: "location", on: "leave", radius_m: 500 });
    expect(leave).toMatchObject({ accept_mode: "observe" });
    expect(leave).not.toHaveProperty("schedule");
  });

  it("RT-13: client validation mirrors the core ranges", () => {
    const ok = { placeName: "Office", lat: 21.02, lon: 105.83, radiusM: 200 };
    expect(isValidLocationTrigger(ok)).toBe(true);
    // Range edges are valid.
    expect(isValidLocationTrigger({ ...ok, lat: -90, lon: 180, radiusM: 50 })).toBe(true);
    expect(isValidLocationTrigger({ ...ok, lat: 90, lon: -180, radiusM: 50000 })).toBe(true);
    // Out-of-range / non-finite / blank values are not.
    expect(isValidLocationTrigger({ ...ok, lat: 90.000001 })).toBe(false);
    expect(isValidLocationTrigger({ ...ok, lat: -91 })).toBe(false);
    expect(isValidLocationTrigger({ ...ok, lon: 181 })).toBe(false);
    expect(isValidLocationTrigger({ ...ok, lon: -180.5 })).toBe(false);
    expect(isValidLocationTrigger({ ...ok, lat: NaN })).toBe(false);
    expect(isValidLocationTrigger({ ...ok, lon: Infinity })).toBe(false);
    expect(isValidLocationTrigger({ ...ok, radiusM: 10 })).toBe(false);
    expect(isValidLocationTrigger({ ...ok, radiusM: 49 })).toBe(false);
    expect(isValidLocationTrigger({ ...ok, radiusM: 50001 })).toBe(false);
    expect(isValidLocationTrigger({ ...ok, placeName: "" })).toBe(false);
    expect(isValidLocationTrigger({ ...ok, placeName: "   " })).toBe(false);
    expect(isValidLocationTrigger({ ...ok, placeName: "x".repeat(121) })).toBe(false);
    expect(isValidLocationTrigger({ ...ok, placeName: "x".repeat(120) })).toBe(true);
  });

  it("RT-14: location summary + history source label", () => {
    const job: CronJobView = {
      ...CHANNEL_JOB,
      trigger: {
        kind: "location",
        place_name: "Office",
        lat: 21.027763,
        lon: 105.83416,
        radius_m: 200,
        on: "arrive",
      },
    };
    expect(routineTriggerSummary(job, enT)).toBe("Office — Arriving · 200 m");
    const leave: CronJobView = {
      ...job,
      trigger: {
        kind: "location",
        place_name: "Home",
        lat: 10.762622,
        lon: 106.660172,
        radius_m: 500,
        on: "leave",
      },
    };
    expect(routineTriggerSummary(leave, enT)).toBe("Home — Leaving · 500 m");
    expect(
      routineHistorySourceLabel({ at: 1, status: "ok", trigger_source: "location" }, enT),
    ).toBe("Location");
  });

  it("RT-15: a location draft hydrates the form fields exactly", () => {
    const base: RoutineDraft = { id: "d", bot_id: "bot-1", prompt: "P" };
    const form = routineDraftToForm({
      ...base,
      trigger: {
        kind: "location",
        place_name: "Office",
        lat: 21.027763,
        lon: 105.83416,
        radius_m: 350,
        on: "leave",
      },
    });
    expect(form).toMatchObject({
      triggerKind: "location",
      locationPlaceName: "Office",
      locationLat: "21.027763",
      locationLon: "105.83416",
      locationRadiusM: "350",
      locationOn: "leave",
      unmapped: false,
    });
  });
});

/* ---------------- DOM rendering with a contract-shaped fetch ------- */

interface PostedBody {
  name?: string;
  prompt: string;
  schedule?: unknown;
  trigger?: unknown;
}

let listFixture: CronJobView[] = [];
let createResponseJob: CronJobView | null = null;
let posted: PostedBody[] = [];
/* Wave 3 harness state. */
let draftsFixture: RoutineDraft[] = [];
let ticketsFixture: Array<{ id: string; state: string; job_id?: string }> = [];
let patchCalls: Array<{ url: string; body: Record<string, unknown> }> = [];
let deleteCalls: string[] = [];
let testCalls: string[] = [];
let draftDeleteCalls: string[] = [];
let callOrder: string[] = [];
let testResponse: { status: number; body: Record<string, unknown> } = {
  status: 202,
  body: { ok: true, ticket_id: "tkt-test" },
};

function installFetch() {
  posted = [];
  patchCalls = [];
  deleteCalls = [];
  testCalls = [];
  draftDeleteCalls = [];
  callOrder = [];
  testResponse = { status: 202, body: { ok: true, ticket_id: "tkt-test" } };
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: unknown, opts?: { method?: string; body?: string }) => {
      const u = String(url);
      const method = opts?.method ?? "GET";
      // Wave 3: test run — checked before the plain create POST.
      if (u.includes("/crons/") && u.endsWith("/test") && method === "POST") {
        testCalls.push(u);
        callOrder.push("test");
        return {
          ok: testResponse.status < 300,
          status: testResponse.status,
          json: async () => testResponse.body,
        };
      }
      if (u.includes("/crons/") && method === "PATCH") {
        const body = JSON.parse(opts?.body ?? "{}") as Record<string, unknown>;
        patchCalls.push({ url: u, body });
        callOrder.push("patch");
        const id = decodeURIComponent(u.split("/crons/")[1] ?? "");
        listFixture = listFixture.map((j) =>
          j.id === id ? ({ ...j, ...body } as CronJobView) : j,
        );
        const updated = listFixture.find((j) => j.id === id);
        return { ok: true, status: 200, json: async () => ({ cron: updated }) };
      }
      if (u.includes("/crons/") && method === "DELETE") {
        deleteCalls.push(u);
        callOrder.push("delete-job");
        const id = decodeURIComponent(u.split("/crons/")[1] ?? "");
        listFixture = listFixture.filter((j) => j.id !== id);
        return { ok: true, status: 200, json: async () => ({ ok: true }) };
      }
      if (u.includes("/crons/") && u.includes("/accept-mode")) {
        return { ok: true, status: 200, json: async () => ({ ok: true }) };
      }
      if (u.includes("/routine-drafts/") && method === "DELETE") {
        draftDeleteCalls.push(u);
        callOrder.push("delete-draft");
        const id = decodeURIComponent(u.split("/routine-drafts/")[1] ?? "");
        draftsFixture = draftsFixture.filter((d) => d.id !== id);
        return { ok: true, status: 200, json: async () => ({ ok: true }) };
      }
      if (u.includes("/routine-drafts")) {
        return { ok: true, status: 200, json: async () => ({ drafts: draftsFixture }) };
      }
      if (u.includes("/api/tickets")) {
        return { ok: true, status: 200, json: async () => ({ tickets: ticketsFixture }) };
      }
      if (u.includes("/crons") && opts?.method === "POST") {
        posted.push(JSON.parse(opts.body ?? "{}") as PostedBody);
        callOrder.push("create");
        const job = createResponseJob;
        if (job) listFixture = [...listFixture, { ...job, webhook_secret: undefined }];
        // The real core wraps the created view as {bot_id, cron}.
        return { ok: true, json: async () => ({ bot_id: "bot-1", cron: job }) };
      }
      if (u.includes("/crons")) {
        return { ok: true, json: async () => ({ crons: listFixture }) };
      }
      throw new Error(`unexpected fetch ${u}`);
    }),
  );
}

let container: HTMLDivElement;
let root: Root;

async function renderRoutines(
  channels: string[] = [],
  routineDraftSignal?: string | null,
  isPrimary?: boolean,
) {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root.render(
      <BotRoutines
        botId="bot-1"
        channels={channels}
        routineDraftSignal={routineDraftSignal}
        isPrimary={isPrimary}
      />,
    );
  });
}

function setValue(el: HTMLInputElement | HTMLTextAreaElement, value: string) {
  const proto =
    el instanceof HTMLTextAreaElement
      ? HTMLTextAreaElement.prototype
      : HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, "value")?.set;
  act(() => {
    setter?.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

function buttonByText(text: string): HTMLButtonElement {
  const btn = [...container.querySelectorAll("button")].find(
    (b) => b.textContent?.trim() === text,
  );
  if (!btn) throw new Error(`button not found: ${text}`);
  return btn as HTMLButtonElement;
}

async function click(el: HTMLElement) {
  await act(async () => {
    el.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
}

beforeEach(async () => {
  listFixture = [];
  createResponseJob = null;
  draftsFixture = [];
  ticketsFixture = [];
  apiMocks.getOsLocation.mockReset();
  apiMocks.getOsLocation.mockResolvedValue(null);
  installFetch();
  // The routine-create POST now attaches the API token (IDEA 2
  // review F1: admission-config writes are token-mandatory), which
  // lazily imports the Tauri API once per session. Warm it here so
  // the click→fetch flow stays within the tests' act flushes, as
  // it does in the app after first use.
  await getApiToken();
});

afterEach(async () => {
  if (root) await act(async () => root.unmount());
  container?.remove();
  vi.unstubAllGlobals();
});

describe("BotRoutines rendering (contract fixtures)", () => {
  it("RD-01: list renders schedule text, channel badge + rate, webhook URL", async () => {
    listFixture = [SCHEDULE_JOB, CHANNEL_JOB, WEBHOOK_JOB];
    await renderRoutines();
    const text = container.textContent ?? "";
    // Schedule job renders exactly as before (daily + next run).
    expect(text).toContain("bot.routines.daily");
    expect(text).toContain("bot.routines.nextRun");
    // Triggered jobs: badge + rate-cap keys present…
    expect(text).toContain("botPanel.routine.badgeChannel");
    expect(text).toContain("botPanel.routine.badgeWebhook");
    expect(text).toContain("botPanel.routine.rateLimit");
    // …the webhook URL is a real rendered value with a copy button…
    const url = routineWebhookUrl(WEBHOOK_JOB)!;
    expect(text).toContain(url);
    expect(
      container.querySelector(`button[aria-label*="${url}"]`) ??
        [...container.querySelectorAll("button")].some((b) =>
          (b.getAttribute("aria-label") ?? "").includes("botPanel.routine.webhookUrlLabel"),
        ),
    ).toBeTruthy();
    // …and next_run_at: 0 never renders a next-run for triggered jobs:
    // exactly one nextRun occurrence (the schedule job's).
    expect(text.split("bot.routines.nextRun").length - 1).toBe(1);
  });

  it("RD-02: creating a channel routine posts the contract body", async () => {
    createResponseJob = CHANNEL_JOB;
    await renderRoutines(["telegram"]);
    await click(buttonByText("botPanel.routine.createButton"));
    await click(buttonByText("botPanel.routine.triggerChannel"));
    // Channel select is populated from the bot's bound channels.
    const select = container.querySelector("select");
    expect(select?.value).toBe("telegram");
    const keyword = container.querySelector<HTMLInputElement>(
      'input[placeholder="botPanel.routine.keywordPlaceholder"]',
    );
    expect(keyword).not.toBeNull();
    setValue(keyword!, "deploy");
    const prompt = container.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="botPanel.routine.promptPlaceholder"]',
    );
    setValue(prompt!, "Run the deploy checklist");
    await click(buttonByText("common.save"));
    expect(posted).toHaveLength(1);
    expect(posted[0]).toEqual({
      prompt: "Run the deploy checklist",
      trigger: {
        kind: "channel_message",
        channel: "telegram",
        keyword: "deploy",
        allow_bot_messages: false,
      },
    });
  });

  it("RD-03: webhook create reveals URL + secret once; a plain re-list does not", async () => {
    createResponseJob = { ...WEBHOOK_JOB, webhook_secret: WEBHOOK_SECRET };
    await renderRoutines();
    await click(buttonByText("botPanel.routine.createButton"));
    await click(buttonByText("botPanel.routine.triggerWebhook"));
    // Explainer shows; NO schedule inputs in webhook mode.
    expect(container.textContent).toContain("botPanel.routine.webhookExplainer");
    expect(container.querySelector('input[type="time"]')).toBeNull();
    const prompt = container.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="botPanel.routine.promptPlaceholder"]',
    );
    setValue(prompt!, "Summarize the build");
    await click(buttonByText("common.save"));
    expect(posted[0].trigger).toEqual({ kind: "webhook" });
    const block = container.querySelector(".botpanel-webhook-created");
    expect(block).not.toBeNull();
    expect(block!.textContent).toContain(routineWebhookUrl(WEBHOOK_JOB)!);
    expect(block!.textContent).toContain(WEBHOOK_SECRET);
    expect(block!.textContent).toContain("X-Dias-Webhook-Secret");
    expect(block!.textContent).toContain("botPanel.routine.webhookSecretOnce");

    // Dismiss hides it…
    const dismiss = block!.querySelector<HTMLButtonElement>(
      'button[aria-label="common.close"]',
    );
    await click(dismiss!);
    expect(container.querySelector(".botpanel-webhook-created")).toBeNull();

    // …and a fresh mount (plain re-list, no create) never shows a secret.
    await act(async () => root.unmount());
    await renderRoutines();
    expect(container.textContent).not.toContain(WEBHOOK_SECRET);
    expect(container.querySelector(".botpanel-webhook-created")).toBeNull();
  });

  it("RD-04: trigger modes swap the form fields", async () => {
    await renderRoutines();
    await click(buttonByText("botPanel.routine.createButton"));
    // Schedule mode (default): time input present, no keyword input.
    expect(container.querySelector('input[type="time"]')).not.toBeNull();
    expect(
      container.querySelector('input[placeholder="botPanel.routine.keywordPlaceholder"]'),
    ).toBeNull();
    await click(buttonByText("botPanel.routine.triggerChannel"));
    expect(container.querySelector('input[type="time"]')).toBeNull();
    expect(
      container.querySelector('input[placeholder="botPanel.routine.keywordPlaceholder"]'),
    ).not.toBeNull();
    expect(container.querySelector('input[type="checkbox"]')).not.toBeNull();
    await click(buttonByText("botPanel.routine.triggerSchedule"));
    expect(container.querySelector('input[type="time"]')).not.toBeNull();
  });
});

/* ================= Wave 3: status model, drill-in, drafts ================= */

const NOW_S = Math.floor(Date.now() / 1000);

const PAUSED_JOB: CronJobView = {
  ...SCHEDULE_JOB,
  id: "job-paused",
  name: "Paused one",
  paused: true,
};

const DISABLED_JOB: CronJobView = {
  ...SCHEDULE_JOB,
  id: "job-disabled",
  name: "Disabled one",
  enabled: false,
  disabled_reason: "Too many failures",
};

const FAILING_JOB: CronJobView = {
  ...SCHEDULE_JOB,
  id: "job-failing",
  name: "Failing one",
  consecutive_failures: 3,
  history: [
    { at: NOW_S - 7200, status: "error", duration_ms: 900, error: "Dias", trigger_source: "schedule" },
    { at: NOW_S - 3600, status: "error", duration_ms: 800, error: "Dias again", trigger_source: "schedule" },
  ],
};

const NEEDSYOU_JOB: CronJobView = {
  ...SCHEDULE_JOB,
  id: "job-needs",
  name: "Needs you one",
  consecutive_failures: 3,
  history: [
    { at: NOW_S - 3600, status: "error", duration_ms: 500, error: "Blocked", trigger_source: "test", ticket_id: "tkt-1" },
  ],
};

describe("routineDisplayState (Wave 3)", () => {
  it("W3-S1: disabled beats paused; paused beats the rest", () => {
    expect(routineDisplayState(DISABLED_JOB, new Set())).toBe("disabled");
    expect(routineDisplayState({ ...PAUSED_JOB, enabled: false }, new Set())).toBe("disabled");
    expect(routineDisplayState(PAUSED_JOB, new Set())).toBe("paused");
    expect(routineDisplayState(SCHEDULE_JOB, new Set())).toBe("active");
  });

  it("W3-S2: needs-you from a last-3 outcome ticket in the needs_human set; beats failing", () => {
    expect(routineDisplayState(NEEDSYOU_JOB, new Set(["tkt-1"]))).toBe("needs-you");
    // Ticket not in the set → not needs-you (falls to failing here).
    expect(routineDisplayState(NEEDSYOU_JOB, new Set(["other"]))).toBe("failing");
    // Ticket older than the last 3 outcomes does not count.
    const stale: CronJobView = {
      ...SCHEDULE_JOB,
      consecutive_failures: 0,
      history: [
        { at: NOW_S - 9000, status: "error", duration_ms: 1, ticket_id: "tkt-1" },
        { at: NOW_S - 8000, status: "ok", duration_ms: 1 },
        { at: NOW_S - 7000, status: "ok", duration_ms: 1 },
        { at: NOW_S - 6000, status: "ok", duration_ms: 1 },
      ],
    };
    expect(routineDisplayState(stale, new Set(["tkt-1"]))).toBe("active");
  });

  it("W3-S3: failing at consecutive_failures >= 2", () => {
    expect(routineDisplayState(FAILING_JOB, new Set())).toBe("failing");
    expect(
      routineDisplayState({ ...SCHEDULE_JOB, consecutive_failures: 1 }, new Set()),
    ).toBe("active");
    expect(
      routineDisplayState({ ...SCHEDULE_JOB, consecutive_failures: 2 }, new Set()),
    ).toBe("failing");
  });
});

describe("routineHistorySourceLabel + routineDraftToForm (Wave 3)", () => {
  it("W3-H1: source badges incl. channel_message:<channel>", () => {
    expect(routineHistorySourceLabel({ at: 0, status: "ok", trigger_source: "schedule" }, enT)).toBe("Schedule");
    expect(routineHistorySourceLabel({ at: 0, status: "ok", trigger_source: "test" }, enT)).toBe("Test");
    expect(routineHistorySourceLabel({ at: 0, status: "ok", trigger_source: "webhook" }, enT)).toBe("Webhook");
    expect(
      routineHistorySourceLabel({ at: 0, status: "ok", trigger_source: "channel_message:telegram" }, enT),
    ).toBe("Channel · telegram");
    expect(routineHistorySourceLabel({ at: 0, status: "ok" }, enT)).toBeNull();
  });

  it("W3-D1: draft schedule shapes invert onto the presets", () => {
    const base: RoutineDraft = { id: "d", bot_id: "bot-1", prompt: "P" };
    expect(routineDraftToForm({ ...base, schedule: { kind: "daily_at", time: "18:30" } }))
      .toMatchObject({ preset: "daily", time: "18:30", unmapped: false });
    expect(
      routineDraftToForm({ ...base, schedule: { kind: "weekly_at", weekdays: [1, 2, 3, 4, 5], time: "08:00" } }).preset,
    ).toBe("weekdays");
    expect(
      routineDraftToForm({ ...base, schedule: { kind: "weekly_at", weekdays: [4, 2], time: "08:00" } }),
    ).toMatchObject({ preset: "weekly", weekdays: [4, 2] });
    expect(
      routineDraftToForm({ ...base, schedule: { kind: "every_minutes", minutes: 45 } }),
    ).toMatchObject({ preset: "every", minutes: 45 });
    expect(
      routineDraftToForm({ ...base, schedule: { kind: "monthly" } }).unmapped,
    ).toBe(true);
  });

  it("W3-D2: draft trigger shapes map; webhook token + deliver_to flag unmapped", () => {
    const base: RoutineDraft = { id: "d", bot_id: "bot-1", prompt: "P" };
    const chan = routineDraftToForm({
      ...base,
      trigger: {
        kind: "channel_message", channel: "telegram", chat_id: "-1",
        sender: "@a", keyword: "go", allow_bot_messages: true,
      },
    });
    expect(chan).toMatchObject({
      triggerKind: "channel", channel: "telegram", chatId: "-1",
      sender: "@a", keyword: "go", allowBotMessages: true, unmapped: false,
    });
    expect(
      routineDraftToForm({ ...base, trigger: { kind: "webhook", token: "tok" } }),
    ).toMatchObject({ triggerKind: "webhook", unmapped: true });
    expect(
      routineDraftToForm({ ...base, trigger: { kind: "webhook" } }).unmapped,
    ).toBe(false);
    expect(routineDraftToForm({ ...base, deliver_to: "telegram:-1" }).unmapped).toBe(true);
  });

  it("W3-D3: email draft trigger maps onto the email form fields", () => {
    const base: RoutineDraft = { id: "d", bot_id: "bot-1", prompt: "P" };
    const form = routineDraftToForm({
      ...base,
      trigger: {
        kind: "email", account: "me@gmail.com", from_contains: "@github.com",
        subject_contains: "invoice", allow_bot_messages: true,
      },
    });
    expect(form).toMatchObject({
      triggerKind: "email", emailAccount: "me@gmail.com",
      emailFrom: "@github.com", emailSubject: "invoice",
      allowBotMessages: true, unmapped: false,
    });
  });

  it("W3-D4: web_change draft maps onto the web fields and keeps its interval", () => {
    const base: RoutineDraft = { id: "d", bot_id: "bot-1", prompt: "P" };
    const form = routineDraftToForm({
      ...base,
      schedule: { kind: "every_minutes", minutes: 45 },
      trigger: {
        kind: "web_change", url: "https://example.com/prices",
        only_main_content: false,
      },
    });
    expect(form).toMatchObject({
      triggerKind: "web_change", webUrl: "https://example.com/prices",
      webOnlyMain: false, preset: "every", minutes: 45, unmapped: false,
    });
  });
});

async function openDrill(name: string) {
  const row = [...container.querySelectorAll<HTMLElement>(".botpanel-routine")].find(
    (r) => r.textContent?.includes(name),
  );
  if (!row) throw new Error(`row not found: ${name}`);
  await click(row);
}

describe("BotRoutines Wave 3 rendering", () => {
  it("W3-01: list shows paused/failing/needs-you/disabled states with health badges only when unhealthy", async () => {
    listFixture = [SCHEDULE_JOB, PAUSED_JOB, FAILING_JOB, NEEDSYOU_JOB, DISABLED_JOB];
    ticketsFixture = [{ id: "tkt-1", state: "needs_human", job_id: "job-needs" }];
    await renderRoutines();
    const text = container.textContent ?? "";
    expect(text).toContain("botPanel.routine.statusFailing");
    expect(text).toContain("sidebar.waitingForYou");
    expect(text).toContain("botPanel.routine.statusDisabled");
    expect(text).toContain("bot.routines.paused");
    const dots = [...container.querySelectorAll(".botpanel-routine-dot")];
    expect(dots).toHaveLength(5);
    // Order: active, paused, failing, needs-you, disabled.
    expect(dots[0].className).toContain("is-on");
    expect(dots[1].className).not.toContain("is-on");
    expect(dots[1].className).not.toContain("is-attention");
    expect(dots[2].className).toContain("is-attention");
    expect(dots[3].className).toContain("is-attention");
    expect(dots[4].className).toContain("is-attention");
  });

  it("W3-02: drill-in Pause sends PATCH {paused:true} and flips to Resume", async () => {
    listFixture = [SCHEDULE_JOB];
    await renderRoutines();
    await openDrill("Morning check");
    expect(container.textContent).toContain("botPanel.routine.historyEmpty");
    await click(buttonByText("botPanel.routine.pause"));
    expect(patchCalls).toHaveLength(1);
    expect(patchCalls[0].url).toContain("/crons/job-sched");
    expect(patchCalls[0].body).toEqual({ paused: true });
    // The reload shows the stored state: the toggle is now Resume.
    expect(buttonByText("botPanel.routine.resume")).toBeTruthy();
  });

  it("W3-03: Save is dirty-gated and PATCHes name/prompt/deliver_to", async () => {
    listFixture = [SCHEDULE_JOB];
    await renderRoutines();
    await openDrill("Morning check");
    const save = buttonByText("common.save");
    expect(save.disabled).toBe(true);
    const promptArea = container.querySelector<HTMLTextAreaElement>(
      ".botpanel-drill-head + * ~ label textarea, .botpanel-section textarea",
    );
    expect(promptArea).not.toBeNull();
    setValue(promptArea!, "Check prices twice");
    expect(buttonByText("common.save").disabled).toBe(false);
    await click(buttonByText("common.save"));
    expect(patchCalls).toHaveLength(1);
    expect(patchCalls[0].body).toEqual({
      name: "Morning check",
      prompt: "Check prices twice",
      deliver_to: null,
    });
  });

  it("W3-04: Delete is two-step — confirm calls DELETE and returns to the list", async () => {
    listFixture = [SCHEDULE_JOB];
    await renderRoutines();
    await openDrill("Morning check");
    await click(buttonByText("common.delete"));
    expect(deleteCalls).toHaveLength(0);
    expect(container.textContent).toContain("botPanel.routine.deleteConfirm");
    await click(buttonByText("common.confirm"));
    expect(deleteCalls).toHaveLength(1);
    expect(deleteCalls[0]).toContain("/crons/job-sched");
    // Back at the list, and the job is gone.
    expect(container.querySelector(".botpanel-drill-head")).toBeNull();
    expect(container.textContent).not.toContain("Morning check");
  });

  it("W3-05: Test POSTs and shows the busy state", async () => {
    listFixture = [SCHEDULE_JOB];
    await renderRoutines();
    await openDrill("Morning check");
    await click(buttonByText("botPanel.routine.test"));
    expect(testCalls).toHaveLength(1);
    expect(testCalls[0]).toContain("/crons/job-sched/test");
    const btn = buttonByText("botPanel.routine.testRunning");
    expect(btn.disabled).toBe(true);
  });

  it("W3-06: Test 409 surfaces the disabled_reason", async () => {
    listFixture = [SCHEDULE_JOB];
    await renderRoutines();
    // testResponse is reset by installFetch in beforeEach — set it now.
    testResponse = {
      status: 409,
      body: { error: "routine disabled", disabled_reason: "Auto-disabled after 5 failures" },
    };
    await openDrill("Morning check");
    await click(buttonByText("botPanel.routine.test"));
    expect(container.textContent).toContain("Auto-disabled after 5 failures");
  });

  it("W3-07: a disabled job shows the reason, the no-resume note, and disabled toggles", async () => {
    listFixture = [DISABLED_JOB];
    await renderRoutines();
    await openDrill("Disabled one");
    const text = container.textContent ?? "";
    expect(text).toContain("Too many failures");
    expect(text).toContain("botPanel.routine.pauseDisabledNote");
    expect(buttonByText("botPanel.routine.pause").disabled).toBe(true);
    expect(buttonByText("botPanel.routine.test").disabled).toBe(true);
  });

  it("W3-08: history renders newest first with source badges, delivery and needs-you marker", async () => {
    const job: CronJobView = {
      ...SCHEDULE_JOB,
      id: "job-hist",
      name: "History one",
      history: [
        {
          at: NOW_S - 7200, status: "ok", duration_ms: 1200,
          reply_excerpt: "All good", trigger_source: "schedule", delivery: "telegram",
        },
        {
          at: NOW_S - 3600, status: "error", duration_ms: 300,
          error: "Provider blew up", trigger_source: "test", ticket_id: "tkt-1",
        },
        {
          at: NOW_S - 1800, status: "ok", duration_ms: 700,
          reply_excerpt: "Recovered nicely", trigger_source: "channel_message:telegram",
        },
      ],
    };
    listFixture = [job];
    ticketsFixture = [{ id: "tkt-1", state: "needs_human", job_id: "job-hist" }];
    await renderRoutines();
    await openDrill("History one");
    const text = container.textContent ?? "";
    const iNew = text.indexOf("Recovered nicely");
    const iMid = text.indexOf("Provider blew up");
    const iOld = text.indexOf("All good");
    expect(iNew).toBeGreaterThanOrEqual(0);
    expect(iNew).toBeLessThan(iMid);
    expect(iMid).toBeLessThan(iOld);
    expect(text).toContain("botPanel.routine.historyOk");
    expect(text).toContain("botPanel.routine.historyError");
    expect(text).toContain("botPanel.routine.sourceTest");
    expect(text).toContain("botPanel.routine.sourceChannel");
    expect(text).toContain("botPanel.routine.sourceSchedule");
    expect(text).toContain("botPanel.routine.historyDelivery");
    // Needs-you marker inside history (and the row state behind us).
    expect(text).toContain("sidebar.waitingForYou");
    const rows = container.querySelectorAll(".botpanel-history-row");
    expect(rows).toHaveLength(3);
  });

  it("W3-09: draft card renders; Review prefills; Save creates then deletes the draft", async () => {
    draftsFixture = [
      {
        id: "draft-1", bot_id: "bot-1", name: "Evening digest",
        prompt: "Summarize the news", schedule: { kind: "daily_at", time: "18:30" },
        created_at: NOW_S - 600,
      },
    ];
    createResponseJob = { ...SCHEDULE_JOB, id: "job-new", name: "Evening digest" };
    await renderRoutines();
    const text = container.textContent ?? "";
    expect(text).toContain("botPanel.routine.draftFromChat");
    expect(text).toContain("Evening digest");
    await click(buttonByText("botPanel.routine.draftReview"));
    expect(container.textContent).toContain("botPanel.routine.draftBanner");
    const nameInput = [...container.querySelectorAll<HTMLInputElement>("input")].find(
      (i) => i.placeholder === "botPanel.routine.namePlaceholder",
    );
    expect(nameInput?.value).toBe("Evening digest");
    const timeInput = container.querySelector<HTMLInputElement>('input[type="time"]');
    expect(timeInput?.value).toBe("18:30");
    await click(buttonByText("common.save"));
    expect(posted).toHaveLength(1);
    expect(posted[0]).toMatchObject({
      name: "Evening digest",
      prompt: "Summarize the news",
      schedule: { kind: "daily_at", time: "18:30" },
    });
    expect(draftDeleteCalls).toHaveLength(1);
    expect(draftDeleteCalls[0]).toContain("/routine-drafts/draft-1");
    expect(callOrder.indexOf("create")).toBeLessThan(callOrder.indexOf("delete-draft"));
    // Draft consumed: the card is gone after the refresh.
    expect(container.textContent).not.toContain("botPanel.routine.draftFromChat");
  });

  it("W3-10: Discard deletes the draft without creating anything", async () => {
    draftsFixture = [
      { id: "draft-9", bot_id: "bot-1", name: "Throwaway", prompt: "Do x", created_at: NOW_S - 60 },
    ];
    await renderRoutines();
    await click(buttonByText("botPanel.routine.draftDiscard"));
    expect(draftDeleteCalls).toHaveLength(1);
    expect(draftDeleteCalls[0]).toContain("/routine-drafts/draft-9");
    expect(posted).toHaveLength(0);
    expect(container.textContent).not.toContain("botPanel.routine.draftFromChat");
  });

  it("W3-11: an unmappable draft field is noted in the form banner", async () => {
    draftsFixture = [
      {
        id: "draft-2", bot_id: "bot-1", name: "Odd draft", prompt: "Do y",
        deliver_to: "telegram:-100", created_at: NOW_S - 60,
      },
    ];
    await renderRoutines();
    await click(buttonByText("botPanel.routine.draftReview"));
    expect(container.textContent).toContain("botPanel.routine.draftBanner");
    expect(container.textContent).toContain("botPanel.routine.draftUnmapped");
    // Cancel leaves the draft untouched.
    await click(buttonByText("common.cancel"));
    expect(draftDeleteCalls).toHaveLength(0);
    expect(container.textContent).toContain("botPanel.routine.draftFromChat");
  });

  it("W3-12: routineDraftSignal auto-opens the draft's prefilled form once", async () => {
    draftsFixture = [
      {
        id: "draft-1", bot_id: "bot-1", name: "Evening digest",
        prompt: "Summarize the news", schedule: { kind: "daily_at", time: "18:30" },
        created_at: NOW_S - 600,
      },
    ];
    await renderRoutines([], "draft-1");
    expect(container.textContent).toContain("botPanel.routine.draftBanner");
    const nameInput = [...container.querySelectorAll<HTMLInputElement>("input")].find(
      (i) => i.placeholder === "botPanel.routine.namePlaceholder",
    );
    expect(nameInput?.value).toBe("Evening digest");
  });
});

describe("BotRoutines Primary Bot P3 (tier-B team digest prefill)", () => {
  it("DG-01: the digest offer exists only on the primary's panel", async () => {
    await renderRoutines();
    expect(container.textContent).not.toContain("botPanel.routine.digestButton");
    await act(async () => root.unmount());
    container.remove();
    await renderRoutines([], null, false);
    expect(container.textContent).not.toContain("botPanel.routine.digestButton");
  });

  it("DG-02: the digest button opens the create form prefilled; Save posts the digest routine", async () => {
    createResponseJob = { ...SCHEDULE_JOB, id: "job-digest", name: "Team digest" };
    await renderRoutines([], null, true);
    await click(buttonByText("botPanel.routine.digestButton"));
    // Prefilled: name + prompt template from the locale strings
    // (this harness renders keys), schedule = daily at 08:00, and
    // NO draft banner — this is a fresh prefill, not a chat draft.
    expect(container.textContent).not.toContain("botPanel.routine.draftBanner");
    const nameInput = [...container.querySelectorAll<HTMLInputElement>("input")].find(
      (i) => i.placeholder === "botPanel.routine.namePlaceholder",
    );
    expect(nameInput?.value).toBe("botPanel.routine.digestName");
    const prompt = container.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="botPanel.routine.promptPlaceholder"]',
    );
    expect(prompt?.value).toBe("botPanel.routine.digestPrompt");
    const timeInput = container.querySelector<HTMLInputElement>('input[type="time"]');
    expect(timeInput?.value).toBe("08:00");
    await click(buttonByText("common.save"));
    expect(posted).toHaveLength(1);
    expect(posted[0]).toMatchObject({
      name: "botPanel.routine.digestName",
      prompt: "botPanel.routine.digestPrompt",
      schedule: { kind: "daily_at", time: "08:00" },
    });
    expect(posted[0].trigger).toBeUndefined();
  });

  it("DG-03: cancelling the prefilled form creates nothing", async () => {
    await renderRoutines([], null, true);
    await click(buttonByText("botPanel.routine.digestButton"));
    await click(buttonByText("common.cancel"));
    expect(posted).toHaveLength(0);
    // The offer is still there afterwards (nothing was consumed).
    expect(container.textContent).toContain("botPanel.routine.digestButton");
  });
});

/* ================= Location trigger: form behaviour ================= */

const LOCATION_JOB: CronJobView = {
  id: "job-loc",
  name: "Office arrival",
  prompt: "Start the standup notes",
  schedule: null,
  trigger: {
    kind: "location",
    place_name: "Office",
    lat: 21.027763,
    lon: 105.83416,
    radius_m: 200,
    on: "arrive",
  },
  rate_limit: RATE,
  enabled: true,
  next_run_at: 0,
  last_run_at: null,
};

async function flushAsync() {
  await act(async () => {
    await new Promise((r) => setTimeout(r, 0));
  });
}

function numberInputs(): HTMLInputElement[] {
  return [...container.querySelectorAll<HTMLInputElement>('input[type="number"]')];
}

async function openLocationForm() {
  await click(buttonByText("botPanel.routine.createButton"));
  await click(buttonByText("botPanel.routine.triggerLocation"));
}

describe("BotRoutines location form", () => {
  it("LOC-01: Use current location fills the fix (6dp); Save posts the location body with no schedule", async () => {
    createResponseJob = LOCATION_JOB;
    apiMocks.getOsLocation.mockResolvedValue({
      lat: 21.0277634,
      lon: 105.8341601,
      accuracy_m: 18,
    });
    await renderRoutines();
    await openLocationForm();
    const place = container.querySelector<HTMLInputElement>(
      'input[placeholder="botPanel.routine.locationPlacePlaceholder"]',
    );
    expect(place).not.toBeNull();
    setValue(place!, "Office");
    await click(buttonByText("botPanel.routine.locationUseCurrent"));
    await flushAsync();
    const [lat, lon, radius] = numberInputs();
    expect(lat.value).toBe("21.027763");
    expect(lon.value).toBe("105.83416");
    expect(radius.value).toBe("200");
    expect(container.textContent).not.toContain(
      "botPanel.routine.locationUseCurrentUnavailable",
    );
    const prompt = container.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="botPanel.routine.promptPlaceholder"]',
    );
    setValue(prompt!, "Start the standup notes");
    await click(buttonByText("common.save"));
    expect(posted).toHaveLength(1);
    expect(posted[0]).toEqual({
      prompt: "Start the standup notes",
      trigger: {
        kind: "location",
        place_name: "Office",
        lat: 21.027763,
        lon: 105.83416,
        radius_m: 200,
        on: "arrive",
      },
    });
    expect(posted[0]).not.toHaveProperty("schedule");
  });

  it("LOC-02: no OS fix shows the honest unavailable note and fills nothing", async () => {
    // beforeEach default: getOsLocation resolves null (outside
    // Tauri / OS refused).
    await renderRoutines();
    await openLocationForm();
    await click(buttonByText("botPanel.routine.locationUseCurrent"));
    await flushAsync();
    expect(container.textContent).toContain(
      "botPanel.routine.locationUseCurrentUnavailable",
    );
    const [lat, lon] = numberInputs();
    expect(lat.value).toBe("");
    expect(lon.value).toBe("");
  });

  it("LOC-03: invalid location values block Save and show the inline error", async () => {
    await renderRoutines();
    await openLocationForm();
    const place = container.querySelector<HTMLInputElement>(
      'input[placeholder="botPanel.routine.locationPlacePlaceholder"]',
    );
    setValue(place!, "Office");
    const prompt = container.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="botPanel.routine.promptPlaceholder"]',
    );
    setValue(prompt!, "Start the standup notes");
    const [lat, lon, radius] = numberInputs();
    // Latitude out of range.
    setValue(lat, "91");
    setValue(lon, "105.83416");
    expect(buttonByText("common.save").disabled).toBe(true);
    expect(container.textContent).toContain("botPanel.routine.locationInvalid");
    // Radius below the 50 m floor.
    setValue(lat, "21.027763");
    setValue(radius, "10");
    expect(buttonByText("common.save").disabled).toBe(true);
    expect(container.textContent).toContain("botPanel.routine.locationInvalid");
    // Blank place name.
    setValue(radius, "200");
    setValue(place!, "");
    expect(buttonByText("common.save").disabled).toBe(true);
    // Fixing everything re-enables Save and clears the error.
    setValue(place!, "Office");
    expect(buttonByText("common.save").disabled).toBe(false);
    expect(container.textContent).not.toContain("botPanel.routine.locationInvalid");
  });

  it("LOC-04: the leave direction posts on: leave", async () => {
    createResponseJob = LOCATION_JOB;
    await renderRoutines();
    await openLocationForm();
    const place = container.querySelector<HTMLInputElement>(
      'input[placeholder="botPanel.routine.locationPlacePlaceholder"]',
    );
    setValue(place!, "Office");
    const [lat, lon] = numberInputs();
    setValue(lat, "21.027763");
    setValue(lon, "105.83416");
    await click(buttonByText("botPanel.routine.locationOnLeave"));
    const prompt = container.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="botPanel.routine.promptPlaceholder"]',
    );
    setValue(prompt!, "Wrap up the day");
    await click(buttonByText("common.save"));
    expect(posted).toHaveLength(1);
    expect(posted[0].trigger).toMatchObject({ kind: "location", on: "leave" });
    expect(posted[0]).not.toHaveProperty("schedule");
  });

  it("LOC-05: a location draft review hydrates the form fields", async () => {
    draftsFixture = [
      {
        id: "draft-loc", bot_id: "bot-1", name: "Office arrival",
        prompt: "Start the standup notes",
        trigger: {
          kind: "location", place_name: "Office", lat: 21.027763,
          lon: 105.83416, radius_m: 350, on: "leave",
        },
        created_at: NOW_S - 60,
      },
    ];
    await renderRoutines();
    await click(buttonByText("botPanel.routine.draftReview"));
    const place = container.querySelector<HTMLInputElement>(
      'input[placeholder="botPanel.routine.locationPlacePlaceholder"]',
    );
    expect(place?.value).toBe("Office");
    const [lat, lon, radius] = numberInputs();
    expect(lat.value).toBe("21.027763");
    expect(lon.value).toBe("105.83416");
    expect(radius.value).toBe("350");
    const leaveChip = buttonByText("botPanel.routine.locationOnLeave");
    expect(leaveChip.className).toContain("is-active");
    expect(container.textContent).not.toContain("botPanel.routine.draftUnmapped");
  });

  it("LOC-06: the job list renders the location summary badge", async () => {
    listFixture = [LOCATION_JOB];
    await renderRoutines();
    expect(container.textContent).toContain("botPanel.routine.badgeLocation");
  });
});
