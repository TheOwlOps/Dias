import { describe, expect, it } from "vitest";

import {
  GROUP_MAX_MEMBERS,
  GROUP_MIN_MEMBERS,
  groupWizardValidity,
} from "./groupWizard";

/**
 * Tests for lib/groupWizard groupWizardValidity — the pure validity rules
 * of NewGroupModal (components/BotGroupManager.tsx).
 *
 * Case ids (WZ-01..WZ-22) follow REPORT-tests-design.md §4a. W2 (Maus UI
 * census) collapsed the 4-step wizard into one dialog: the step input
 * and the per-step canProceed gate are gone, so WZ-13..WZ-18 and WZ-20
 * (which pinned step behavior) were retired with the wizard; the
 * remaining cases pin the same expressions and thresholds as before,
 * including the quirks: selected is never deduped (WZ-22) and >6 is
 * rejected by the pure function even though toggle() makes that state
 * unreachable (WZ-05).
 */

/** n distinct bot ids: ["b1".."bn"]. */
function sel(n: number): string[] {
  return Array.from({ length: n }, (_, i) => `b${i + 1}`);
}

/** Base valid input: name set, 3 members, chief is b2. */
const base = { name: "Team", selected: sel(3), chiefId: "b2" as string | null };

function validity(overrides: Partial<typeof base> = {}) {
  return groupWizardValidity({ ...base, ...overrides });
}

describe("lib/groupWizard groupWizardValidity members bounds", () => {
  it("WZ-01: empty selection is invalid, not at cap, chief invalid, cannot submit", () => {
    expect(validity({ selected: [] })).toEqual({
      membersValid: false,
      nameValid: true,
      chiefValid: false,
      atCap: false,
      canSubmit: false,
    });
  });

  it("WZ-02: 1 member is below the minimum even with a valid chief", () => {
    const v = validity({ selected: sel(1), chiefId: "b1" });
    expect(v.membersValid).toBe(false);
    expect(v.chiefValid).toBe(true);
    expect(v.canSubmit).toBe(false);
  });

  it("WZ-03: 2 members is exactly the minimum — whole object valid", () => {
    expect(GROUP_MIN_MEMBERS).toBe(2);
    expect(validity({ selected: sel(2), chiefId: "b1" })).toEqual({
      membersValid: true,
      nameValid: true,
      chiefValid: true,
      atCap: false,
      canSubmit: true,
    });
  });

  it("WZ-04: 6 members is exactly the maximum and is at cap", () => {
    expect(GROUP_MAX_MEMBERS).toBe(6);
    const v = validity({ selected: sel(6), chiefId: "b6" });
    expect(v.membersValid).toBe(true);
    expect(v.atCap).toBe(true);
  });

  it("WZ-05: 7 members is rejected by the pure function even though the UI cannot create it (pin)", () => {
    const v = validity({ selected: sel(7), chiefId: "b1" });
    expect(v.membersValid).toBe(false);
    expect(v.atCap).toBe(true);
    expect(v.canSubmit).toBe(false);
  });

  it("WZ-06: 5 members is not at cap", () => {
    expect(validity({ selected: sel(5) }).atCap).toBe(false);
  });
});

describe("lib/groupWizard groupWizardValidity name", () => {
  it("WZ-07: empty name is invalid and blocks submit", () => {
    const v = validity({ name: "" });
    expect(v.nameValid).toBe(false);
    expect(v.canSubmit).toBe(false);
  });

  it("WZ-08: whitespace-only name is invalid — trimmed before counting", () => {
    expect(validity({ name: "   " }).nameValid).toBe(false);
  });

  it("WZ-09: a name with surrounding spaces is valid", () => {
    expect(validity({ name: " Team " }).nameValid).toBe(true);
  });
});

describe("lib/groupWizard groupWizardValidity chief", () => {
  it("WZ-10: null chief is invalid and blocks submit even when members/name are valid", () => {
    const v = validity({ chiefId: null });
    expect(v.chiefValid).toBe(false);
    expect(v.canSubmit).toBe(false);
  });

  it("WZ-11: a chief who is a selected member is valid", () => {
    expect(validity({ chiefId: "b3" }).chiefValid).toBe(true);
  });

  it("WZ-12: a stale chief outside the selection is invalid", () => {
    expect(validity({ chiefId: "b-gone" }).chiefValid).toBe(false);
  });
});

describe("lib/groupWizard groupWizardValidity canSubmit", () => {
  it("WZ-19: base input can submit", () => {
    expect(validity().canSubmit).toBe(true);
  });

  it("WZ-21: breaking exactly one of members/name/chief blocks submit", () => {
    expect(
      validity({ selected: sel(1), chiefId: "b1" }).canSubmit,
    ).toBe(false);
    expect(validity({ name: "" }).canSubmit).toBe(false);
    expect(validity({ chiefId: null }).canSubmit).toBe(false);
  });
});

describe("lib/groupWizard groupWizardValidity quirks", () => {
  it("WZ-22: duplicate ids are not deduped — raw length counts toward the minimum (pin)", () => {
    const v = validity({ selected: ["b1", "b1"], chiefId: "b1" });
    expect(v.membersValid).toBe(true);
  });
});
