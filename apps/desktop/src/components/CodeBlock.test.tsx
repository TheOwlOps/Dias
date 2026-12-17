/**
 * SSR tests for CodeBlock (components/MessageParts.tsx), following the
 * PlanCard.test.tsx pattern: vitest runs in plain node, so the
 * component is rendered with `renderToStaticMarkup` and asserted on
 * the HTML string. Rendered bare, the LanguageContext default `t`
 * returns the i18n key itself, so button aria-labels show as
 * `chat.copyCode` / `chat.downloadCode`.
 *
 * P2.9 pins: a fixed-height header strip carrying the language label,
 * line numbers only for blocks over 20 lines, the `.cb-actions`
 * opacity class on the actions container, and copy/download hidden
 * while streaming (via CodeActionsHiddenContext).
 */
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { CodeActionsHiddenContext, CodeBlock } from "./MessageParts";

function codeWithLines(n: number): string {
  return Array.from({ length: n }, (_, i) => `line ${i + 1}`).join("\n");
}

function render(code: string, lang = "typescript"): string {
  return renderToStaticMarkup(<CodeBlock code={code} lang={lang} />);
}

describe("CodeBlock", () => {
  it("renders a header strip with the language label", () => {
    const html = render("const x = 1;");
    expect(html).toContain('class="cb-header"');
    expect(html).toContain("height:34px");
    expect(html).toContain("typescript");
  });

  it("renders no line-number gutter at or below 20 lines", () => {
    expect(render(codeWithLines(3))).not.toContain("cb-line-number");
    expect(render(codeWithLines(20))).not.toContain("cb-line-number");
  });

  it("renders a line-number gutter above 20 lines", () => {
    const html = render(codeWithLines(21));
    expect(html).toContain('class="cb-line-numbers"');
    expect(html).toContain('class="cb-line-number"');
    expect(html).toContain(">21<");
    // The gutter is decorative for assistive tech and excluded from
    // the copied text (copy uses the raw code string).
    expect(html).toContain('aria-hidden="true"');
  });

  it("puts the copy/download actions in the .cb-actions opacity container", () => {
    const html = render("const x = 1;");
    expect(html).toContain('class="cb-actions"');
    expect(html).toContain('aria-label="chat.downloadCode"');
    expect(html).toContain('aria-label="chat.copyCode"');
  });

  it("hides the actions while streaming but keeps the header strip", () => {
    const html = renderToStaticMarkup(
      <CodeActionsHiddenContext.Provider value={true}>
        <CodeBlock code={"const x = 1;"} lang="typescript" />
      </CodeActionsHiddenContext.Provider>,
    );
    expect(html).not.toContain("cb-actions");
    expect(html).not.toContain("chat.copyCode");
    expect(html).not.toContain("chat.downloadCode");
    expect(html).toContain('class="cb-header"');
    expect(html).toContain("typescript");
  });
});
