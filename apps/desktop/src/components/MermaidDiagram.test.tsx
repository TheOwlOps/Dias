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
        svg: `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 40" data-diagram="flow"><text>FlowSteps</text></svg>`,
      };
    }),
  },
}));

import mermaid from "mermaid";
import en from "../../public/locales/en.json";
import { LanguageProvider } from "../lib/language";
import type { ChatMessage } from "../lib/types";
import { CodeActionsHiddenContext, MessageBubble } from "./MessageParts";
import {
  buildStandaloneSvgMarkup,
  diagramSvgSize,
  MermaidDiagram,
} from "./MermaidDiagram";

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
  localStorage.setItem("dias.locale", "en");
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

  it("includes zero on implicit bar axes and respects explicit scales", async () => {
    const data = "xychart-beta\nbar [20,32,45]\nline [15,50]";
    await mount(<MermaidDiagram code={data} />);
    expect(renderMock.mock.calls[0][1]).toContain("y-axis 0 --> 50");
    const explicit = "xychart-beta\ny-axis 10 --> 50\nbar [20,32,45]";
    await act(async () => root!.render(<LanguageProvider><MermaidDiagram code={explicit} /></LanguageProvider>));
    expect(renderMock.mock.calls[1][1]).toBe(explicit);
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

describe("diagram PNG export helpers", () => {
  function parseSvg(markup: string): SVGSVGElement {
    const doc = new DOMParser().parseFromString(markup, "image/svg+xml");
    return doc.documentElement as unknown as SVGSVGElement;
  }

  it("reads intrinsic geometry from the viewBox, origin included", () => {
    const svg = parseSvg(
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="4 4 360 502"><rect width="10" height="10"/></svg>',
    );
    expect(diagramSvgSize(svg)).toEqual({ x: 4, y: 4, width: 360, height: 502 });
  });

  it("returns null when the svg carries no usable geometry", () => {
    const svg = parseSvg('<svg xmlns="http://www.w3.org/2000/svg"></svg>');
    expect(diagramSvgSize(svg)).toBeNull();
    expect(buildStandaloneSvgMarkup(svg, "#0e0e0e")).toBeNull();
  });

  it("builds a standalone svg with explicit size and a baked background", () => {
    const svg = parseSvg(
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="4 4 360 502" style="max-width: 360px"><text>Step</text></svg>',
    );
    const out = buildStandaloneSvgMarkup(svg, "#0e0e0e");
    expect(out).not.toBeNull();
    expect(out!.width).toBe(360);
    expect(out!.height).toBe(502);
    expect(out!.markup).toContain('width="360"');
    expect(out!.markup).toContain('height="502"');
    expect(out!.markup).not.toContain("max-width");
    // The background rect is the first painted element and covers
    // the whole viewBox, origin included.
    const doc = new DOMParser().parseFromString(out!.markup, "image/svg+xml");
    const rect = doc.querySelector("rect");
    expect(rect?.getAttribute("fill")).toBe("#0e0e0e");
    expect(rect?.getAttribute("x")).toBe("4");
    expect(rect?.getAttribute("y")).toBe("4");
    expect(rect?.getAttribute("width")).toBe("360");
    expect(rect?.getAttribute("height")).toBe("502");
    expect(doc.documentElement.firstElementChild).toBe(rect);
    expect(doc.querySelector("text")?.textContent).toBe("Step");
  });
});

describe("MermaidDiagram PNG actions", () => {
  // jsdom has no raster pipeline (canvas 2d, image loading, image
  // clipboard), so the platform seams are stubbed at the boundary —
  // the same spirit as the mermaid module mock above. What is pinned
  // here is the component contract: which buttons appear, that copy
  // hands an image/png ClipboardItem to the clipboard, and that
  // download delivers an image/png blob. The real raster is verified
  // in a browser (see the wave report), not here.
  const writeMock = vi.fn(async (_items: unknown[]) => {});
  let clipboardItems: Array<Record<string, Blob>> = [];
  let origCreateObjectURL: typeof URL.createObjectURL;
  let origRevokeObjectURL: typeof URL.revokeObjectURL;
  let origGetContext: typeof HTMLCanvasElement.prototype.getContext;
  let origToBlob: typeof HTMLCanvasElement.prototype.toBlob;
  let anchorClickSpy: ReturnType<typeof vi.spyOn> | null = null;

  class StubImage {
    onload: (() => void) | null = null;
    onerror: (() => void) | null = null;
    set src(_value: string) {
      queueMicrotask(() => this.onload?.());
    }
  }

  class StubClipboardItem {
    constructor(readonly items: Record<string, Blob>) {
      clipboardItems.push(items);
    }
  }

  beforeEach(() => {
    clipboardItems = [];
    writeMock.mockClear();
    origCreateObjectURL = URL.createObjectURL;
    origRevokeObjectURL = URL.revokeObjectURL;
    URL.createObjectURL = vi.fn(() => "blob:stub");
    URL.revokeObjectURL = vi.fn();
    origGetContext = HTMLCanvasElement.prototype.getContext;
    origToBlob = HTMLCanvasElement.prototype.toBlob;
    HTMLCanvasElement.prototype.getContext = vi.fn(() => ({
      fillStyle: "",
      fillRect: vi.fn(),
      drawImage: vi.fn(),
    })) as unknown as typeof HTMLCanvasElement.prototype.getContext;
    HTMLCanvasElement.prototype.toBlob = function (
      cb: BlobCallback,
    ) {
      cb(new Blob(["png-bytes"], { type: "image/png" }));
    } as typeof HTMLCanvasElement.prototype.toBlob;
    anchorClickSpy = vi
      .spyOn(HTMLAnchorElement.prototype, "click")
      .mockImplementation(() => {});
    vi.stubGlobal("Image", StubImage);
    vi.stubGlobal("ClipboardItem", StubClipboardItem);
    Object.defineProperty(window.navigator, "clipboard", {
      value: { write: writeMock },
      configurable: true,
    });
  });

  afterEach(() => {
    URL.createObjectURL = origCreateObjectURL;
    URL.revokeObjectURL = origRevokeObjectURL;
    HTMLCanvasElement.prototype.getContext = origGetContext;
    HTMLCanvasElement.prototype.toBlob = origToBlob;
    anchorClickSpy?.mockRestore();
    anchorClickSpy = null;
    delete (window.navigator as { clipboard?: unknown }).clipboard;
  });

  function pngButton(label: string): HTMLButtonElement | null {
    return host.querySelector(`button[aria-label="${label}"]`);
  }

  it("shows copy/download PNG actions once the diagram renders", async () => {
    await mount(<MermaidDiagram code={VALID} />);
    expect(pngButton("Copy diagram as PNG")).not.toBeNull();
    expect(pngButton("Download diagram as PNG")).not.toBeNull();
  });

  it("shows no PNG actions on the code-block fallback", async () => {
    await mount(<MermaidDiagram code={"flowchart TD\n  A INVALID --->>"} />);
    expect(pngButton("Copy diagram as PNG")).toBeNull();
    expect(pngButton("Download diagram as PNG")).toBeNull();
  });

  it("copy writes an image/png ClipboardItem and flips to copied feedback", async () => {
    await mount(<MermaidDiagram code={VALID} />);
    await act(async () => {
      pngButton("Copy diagram as PNG")!.click();
    });
    await flush();
    expect(writeMock).toHaveBeenCalledTimes(1);
    expect(clipboardItems).toHaveLength(1);
    const blob = clipboardItems[0]["image/png"];
    expect(blob).toBeInstanceOf(Blob);
    expect(blob.type).toBe("image/png");
    expect(pngButton("Copied diagram PNG to clipboard")).not.toBeNull();
  });

  it("download delivers the PNG blob through an anchor click", async () => {
    await mount(<MermaidDiagram code={VALID} />);
    await act(async () => {
      pngButton("Download diagram as PNG")!.click();
    });
    await flush();
    expect(URL.createObjectURL).toHaveBeenCalledWith(
      expect.objectContaining({ type: "image/png" }),
    );
    expect(anchorClickSpy).toHaveBeenCalled();
    expect(writeMock).not.toHaveBeenCalled();
  });

  it("falls back to a download when the image clipboard rejects", async () => {
    writeMock.mockRejectedValueOnce(new Error("denied"));
    await mount(<MermaidDiagram code={VALID} />);
    await act(async () => {
      pngButton("Copy diagram as PNG")!.click();
    });
    await flush();
    expect(writeMock).toHaveBeenCalledTimes(1);
    expect(anchorClickSpy).toHaveBeenCalled();
    expect(pngButton("Copied diagram PNG to clipboard")).toBeNull();
  });
});
