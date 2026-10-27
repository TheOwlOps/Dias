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
  initialPlanSessionState,
  normalizePlanStatus,
  parsePlanSteps,
  parseSessionPlanResponse,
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
  it("keeps every status of the union, blocked included", () => {
    expect(normalizePlanStatus("pending")).toBe("pending");
    expect(normalizePlanStatus("in_progress")).toBe("in_progress");
    expect(normalizePlanStatus("blocked")).toBe("blocked");
    expect(normalizePlanStatus("done")).toBe("done");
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
    expect(planProgress(steps)).toEqual({ done: 2, blocked: 0, total: 4 });
  });

  it("counts blocked separately from done", () => {
    const steps = [step("a", "done"), step("b", "blocked"), step("c", "blocked")];
    expect(planProgress(steps)).toEqual({ done: 1, blocked: 2, total: 3 });
  });

  it("is 0/0 for an empty plan", () => {
    expect(planProgress([])).toEqual({ done: 0, blocked: 0, total: 0 });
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
