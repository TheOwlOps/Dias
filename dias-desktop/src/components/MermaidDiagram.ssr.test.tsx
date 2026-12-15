/**
 * SSR tests for Q2 diagram fences (node environment, following the
 * CodeBlock.test.tsx pattern): before effects run — first paint,
 * static export, any non-DOM surface — a ```mermaid block must
 * render as the ordinary code block carrying the raw source. The
 * diagram only ever REPLACES a block that already reads fine, so a
 * mermaid message can never be an empty or broken bubble.
 */
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { ChatMessage } from "../lib/types";
import { MessageBubble } from "./MessageParts";
import { MermaidDiagram } from "./MermaidDiagram";

function message(text: string): ChatMessage {
  return { id: "m1", role: "assistant", text, ts: 1 };
}

describe("mermaid fence without effects (SSR)", () => {
  it("renders the raw source as a code block", () => {
    const html = renderToStaticMarkup(
      <MermaidDiagram code={"flowchart TD\n  A[One] --> B[Two]"} />,
    );
    expect(html).toContain('class="cb-block"');
    expect(html).toContain("flowchart TD");
    expect(html).toContain("mermaid");
    // The diagram host renders EMPTY — no SVG is ever produced
    // without effects; the code block above is the whole content.
    expect(html).toContain(
      'aria-label="Process diagram" style="display:none"></div>',
    );
  });

  it("renders a full plan message with its prose and source intact", () => {
    const html = renderToStaticMarkup(
      <MessageBubble
        message={message(
          "Plan:\n\n```mermaid\nflowchart TD\n  A --> B\n```\n\nProceed?",
        )}
      />,
    );
    expect(html).toContain("Plan:");
    expect(html).toContain("flowchart TD");
    expect(html).toContain("Proceed?");
    expect(html).toContain(
      'aria-label="Process diagram" style="display:none"></div>',
    );
  });
});
