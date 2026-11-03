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
  routineRateLimitText,
  routineTriggerSummary,
  routineWebhookUrl,
  type CronJobView,
  type RoutineCreateInput,
} from "./BotPanel";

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

function installFetch() {
  posted = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: unknown, opts?: { method?: string; body?: string }) => {
      const u = String(url);
      if (u.includes("/crons") && opts?.method === "POST") {
        posted.push(JSON.parse(opts.body ?? "{}") as PostedBody);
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

async function renderRoutines(channels: string[] = []) {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root.render(<BotRoutines botId="bot-1" channels={channels} />);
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
    expect(block!.textContent).toContain("X-Boom-Webhook-Secret");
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
