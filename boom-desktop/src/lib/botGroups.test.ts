import { describe, expect, it } from "vitest";

import { findMentions, parseGroup } from "./botGroups";
import type { BotRef } from "./botGroups";

/**
 * Tests for lib/botGroups parseGroup + findMentions.
 *
 * The describe titles say "lib/botGroups parseGroup" on purpose: there is
 * another parseGroup in components/GroupManager.tsx and these cases pin
 * THIS module's behaviour only.
 *
 * All expectations are the current code's real behaviour (read from
 * botGroups.ts before writing):
 *  - isRecord is `typeof v === "object" && v !== null`, so an array passes
 *    isRecord and fails later on group.id (pinned below).
 *  - stringList only filters by type: duplicates and "" survive.
 *  - chief_bot_id is `typeof string ? value : null` and the key is always
 *    present in the returned object.
 *  - created_at is optString: any non-string becomes "".
 */

// ---------------------------------------------------------------------------
// Fixtures / helpers
// ---------------------------------------------------------------------------

function baseGroup(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    id: "g1",
    name: "Team",
    bot_ids: ["a", "b"],
    chief_bot_id: "a",
    created_at: "2026-01-01T00:00:00Z",
    ...overrides,
  };
}

const ala: BotRef = { id: "bot-ala", name: "Ala", avatar_emoji: "🦉" };
const alaList: BotRef = { id: "bot-ala-list", name: "Ala List", avatar_emoji: "📋" };
const bee: BotRef = { id: "bot-b", name: "B", avatar_emoji: "🐝" };
const ay: BotRef = { id: "bot-a", name: "A", avatar_emoji: "🅰️" };
const mail: BotRef = { id: "bot-mail", name: "Mail", avatar_emoji: "✉️" };
const aPlusB: BotRef = { id: "bot-aplusb", name: "A+B", avatar_emoji: "➕" };

// ---------------------------------------------------------------------------
// 1. parseGroup — chief_bot_id
// ---------------------------------------------------------------------------

describe("lib/botGroups parseGroup chief_bot_id", () => {
  it("keeps a string chief_bot_id and the key exists in the result", () => {
    const group = parseGroup(baseGroup({ chief_bot_id: "bot-9" }));
    expect(group.chief_bot_id).toBe("bot-9");
    expect(group).toHaveProperty("chief_bot_id");
    expect(Object.keys(group)).toContain("chief_bot_id");
  });

  it('keeps an empty-string chief_bot_id as ""', () => {
    expect(parseGroup(baseGroup({ chief_bot_id: "" })).chief_bot_id).toBe("");
  });

  it("maps a null chief_bot_id to null", () => {
    expect(parseGroup(baseGroup({ chief_bot_id: null })).chief_bot_id).toBeNull();
  });

  it("maps a missing chief_bot_id to null", () => {
    const input = baseGroup();
    delete input.chief_bot_id;
    expect(parseGroup(input).chief_bot_id).toBeNull();
  });

  it("maps an undefined chief_bot_id to null", () => {
    expect(parseGroup(baseGroup({ chief_bot_id: undefined })).chief_bot_id).toBeNull();
  });

  it("maps a numeric chief_bot_id (42) to null without throwing", () => {
    expect(() => parseGroup(baseGroup({ chief_bot_id: 42 }))).not.toThrow();
    expect(parseGroup(baseGroup({ chief_bot_id: 42 })).chief_bot_id).toBeNull();
  });

  it("maps boolean and object chief_bot_id values to null", () => {
    expect(parseGroup(baseGroup({ chief_bot_id: true })).chief_bot_id).toBeNull();
    expect(parseGroup(baseGroup({ chief_bot_id: {} })).chief_bot_id).toBeNull();
  });

  it("maps an array chief_bot_id to null", () => {
    expect(parseGroup(baseGroup({ chief_bot_id: ["bot-1"] })).chief_bot_id).toBeNull();
  });
});

// ---------------------------------------------------------------------------
// 2. parseGroup — bot_ids via stringList
// ---------------------------------------------------------------------------

describe("lib/botGroups parseGroup bot_ids (stringList)", () => {
  it("keeps a string array in order", () => {
    expect(parseGroup(baseGroup({ bot_ids: ["a", "b"] })).bot_ids).toEqual(["a", "b"]);
  });

  it("drops non-string entries and keeps the remaining strings in order", () => {
    expect(
      parseGroup(baseGroup({ bot_ids: ["a", 1, null, "b", {}, true] })).bot_ids,
    ).toEqual(["a", "b"]);
  });

  it("maps a missing bot_ids to []", () => {
    const input = baseGroup();
    delete input.bot_ids;
    expect(parseGroup(input).bot_ids).toEqual([]);
  });

  it("maps a non-array bot_ids (a bare string) to []", () => {
    expect(parseGroup(baseGroup({ bot_ids: "a" })).bot_ids).toEqual([]);
  });

  it("maps a null bot_ids to []", () => {
    expect(parseGroup(baseGroup({ bot_ids: null })).bot_ids).toEqual([]);
  });

  // Pin: stringList filters by type only — it does not dedupe and does not
  // drop empty strings.
  it('keeps duplicates and empty strings (["a","a"] and [""])', () => {
    expect(parseGroup(baseGroup({ bot_ids: ["a", "a"] })).bot_ids).toEqual(["a", "a"]);
    expect(parseGroup(baseGroup({ bot_ids: [""] })).bot_ids).toEqual([""]);
  });
});

// ---------------------------------------------------------------------------
// 3. parseGroup — id / name errors and exact output shape
// ---------------------------------------------------------------------------

describe("lib/botGroups parseGroup id/name validation", () => {
  it("throws the group.id message when id is missing", () => {
    const input = baseGroup();
    delete input.id;
    expect(() => parseGroup(input)).toThrow(
      "malformed response: group.id must be a string",
    );
  });

  it("throws the group.id message when id is a number (123)", () => {
    expect(() => parseGroup(baseGroup({ id: 123 }))).toThrow(
      "malformed response: group.id must be a string",
    );
  });

  it("throws the group.id message when id is null", () => {
    expect(() => parseGroup(baseGroup({ id: null }))).toThrow(
      "malformed response: group.id must be a string",
    );
  });

  it("throws the group.name message when name is missing", () => {
    const input = baseGroup();
    delete input.name;
    expect(() => parseGroup(input)).toThrow(
      "malformed response: group.name must be a string",
    );
  });

  it("throws the group.name message when name is a number (42)", () => {
    expect(() => parseGroup(baseGroup({ name: 42 }))).toThrow(
      "malformed response: group.name must be a string",
    );
  });

  it('does not throw for an empty-string name ("")', () => {
    expect(() => parseGroup(baseGroup({ name: "" }))).not.toThrow();
    expect(parseGroup(baseGroup({ name: "" })).name).toBe("");
  });

  it("returns exactly the 5 BotGroup keys, ignoring unknown extra fields", () => {
    const group = parseGroup(
      baseGroup({ extra_field: "ignored", another: 123 }),
    );
    expect(group).toEqual({
      id: "g1",
      name: "Team",
      bot_ids: ["a", "b"],
      chief_bot_id: "a",
      created_at: "2026-01-01T00:00:00Z",
    });
    expect(Object.keys(group)).toHaveLength(5);
  });
});

// ---------------------------------------------------------------------------
// 4. parseGroup — non-record input + created_at
// ---------------------------------------------------------------------------

describe("lib/botGroups parseGroup non-record input and created_at", () => {
  it("throws the bot-group-entry message for null", () => {
    expect(() => parseGroup(null)).toThrow("malformed response: bot group entry");
  });

  it("throws the bot-group-entry message for undefined", () => {
    expect(() => parseGroup(undefined)).toThrow("malformed response: bot group entry");
  });

  it("throws the bot-group-entry message for a string", () => {
    expect(() => parseGroup("str")).toThrow("malformed response: bot group entry");
  });

  it("throws the bot-group-entry message for a number (42)", () => {
    expect(() => parseGroup(42)).toThrow("malformed response: bot group entry");
  });

  // Pin / quirk: an array is `typeof "object"` and non-null, so it PASSES
  // isRecord; the failure is deferred to reqString on id, so the message is
  // the group.id one, not the bot-group-entry one.
  it("array input passes isRecord and fails on group.id instead", () => {
    expect(() => parseGroup([])).toThrow(
      "malformed response: group.id must be a string",
    );
    expect(() => parseGroup(["g1"])).toThrow(
      "malformed response: group.id must be a string",
    );
  });

  it('maps a missing created_at to ""', () => {
    const input = baseGroup();
    delete input.created_at;
    expect(parseGroup(input).created_at).toBe("");
  });

  it('maps a numeric created_at to ""', () => {
    expect(parseGroup(baseGroup({ created_at: 123 })).created_at).toBe("");
  });

  it('maps a null created_at to ""', () => {
    expect(parseGroup(baseGroup({ created_at: null })).created_at).toBe("");
  });

  it("keeps a string created_at unchanged", () => {
    expect(
      parseGroup(baseGroup({ created_at: "2026-10-23T01:00:00Z" })).created_at,
    ).toBe("2026-10-23T01:00:00Z");
  });
});

// ---------------------------------------------------------------------------
// 5. findMentions
// ---------------------------------------------------------------------------

describe("lib/botGroups findMentions", () => {
  it("returns [] when the text contains no @", () => {
    expect(findMentions("hello Ala, no mention here", [ala])).toEqual([]);
  });

  it("returns [] when there are no members", () => {
    expect(findMentions("@Ala ơi", [])).toEqual([]);
  });

  it("matches a member mentioned at the start of the text", () => {
    expect(findMentions("@Ala ơi", [ala])).toEqual([ala]);
  });

  it("matches case-insensitively and returns the original member", () => {
    expect(findMentions("@ala ơi", [ala])).toEqual([ala]);
  });

  it("deduplicates repeated mentions of the same member (even across cases)", () => {
    expect(findMentions("@Ala @ala", [ala])).toEqual([ala]);
  });

  // Pin: members are sorted longest-name-first before building the regex
  // alternation, so the longer name wins over its own prefix.
  it("prefers the longest name: '@Ala List' matches 'Ala List', not 'Ala'", () => {
    expect(findMentions("@Ala List ơi", [ala, alaList])).toEqual([alaList]);
  });

  it("returns members in order of first appearance in the text", () => {
    expect(findMentions("@B @A", [ay, bee])).toEqual([bee, ay]);
  });

  // Pin: the regex requires start / whitespace / ([\"'@ before the @, so
  // the @ inside an email address (preceded by a letter) never matches.
  it("does not match the @ inside an email address", () => {
    expect(findMentions("bob@mail.com", [mail])).toEqual([]);
  });

  // Pin: regex metacharacters in names are escaped, so "A+B" is literal.
  it("matches a name containing regex characters literally ('A+B')", () => {
    expect(findMentions("@A+B ơi", [aPlusB])).toEqual([aPlusB]);
  });

  it("returns [] for an @name that is not a member", () => {
    expect(findMentions("@Nobody ơi", [ala])).toEqual([]);
  });
});
