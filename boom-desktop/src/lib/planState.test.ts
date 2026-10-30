/**
 * Tests for the plan-state helpers (lib/planState.ts) behind the
 * ChatView plan card. These pin the three tour bugs:
 *  1. the progress counter must derive from the step statuses;
 *  2. a new plan replaces the old one and a plan-free turn must not
 *     re-attach an earlier plan (stale cards stacking up);
 *  3. switching sessions clears the previous session's plan, and a
 *     "blocked" step status must survive parsing instead of being
 *     rewritten to "pending" (or leaking into the next session).
 */
import { describe, expect, it } from "vitest";
import type { PlanStep } from "./types";
import {
  applyLoadedPlan,
  applyPublishedPlan,
  beginPlanTurn,
  currentStepNumber,
  formatElapsedClock,
  initialPlanSessionState,
  normalizePlanStatus,
  parsePlanSteps,
  parseSessionPlanResponse,
  planAllResolved,
  planProgress,
  planToAttach,
  switchPlanSession,
  type PlanSessionState,
} from "./planState";

const step = (text: string, status: PlanStep["status"]): PlanStep => ({
  text,
  status,
});

describe("normalizePlanStatus", () => {
  it("keeps every status of the union, blocked and failed included", () => {
    expect(normalizePlanStatus("pending")).toBe("pending");
    expect(normalizePlanStatus("in_progress")).toBe("in_progress");
    expect(normalizePlanStatus("blocked")).toBe("blocked");
    expect(normalizePlanStatus("done")).toBe("done");
    expect(normalizePlanStatus("failed")).toBe("failed");
  });

  it("coerces unknown or missing statuses to pending", () => {
    expect(normalizePlanStatus("completed")).toBe("pending");
    expect(normalizePlanStatus("")).toBe("pending");
    expect(normalizePlanStatus(undefined)).toBe("pending");
    expect(normalizePlanStatus(3)).toBe("pending");
  });
});

describe("parsePlanSteps", () => {
  it("preserves blocked and done statuses from the wire", () => {
    const parsed = parsePlanSteps([
      { text: "Research", status: "done" },
      { text: "Wait for API key", status: "blocked" },
      { text: "Ship", status: "in_progress" },
    ]);
    expect(parsed).toEqual([
      { text: "Research", status: "done" },
      { text: "Wait for API key", status: "blocked" },
      { text: "Ship", status: "in_progress" },
    ]);
  });

  it("preserves the failed status and the recorded error (outcome regression)", () => {
    // Before the outcome pass the parser kept only text+status, so a
    // step the harness had settled as failed rendered as a pending
    // hollow circle and its reason never reached the card at all.
    const parsed = parsePlanSteps([
      { text: "Search shops", status: "failed", error: "web_fetch: HTTP 403" },
      { text: "Compare", status: "blocked", error: "needs an API key" },
      { text: "Draft", status: "in_progress", error: "web_search: timeout" },
      { text: "Ship", status: "done", error: "" },
    ]);
    expect(parsed).toEqual([
      { text: "Search shops", status: "failed", error: "web_fetch: HTTP 403" },
      { text: "Compare", status: "blocked", error: "needs an API key" },
      { text: "Draft", status: "in_progress", error: "web_search: timeout" },
      { text: "Ship", status: "done" },
    ]);
  });

  it("drops non-record entries and empty texts; unknown status becomes pending", () => {
    expect(
      parsePlanSteps([
        null,
        "nope",
        { status: "done" },
        { text: "", status: "done" },
        { text: "Real step", status: "weird" },
      ]),
    ).toEqual([{ text: "Real step", status: "pending" }]);
  });

  it("returns null for non-arrays and for arrays with no usable steps", () => {
    expect(parsePlanSteps(undefined)).toBeNull();
    expect(parsePlanSteps({ steps: [] })).toBeNull();
    expect(parsePlanSteps([])).toBeNull();
    expect(parsePlanSteps([{ text: "" }])).toBeNull();
  });
});

describe("parseSessionPlanResponse", () => {
  it("reads plan.steps and keeps blocked/done (restore-path regression)", () => {
    // The old inline parser in getSessionPlan whitelisted only
    // in_progress/done and rewrote "blocked" to "pending".
    const body = {
      ok: true,
      session_id: "botmsg_b1",
      plan: {
        steps: [
          { text: "A", status: "done" },
          { text: "B", status: "blocked" },
        ],
        updated_at: 123,
      },
    };
    expect(parseSessionPlanResponse(body)).toEqual([
      { text: "A", status: "done" },
      { text: "B", status: "blocked" },
    ]);
  });

  it("returns null when there is no plan", () => {
    expect(parseSessionPlanResponse({ ok: true, plan: null })).toBeNull();
    expect(parseSessionPlanResponse({})).toBeNull();
    expect(parseSessionPlanResponse(null)).toBeNull();
  });
});

describe("planProgress", () => {
  it("derives done/total from the actual step statuses", () => {
    const steps = [
      step("a", "done"),
      step("b", "done"),
      step("c", "in_progress"),
      step("d", "pending"),
    ];
    expect(planProgress(steps)).toEqual({ done: 2, blocked: 0, failed: 0, total: 4 });
  });

  it("counts blocked separately from done", () => {
    const steps = [step("a", "done"), step("b", "blocked"), step("c", "blocked")];
    expect(planProgress(steps)).toEqual({ done: 1, blocked: 2, failed: 0, total: 3 });
  });

  it("counts failed separately — done means SUCCEEDED only", () => {
    const steps = [step("a", "done"), step("b", "failed"), step("c", "failed")];
    expect(planProgress(steps)).toEqual({ done: 1, blocked: 0, failed: 2, total: 3 });
  });

  it("is 0/0 for an empty plan", () => {
    expect(planProgress([])).toEqual({ done: 0, blocked: 0, failed: 0, total: 0 });
  });
});

describe("formatElapsedClock", () => {
  it("formats sub-minute durations as 0:ss with zero-padded seconds", () => {
    expect(formatElapsedClock(0)).toBe("0:00");
    expect(formatElapsedClock(7_000)).toBe("0:07");
    expect(formatElapsedClock(59_000)).toBe("0:59");
  });

  it("formats minutes and seconds as m:ss", () => {
    expect(formatElapsedClock(72_000)).toBe("1:12");
    expect(formatElapsedClock(723_000)).toBe("12:03");
  });

  it("overflows minutes past 59 instead of switching to an hours form", () => {
    expect(formatElapsedClock(3_723_000)).toBe("62:03");
    expect(formatElapsedClock(4_323_000)).toBe("72:03");
  });

  it("floors sub-second remainders and clamps negatives to 0:00", () => {
    expect(formatElapsedClock(7_999)).toBe("0:07");
    expect(formatElapsedClock(-5_000)).toBe("0:00");
  });
});

describe("currentStepNumber", () => {
  it("points at the in-progress step", () => {
    const steps = [
      step("a", "done"),
      step("b", "in_progress"),
      step("c", "pending"),
    ];
    expect(currentStepNumber(steps)).toBe(2);
  });

  it("prefers in_progress over an earlier pending step", () => {
    const steps = [
      step("a", "pending"),
      step("b", "done"),
      step("c", "in_progress"),
    ];
    expect(currentStepNumber(steps)).toBe(3);
  });

  it("falls back to the first pending or blocked step when none is in progress", () => {
    expect(
      currentStepNumber([step("a", "done"), step("b", "pending")]),
    ).toBe(2);
    expect(
      currentStepNumber([step("a", "done"), step("b", "blocked")]),
    ).toBe(2);
    expect(currentStepNumber([step("a", "blocked")])).toBe(1);
  });

  it("returns the total when every step is done, and 0 for an empty plan", () => {
    expect(currentStepNumber([step("a", "done"), step("b", "done")])).toBe(2);
    expect(currentStepNumber([])).toBe(0);
  });
});

describe("planAllResolved", () => {
  it("is true when every step is done", () => {
    expect(planAllResolved([step("a", "done"), step("b", "done")])).toBe(true);
  });

  it("treats blocked as resolved (terminal) — the summary names it separately", () => {
    expect(planAllResolved([step("a", "done"), step("b", "blocked")])).toBe(
      true,
    );
  });

  it("is false while any step is pending or in_progress", () => {
    expect(planAllResolved([step("a", "done"), step("b", "pending")])).toBe(
      false,
    );
    expect(
      planAllResolved([step("a", "done"), step("b", "in_progress")]),
    ).toBe(false);
  });

  it("is true for an empty plan", () => {
    expect(planAllResolved([])).toBe(true);
  });
});

describe("plan session lifecycle", () => {
  const loaded: PlanSessionState = {
    sessionKey: "botmsg_b1",
    steps: [step("old", "blocked")],
    turnSteps: null,
  };

  it("a published plan replaces the previous one wholesale (no stacking)", () => {
    const next = [step("new 1", "in_progress"), step("new 2", "pending")];
    const s = applyPublishedPlan(loaded, next);
    expect(s.steps).toEqual(next);
    expect(s.turnSteps).toEqual(next);
    expect(s.steps?.some((x) => x.text === "old")).toBe(false);
  });

  it("switching sessions clears the previous session's plan, blocked included", () => {
    const s = switchPlanSession(loaded, "botmsg_b2");
    expect(s).toEqual({ sessionKey: "botmsg_b2", steps: null, turnSteps: null });
  });

  it("switching to no session (null key) also clears", () => {
    const s = switchPlanSession(loaded, null);
    expect(s.steps).toBeNull();
    expect(s.turnSteps).toBeNull();
  });

  it("switchPlanSession with the same key is a no-op (same reference)", () => {
    expect(switchPlanSession(loaded, "botmsg_b1")).toBe(loaded);
  });

  it("a stale load for a previous session is ignored; a load for the current session applies", () => {
    const switched = switchPlanSession(loaded, "botmsg_b2");
    const stale = applyLoadedPlan(switched, "botmsg_b1", [step("stale", "done")]);
    expect(stale.steps).toBeNull();
    const fresh = applyLoadedPlan(switched, "botmsg_b2", [step("fresh", "done")]);
    expect(fresh.steps).toEqual([step("fresh", "done")]);
    // A null load (session has no plan) clears the card.
    expect(applyLoadedPlan(fresh, "botmsg_b2", null).steps).toBeNull();
  });

  it("a plan-free turn attaches nothing, even when the session has a plan", () => {
    // Turn 1 publishes a plan; turn 2 publishes none. Without the
    // beginPlanTurn reset, turn 2's reply would re-attach turn 1's
    // plan (the stacking bug).
    let s: PlanSessionState = { ...initialPlanSessionState, sessionKey: "s1" };
    s = applyPublishedPlan(s, [step("t1", "done")]);
    expect(planToAttach(s)).toEqual([step("t1", "done")]);
    s = beginPlanTurn(s);
    expect(planToAttach(s)).toBeUndefined();
    // The pinned session plan itself survives the turn boundary.
    expect(s.steps).toEqual([step("t1", "done")]);
  });

  it("a plan published mid-turn is attachable at that turn's end", () => {
    let s = beginPlanTurn(loaded);
    s = applyPublishedPlan(s, [step("now", "in_progress")]);
    expect(planToAttach(s)).toEqual([step("now", "in_progress")]);
  });
});
