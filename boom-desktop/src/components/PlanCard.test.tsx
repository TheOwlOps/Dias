/**
 * SSR tests for PlanCard (components/PlanCard.tsx), following the
 * DmStatusPill.test.tsx pattern: vitest runs in plain node, so the
 * component is rendered with `renderToStaticMarkup` and asserted on
 * the HTML string. Rendered bare, the LanguageContext default `t`
 * returns the i18n key itself (no interpolation), so the progress
 * label shows as `chat.planProgress` and the blocked suffix as
 * `chat.planBlockedCount` — the numeric derivation itself is pinned
 * by the planProgress tests in lib/planState.test.ts.
 */
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { PlanStep } from "../lib/types";
import { PlanCard } from "./PlanCard";

function render(steps: PlanStep[]): string {
  return renderToStaticMarkup(<PlanCard steps={steps} />);
}

describe("PlanCard", () => {
  it("renders each step with its status class, done included", () => {
    const html = render([
      { text: "Research", status: "done" },
      { text: "Draft", status: "in_progress" },
      { text: "Ship", status: "pending" },
    ]);
    expect(html).toContain('class="plan-step plan-step-done"');
    expect(html).toContain('class="plan-step plan-step-in_progress"');
    expect(html).toContain('class="plan-step plan-step-pending"');
    expect(html).toContain("Research");
    // No blocked steps -> no blocked suffix in the progress label.
    expect(html).not.toContain("chat.planBlockedCount");
  });

  it("renders a blocked step with its own class/icon and a blocked count label", () => {
    const html = render([
      { text: "Research", status: "done" },
      { text: "Needs an API key", status: "blocked" },
    ]);
    expect(html).toContain('class="plan-step plan-step-blocked"');
    expect(html).toContain("Needs an API key");
    // The header progress gains the localized blocked-count suffix
    // (key form under the default test translator) instead of leaking
    // the raw status string as a text label.
    expect(html).toContain("chat.planBlockedCount");
    expect(html).toContain("<svg");
  });

  it("renders nothing for an empty plan", () => {
    expect(render([])).toBe("");
  });
});
