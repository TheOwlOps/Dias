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
