/**
 * Pure-function tests for the Wave 1 status whisper derivation.
 *
 * The honesty contract under test: the whisper may only claim an
 * activity the bot is REALLY doing right now —
 *   plan step (verbatim) > current tool (Wave 0 approval taxonomy /
 *   structured narration label) > generic phrase (flagged
 *   `specific: false` so the render layer delays it).
 * A finished tool call (its result already landed) must never be
 * presented as still running.
 */
import { describe, expect, it } from "vitest";
import { interpolate, type TranslateParams } from "../lib/language";
import type { ThoughtStep } from "../lib/types";
import { deriveWhisper, toolNameFromDetail } from "./statusWhisper";

const DICT: Record<string, string> = {
  "chat.whisperWorking": "Working on it…",
  "chat.phase_searching": "Searching",
  "chat.phase_writing": "Writing",
  "chat.whisperSubagent": "Delegating: {task}…",
  "chat.whisperSubagentDone": "Subagent finished — {outcome}",
  "chat.narration_search": "Searching {object}…",
  "chat.narration_fetch": "Reading {object}…",
  "chat.narration_browse": "Opening {object}…",
  "approvals.actionShell": "Run a command",
  "approvals.actionFileWrite": "Write a file",
  "approvals.actionOutboundSend": "Send a message",
  "approvals.brokerTitle": "Approval needed",
};

function t(key: string, params?: TranslateParams): string {
  return interpolate(DICT[key] ?? key, params);
}

const step = (over: Partial<ThoughtStep>): ThoughtStep => ({
  phase: "thinking",
  atMs: 0,
  ...over,
});

describe("toolNameFromDetail", () => {
  it("takes the head before the arg summary", () => {
    expect(toolNameFromDetail("shell_run · echo hi")).toBe("shell_run");
  });
  it("strips the :error marker", () => {
    expect(toolNameFromDetail("web_search:error")).toBe("web_search");
  });
  it("handles a bare tool name and missing detail", () => {
    expect(toolNameFromDetail("read_file")).toBe("read_file");
    expect(toolNameFromDetail(undefined)).toBeNull();
    expect(toolNameFromDetail("")).toBeNull();
  });
});

describe("deriveWhisper", () => {
  it("tier 1: the in-progress plan step speaks verbatim, ahead of any tool", () => {
    const w = deriveWhisper(
      {
        plan: [
          { text: "Research options", status: "done" },
          { text: "Compare prices on Tmall", status: "in_progress" },
          { text: "Summarize", status: "pending" },
        ],
        steps: [step({ phase: "tool_call", detail: "shell_run · echo hi" })],
      },
      t,
    );
    expect(w).toEqual({ text: "Compare prices on Tmall", specific: true });
  });

  it("tier 1: a plan with no in-progress step does not claim one", () => {
    const w = deriveWhisper(
      {
        plan: [{ text: "Research options", status: "done" }],
        steps: [step({ phase: "thinking" })],
      },
      t,
    );
    expect(w).toEqual({ text: "Working on it…", specific: false });
  });

  it("tier 2: a search step with a sanitized host uses the narration label", () => {
    const w = deriveWhisper(
      { steps: [step({ phase: "searching", kind: "search", object: "example.com", detail: "web_search · rust" })] },
      t,
    );
    expect(w).toEqual({ text: "Searching example.com…", specific: true });
  });

  it("tier 2: a broker-classified tool uses the approval taxonomy phrase", () => {
    const w = deriveWhisper(
      { steps: [step({ phase: "tool_call", detail: "shell_run · echo hi" })] },
      t,
    );
    expect(w).toEqual({ text: "Run a command…", specific: true });
  });

  it("tier 2: an outbound send tool maps through the same taxonomy", () => {
    const w = deriveWhisper(
      { steps: [step({ phase: "tool_call", detail: "telegram_send · hello" })] },
      t,
    );
    expect(w).toEqual({ text: "Send a message…", specific: true });
  });

  it("tier 2: a searching phase without a host still honestly says Searching", () => {
    const w = deriveWhisper(
      { steps: [step({ phase: "searching", detail: "web_search · rust version" })] },
      t,
    );
    expect(w).toEqual({ text: "Searching…", specific: true });
  });

  it("tier 2: a tool with no human label falls to the generic phrase", () => {
    const w = deriveWhisper(
      { steps: [step({ phase: "tool_call", detail: "memory_search · cats" })] },
      t,
    );
    expect(w).toEqual({ text: "Working on it…", specific: false });
  });

  it("honesty: a tool whose result already landed is NOT claimed as running", () => {
    const w = deriveWhisper(
      {
        steps: [
          step({ phase: "tool_call", detail: "shell_run · echo hi" }),
          step({ phase: "tool_result", detail: "shell_run" }),
        ],
      },
      t,
    );
    expect(w).toEqual({ text: "Working on it…", specific: false });
  });

  it("writing phase is real activity and shows immediately", () => {
    const w = deriveWhisper(
      { steps: [step({ phase: "writing" })], phase: "writing" },
      t,
    );
    expect(w).toEqual({ text: "Writing…", specific: true });
  });

  it("subagent phase: the delegation digest speaks, specifically", () => {
    const w = deriveWhisper(
      { steps: [step({ phase: "subagent", detail: "Audit the deployment log" })] },
      t,
    );
    expect(w).toEqual({
      text: "Delegating: Audit the deployment log…",
      specific: true,
    });
  });

  it("subagent_done phase: the contract outcome line speaks", () => {
    const w = deriveWhisper(
      {
        steps: [
          step({ phase: "subagent_done", detail: "completed: 7 widgets counted" }),
        ],
      },
      t,
    );
    expect(w).toEqual({
      text: "Subagent finished — completed: 7 widgets counted",
      specific: true,
    });
  });

  it("a later step supersedes the delegation whisper", () => {
    const w = deriveWhisper(
      {
        steps: [
          step({ phase: "subagent", detail: "Audit the deployment log" }),
          step({ phase: "writing" }),
        ],
        phase: "writing",
      },
      t,
    );
    expect(w).toEqual({ text: "Writing…", specific: true });
  });

  it("pure reasoning is generic (delayed by the render layer)", () => {
    const w = deriveWhisper({ steps: [step({ phase: "thinking" })] }, t);
    expect(w).toEqual({ text: "Working on it…", specific: false });
  });

  it("no activity at all is generic", () => {
    expect(deriveWhisper({}, t)).toEqual({
      text: "Working on it…",
      specific: false,
    });
  });
});
