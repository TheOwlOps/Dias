/* Shared helpers for ChatView. */

export function uid(): string {
  return typeof crypto !== "undefined" && "randomUUID" in crypto
    ? crypto.randomUUID()
    : `${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

/** Split text into word chunks, keeping trailing whitespace per chunk. */
export function splitWords(text: string): string[] {
  return text.match(/\S+\s*/g) ?? [];
}

/**
 * Close the markdown constructs a mid-stream cut leaves open, so a
 * partial reply can go through the SAME markdown renderer as the
 * settled message: bold/code/fences render correctly while the
 * text grows, and when the stream completes nothing reflows —
 * the final render is pixel-identical to the last streamed one.
 * (The old approach streamed raw plain text and swapped to
 * markdown at the end; Son called the effect ugly, rightly.)
 */
export function closePartialMarkdown(src: string): string {
  if (!src) return src;
  // Fenced code block left open: close it so the tail isn't
  // swallowed into one giant code card.
  let inFence = false;
  for (const line of src.split("\n")) {
    if (line.trimStart().startsWith("```")) inFence = !inFence;
  }
  if (inFence) return `${src}\n\`\`\``;
  // Emphasis/code counting ignores anything inside inline code.
  const noCode = src.replace(/`[^`\n]*`/g, "");
  const count = (s: string, sub: string) => s.split(sub).length - 1;
  let out = src;
  if (count(noCode, "`") % 2 === 1) out += "`";
  if (count(noCode, "**") % 2 === 1) out += "**";
  if (count(noCode, "~~") % 2 === 1) out += "~~";
  const loneStars = noCode.replace(/\*\*/g, "");
  if (count(loneStars, "*") % 2 === 1) out += "*";
  return out;
}

/** The first `wordsShown` word-chunks of `text`, markdown-closed. */
export function partialMarkdown(text: string, wordsShown: number): string {
  const chunks = splitWords(text);
  if (wordsShown >= chunks.length) return closePartialMarkdown(text);
  return closePartialMarkdown(chunks.slice(0, wordsShown).join(""));
}

/**
 * Split `text` into safely-completed blocks for Grok-style block
 * reveal (see ChatView's TEXT REVEAL note).
 *
 * A block is REVEALED only when safely complete:
 *  - terminated by a blank line outside any fenced code block, or
 *  - it is a completed ATX heading line (`#{1,6} ` at line start,
 *    line terminated) outside a fence — the heading is its own block.
 *
 * A blank line INSIDE a fenced code block (``` toggles) is not a
 * boundary; a fenced block becomes one segment only after its closing
 * fence, at the next safe boundary. An unterminated fence reveals
 * nothing after the fence start.
 *
 * `revealed` is the complete blocks in order (each without the
 * trailing blank separator); `rest` is everything after the last
 * safe boundary (raw), or the whole text when there is no boundary.
 *
 * Invariants:
 *  - Prefix stability: for any `T` and extension `E`,
 *    splitRevealedSegments(T).revealed is an element-wise prefix of
 *    splitRevealedSegments(T + E).revealed.
 *  - No text loss: every non-empty line of the input appears in
 *    exactly one revealed segment or in `rest`, in order.
 */
export function splitRevealedSegments(text: string): {
  revealed: string[];
  rest: string;
} {
  if (!text) return { revealed: [], rest: "" };
  const hasTrailingNewline = text.endsWith("\n");
  const lines = text.split("\n");
  if (hasTrailingNewline) lines.pop();
  const revealed: string[] = [];
  let current: string[] = [];
  let inFence = false;
  let hasBoundary = false;
  let boundaryEnd = 0;
  let offset = 0;
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const isTerminated = i < lines.length - 1 || hasTrailingNewline;
    const lineEnd = offset + line.length + (isTerminated ? 1 : 0);
    const isFence = line.trimStart().startsWith("```");
    if (inFence) {
      current.push(line);
      if (isFence) inFence = false;
      offset = lineEnd;
      continue;
    }
    if (isFence) {
      inFence = true;
      current.push(line);
      offset = lineEnd;
      continue;
    }
    if (line.trim() === "") {
      if (current.length > 0) {
        revealed.push(current.join("\n"));
        current = [];
      }
      hasBoundary = true;
      boundaryEnd = lineEnd;
      offset = lineEnd;
      continue;
    }
    if (/^#{1,6} /.test(line) && isTerminated) {
      if (current.length > 0) {
        revealed.push(current.join("\n"));
        current = [];
      }
      revealed.push(line);
      hasBoundary = true;
      boundaryEnd = lineEnd;
      offset = lineEnd;
      continue;
    }
    current.push(line);
    offset = lineEnd;
  }
  return { revealed, rest: hasBoundary ? text.slice(boundaryEnd) : text };
}
