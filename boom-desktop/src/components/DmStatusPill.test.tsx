/**
 * SSR tests for DmStatusPill (components/DmStatusPill.tsx).
 *
 * The vitest environment is plain node (no jsdom / testing-library in this
 * repo), so the component is rendered with `renderToStaticMarkup` from
 * react-dom/server and asserted on the HTML string. The component is
 * rendered bare, without a LanguageProvider: the LanguageContext default
 * `t` returns the key itself, so the visible label in the markup is the
 * i18n key (e.g. `dm.statusReplied`), not translated text.
 *
 * `STATUS_META` is intentionally NOT exported by the component, so these
 * tests pin the display contract instead: the `dm-status-pill is-<status>`
 * class, the label key, and the presence of an icon SVG for each of the
 * four `BotDM["status"]` values. Icon identity per status is only pinned
 * indirectly (an `<svg` is present; the four outputs are pairwise
 * distinct) — see REPORT-tests-slash-pill.md.
 */
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { BotDM } from "../lib/botGroups";
import { DmStatusPill } from "./DmStatusPill";

function renderPill(status: BotDM["status"]): string {
  return renderToStaticMarkup(<DmStatusPill status={status} />);
}

describe("DmStatusPill", () => {
  it("DM-01: renders replied with is-replied class, dm.statusReplied label and an icon", () => {
    const html = renderPill("replied");
    expect(html).toContain('class="dm-status-pill is-replied"');
    expect(html).toContain(">dm.statusReplied<");
    expect(html).toContain("<svg");
  });

  it("DM-02: renders pending with is-pending class, dm.statusPending label and an icon", () => {
    const html = renderPill("pending");
    expect(html).toContain('class="dm-status-pill is-pending"');
    expect(html).toContain(">dm.statusPending<");
    expect(html).toContain("<svg");
  });

  it("DM-03: renders timeout with is-timeout class, dm.statusTimeout label and an icon", () => {
    const html = renderPill("timeout");
    expect(html).toContain('class="dm-status-pill is-timeout"');
    expect(html).toContain(">dm.statusTimeout<");
    expect(html).toContain("<svg");
  });

  it("DM-04: renders failed with is-failed class, dm.statusFailed label and an icon", () => {
    const html = renderPill("failed");
    expect(html).toContain('class="dm-status-pill is-failed"');
    expect(html).toContain(">dm.statusFailed<");
    expect(html).toContain("<svg");
  });

  it("DM-05: the four statuses render pairwise-distinct markup with distinct modifiers and labels", () => {
    const statuses: Array<BotDM["status"]> = [
      "pending",
      "replied",
      "timeout",
      "failed",
    ];
    const htmls = statuses.map((s) => renderPill(s));
    // Pairwise distinct overall output.
    expect(new Set(htmls).size).toBe(4);
    // Distinct modifiers.
    const modifiers = htmls.map(
      (h) => h.match(/dm-status-pill (is-[a-z]+)/)?.[1],
    );
    expect(modifiers.every((m) => typeof m === "string")).toBe(true);
    expect(new Set(modifiers).size).toBe(4);
    // Distinct label keys.
    const labels = htmls.map((h) => h.match(/>(dm\.status[A-Za-z]+)</)?.[1]);
    expect(labels.every((l) => typeof l === "string")).toBe(true);
    expect(new Set(labels).size).toBe(4);
  });
});
