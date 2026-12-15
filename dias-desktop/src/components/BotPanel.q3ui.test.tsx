/** @vitest-environment jsdom */
/**
 * Q3 UI wave — the four read-only visibility surfaces over records
 * the core already kept (Q3 audit, 2026-11-17):
 *
 * - BotWaitingParks: the durable park registry (park_questions in
 *   the approvals snapshot), filtered to the panel's bot.
 * - BotColdDms: the cold bot-to-bot DM inbox (GET /api/bot-dms),
 *   filtered to DMs this bot sent or received; a row opens the
 *   full record in a dialog.
 * - BotDeferredTickets: routine tickets the pump deferred (failed
 *   state + job + next attempt), with the defer reason localized.
 * - RoutineTranscript: the slice of the job's cron session inside
 *   one outcome's window — older runs of the same job stay out.
 *
 * Rendered without a LanguageProvider, so labels are i18n keys.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { getApiToken } from "../lib/api";
import {
  BotColdDms,
  BotDeferredTickets,
  BotWaitingParks,
  RoutineTranscript,
  type CronJobView,
} from "./BotPanel";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

const NOW = Math.floor(Date.now() / 1000);

let container: HTMLDivElement;
let root: Root;
let approvals: unknown = {};
let dms: unknown[] = [];
let tickets: unknown[] = [];
let sessionMessages: unknown[] = [];

function installFetch() {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: unknown) => {
      const u = String(url);
      if (u.includes("/api/approvals")) {
        return { ok: true, json: async () => approvals };
      }
      if (u.includes("/api/bot-dms")) {
        return { ok: true, json: async () => ({ ok: true, dms }) };
      }
      if (u.includes("/api/tickets")) {
        return { ok: true, json: async () => ({ ok: true, total: tickets.length, tickets }) };
      }
      if (u.includes("/api/sessions/")) {
        return { ok: true, json: async () => ({ messages: sessionMessages }) };
      }
      return { ok: true, json: async () => ({}) };
    }),
  );
}

beforeEach(async () => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  approvals = {};
  dms = [];
  tickets = [];
  sessionMessages = [];
  installFetch();
  // Warm the lazy Tauri import behind apiAuthHeaders (the
  // BotPanel.routines.test.tsx pattern).
  await getApiToken();
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

describe("BotWaitingParks (Q3 UI)", () => {
  it("renders only this bot's parks, with kind label and question text", async () => {
    approvals = {
      pending: [],
      park_questions: [
        {
          id: "pq_1",
          kind: "payment",
          bot_id: "bot-1",
          session_id: "botmsg_bot-1",
          tool: "stripe_charge",
          text: "Charge a card via Stripe — Pro plan (2500 USD)",
          created_at: NOW - 120,
          expires_at: NOW + 780,
        },
        {
          id: "pq_2",
          kind: "plan",
          bot_id: "bot-2",
          session_id: "botmsg_bot-2",
          tool: "update_plan",
          text: "Approve the plan?",
          created_at: NOW - 60,
          expires_at: NOW + 840,
        },
      ],
    };
    await act(async () => {
      root.render(<BotWaitingParks botId="bot-1" />);
    });
    const text = container.textContent ?? "";
    expect(text).toContain("botPanel.parks.title");
    expect(text).toContain("botPanel.parks.kindPayment");
    expect(text).toContain("Charge a card via Stripe — Pro plan (2500 USD)");
    expect(text).not.toContain("Approve the plan?");
  });

  it("shows the quiet empty note when nothing is waiting", async () => {
    approvals = { pending: [], park_questions: [] };
    await act(async () => {
      root.render(<BotWaitingParks botId="bot-1" />);
    });
    expect(container.textContent ?? "").toContain("botPanel.parks.empty");
  });
});

describe("BotColdDms (Q3 UI)", () => {
  const dm = {
    id: "dm_1",
    group_id: null,
    from_bot_id: "bot-1",
    from_bot_name: "Alpha",
    to_bot_id: "bot-2",
    to_bot_name: "Beta",
    task: "Check the deploy status",
    context: "Owner asked for a summary",
    reply: "Deploy is green",
    status: "replied",
    depth: 0,
    reply_to_msg_id: null,
    created_at: NOW - 300,
    ack_text: "On it",
  };

  it("lists DMs this bot took part in (either direction), not other bots'", async () => {
    dms = [
      dm,
      {
        ...dm,
        id: "dm_2",
        from_bot_id: "bot-3",
        from_bot_name: "Gamma",
        to_bot_id: "bot-9",
        to_bot_name: "Delta",
        task: "Unrelated task",
      },
    ];
    await act(async () => {
      root.render(<BotColdDms botId="bot-2" />);
    });
    const text = container.textContent ?? "";
    expect(text).toContain("botPanel.coldDms.title");
    expect(text).toContain("botPanel.coldDms.received");
    expect(text).toContain("Alpha");
    expect(text).toContain("Check the deploy status");
    expect(text).toContain("botPanel.coldDms.statusReplied");
    expect(text).not.toContain("Unrelated task");
  });

  it("a row opens the full record: context, reply and ack", async () => {
    dms = [dm];
    await act(async () => {
      root.render(<BotColdDms botId="bot-1" />);
    });
    const row = container.querySelector(".botpanel-dm-row") as HTMLButtonElement;
    expect(row).not.toBeNull();
    await act(async () => {
      row.click();
    });
    const text = container.textContent ?? "";
    expect(text).toContain("Owner asked for a summary");
    expect(text).toContain("Deploy is green");
    expect(text).toContain("On it");
  });

  it("renders a blocked refusal record: Blocked chip, note in the row, class + translated origin in the dialog", async () => {
    dms = [
      {
        ...dm,
        id: "dm_blocked",
        task: "",
        context: "",
        reply: null,
        status: "blocked",
        ack_text: null,
        block_class: "provider_key",
        block_origin: "routine",
      },
    ];
    await act(async () => {
      root.render(<BotColdDms botId="bot-1" />);
    });
    const row = container.querySelector(".botpanel-dm-row") as HTMLButtonElement;
    expect(row).not.toBeNull();
    const rowText = row.textContent ?? "";
    expect(rowText).toContain("botPanel.coldDms.statusBlocked");
    expect(rowText).toContain("botPanel.coldDms.blockedNote");
    const status = container.querySelector(".botpanel-dm-status");
    expect(status?.classList.contains("is-blocked")).toBe(true);
    await act(async () => {
      row.click();
    });
    const text = container.textContent ?? "";
    expect(text).toContain("botPanel.coldDms.blockedNote");
    expect(text).toContain("botPanel.coldDms.blockedClass");
    expect(text).toContain("provider_key");
    expect(text).toContain("botPanel.coldDms.blockedOrigin");
    expect(text).toContain("botPanel.coldDms.blockedOriginRoutine");
    // No empty Task field for a blocked record.
    expect(text).not.toContain("botPanel.coldDms.task");
  });

  it("shows the empty note when the bot has no cold DMs", async () => {
    dms = [];
    await act(async () => {
      root.render(<BotColdDms botId="bot-1" />);
    });
    expect(container.textContent ?? "").toContain("botPanel.coldDms.empty");
  });
});

describe("BotDeferredTickets (Q3 UI)", () => {
  const jobs: CronJobView[] = [
    {
      id: "job-9",
      name: "Deploy watcher",
      prompt: "Run the deploy checklist",
      schedule: null,
      enabled: true,
    },
  ];
  const deferred = {
    id: "tkt_d1",
    kind: "routine_webhook",
    state: "failed",
    bot_id: "bot-1",
    session_id: "cron_job-9",
    job_id: "job-9",
    trigger_source: "webhook",
    attempts: 1,
    next_attempt_at: NOW + 300,
    created_at: NOW - 60,
    updated_at: NOW - 60,
    history: [{ at: NOW - 60, note: "deferred_accept_mode_off" }],
  };

  it("renders the job name, the accept-off reason and the next try", async () => {
    tickets = [deferred];
    await act(async () => {
      root.render(<BotDeferredTickets botId="bot-1" jobs={jobs} />);
    });
    const text = container.textContent ?? "";
    expect(text).toContain("botPanel.routine.deferredTitle");
    expect(text).toContain("Deploy watcher");
    expect(text).toContain("botPanel.routine.deferredReasonAcceptOff");
    expect(text).toContain("botPanel.routine.deferredNext");
  });

  it("renders nothing when no ticket is deferred (quiet surface)", async () => {
    tickets = [
      { ...deferred, id: "tkt_done", state: "failed", job_id: null, next_attempt_at: null },
    ];
    await act(async () => {
      root.render(<BotDeferredTickets botId="bot-1" jobs={jobs} />);
    });
    expect(container.textContent ?? "").toBe("");
  });
});

describe("RoutineTranscript (Q3 UI)", () => {
  it("shows only the messages inside the run's window", async () => {
    sessionMessages = [
      { id: 1, role: "user", content: "OLDER RUN PROMPT", created_at: NOW - 3600 },
      { id: 2, role: "user", content: "THIS RUN PROMPT", created_at: NOW - 30 },
      { id: 3, role: "assistant", content: "THIS RUN REPLY", created_at: NOW - 5 },
    ];
    await act(async () => {
      root.render(
        <RoutineTranscript
          jobId="job-9"
          entry={{ at: NOW, status: "ok", duration_ms: 60_000 }}
        />,
      );
    });
    const text = container.textContent ?? "";
    expect(text).toContain("THIS RUN PROMPT");
    expect(text).toContain("THIS RUN REPLY");
    expect(text).not.toContain("OLDER RUN PROMPT");
    expect(text).toContain("botPanel.routine.transcriptPrompt");
    expect(text).toContain("botPanel.routine.transcriptReply");
  });

  it("shows the empty note when the run left no messages (busy/skipped)", async () => {
    sessionMessages = [];
    await act(async () => {
      root.render(
        <RoutineTranscript
          jobId="job-9"
          entry={{ at: NOW, status: "busy", duration_ms: 0 }}
        />,
      );
    });
    expect(container.textContent ?? "").toContain("botPanel.routine.transcriptEmpty");
  });
});
