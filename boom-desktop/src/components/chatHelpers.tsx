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

/**
 * Split `text` at SENTENCE boundaries (Phase 2 — P2.2 first-paint
 * guard). A sentence counts as complete only when its terminating
 * punctuation is followed by whitespace — mid-stream, a trailing
 * "…giá 141." must not be revealed before the continuation ("5
 * triệu") proves the sentence really ended. Closing quotes/brackets
 * after the punctuation belong to the sentence.
 *
 * Prefix-stable: once a sentence is complete it stays complete under
 * any extension of the text.
 */
export function splitCompleteSentences(text: string): {
  sentences: string[];
  rest: string;
} {
  const sentences: string[] = [];
  let start = 0;
  const re = /[.!?…]+["'”’)\]]*\s+/g;
  let m: RegExpExecArray | null;
  while ((m = re.exec(text)) !== null) {
    const end = m.index + m[0].length;
    const s = text.slice(start, end).trim();
    if (s) sentences.push(s);
    start = end;
  }
  return { sentences, rest: text.slice(start) };
}

/**
 * The guarded split used by the live path once the first-paint guard
 * trips (~2s into a turn with no completed block): reveal at sentence
 * boundaries inside the pending block instead of leaving the user
 * staring at a status line. As soon as a real block boundary lands,
 * the base splitter takes over — its blocks contain the sentences, so
 * nothing already shown is ever taken back.
 */
export function guardedSegments(text: string): {
  revealed: string[];
  rest: string;
} {
  const base = splitRevealedSegments(text);
  if (base.revealed.length > 0) return base;
  const { sentences, rest } = splitCompleteSentences(base.rest);
  return { revealed: sentences, rest };
}

/**
 * Burst coalescing for segment landings (Phase 2 — P2.8): within one
 * render batch only the NEWEST newly-landed segment animates; the
 * rest appear statically. Returns the index to animate, or -1 when
 * nothing new landed (or nothing should animate). A segment that
 * landed statically can never become the animated one later: the
 * animated index is always the last one of a strictly growing count.
 */
export function animatedSegmentIndex(
  prevCount: number,
  nextCount: number,
): number {
  return nextCount > prevCount ? nextCount - 1 : -1;
}
