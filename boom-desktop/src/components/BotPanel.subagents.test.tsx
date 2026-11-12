/** @vitest-environment jsdom */
/**
 * Subagent jobs section (subagent design W3) — UI contract tests.
 *
 * The fixture IS the core contract of GET /api/bots/{id}/subagent-jobs:
 * job rows carry the status_json shape (subagent_id, status, task
 * digest, started_at/finished_at in unix seconds) plus the finished
 * job's result contract inlined as `report` (status, summary,
 * evidence[{claim, verified}], errors).
 *
 * Rendered without a LanguageProvider, so labels assert as i18n keys.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import { BotSubagents } from "./BotPanel";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

const DONE_JOB = {
  subagent_id: "subjob_1",
  status: "done",
  task: "Audit the deployment log file end to end",
  started_at: 1000,
  finished_at: 1065,
  report: {
    status: "completed",
    summary: "Audited 42 log files; 3 anomalies found.",
    evidence: [
      { claim: "report written to docs/audit.md", verified: true },
      { claim: "all services healthy", verified: false },
      { claim: "latency looked fine", verified: null },
    ],
    errors: [],
  },
};

const RUNNING_JOB = {
  subagent_id: "subjob_2",
  status: "running",
  task: "Keep re-reading the spin file until told to stop",
  started_at: 2000,
};

let jobsFixture: unknown[] = [];

function installFetch() {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: unknown) => {
      const u = String(url);
      if (u.includes("/subagent-jobs")) {
        return {
          ok: true,
          status: 200,
          json: async () => ({ bot_id: "bot-1", jobs: jobsFixture }),
        };
      }
      throw new Error(`unexpected fetch ${u}`);
    }),
  );
}

let container: HTMLDivElement;
let root: Root;

async function renderSection() {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => {
    root.render(<BotSubagents botId="bot-1" />);
  });
  // The section's load chain (auth headers → fetch → parse) takes
  // more than one microtask round; flush again so assertions see
  // the settled state, not the loading line.
  await act(async () => {});
}

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
  vi.unstubAllGlobals();
});

describe("BotSubagents", () => {
  it("shows the empty state when the bot never delegated", async () => {
    jobsFixture = [];
    installFetch();
    await renderSection();
    expect(container.textContent).toContain("botPanel.subagents.title");
    expect(container.textContent).toContain("botPanel.subagents.empty");
  });

  it("renders job rows with status and duration, and expands the contract", async () => {
    jobsFixture = [DONE_JOB, RUNNING_JOB];
    installFetch();
    await renderSection();

    const text = container.textContent ?? "";
    expect(text).toContain("Audit the deployment log file end to end");
    expect(text).toContain("botPanel.subagents.statusDone");
    // 1065 - 1000 = 65s → "1m 5s"
    expect(text).toContain("1m 5s");
    expect(text).toContain("Keep re-reading the spin file until told to stop");
    expect(text).toContain("botPanel.subagents.statusRunning");
    // The contract stays collapsed until the owner opens the row.
    expect(text).not.toContain("Audited 42 log files");

    const head = Array.from(container.querySelectorAll("button")).find((b) =>
      b.textContent?.includes("Audit the deployment log"),
    );
    expect(head).toBeTruthy();
    await act(async () => {
      head!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });

    const open = container.textContent ?? "";
    expect(open).toContain("Audited 42 log files; 3 anomalies found.");
    expect(open).toContain("✓ report written to docs/audit.md");
    expect(open).toContain("botPanel.subagents.evidenceVerified");
    expect(open).toContain("✗ all services healthy");
    expect(open).toContain("latency looked fine");
  });
});
