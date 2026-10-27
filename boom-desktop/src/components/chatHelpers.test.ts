/**
 * Unit tests for `splitRevealedSegments` in chatHelpers: the pure
 * splitter behind Grok-style block-reveal streaming in ChatView.
 *
 * No rendering: only the exported pure function is exercised, in the
 * plain node environment (same style as GroupMessageParts.test.ts).
 */
import { describe, expect, it } from "vitest";
import { animatedSegmentIndex, guardedSegments, splitCompleteSentences, splitRevealedSegments } from "./chatHelpers";

describe("splitRevealedSegments — paragraphs", () => {
  it("reveals blocks terminated by a blank line and keeps the tail in rest", () => {
    expect(splitRevealedSegments("A\n\nB\n\nC")).toEqual({
      revealed: ["A", "B"],
      rest: "C",
    });
  });

  it("a trailing blank line flushes the last block", () => {
    expect(splitRevealedSegments("A\n\nB\n\n")).toEqual({
      revealed: ["A", "B"],
      rest: "",
    });
    expect(splitRevealedSegments("A\n\n")).toEqual({
      revealed: ["A"],
      rest: "",
    });
  });

  it("keeps a multi-line paragraph as one segment", () => {
    expect(splitRevealedSegments("line one\nline two\n\nnext")).toEqual({
      revealed: ["line one\nline two"],
      rest: "next",
    });
  });
});

describe("splitRevealedSegments — no boundary yet", () => {
  it("a single unterminated paragraph reveals nothing", () => {
    expect(splitRevealedSegments("hello world")).toEqual({
      revealed: [],
      rest: "hello world",
    });
  });

  it("a paragraph terminated by a single newline (no blank line) reveals nothing", () => {
    expect(splitRevealedSegments("hello world\n")).toEqual({
      revealed: [],
      rest: "hello world\n",
    });
  });

  it("empty input reveals nothing", () => {
    expect(splitRevealedSegments("")).toEqual({ revealed: [], rest: "" });
  });
});

describe("splitRevealedSegments — code fences", () => {
  it("a blank line inside a fence does not split; the fence is one segment after close + boundary", () => {
    const text = "```ts\nconst a = 1;\n\nconst b = 2;\n```\n\nAfter";
    expect(splitRevealedSegments(text)).toEqual({
      revealed: ["```ts\nconst a = 1;\n\nconst b = 2;\n```"],
      rest: "After",
    });
  });

  it("a closed fence without a following blank line is not revealed yet", () => {
    const text = "```\ncode\n```\n";
    expect(splitRevealedSegments(text)).toEqual({
      revealed: [],
      rest: text,
    });
    // …and the blank line after the closing fence flushes it as one segment.
    expect(splitRevealedSegments("```\ncode\n```\n\n")).toEqual({
      revealed: ["```\ncode\n```"],
      rest: "",
    });
  });

  it("an unterminated fence reveals nothing after the fence start", () => {
    const text = "Before\n\n```\ncode\n\nmore code";
    expect(splitRevealedSegments(text)).toEqual({
      revealed: ["Before"],
      rest: "```\ncode\n\nmore code",
    });
  });

  it("a heading or blank line inside a fence is not a boundary", () => {
    const text = "```\n# not a heading\n\nstill code\n```\n\nNext";
    const { revealed, rest } = splitRevealedSegments(text);
    expect(revealed).toEqual(["```\n# not a heading\n\nstill code\n```"]);
    expect(rest).toBe("Next");
  });
});

describe("splitRevealedSegments — headings and lists", () => {
  it("a heading completes on its line end, without waiting for a blank line", () => {
    expect(splitRevealedSegments("# Title\nBody")).toEqual({
      revealed: ["# Title"],
      rest: "Body",
    });
    expect(splitRevealedSegments("## Section\n")).toEqual({
      revealed: ["## Section"],
      rest: "",
    });
  });

  it("an unterminated heading line is not revealed", () => {
    expect(splitRevealedSegments("# Title")).toEqual({
      revealed: [],
      rest: "# Title",
    });
  });

  it("a heading followed by a blank line still reveals only the heading once", () => {
    expect(splitRevealedSegments("# Title\n\nBody\n\n")).toEqual({
      revealed: ["# Title", "Body"],
      rest: "",
    });
  });

  it("a list block completes at a blank line, as one segment", () => {
    expect(splitRevealedSegments("- one\n- two\n- three\n\nNext")).toEqual({
      revealed: ["- one\n- two\n- three"],
      rest: "Next",
    });
  });
});

describe("splitRevealedSegments — invariants on a composite sample", () => {
  const sample =
    "# Title\n\nFirst para.\n\n```ts\nconst a = 1;\n\nconst b = 2;\n```\n\n- one\n- two\n\nLast para";

  it("splits the composite sample into the expected segments", () => {
    expect(splitRevealedSegments(sample)).toEqual({
      revealed: [
        "# Title",
        "First para.",
        "```ts\nconst a = 1;\n\nconst b = 2;\n```",
        "- one\n- two",
      ],
      rest: "Last para",
    });
  });

  it("no text loss: every non-empty line appears exactly once, in order", () => {
    const { revealed, rest } = splitRevealedSegments(sample);
    const recovered = [...revealed, rest]
      .join("\n")
      .split("\n")
      .filter((l) => l.trim() !== "");
    const original = sample.split("\n").filter((l) => l.trim() !== "");
    expect(recovered).toEqual(original);
  });

  it("prefix stability: revealed only ever grows as the text is extended", () => {
    let prev: string[] = [];
    // Walk every prefix of the sample, character by character.
    for (let i = 0; i <= sample.length; i++) {
      const { revealed } = splitRevealedSegments(sample.slice(0, i));
      expect(revealed.slice(0, prev.length)).toEqual(prev);
      prev = revealed;
    }
    // Explicit extension check from a mid-stream snapshot.
    const mid = splitRevealedSegments(sample.slice(0, 30)).revealed;
    const full = splitRevealedSegments(sample).revealed;
    expect(full.slice(0, mid.length)).toEqual(mid);
  });
});

describe("splitCompleteSentences (P2.2 first-paint guard)", () => {
  it("reveals only sentences closed by punctuation + whitespace", () => {
    expect(splitCompleteSentences("One. Two. Three")).toEqual({
      sentences: ["One.", "Two."],
      rest: "Three",
    });
  });

  it("a trailing number fragment is never cut early", () => {
    // "141." looks like a sentence end until "5" proves it is a decimal.
    expect(splitCompleteSentences("Giá là 141.")).toEqual({
      sentences: [],
      rest: "Giá là 141.",
    });
    expect(splitCompleteSentences("Giá là 141.5 triệu đồng. Rẻ")).toEqual({
      sentences: ["Giá là 141.5 triệu đồng."],
      rest: "Rẻ",
    });
  });

  it("keeps closing quotes with their sentence", () => {
    expect(splitCompleteSentences('Anh nói "xong rồi." Rồi đi.')).toEqual({
      sentences: ['Anh nói "xong rồi."'],
      rest: "Rồi đi.",
    });
  });

  it("is prefix-stable as text grows", () => {
    let prev: string[] = [];
    const sample = "First one. Second one! Is it three? Yes… maybe";
    for (let i = 0; i <= sample.length; i++) {
      const { sentences } = splitCompleteSentences(sample.slice(0, i));
      expect(sentences.slice(0, prev.length)).toEqual(prev);
      prev = sentences;
    }
  });
});

describe("guardedSegments (P2.2)", () => {
  it("falls back to sentences while no block has completed", () => {
    expect(guardedSegments("One. Two. Three")).toEqual({
      revealed: ["One.", "Two."],
      rest: "Three",
    });
  });

  it("prefers real blocks the moment a boundary lands", () => {
    expect(guardedSegments("One. Two.\n\nThree")).toEqual({
      revealed: ["One. Two."],
      rest: "Three",
    });
  });

  it("reveals nothing for a lone unterminated fragment", () => {
    expect(guardedSegments("Đang viết dở")).toEqual({
      revealed: [],
      rest: "Đang viết dở",
    });
  });
});

describe("animatedSegmentIndex (P2.8 burst coalescing)", () => {
  it("animates only the newest segment of a batch", () => {
    expect(animatedSegmentIndex(0, 3)).toBe(2);
    expect(animatedSegmentIndex(2, 3)).toBe(2);
  });

  it("animates a single normal landing", () => {
    expect(animatedSegmentIndex(0, 1)).toBe(0);
  });

  it("animates nothing when the count did not grow", () => {
    expect(animatedSegmentIndex(3, 3)).toBe(-1);
    expect(animatedSegmentIndex(3, 2)).toBe(-1);
  });
});
