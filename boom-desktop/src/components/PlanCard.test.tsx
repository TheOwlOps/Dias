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

type PlanCardProps = {
  compact?: boolean;
  live?: boolean;
  elapsedMs?: number;
  stalled?: boolean;
  turnMs?: number;
  collapsibleSummary?: boolean;
};

function render(steps: PlanStep[], props: PlanCardProps = {}): string {
  return renderToStaticMarkup(<PlanCard steps={steps} {...props} />);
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

  it("marks a blocked step with a text chip, not color alone", () => {
    const html = render([
      { text: "Research", status: "done" },
      { text: "Needs an API key", status: "blocked" },
    ]);
    expect(html).toContain('class="plan-step-blocked-chip"');
    expect(html).toContain("chat.planBlockedStep");
  });

  it("live header names the current step instead of the done counter", () => {
    const html = render(
      [
        { text: "Research", status: "done" },
        { text: "Draft", status: "in_progress" },
        { text: "Ship", status: "pending" },
      ],
      { live: true },
    );
    // Under the default test translator the key stands in for
    // "Step {n} of {m}"; the n/m derivation is pinned by the
    // currentStepNumber tests in lib/planState.test.ts.
    expect(html).toContain("chat.planCurrentStep");
    expect(html).not.toContain("chat.planProgress");
  });

  it("live header appends the elapsed clock only once the turn passes 10s", () => {
    const steps: PlanStep[] = [
      { text: "Research", status: "done" },
      { text: "Draft", status: "in_progress" },
    ];
    const long = render(steps, { live: true, elapsedMs: 42_000 });
    expect(long).toContain("· 0:42");
    const short = render(steps, { live: true, elapsedMs: 5_000 });
    expect(short).not.toContain("0:05");
    // Non-live cards never gain the current-step header or the clock.
    const settled = render(steps, { elapsedMs: 42_000 });
    expect(settled).toContain("chat.planProgress");
    expect(settled).not.toContain("chat.planCurrentStep");
  });

  it("a settled (non-live) card never spins its in_progress step", () => {
    const steps: PlanStep[] = [
      { text: "Draft", status: "in_progress" },
      { text: "Ship", status: "pending" },
    ];
    const settled = render(steps);
    expect(settled).toContain('class="plan-step plan-step-in_progress"');
    expect(settled).not.toContain("thoughts-spin");
    // The same plan while live does spin.
    expect(render(steps, { live: true })).toContain("thoughts-spin");
  });

  it("flags the in-progress step and renders a stall note when stalled", () => {
    const steps: PlanStep[] = [
      { text: "Research", status: "done" },
      { text: "Draft", status: "in_progress" },
    ];
    const html = render(steps, {
      live: true,
      stalled: true,
      elapsedMs: 75_000,
    });
    expect(html).toContain(
      'class="plan-step plan-step-in_progress plan-step-stalled"',
    );
    expect(html).toContain('class="plan-step-stall-note"');
    expect(html).toContain("chat.stallWaiting");
    // Without the flag the same plan renders plainly.
    const calm = render(steps, { live: true, elapsedMs: 75_000 });
    expect(calm).not.toContain("plan-step-stalled");
    expect(calm).not.toContain("chat.stallWaiting");
  });

  it("collapses a finished >10s plan to a one-line summary button", () => {
    const html = render(
      [
        { text: "Research", status: "done" },
        { text: "Ship", status: "done" },
      ],
      { collapsibleSummary: true, turnMs: 45_000 },
    );
    expect(html).toContain("<button");
    expect(html).toContain('aria-expanded="false"');
    expect(html).toContain("chat.planSummaryLine");
    // The step list is gone while collapsed.
    expect(html).not.toContain("plan-card-steps");
    expect(html).not.toContain("Research");
    expect(html).not.toContain("chat.planBlockedCount");
  });

  it("summary line names the blocked count when a resolved plan has blocked steps", () => {
    const html = render(
      [
        { text: "Research", status: "done" },
        { text: "Needs an API key", status: "blocked" },
      ],
      { collapsibleSummary: true, turnMs: 20_000 },
    );
    expect(html).toContain("chat.planSummaryLine");
    expect(html).toContain("chat.planBlockedCount");
    expect(html).not.toContain("plan-card-steps");
  });

  it("renders a failed step with its own class, a chip, its reason and a failed count", () => {
    const html = render([
      { text: "Research", status: "done" },
      {
        text: "Search shops",
        status: "failed",
        error: "web_fetch: HTTP 403 from tmall.com",
      },
      { text: "Report", status: "done" },
    ]);
    expect(html).toContain('class="plan-step plan-step-failed plan-step-has-reason"');
    expect(html).toContain('class="plan-step-failed-chip"');
    expect(html).toContain("chat.planFailedStep");
    // The rendered reason is the plain-language outcome line for
    // the error's signature (403 -> not allowed); the raw tool
    // error survives ONLY in the reason's tooltip, and the header
    // counts the failure separately from the done count.
    expect(html).toContain('class="plan-step-reason"');
    const reasonSpan = html.match(
      /<span class="plan-step-reason" title="([^"]*)">([^<]*)<\/span>/,
    );
    expect(reasonSpan?.[2]).toBe("chat.planFailNotAllowed");
    expect(reasonSpan?.[1]).toBe("web_fetch: HTTP 403 from tmall.com");
    expect(html).toContain("chat.planFailedCount");
  });

  it("renders the recorded reason under blocked and in-progress steps", () => {
    const html = render([
      { text: "Compare", status: "blocked", error: "needs an API key" },
      { text: "Search", status: "in_progress", error: "web_search: timeout" },
    ]);
    // Blocked steps keep the model's own prose verbatim — it was
    // written for the user, not leaked from a tool.
    expect(html).toContain("needs an API key");
    // The harness's failure note on the step being worked on is
    // visible live, not only after the turn settles — as a mapped
    // outcome line, with the raw note only in the tooltip.
    const reasonSpan = html.match(
      /<span class="plan-step-reason" title="web_search: timeout">([^<]*)<\/span>/,
    );
    expect(reasonSpan?.[1]).toBe("chat.planFailTimeout");
    expect(html).toContain('class="plan-step plan-step-in_progress plan-step-has-reason"');
  });

  it("maps the audit's raw timeout example to the timeout line, never rendering it", () => {
    const raw =
      "web_search: Error: Tool 'web_search' failed — network timeout after 30s";
    const html = render([
      { text: "Search", status: "failed", error: raw },
    ]);
    const reasonSpan = html.match(
      /<span class="plan-step-reason" title="([^"]*)">([^<]*)<\/span>/,
    );
    expect(reasonSpan?.[2]).toBe("chat.planFailTimeout");
    // The tooltip carries the raw record (HTML-escaped by React).
    expect(reasonSpan?.[1]).toBe(raw.replace(/'/g, "&#x27;"));
  });

  it("renders the settle-blocked step with the localized turn-ended line", () => {
    const settle = "Lượt trả lời kết thúc trước khi bước này hoàn thành";
    const html = render([
      { text: "Search", status: "blocked", error: settle },
    ]);
    const reasonSpan = html.match(
      /<span class="plan-step-reason" title="([^"]*)">([^<]*)<\/span>/,
    );
    // Core's hard-coded Vietnamese settle sentence is localized
    // like everything else on the card; the raw record stays in
    // the tooltip.
    expect(reasonSpan?.[2]).toBe("chat.planBlockedTurnEnded");
    expect(reasonSpan?.[1]).toBe(settle);
  });

  it("never shows a leftover reason on a done step", () => {
    const html = render([
      { text: "Search", status: "done", error: "web_search: timeout" },
    ]);
    expect(html).not.toContain("plan-step-reason");
    expect(html).not.toContain("web_search: timeout");
  });

  it("step titles carry the full text as a tooltip (CSS clamps the visible lines)", () => {
    const long = "A very long step title that the layout will clamp";
    const html = render([{ text: long, status: "pending" }]);
    expect(html).toContain(`title="${long}"`);
  });

  it("summary line names the failed count when a resolved plan has failed steps", () => {
    const html = render(
      [
        { text: "Research", status: "done" },
        { text: "Search shops", status: "failed", error: "web_fetch: HTTP 403" },
      ],
      { collapsibleSummary: true, turnMs: 20_000 },
    );
    expect(html).toContain("chat.planSummaryLine");
    expect(html).toContain("chat.planFailedCount");
    expect(html).not.toContain("plan-card-steps");
  });

  it("renders the full card when the summary conditions do not hold", () => {
    const done: PlanStep[] = [{ text: "Research", status: "done" }];
    // Turn too short (<=10s).
    const short = render(done, { collapsibleSummary: true, turnMs: 5_000 });
    expect(short).toContain("plan-card-steps");
    expect(short).toContain("Research");
    // Plan not resolved yet.
    const open = render(
      [
        { text: "Research", status: "done" },
        { text: "Ship", status: "pending" },
      ],
      { collapsibleSummary: true, turnMs: 20_000 },
    );
    expect(open).toContain("plan-card-steps");
    expect(open).toContain("Ship");
    // collapsibleSummary not requested.
    const plain = render(done, { turnMs: 45_000 });
    expect(plain).toContain("plan-card-steps");
  });
});
