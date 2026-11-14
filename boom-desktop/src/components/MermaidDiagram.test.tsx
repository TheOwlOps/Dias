/** @vitest-environment jsdom */
/**
 * Q2 diagram rendering — component-seam tests.
 *
 * The real mermaid library cannot lay out SVG under jsdom (no
 * getBBox), so this file mocks `mermaid` at the module boundary and
 * pins the INTEGRATION contract of MermaidDiagram + MessageParts:
 *
 *  - a ```mermaid fence in an assistant message renders the SVG the
 *    library returns, adopted as DOM nodes (a marker attribute the
 *    mock embeds survives the trip through the sanitizer);
 *  - a diagram the library rejects degrades to the plain CodeBlock
 *    with the raw source — never a broken or empty message;
 *  - while the message streams, no render is attempted (code block
 *    only);
 *  - a message with NO diagram never touches the library at all —
 *    plain chats pay nothing (the lazy-import contract).
 *
 * The real parser is exercised separately in
 * MermaidDiagram.real.test.tsx.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("mermaid", () => ({
  default: {
    initialize: vi.fn(),
    render: vi.fn(async (_id: string, text: string) => {
      if (text.includes("INVALID")) {
        throw new Error("Parse error on line 2");
      }
      return {
        svg: `<svg xmlns="http://www.w3.org/2000/svg" data-diagram="flow"><text>FlowSteps</text></svg>`,
      };
    }),
  },
}));

import mermaid from "mermaid";
import en from "../../public/locales/en.json";
import { LanguageProvider } from "../lib/language";
import type { ChatMessage } from "../lib/types";
import { CodeActionsHiddenContext, MessageBubble } from "./MessageParts";
import { MermaidDiagram } from "./MermaidDiagram";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

const renderMock = vi.mocked(mermaid.render);
const initializeMock = vi.mocked(mermaid.initialize);

let host: HTMLDivElement;
let root: Root | null = null;

async function flush(times = 8) {
  for (let i = 0; i < times; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });
  }
}

async function mount(node: React.ReactNode) {
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  await act(async () => {
    root!.render(<LanguageProvider>{node}</LanguageProvider>);
  });
  await flush();
}

function message(text: string): ChatMessage {
  return { id: "m1", role: "assistant", text, ts: 1 };
}

const VALID = "flowchart TD\n  A[One] --> B[Two]";
const PLAN_MESSAGE = [
  "Here is the plan:",
  "",
  "```mermaid",
  VALID,
  "```",
  "",
  "Shall I proceed?",
].join("\n");

beforeEach(() => {
  localStorage.clear();
  localStorage.setItem("boom.locale", "en");
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: unknown) => {
      if (String(input).includes("/locales/")) {
        return new Response(JSON.stringify(en), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      return new Response("{}", { status: 200 });
    }),
  );
  renderMock.mockClear();
  initializeMock.mockClear();
});

afterEach(async () => {
  if (root) {
    await act(async () => {
      root!.unmount();
    });
    root = null;
  }
  host?.remove();
  vi.unstubAllGlobals();
});

describe("MermaidDiagram", () => {
  it("renders the library's SVG for a valid diagram", async () => {
    await mount(<MermaidDiagram code={VALID} />);
    const svg = host.querySelector(".mermaid-diagram svg");
    expect(svg).not.toBeNull();
    expect(svg?.getAttribute("data-diagram")).toBe("flow");
    expect(svg?.textContent).toContain("FlowSteps");
    expect(renderMock).toHaveBeenCalledTimes(1);
    // The library is initialized exactly once (module-level load,
    // this is the first render in the file) with strict security.
    expect(initializeMock).toHaveBeenCalledTimes(1);
    expect(initializeMock).toHaveBeenCalledWith(
      expect.objectContaining({
        securityLevel: "strict",
        startOnLoad: false,
        flowchart: { htmlLabels: false },
      }),
    );
    // The code-block fallback is gone once the diagram lands.
    expect(host.querySelector(".cb-block")).toBeNull();
  });

  it("falls back to the raw code block when the library rejects the source", async () => {
    await mount(<MermaidDiagram code={"flowchart TD\n  A INVALID --->>"} />);
    expect(host.querySelector(".mermaid-diagram svg")).toBeNull();
    const block = host.querySelector(".cb-block");
    expect(block).not.toBeNull();
    expect(block?.textContent).toContain("A INVALID --->>");
    expect(block?.textContent).toContain("mermaid");
  });

  it("does not attempt a render while the message streams", async () => {
    await mount(
      <CodeActionsHiddenContext.Provider value={true}>
        <MermaidDiagram code={VALID} />
      </CodeActionsHiddenContext.Provider>,
    );
    expect(renderMock).not.toHaveBeenCalled();
    expect(host.querySelector(".cb-block")).not.toBeNull();
    expect(host.querySelector(".mermaid-diagram svg")).toBeNull();
  });
});

describe("MessageBubble mermaid fences", () => {
  it("renders a diagram for a mermaid fence in a plan message", async () => {
    await mount(<MessageBubble message={message(PLAN_MESSAGE)} />);
    expect(renderMock).toHaveBeenCalledTimes(1);
    expect(host.querySelector(".mermaid-diagram svg")).not.toBeNull();
    expect(host.textContent).toContain("Here is the plan:");
    expect(host.textContent).toContain("Shall I proceed?");
  });

  it("never touches the library for a message without diagrams", async () => {
    await mount(
      <MessageBubble message={message("Just a plain answer, no blocks.")} />,
    );
    expect(renderMock).not.toHaveBeenCalled();
    expect(host.textContent).toContain("Just a plain answer, no blocks.");
    expect(host.querySelector(".mermaid-diagram")).toBeNull();
  });

  it("leaves non-mermaid code fences as code blocks", async () => {
    await mount(
      <MessageBubble
        message={message("```ts\nconst x = 1;\n```")}
      />,
    );
    expect(renderMock).not.toHaveBeenCalled();
    expect(host.querySelector(".cb-block")?.textContent).toContain(
      "const x = 1;",
    );
  });
});
