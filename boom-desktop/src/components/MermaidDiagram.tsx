// MermaidDiagram.tsx — renders a ```mermaid fenced block in a chat
// message as an SVG process diagram (Q2, Grok Bot parity).
//
// Safety model:
//  - The `mermaid` package is loaded LAZILY (dynamic import on the
//    first diagram only) — a chat with no diagrams never downloads or
//    executes it.
//  - Mermaid runs with securityLevel 'strict' and htmlLabels off:
//    node labels are plain SVG text, never HTML, and no click
//    interactions are emitted.
//  - The returned SVG string is NOT injected as HTML. It is parsed
//    as XML (DOMParser, image/svg+xml), walked by a sanitizer that
//    drops script/foreignObject elements, on* attributes and any
//    href that is not a same-document fragment, and only then
//    adopted into the live DOM as nodes.
//  - Any failure — module load, parse, render, sanitize — degrades
//    to the ordinary CodeBlock with the raw source, so a malformed
//    diagram can never break a message. While the message streams,
//    the plain code block shows (same contract as CodeBlock's
//    hidden actions); the diagram swaps in once the text settles.

import { useContext, useEffect, useRef, useState } from "react";
import type { Mermaid } from "mermaid";
import { CodeActionsHiddenContext, CodeBlock } from "./MessageParts";
import "./MermaidDiagram.css";

let mermaidPromise: Promise<Mermaid> | null = null;
let renderCounter = 0;

function loadMermaid(): Promise<Mermaid> {
  if (!mermaidPromise) {
    mermaidPromise = import("mermaid").then((mod) => {
      const mermaid = mod.default;
      mermaid.initialize({
        startOnLoad: false,
        securityLevel: "strict",
        suppressErrorRendering: true,
        theme: "base",
        themeVariables: {
          background: "transparent",
          primaryColor: "#1a1a1a",
          primaryTextColor: "#f5f5f5",
          primaryBorderColor: "rgba(255, 255, 255, 0.28)",
          secondaryColor: "#0e0e0e",
          secondaryTextColor: "#f5f5f5",
          tertiaryColor: "#0e0e0e",
          tertiaryTextColor: "#f5f5f5",
          lineColor: "rgba(255, 255, 255, 0.46)",
          textColor: "#f5f5f5",
          mainBkg: "#1a1a1a",
          nodeBorder: "rgba(255, 255, 255, 0.28)",
          edgeLabelBackground: "#0e0e0e",
          fontFamily: "'Work Sans', sans-serif",
          fontSize: "14px",
        },
        flowchart: { htmlLabels: false },
      });
      return mermaid;
    });
  }
  return mermaidPromise;
}

/** Strip anything executable or navigable from a parsed SVG tree. */
export function sanitizeSvgTree(root: ParentNode): void {
  root
    .querySelectorAll("script, foreignObject, iframe, object, embed")
    .forEach((el) => el.remove());
  root.querySelectorAll("*").forEach((el) => {
    for (const attr of Array.from(el.attributes)) {
      const name = attr.name.toLowerCase();
      if (name.startsWith("on")) {
        el.removeAttribute(attr.name);
      } else if (
        (name === "href" || name === "xlink:href") &&
        !attr.value.startsWith("#")
      ) {
        el.removeAttribute(attr.name);
      }
    }
  });
}

export function MermaidDiagram({ code }: { code: string }) {
  const streaming = useContext(CodeActionsHiddenContext);
  const hostRef = useRef<HTMLDivElement | null>(null);
  const [rendered, setRendered] = useState(false);
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    if (streaming) return;
    let cancelled = false;
    setRendered(false);
    setFailed(false);
    (async () => {
      try {
        const mermaid = await loadMermaid();
        renderCounter += 1;
        const { svg } = await mermaid.render(
          `boom-mermaid-${renderCounter}`,
          code,
        );
        if (cancelled) return;
        const host = hostRef.current;
        if (!host) return;
        const doc = new DOMParser().parseFromString(svg, "image/svg+xml");
        if (doc.querySelector("parsererror")) {
          throw new Error("mermaid produced unparsable svg");
        }
        sanitizeSvgTree(doc);
        host.replaceChildren(document.importNode(doc.documentElement, true));
        setRendered(true);
      } catch {
        if (!cancelled) setFailed(true);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [code, streaming]);

  // Streaming or any render failure: the raw block, exactly like any
  // other fenced code — a diagram is never a broken message.
  if (streaming || failed) {
    return <CodeBlock code={code} lang="mermaid" />;
  }
  return (
    <div className="mermaid-diagram-wrap">
      {!rendered && <CodeBlock code={code} lang="mermaid" />}
      <div
        ref={hostRef}
        className="mermaid-diagram"
        role="img"
        aria-label="Process diagram"
        style={rendered ? undefined : { display: "none" }}
      />
    </div>
  );
}
