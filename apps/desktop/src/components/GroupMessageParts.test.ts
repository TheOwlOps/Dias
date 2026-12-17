/**
 * Unit tests for the pure mention helpers in GroupMessageParts:
 * `getMentionQuery` (composer autocomplete detection) and
 * `tokenizeMentions` (splitting message text into text / mention tokens).
 *
 * No rendering: only the exported pure functions are exercised, in the
 * plain node environment. Expectations are pinned to the real behavior
 * of the source (read before writing), including its quirks:
 *  - a bare "@" already yields an (empty) query — the picker opens;
 *  - `tokenizeMentions` emits the boundary prefix character (space, "(",
 *    ...) as its OWN text token, separate from the preceding text;
 *  - mention token text uses the member's canonical name, so joining
 *    token texts does NOT always reproduce the input (see "@ala" case).
 */
import { describe, expect, it } from "vitest";
import { getMentionQuery, isCoordinationMessage, parseHandoffNotice, planStepGlyph, tokenizeMentions } from "./GroupMessageParts";
import type { MentionToken } from "./GroupMessageParts";
import type { BotRef } from "../lib/botGroups";

function member(id: string, name: string): BotRef {
  return { id, name, avatar_emoji: "🤖" };
}

const ala = member("bot-ala", "Ala");
const alaList = member("bot-ala-list", "Ala List");
const mail = member("bot-mail", "Mail");
const aPlusB = member("bot-aplusb", "A+B");

/** Compact view of a token list: [type, text] pairs. */
function shape(tokens: MentionToken[]): Array<[string, string]> {
  return tokens.map((t) => [t.type, t.text]);
}

describe("getMentionQuery", () => {
  it("bare @ at start opens the picker with an empty query", () => {
    expect(getMentionQuery("@", 1)).toEqual({ query: "", start: 0 });
  });

  it("bare @ after a space opens the picker with an empty query", () => {
    expect(getMentionQuery("hi @", 4)).toEqual({ query: "", start: 3 });
  });

  it("returns the typed query and the @ index after a space", () => {
    expect(getMentionQuery("hi @al", 6)).toEqual({ query: "al", start: 3 });
  });

  it("returns the query for a mention at the very start", () => {
    expect(getMentionQuery("@al", 3)).toEqual({ query: "al", start: 0 });
  });

  it("treats an opening paren as a valid boundary before @", () => {
    expect(getMentionQuery("(@al", 4)).toEqual({ query: "al", start: 1 });
  });

  it("returns null for plain text without @", () => {
    expect(getMentionQuery("hello", 5)).toBeNull();
  });

  it("returns null for an empty value", () => {
    expect(getMentionQuery("", 0)).toBeNull();
  });

  it("returns null for an email address (bob@mail.com)", () => {
    expect(getMentionQuery("bob@mail.com", 13)).toBeNull();
  });

  it("returns null when @ directly follows a letter (a@b)", () => {
    expect(getMentionQuery("a@b", 3)).toBeNull();
  });

  it("only looks at the text before the caret (caret mid-sentence)", () => {
    expect(getMentionQuery("hi @al bạn", 6)).toEqual({
      query: "al",
      start: 3,
    });
  });

  it("allows spaces inside the query (names with spaces)", () => {
    expect(getMentionQuery("@ala li", 7)).toEqual({
      query: "ala li",
      start: 0,
    });
  });

  it("matches unicode letters in the query (\\p{L})", () => {
    expect(getMentionQuery("@việt", 5)).toEqual({ query: "việt", start: 0 });
  });

  it("allows a trailing hyphen and a leading digit in the query", () => {
    expect(getMentionQuery("@al-", 4)).toEqual({ query: "al-", start: 0 });
    expect(getMentionQuery("@1a", 3)).toEqual({ query: "1a", start: 0 });
  });

  it("returns null for @ followed by a space (query cannot start blank)", () => {
    expect(getMentionQuery("@ ", 2)).toBeNull();
  });
});

describe("planStepGlyph", () => {
  // Glyphs mirror the live stream bubble in GroupChatView, plus the
  // blocked branch that bubble's inline map swallows into "·".
  it("maps done to a check mark", () => {
    expect(planStepGlyph("done")).toBe("✓");
  });

  it("maps in_progress to a right-pointing triangle", () => {
    expect(planStepGlyph("in_progress")).toBe("▸");
  });

  it("maps blocked to the no-entry glyph (not the pending dot)", () => {
    expect(planStepGlyph("blocked")).toBe("⊘");
  });

  it("maps pending to the middle dot, like the stream bubble", () => {
    expect(planStepGlyph("pending")).toBe("·");
  });
});

describe("tokenizeMentions", () => {
  it("returns the whole input as one text token when there are no members", () => {
    expect(tokenizeMentions("@Ala hi", [])).toEqual([
      { type: "text", text: "@Ala hi" },
    ]);
  });

  it("returns one text token when the text has no mention", () => {
    expect(tokenizeMentions("hello world", [ala])).toEqual([
      { type: "text", text: "hello world" },
    ]);
  });

  it("splits a leading mention from the following text, keeping the member object", () => {
    const tokens = tokenizeMentions("@Ala hi", [ala]);
    expect(shape(tokens)).toEqual([
      ["mention", "@Ala"],
      ["text", " hi"],
    ]);
    expect(tokens[0].member).toBe(ala);
    expect(tokens[0].member?.id).toBe("bot-ala");
  });

  it("splits a mid-text mention; the space prefix is its own text token (pin)", () => {
    // Real behavior: the boundary prefix char captured by the regex is
    // pushed as a separate text token, so "hi " arrives as "hi" + " ".
    const tokens = tokenizeMentions("hi @Ala!", [ala]);
    expect(shape(tokens)).toEqual([
      ["text", "hi"],
      ["text", " "],
      ["mention", "@Ala"],
      ["text", "!"],
    ]);
    expect(tokens[2].member).toBe(ala);
  });

  it("canonicalizes the mention text to the member's exact name (pin)", () => {
    // Input "@ala" renders as "@Ala": joining token texts does NOT
    // reproduce the input for this case.
    const tokens = tokenizeMentions("@ala", [ala]);
    expect(tokens).toHaveLength(1);
    expect(tokens[0].type).toBe("mention");
    expect(tokens[0].text).toBe("@Ala");
    expect(tokens[0].member).toBe(ala);
  });

  it("matches the longest member name first", () => {
    const tokens = tokenizeMentions("@Ala List", [ala, alaList]);
    expect(tokens).toHaveLength(1);
    expect(tokens[0].type).toBe("mention");
    expect(tokens[0].text).toBe("@Ala List");
    expect(tokens[0].member).toBe(alaList);
  });

  it("does not dedupe repeated mentions of the same member (pin)", () => {
    const tokens = tokenizeMentions("@Ala @Ala", [ala]);
    const mentions = tokens.filter((t) => t.type === "mention");
    expect(mentions).toHaveLength(2);
    expect(mentions.every((t) => t.member === ala)).toBe(true);
    expect(shape(tokens)).toEqual([
      ["mention", "@Ala"],
      ["text", " "],
      ["mention", "@Ala"],
    ]);
  });

  it("leaves an unknown @name as plain text", () => {
    expect(tokenizeMentions("@Unknown", [ala])).toEqual([
      { type: "text", text: "@Unknown" },
    ]);
  });

  it("does not treat an email address as a mention", () => {
    expect(tokenizeMentions("bob@mail.com", [mail])).toEqual([
      { type: "text", text: "bob@mail.com" },
    ]);
  });

  it("handles a mention wrapped in parentheses", () => {
    const tokens = tokenizeMentions("(@Ala)", [ala]);
    expect(shape(tokens)).toEqual([
      ["text", "("],
      ["mention", "@Ala"],
      ["text", ")"],
    ]);
  });

  it("matches member names containing regex metacharacters (A+B)", () => {
    const tokens = tokenizeMentions("@A+B", [aPlusB]);
    expect(tokens).toHaveLength(1);
    expect(tokens[0].type).toBe("mention");
    expect(tokens[0].text).toBe("@A+B");
    expect(tokens[0].member).toBe(aPlusB);
  });

  it("joining token texts reproduces the input (except canonical-name cases)", () => {
    const inputs = [
      "@Ala hi",
      "hi @Ala!",
      "(@Ala)",
      "@Ala @Ala",
      "plain text, no bots",
    ];
    for (const input of inputs) {
      const joined = tokenizeMentions(input, [ala])
        .map((t) => t.text)
        .join("");
      expect(joined).toBe(input);
    }
  });
});

describe("parseHandoffNotice / isCoordinationMessage (Wave 2)", () => {
  it("parses the live handoff route core emits ({from} -> {to})", () => {
    expect(parseHandoffNotice("🤝 Alpha -> Beta")).toEqual({ from: "Alpha", to: "Beta" });
    expect(parseHandoffNotice("🤝 Chief Bot -> Ala List")).toEqual({
      from: "Chief Bot",
      to: "Ala List",
    });
  });

  it("rejects system text that is not a handoff notice", () => {
    expect(parseHandoffNotice("🤝 no route here")).toBeNull();
    expect(parseHandoffNotice("/help output")).toBeNull();
    expect(parseHandoffNotice("Alpha -> Beta")).toBeNull();
  });

  it("classifies DM records and handoff notices as coordination", () => {
    expect(isCoordinationMessage({ bot_id: "__dm__", text: "x" })).toBe(true);
    expect(isCoordinationMessage({ bot_id: "bot-1", dm_id: "dm_1", text: "x" })).toBe(true);
    expect(isCoordinationMessage({ bot_id: "system", text: "🤝 A -> B" })).toBe(true);
  });

  it("does not classify ordinary or slash system rows as coordination", () => {
    expect(isCoordinationMessage({ bot_id: "system", text: "help text" })).toBe(false);
    expect(isCoordinationMessage({ bot_id: "bot-1", text: "hello" })).toBe(false);
    expect(isCoordinationMessage({ bot_id: "", text: "hi" })).toBe(false);
  });
});
