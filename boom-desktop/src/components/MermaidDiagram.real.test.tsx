/** @vitest-environment jsdom */
/**
 * Real-library checks for the Q2 diagram support (no mocks):
 *
 *  - `mermaid.parse` runs under jsdom (it is grammar-only), so the
 *    suite pins that the REAL parser accepts the flowchart shape the
 *    bot-side convention teaches and rejects malformed input — the
 *    same validation the live check applies to captured bot output.
 *  - `mermaid.render` does NOT run under jsdom (no SVG layout:
 *    getBBox is unimplemented), which is why the component-seam
 *    tests in MermaidDiagram.test.tsx mock the library at the module
 *    boundary; real visual rendering is verified in the Tauri app,
 *    not here.
 *  - The SVG sanitizer is exercised directly on hostile input.
 */
import { describe, expect, it } from "vitest";
import mermaid from "mermaid";
import { sanitizeSvgTree } from "./MermaidDiagram";

mermaid.initialize({
  startOnLoad: false,
  securityLevel: "strict",
  suppressErrorRendering: true,
});

const CONVENTION_SAMPLE = [
  "flowchart TD",
  "  A[Research the options] --> B[Draft the plan]",
  "  B --> C{Owner approves?}",
  "  C -->|yes| D[Run the steps]",
  "  C -->|no| E[Revise and re-present]",
  "  D --> F[Report the outcome]",
].join("\n");

describe("real mermaid parser", () => {
  it("accepts the flowchart shape the convention teaches", async () => {
    const res = await mermaid.parse(CONVENTION_SAMPLE);
    expect(res?.diagramType).toBe("flowchart-v2");
  });

  it("rejects malformed diagram source", async () => {
    await expect(
      mermaid.parse("flowchart TD\n  A --->> {{{\n  B -->"),
    ).rejects.toThrow();
  });
});

describe("sanitizeSvgTree", () => {
  function parse(svg: string): Document {
    return new DOMParser().parseFromString(svg, "image/svg+xml");
  }

  it("keeps a benign diagram tree intact", () => {
    const doc = parse(
      '<svg xmlns="http://www.w3.org/2000/svg"><g><rect width="10" height="10"/><text>Step 1</text><a href="#node-a"><text>link</text></a></g></svg>',
    );
    sanitizeSvgTree(doc);
    expect(doc.querySelector("rect")).not.toBeNull();
    expect(doc.querySelector("text")?.textContent).toBe("Step 1");
    expect(doc.querySelector("a")?.getAttribute("href")).toBe("#node-a");
  });

  it("strips scripts, foreignObject, handlers and external hrefs", () => {
    const doc = parse(
      '<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script><foreignObject><div>html</div></foreignObject><g onclick="evil()"><text onmouseover="evil()">x</text><a href="https://example.com/phish"><text>y</text></a><a href="javascript:evil()"><text>z</text></a></g></svg>',
    );
    sanitizeSvgTree(doc);
    expect(doc.querySelector("script")).toBeNull();
    expect(doc.querySelector("foreignObject")).toBeNull();
    expect(doc.querySelector("[onclick]")).toBeNull();
    expect(doc.querySelector("[onmouseover]")).toBeNull();
    const hrefs = Array.from(doc.querySelectorAll("a")).map((a) =>
      a.getAttribute("href"),
    );
    expect(hrefs).toEqual([null, null]);
    // The visible label text survives — only the executable /
    // navigable parts are removed.
    expect(doc.querySelector("g")?.textContent).toContain("x");
  });

  it("converts a sized label foreignObject to plain svg text", () => {
    // The shape the library actually emits for a node label: an
    // XHTML div inside a sized foreignObject. Only the text may
    // cross into the adopted tree, as an SVG <text>.
    const doc = parse(
      '<svg xmlns="http://www.w3.org/2000/svg"><g class="label" transform="translate(-60, -10)"><rect></rect><foreignObject width="120" height="21"><div xmlns="http://www.w3.org/1999/xhtml"><span class="nodeLabel"><p>Research the options</p></span></div></foreignObject></g></svg>',
    );
    sanitizeSvgTree(doc);
    expect(doc.querySelector("foreignObject")).toBeNull();
    expect(doc.querySelector("div")).toBeNull();
    const text = doc.querySelector("text");
    expect(text?.textContent).toBe("Research the options");
    expect(text?.getAttribute("text-anchor")).toBe("middle");
    expect(text?.getAttribute("x")).toBe("60");
  });

  it("keeps multi-line labels as tspans when converting", () => {
    const doc = parse(
      '<svg xmlns="http://www.w3.org/2000/svg"><foreignObject width="100" height="40"><div xmlns="http://www.w3.org/1999/xhtml"><p>First line</p><p>Second line</p></div></foreignObject></svg>',
    );
    sanitizeSvgTree(doc);
    const text = doc.querySelector("text");
    expect(text?.querySelectorAll("tspan")).toHaveLength(2);
    expect(text?.textContent).toContain("First line");
    expect(text?.textContent).toContain("Second line");
  });

  it("label conversion carries text only — hostile label markup leaves no elements", () => {
    const doc = parse(
      '<svg xmlns="http://www.w3.org/2000/svg"><foreignObject width="120" height="21"><div xmlns="http://www.w3.org/1999/xhtml"><p onclick="evil()">Hi</p><img src="x" onerror="evil()"/></div></foreignObject></svg>',
    );
    sanitizeSvgTree(doc);
    expect(doc.querySelector("foreignObject")).toBeNull();
    expect(doc.querySelector("img")).toBeNull();
    expect(doc.querySelector("[onclick]")).toBeNull();
    expect(doc.querySelector("[onerror]")).toBeNull();
    expect(doc.querySelector("text")?.textContent).toContain("Hi");
  });

  it("drops a foreignObject that is not a sized text label, content included", () => {
    const doc = parse(
      '<svg xmlns="http://www.w3.org/2000/svg"><foreignObject><div>html</div></foreignObject></svg>',
    );
    sanitizeSvgTree(doc);
    expect(doc.querySelector("foreignObject")).toBeNull();
    expect(doc.querySelector("text")).toBeNull();
    expect(doc.documentElement.textContent).not.toContain("html");
  });
});
