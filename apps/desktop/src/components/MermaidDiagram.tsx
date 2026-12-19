// MermaidDiagram.tsx — renders a ```mermaid fenced block in a chat
// message as an SVG process diagram.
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
//
// Label handling: the library emits node labels as <foreignObject>
// HTML even with htmlLabels off. The sanitizer never adopts a
// foreignObject node — HTML inside a diagram is exactly what strict
// mode keeps out — but dropping it whole also erased every node
// label, leaving empty shapes. A label-shaped foreignObject (a
// sized box holding plain text) is therefore rewritten as an
// equivalent SVG <text> during sanitization: only its text survives,
// as inert SVG text — the same form the edge labels already use.
// Any other foreignObject is removed outright.
//
// PNG export: the rendered diagram can be copied or downloaded as a
// PNG, rasterized from the live (sanitized) SVG at 2x. The diagram
// palette is fixed and dark — light ink on a transparent background —
// so a transparent PNG pasted onto a light surface would be
// unreadable. The export therefore bakes in the card's own surface
// color, read from the rendered card (the chat code surface), which
// is the background the diagram was designed against in both app
// themes.

import { useCallback, useContext, useEffect, useRef, useState } from "react";
import type { Mermaid } from "mermaid";
import { Check, Copy, Download } from "lucide-react";
import { CodeActionsHiddenContext, CodeBlock } from "./MessageParts";
import { useLanguage } from "../lib/language";
import "./MermaidDiagram.css";

let mermaidPromise: Promise<Mermaid> | null = null;
let renderCounter = 0;

/** Diagram typography — the same values the library theme uses, so
 * labels converted from foreignObject match native SVG text. */
const DIAGRAM_FONT_FAMILY = "'Work Sans', sans-serif";
const DIAGRAM_FONT_SIZE = "14px";
const DIAGRAM_TEXT_COLOR = "#f5f5f5";
/** Card surface behind a diagram when no rendered card can be read
 * (the chat code surface, --im-code-bg on .gc-md). */
const DIAGRAM_SURFACE_FALLBACK = "#0e0e0e";
/** Raster scale for PNG export — 2x keeps lines and text crisp. */
export const DIAGRAM_PNG_SCALE = 2;
/** "Copied" feedback on the copy button reverts after this long. */
const COPIED_REVERT_MS = 2000;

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
          primaryTextColor: DIAGRAM_TEXT_COLOR,
          primaryBorderColor: "rgba(255, 255, 255, 0.28)",
          secondaryColor: "#0e0e0e",
          secondaryTextColor: DIAGRAM_TEXT_COLOR,
          tertiaryColor: "#0e0e0e",
          tertiaryTextColor: DIAGRAM_TEXT_COLOR,
          lineColor: "rgba(255, 255, 255, 0.46)",
          textColor: DIAGRAM_TEXT_COLOR,
          mainBkg: "#1a1a1a",
          nodeBorder: "rgba(255, 255, 255, 0.28)",
          edgeLabelBackground: "#0e0e0e",
          fontFamily: DIAGRAM_FONT_FAMILY,
          fontSize: DIAGRAM_FONT_SIZE,
        },
        flowchart: { htmlLabels: false },
      });
      return mermaid;
    });
  }
  return mermaidPromise;
}

const SVG_NS = "http://www.w3.org/2000/svg";

// Mermaid's implicit lower bound makes the smallest positive bar look like zero.
function withBarBaseline(code: string): string {
  if (!/^\s*xychart\b/.test(code) || !/^\s*bar\s*\[/m.test(code) || /^\s*y-axis\b/m.test(code)) return code;
  let low = 0, high = 0;
  for (const series of code.matchAll(/^[ \t]*(?:bar|line)\s*\[([^\]]+)\]/gm)) {
    for (const value of series[1].split(",")) {
      low = Math.min(low, Number(value));
      high = Math.max(high, Number(value));
    }
  }
  if (!Number.isFinite(high - low) || high === low) return code;
  return code.replace(/^[ \t]*(?:bar|line)\s*\[/m, `y-axis ${low} --> ${high}\n$&`);
}

/** Plain-text lines inside a label foreignObject: <p> and <br> are
 * line breaks, every other element just contributes its text. */
function labelLines(fo: Element): string[] {
  const lines: string[] = [];
  let current = "";
  const walk = (node: Node) => {
    node.childNodes.forEach((child) => {
      if (child.nodeType === 3) {
        current += child.textContent ?? "";
      } else if (child.nodeName.toLowerCase() === "br") {
        lines.push(current);
        current = "";
      } else if (child.nodeName.toLowerCase() === "p") {
        walk(child);
        lines.push(current);
        current = "";
      } else {
        walk(child);
      }
    });
  };
  walk(fo);
  lines.push(current);
  return lines.map((s) => s.trim()).filter(Boolean);
}

/**
 * Rewrite each label-shaped foreignObject as an SVG <text> holding
 * the same lines, centered in the label's box; remove any other
 * foreignObject. Only text crosses over — no element, attribute or
 * style from the HTML label is adopted.
 */
export function convertLabelForeignObjects(root: ParentNode): void {
  root.querySelectorAll("foreignObject").forEach((fo) => {
    const width = parseFloat(fo.getAttribute("width") ?? "");
    const height = parseFloat(fo.getAttribute("height") ?? "");
    const lines = labelLines(fo);
    if (!(width > 0) || !(height > 0) || lines.length === 0) {
      fo.remove();
      return;
    }
    const x = parseFloat(fo.getAttribute("x") ?? "") || 0;
    const y = parseFloat(fo.getAttribute("y") ?? "") || 0;
    const cx = x + width / 2;
    const text = fo.ownerDocument.createElementNS(SVG_NS, "text");
    text.setAttribute("x", String(cx));
    text.setAttribute("y", String(y + height / 2));
    text.setAttribute("text-anchor", "middle");
    text.setAttribute("dominant-baseline", "central");
    text.setAttribute("fill", DIAGRAM_TEXT_COLOR);
    text.setAttribute("font-family", DIAGRAM_FONT_FAMILY);
    text.setAttribute("font-size", DIAGRAM_FONT_SIZE);
    lines.forEach((line, i) => {
      const tspan = fo.ownerDocument.createElementNS(SVG_NS, "tspan");
      tspan.setAttribute("x", String(cx));
      if (i > 0) {
        tspan.setAttribute("dy", "1.1em");
      } else if (lines.length > 1) {
        tspan.setAttribute("dy", `${-0.55 * (lines.length - 1)}em`);
      }
      tspan.textContent = line;
      text.appendChild(tspan);
    });
    fo.replaceWith(text);
  });
}

/** Strip anything executable or navigable from a parsed SVG tree. */
export function sanitizeSvgTree(root: ParentNode): void {
  convertLabelForeignObjects(root);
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

export interface DiagramSize {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** Intrinsic diagram geometry: the viewBox is authoritative; the
 * width/height attributes and the laid-out box are fallbacks. */
export function diagramSvgSize(svg: SVGSVGElement): DiagramSize | null {
  const viewBox = svg.getAttribute("viewBox");
  if (viewBox) {
    const parts = viewBox.split(/[\s,]+/).map(Number);
    if (
      parts.length === 4 &&
      parts.every((n) => Number.isFinite(n)) &&
      parts[2] > 0 &&
      parts[3] > 0
    ) {
      return { x: parts[0], y: parts[1], width: parts[2], height: parts[3] };
    }
  }
  const w = parseFloat(svg.getAttribute("width") ?? "");
  const h = parseFloat(svg.getAttribute("height") ?? "");
  if (w > 0 && h > 0) return { x: 0, y: 0, width: w, height: h };
  const rect = svg.getBoundingClientRect();
  if (rect.width > 0 && rect.height > 0) {
    return { x: 0, y: 0, width: rect.width, height: rect.height };
  }
  return null;
}

/**
 * Serialize a rendered diagram SVG as a standalone document sized to
 * its intrinsic geometry, with a background rect in `background`
 * painted behind the artwork (see the export note at the top).
 * Returns null when the geometry cannot be determined.
 */
export function buildStandaloneSvgMarkup(
  svg: SVGSVGElement,
  background: string,
): { markup: string; width: number; height: number } | null {
  const size = diagramSvgSize(svg);
  if (!size) return null;
  const clone = svg.cloneNode(true) as SVGSVGElement;
  clone.setAttribute("xmlns", SVG_NS);
  clone.setAttribute("width", String(Math.round(size.width)));
  clone.setAttribute("height", String(Math.round(size.height)));
  // The live node is styled for fluid layout (max-width / 100%);
  // the export stands alone at its intrinsic size.
  clone.removeAttribute("style");
  const rect = clone.ownerDocument.createElementNS(SVG_NS, "rect");
  rect.setAttribute("x", String(size.x));
  rect.setAttribute("y", String(size.y));
  rect.setAttribute("width", String(size.width));
  rect.setAttribute("height", String(size.height));
  rect.setAttribute("fill", background);
  clone.insertBefore(rect, clone.firstChild);
  return {
    markup: new XMLSerializer().serializeToString(clone),
    width: size.width,
    height: size.height,
  };
}

/** Rasterize a rendered diagram SVG to a PNG blob at `scale`. */
export async function svgToPngBlob(
  svg: SVGSVGElement,
  background: string,
  scale: number = DIAGRAM_PNG_SCALE,
): Promise<Blob | null> {
  const standalone = buildStandaloneSvgMarkup(svg, background);
  if (!standalone) return null;
  const url = URL.createObjectURL(
    new Blob([standalone.markup], { type: "image/svg+xml;charset=utf-8" }),
  );
  try {
    const img = new Image();
    await new Promise<void>((resolve, reject) => {
      img.onload = () => resolve();
      img.onerror = () => reject(new Error("diagram svg failed to load"));
      img.src = url;
    });
    const canvas = document.createElement("canvas");
    canvas.width = Math.round(standalone.width * scale);
    canvas.height = Math.round(standalone.height * scale);
    const ctx = canvas.getContext("2d");
    if (!ctx) return null;
    // The markup already paints the background rect; filling the
    // canvas too keeps the raster opaque even if a renderer clips
    // the rect to the viewport differently.
    ctx.fillStyle = background;
    ctx.fillRect(0, 0, canvas.width, canvas.height);
    ctx.drawImage(img, 0, 0, canvas.width, canvas.height);
    return await new Promise<Blob | null>((resolve) =>
      canvas.toBlob(resolve, "image/png"),
    );
  } finally {
    URL.revokeObjectURL(url);
  }
}

function downloadPngBlob(blob: Blob): void {
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = "diagram.png";
  a.click();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export function MermaidDiagram({ code }: { code: string }) {
  const { t } = useLanguage();
  const streaming = useContext(CodeActionsHiddenContext);
  const hostRef = useRef<HTMLDivElement | null>(null);
  const cardRef = useRef<HTMLDivElement | null>(null);
  const [rendered, setRendered] = useState(false);
  const [failed, setFailed] = useState(false);
  const [copied, setCopied] = useState(false);
  const timer = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (timer.current !== null) window.clearTimeout(timer.current);
    },
    [],
  );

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
          `dias-mermaid-${renderCounter}`,
          withBarBaseline(code),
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

  /** The surface the diagram actually sits on, so the baked PNG
   * background matches what the owner sees; the chat code surface
   * is the fallback when no card can be read. */
  const exportBackground = useCallback((): string => {
    const card = cardRef.current;
    if (card) {
      const bg = window.getComputedStyle(card).backgroundColor;
      if (bg && bg !== "transparent" && bg !== "rgba(0, 0, 0, 0)") return bg;
    }
    return DIAGRAM_SURFACE_FALLBACK;
  }, []);

  const renderPng = useCallback(async (): Promise<Blob | null> => {
    const svg = hostRef.current?.querySelector("svg");
    if (!svg) return null;
    try {
      return await svgToPngBlob(svg, exportBackground());
    } catch {
      return null;
    }
  }, [exportBackground]);

  const copyPng = useCallback(async () => {
    const blob = await renderPng();
    if (!blob) return;
    try {
      await navigator.clipboard.write([
        new ClipboardItem({ "image/png": blob }),
      ]);
    } catch {
      // Image clipboard unavailable or denied (older webview,
      // focus rules): deliver the same PNG as a download instead
      // of failing silently.
      downloadPngBlob(blob);
      return;
    }
    setCopied(true);
    if (timer.current !== null) window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => setCopied(false), COPIED_REVERT_MS);
  }, [renderPng]);

  const downloadPng = useCallback(async () => {
    const blob = await renderPng();
    if (blob) downloadPngBlob(blob);
  }, [renderPng]);

  // Streaming or any render failure: the raw block, exactly like any
  // other fenced code — a diagram is never a broken message.
  if (streaming || failed) {
    return <CodeBlock code={code} lang="mermaid" />;
  }
  return (
    <div className="mermaid-diagram-wrap">
      {!rendered && <CodeBlock code={code} lang="mermaid" />}
      <div
        ref={cardRef}
        className="mermaid-diagram-card"
        style={rendered ? undefined : { display: "none" }}
      >
        <div className="mermaid-diagram-header">
          <span className="mermaid-diagram-label">mermaid</span>
          {/* Screen-reader announcement for the copy outcome: the
              visible "Copied" label is transient and easy to miss. */}
          <span
            aria-live="polite"
            aria-atomic="true"
            style={{
              position: "absolute",
              width: 1,
              height: 1,
              overflow: "hidden",
              clip: "rect(0 0 0 0)",
              whiteSpace: "nowrap",
            }}
          >
            {copied ? t("chat.copied") : ""}
          </span>
          <span className="mermaid-diagram-actions">
            <button
              type="button"
              className="mermaid-diagram-action"
              onClick={downloadPng}
              aria-label={t("chat.downloadDiagramPng")}
            >
              <Download size={15} />
            </button>
            <button
              type="button"
              className="mermaid-diagram-action"
              data-copied={copied || undefined}
              onClick={copyPng}
              aria-label={
                copied ? t("chat.copiedDiagramPng") : t("chat.copyDiagramPng")
              }
            >
              {copied ? <Check size={15} /> : <Copy size={15} />}
              {copied && <span>{t("chat.copied")}</span>}
            </button>
          </span>
        </div>
        <div
          ref={hostRef}
          className="mermaid-diagram"
          role="img"
          aria-label="Process diagram"
          style={rendered ? undefined : { display: "none" }}
        />
      </div>
    </div>
  );
}
