import { describe, expect, it } from "vitest";

import {
  audienceHasIgnoredMentions,
  deriveGroupAudience,
  effectiveChief,
  type GroupAudience,
} from "./groupAudience";
import type { BotRef } from "./botGroups";

/**
 * Tests for lib/groupAudience — matrix from REPORT-tests-design.md §1
 * (worker/w2-tests-design): 39 cases = deriveGroupAudience 23 +
 * effectiveChief 8 + audienceHasIgnoredMentions 8.
 *
 * All expectations are the frontend code's real behaviour (read from
 * groupAudience.ts @190a48f before writing):
 *  - Branch order in deriveGroupAudience: empty -> fanout -> mentions
 *    -> chief. A non-member fromBotId deliberately falls through to
 *    mentions/chief (frontend choice, pinned — it differs from the
 *    backend, which would fan out for a known external sender).
 *  - findMentions behaviour (case-insensitive, longest-name-first,
 *    dedupe, first-mention order, email is not a mention) is covered
 *    in depth by botGroups.test.ts; only integration cases are kept
 *    here (DA-17 / DA-20).
 */

// ---------------------------------------------------------------------------
// Fixtures (REPORT-tests-design.md §1.2)
// ---------------------------------------------------------------------------

const ala: BotRef = { id: "bot-a", name: "Ala", avatar_emoji: "🦉" };
const bee: BotRef = { id: "bot-b", name: "Bee", avatar_emoji: "🐝" };
const cid: BotRef = { id: "bot-c", name: "Cid", avatar_emoji: "🐙" };
const alaList: BotRef = { id: "bot-al", name: "Ala List", avatar_emoji: "📋" };
const mail: BotRef = { id: "bot-m", name: "Mail", avatar_emoji: "✉️" };
const trio: BotRef[] = [ala, bee, cid]; // group order fixed: A, B, C

// ---------------------------------------------------------------------------
// deriveGroupAudience — empty branch (highest priority)
// ---------------------------------------------------------------------------

describe("lib/groupAudience deriveGroupAudience empty", () => {
  it("DA-01: empty members with no sender returns empty", () => {
    expect(
      deriveGroupAudience({ fromBotId: null, text: "", members: [] }),
    ).toEqual({ kind: "empty" });
  });

  it("DA-02: empty check runs before fanout and mentions", () => {
    expect(
      deriveGroupAudience({
        fromBotId: "bot-a",
        text: "@Ala hi",
        members: [],
        chiefBotId: "bot-a",
      }),
    ).toEqual({ kind: "empty" });
  });
});

// ---------------------------------------------------------------------------
// deriveGroupAudience — fanout branch (send-as bot is a member)
// ---------------------------------------------------------------------------

describe("lib/groupAudience deriveGroupAudience fanout", () => {
  it("DA-03: member sender fans out to every other member in group order", () => {
    const result = deriveGroupAudience({
      fromBotId: "bot-b",
      text: "hello",
      members: trio,
    });
    expect(result).toEqual({
      kind: "fanout",
      sender: bee,
      recipients: [ala, cid],
    });
    if (result.kind === "fanout") expect(result.sender).toBe(bee);
  });

  it("DA-04: first member as sender fans out to the rest", () => {
    expect(
      deriveGroupAudience({ fromBotId: "bot-a", text: "hello", members: trio }),
    ).toEqual({ kind: "fanout", sender: ala, recipients: [bee, cid] });
  });

  it("DA-05: last member as sender fans out to the rest", () => {
    expect(
      deriveGroupAudience({ fromBotId: "bot-c", text: "hello", members: trio }),
    ).toEqual({ kind: "fanout", sender: cid, recipients: [ala, bee] });
  });

  it("DA-06: single-member group is still fanout with empty recipients", () => {
    expect(
      deriveGroupAudience({
        fromBotId: "bot-a",
        text: "hello",
        members: [ala],
      }),
    ).toEqual({ kind: "fanout", sender: ala, recipients: [] });
  });

  it("DA-07: fanout ignores mentions entirely", () => {
    expect(
      deriveGroupAudience({
        fromBotId: "bot-a",
        text: "@Cid please",
        members: trio,
      }),
    ).toEqual({ kind: "fanout", sender: ala, recipients: [bee, cid] });
  });

  it("DA-08: fanout ignores the chief", () => {
    expect(
      deriveGroupAudience({
        fromBotId: "bot-a",
        text: "hello",
        members: trio,
        chiefBotId: "bot-c",
      }),
    ).toEqual({ kind: "fanout", sender: ala, recipients: [bee, cid] });
  });
});

// ---------------------------------------------------------------------------
// deriveGroupAudience — fall-through when fromBotId is not a member
// ---------------------------------------------------------------------------

describe("lib/groupAudience deriveGroupAudience non-member fall-through", () => {
  it("DA-09: non-member sender with a valid mention falls through to mentions", () => {
    expect(
      deriveGroupAudience({
        fromBotId: "bot-outsider",
        text: "@Bee hi",
        members: trio,
        chiefBotId: "bot-a",
      }),
    ).toEqual({ kind: "mentions", targets: [bee] });
  });

  it("DA-10: non-member sender with plain text falls through to the designated chief", () => {
    expect(
      deriveGroupAudience({
        fromBotId: "bot-outsider",
        text: "hello",
        members: trio,
        chiefBotId: "bot-c",
      }),
    ).toEqual({ kind: "chief", chief: cid });
  });

  it("DA-11: non-member sender with plain text and no chief falls to the first member", () => {
    expect(
      deriveGroupAudience({
        fromBotId: "bot-outsider",
        text: "hello",
        members: trio,
      }),
    ).toEqual({ kind: "chief", chief: ala });
  });

  it("DA-12: empty-string fromBotId behaves like null/undefined", () => {
    expect(
      deriveGroupAudience({ fromBotId: "", text: "hello", members: trio }),
    ).toEqual({ kind: "chief", chief: ala });
  });

  it("DA-13: non-member sender with an unknown mention falls through to chief", () => {
    expect(
      deriveGroupAudience({
        fromBotId: "bot-outsider",
        text: "@Nobody hi",
        members: trio,
      }),
    ).toEqual({ kind: "chief", chief: ala });
  });
});

// ---------------------------------------------------------------------------
// deriveGroupAudience — mentions branch (no valid fromBotId)
// ---------------------------------------------------------------------------

describe("lib/groupAudience deriveGroupAudience mentions", () => {
  it("DA-14: a valid mention targets only the mentioned member", () => {
    expect(
      deriveGroupAudience({ fromBotId: null, text: "@Bee hi", members: trio }),
    ).toEqual({ kind: "mentions", targets: [bee] });
  });

  it("DA-15: multiple targets keep first-mention order, not group order", () => {
    expect(
      deriveGroupAudience({
        fromBotId: null,
        text: "@Cid @Ala go",
        members: trio,
      }),
    ).toEqual({ kind: "mentions", targets: [cid, ala] });
  });

  it("DA-16: repeated mentions dedupe case-insensitively", () => {
    expect(
      deriveGroupAudience({
        fromBotId: null,
        text: "@bee @Bee again",
        members: trio,
      }),
    ).toEqual({ kind: "mentions", targets: [bee] });
  });

  it("DA-17: longest name wins over its own prefix", () => {
    expect(
      deriveGroupAudience({
        fromBotId: null,
        text: "@Ala List hi",
        members: [ala, alaList],
      }),
    ).toEqual({ kind: "mentions", targets: [alaList] });
  });

  it("DA-18: an unknown mention falls through to chief instead of empty mentions", () => {
    expect(
      deriveGroupAudience({
        fromBotId: null,
        text: "@Nobody hi",
        members: trio,
      }),
    ).toEqual({ kind: "chief", chief: ala });
  });

  it("DA-19: mentions win over chief triage", () => {
    expect(
      deriveGroupAudience({
        fromBotId: null,
        text: "@Bee hi",
        members: trio,
        chiefBotId: "bot-c",
      }),
    ).toEqual({ kind: "mentions", targets: [bee] });
  });

  it("DA-20: an @ inside an email address is not a mention", () => {
    expect(
      deriveGroupAudience({
        fromBotId: null,
        text: "bob@mail.com",
        members: [mail],
      }),
    ).toEqual({ kind: "chief", chief: mail });
  });
});

// ---------------------------------------------------------------------------
// deriveGroupAudience — chief branch (final fall-through)
// ---------------------------------------------------------------------------

describe("lib/groupAudience deriveGroupAudience chief", () => {
  it("DA-21: designated chief wins even when not the first member", () => {
    expect(
      deriveGroupAudience({
        fromBotId: null,
        text: "hello",
        members: trio,
        chiefBotId: "bot-c",
      }),
    ).toEqual({ kind: "chief", chief: cid });
  });

  it("DA-22: null, undefined and empty-string chief all fall back to the first member", () => {
    expect(
      deriveGroupAudience({
        fromBotId: null,
        text: "hello",
        members: trio,
        chiefBotId: null,
      }),
    ).toEqual({ kind: "chief", chief: ala });
    expect(
      deriveGroupAudience({ fromBotId: null, text: "hello", members: trio }),
    ).toEqual({ kind: "chief", chief: ala });
    expect(
      deriveGroupAudience({
        fromBotId: null,
        text: "hello",
        members: trio,
        chiefBotId: "",
      }),
    ).toEqual({ kind: "chief", chief: ala });
  });

  it("DA-23: a stale chief id falls back to the first member", () => {
    expect(
      deriveGroupAudience({
        fromBotId: null,
        text: "hello",
        members: trio,
        chiefBotId: "bot-gone",
      }),
    ).toEqual({ kind: "chief", chief: ala });
  });
});

// ---------------------------------------------------------------------------
// effectiveChief (direct)
// ---------------------------------------------------------------------------

describe("lib/groupAudience effectiveChief", () => {
  it("EC-01: returns the designated chief in the middle of the group", () => {
    expect(effectiveChief(trio, "bot-b")).toBe(bee);
  });

  it("EC-02: returns the designated chief when it is the first member", () => {
    expect(effectiveChief(trio, "bot-a")).toBe(ala);
  });

  it("EC-03: null chief falls back to the first member", () => {
    expect(effectiveChief(trio, null)).toBe(ala);
  });

  it("EC-04: undefined and empty-string chief fall back to the first member", () => {
    expect(effectiveChief(trio, undefined)).toBe(ala);
    expect(effectiveChief(trio, "")).toBe(ala);
  });

  it("EC-05: a stale chief id falls back to the first member", () => {
    expect(effectiveChief(trio, "bot-gone")).toBe(ala);
  });

  it("EC-06: empty members with a chief id returns null", () => {
    expect(effectiveChief([], "bot-a")).toBeNull();
  });

  it("EC-07: empty members with null chief returns null", () => {
    expect(effectiveChief([], null)).toBeNull();
  });

  it("EC-08: single member with a stale chief falls back to that member", () => {
    expect(effectiveChief([bee], "bot-gone")).toBe(bee);
  });
});

// ---------------------------------------------------------------------------
// audienceHasIgnoredMentions
// ---------------------------------------------------------------------------

describe("lib/groupAudience audienceHasIgnoredMentions", () => {
  it("IM-01: a real fanout audience with a valid mention reports ignored mentions", () => {
    const text = "@Cid please";
    const a = deriveGroupAudience({ fromBotId: "bot-a", text, members: trio });
    expect(a.kind).toBe("fanout");
    expect(audienceHasIgnoredMentions(a, text, trio)).toBe(true);
  });

  it("IM-02: fanout with plain text reports no ignored mentions", () => {
    const text = "hello";
    const a = deriveGroupAudience({ fromBotId: "bot-a", text, members: trio });
    expect(a.kind).toBe("fanout");
    expect(audienceHasIgnoredMentions(a, text, trio)).toBe(false);
  });

  it("IM-03: fanout with an unknown mention reports no ignored mentions", () => {
    const text = "@Nobody hi";
    const a = deriveGroupAudience({ fromBotId: "bot-a", text, members: trio });
    expect(a.kind).toBe("fanout");
    expect(audienceHasIgnoredMentions(a, text, trio)).toBe(false);
  });

  it("IM-04: fanout with a lowercase mention reports ignored mentions", () => {
    const text = "@bee hi";
    const a = deriveGroupAudience({ fromBotId: "bot-a", text, members: trio });
    expect(a.kind).toBe("fanout");
    expect(audienceHasIgnoredMentions(a, text, trio)).toBe(true);
  });

  it("IM-05: a mentions audience never reports ignored mentions", () => {
    const a: GroupAudience = { kind: "mentions", targets: [bee] };
    expect(audienceHasIgnoredMentions(a, "@Bee hi", trio)).toBe(false);
  });

  it("IM-06: a chief audience never reports ignored mentions", () => {
    const a: GroupAudience = { kind: "chief", chief: ala };
    expect(audienceHasIgnoredMentions(a, "@Bee hi", trio)).toBe(false);
  });

  it("IM-07: an empty audience never reports ignored mentions", () => {
    const a: GroupAudience = { kind: "empty" };
    expect(audienceHasIgnoredMentions(a, "@Bee hi", trio)).toBe(false);
  });

  it("IM-08: lookup uses the members passed at call time, not at derive time", () => {
    const a: GroupAudience = {
      kind: "fanout",
      sender: ala,
      recipients: [bee],
    };
    expect(audienceHasIgnoredMentions(a, "@Bee hi", [])).toBe(false);
  });
});
