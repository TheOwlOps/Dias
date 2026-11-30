import { describe, expect, it } from "vitest";

import {
  adoptServerIds,
  findMentions,
  parseGroup,
  parseGroupMessage,
  parseGroupMessageResult,
  previewFromGroup,
  reconcileGroups,
  reconcilePreviews,
  sameGroupValue,
} from "./botGroups";
import type { BotGroup, BotRef, GroupMessage } from "./botGroups";

/**
 * Tests for lib/botGroups parseGroup + parseGroupMessage + findMentions.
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
 *  - created_at goes through epochOrIsoToIso: epoch-seconds numbers
 *    become ISO strings, ISO strings pass through, anything else "".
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

function baseMessage(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    id: "m1",
    bot_id: "bot-1",
    bot_name: "EvalB",
    text: "Câu trả lời cuối cùng",
    created_at: "2026-01-01T00:00:00Z",
    reactions: [],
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

  it("returns exactly the 7 BotGroup keys, ignoring unknown extra fields", () => {
    const group = parseGroup(
      baseGroup({ extra_field: "ignored", another: 123 }),
    );
    expect(group).toEqual({
      id: "g1",
      name: "Team",
      bot_ids: ["a", "b"],
      chief_bot_id: "a",
      created_at: "2026-01-01T00:00:00Z",
      hidden: undefined,
      last_message: undefined,
    });
    expect(Object.keys(group)).toHaveLength(7);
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

  it("converts a numeric (epoch-seconds) created_at to ISO", () => {
    expect(parseGroup(baseGroup({ created_at: 123 })).created_at).toBe(
      new Date(123 * 1000).toISOString(),
    );
    expect(parseGroup(baseGroup({ created_at: 1761145200 })).created_at).toBe(
      "2025-10-22T15:00:00.000Z",
    );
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
// 4b. parseGroup — last_message (khoan dung: hỏng → null, vắng → undefined)
// ---------------------------------------------------------------------------

describe("lib/botGroups parseGroup last_message", () => {
  it("maps a missing last_message to undefined (pre-feature backend)", () => {
    const group = parseGroup(baseGroup());
    expect(group.last_message).toBeUndefined();
    expect(Object.keys(group)).toContain("last_message");
  });

  it("maps an explicit null last_message to null", () => {
    expect(parseGroup(baseGroup({ last_message: null })).last_message).toBeNull();
  });

  it("parses a full last_message with a string created_at unchanged", () => {
    const group = parseGroup(
      baseGroup({
        last_message: {
          id: "bmsg_1",
          bot_id: "bot-coder",
          bot_name: "Coder",
          text: "hello",
          created_at: "2026-01-02T03:04:05.000Z",
        },
      }),
    );
    expect(group.last_message).toEqual({
      id: "bmsg_1",
      bot_id: "bot-coder",
      bot_name: "Coder",
      text: "hello",
      created_at: "2026-01-02T03:04:05.000Z",
    });
  });

  it("converts an epoch-seconds numeric created_at to ISO", () => {
    const group = parseGroup(
      baseGroup({
        last_message: {
          id: "bmsg_2",
          bot_id: "",
          bot_name: "user",
          text: "hi",
          created_at: 1790000000,
        },
      }),
    );
    expect(group.last_message?.created_at).toBe(
      new Date(1790000000 * 1000).toISOString(),
    );
  });

  it('maps a non-positive / non-finite epoch created_at to ""', () => {
    const mk = (created_at: unknown) =>
      parseGroup(
        baseGroup({
          last_message: { id: "m", bot_id: "", bot_name: "", text: "x", created_at },
        }),
      ).last_message?.created_at;
    expect(mk(0)).toBe("");
    expect(mk(-5)).toBe("");
    expect(mk(Number.NaN)).toBe("");
    expect(mk(null)).toBe("");
  });

  it("fills missing id/bot_id/bot_name with empty strings", () => {
    const group = parseGroup(baseGroup({ last_message: { text: "only text" } }));
    expect(group.last_message).toEqual({
      id: "",
      bot_id: "",
      bot_name: "",
      text: "only text",
      created_at: "",
    });
  });

  it("maps malformed last_message values to null without throwing", () => {
    const bad: unknown[] = [
      "x",
      42,
      true,
      [],
      { text: 42 },
      { id: "m" },
      { text: null },
    ];
    for (const v of bad) {
      expect(() => parseGroup(baseGroup({ last_message: v }))).not.toThrow();
      expect(parseGroup(baseGroup({ last_message: v })).last_message).toBeNull();
    }
  });
});

// ---------------------------------------------------------------------------
// 4c. previewFromGroup — hàm thuần, chuẩn hoá hiển thị (§5)
// ---------------------------------------------------------------------------

function groupWithLast(
  last: Record<string, unknown> | null | undefined,
): BotGroup {
  return parseGroup(baseGroup({ last_message: last }));
}

describe("lib/botGroups previewFromGroup", () => {
  it("returns null when last_message is null", () => {
    expect(previewFromGroup(groupWithLast(null))).toBeNull();
  });

  it("returns null when last_message is absent (undefined)", () => {
    expect(previewFromGroup(groupWithLast(undefined))).toBeNull();
    expect(previewFromGroup(parseGroup(baseGroup()))).toBeNull();
  });

  it("collapses whitespace/newlines and strips ** for a normal message", () => {
    const pv = previewFromGroup(
      groupWithLast({
        id: "m1",
        bot_id: "bot-a",
        bot_name: "Ala",
        text: "  **Bold** move\nnext\t line  ",
        created_at: 1790000000,
      }),
    );
    expect(pv).toEqual({
      groupId: "g1",
      text: "Bold move next line",
      created_at: new Date(1790000000 * 1000).toISOString(),
      kind: "text",
      bot_id: "bot-a",
      bot_name: "Ala",
    });
  });

  it("formats a DM handoff marker as '<route>: <task>' with no [dm: left", () => {
    const pv = previewFromGroup(
      groupWithLast({
        id: "m2",
        bot_id: "__dm__",
        bot_name: "🤖 Coder → Writer",
        text: "[dm:dm_1] 💬 Private DM (depth 1): Dịch chương 3 sang tiếng Anh",
        created_at: "2026-01-02T00:00:00.000Z",
      }),
    );
    expect(pv?.kind).toBe("dm");
    expect(pv?.text).toBe("Coder → Writer: Dịch chương 3 sang tiếng Anh");
    expect(pv?.text).not.toContain("[dm:");
  });

  it("detects a DM by the [dm: prefix even without the __dm__ bot_id", () => {
    const pv = previewFromGroup(
      groupWithLast({
        id: "m3",
        bot_id: "bot-x",
        bot_name: "🤖 Ala → Bee",
        text: "[dm:dm_9] Private DM (depth 2): Tóm tắt file",
        created_at: "",
      }),
    );
    expect(pv?.kind).toBe("dm");
    expect(pv?.text).toBe("Ala → Bee: Tóm tắt file");
  });

  it("falls back to the bare route when the DM task is empty", () => {
    const pv = previewFromGroup(
      groupWithLast({
        id: "m4",
        bot_id: "__dm__",
        bot_name: "🤖 Coder → Writer",
        text: "[dm:dm_2] 💬 Private DM (depth 1): ",
        created_at: "",
      }),
    );
    expect(pv?.kind).toBe("dm");
    expect(pv?.text).toBe("Coder → Writer");
  });

  it("returns null for a DM marker with an empty route", () => {
    expect(
      previewFromGroup(
        groupWithLast({
          id: "m5",
          bot_id: "__dm__",
          bot_name: "🤖 ",
          text: "[dm:dm_3] 💬 Private DM (depth 1): việc gì đó",
          created_at: "",
        }),
      ),
    ).toBeNull();
  });

  it("marks the image-only placeholder as kind photo and keeps raw text", () => {
    const pv = previewFromGroup(
      groupWithLast({
        id: "m6",
        bot_id: "bot-a",
        bot_name: "Ala",
        text: "[đính kèm hình ảnh]",
        created_at: "",
      }),
    );
    expect(pv?.kind).toBe("photo");
    expect(pv?.text).toBe("[đính kèm hình ảnh]");
  });

  it("returns null for a whitespace-only message", () => {
    expect(
      previewFromGroup(
        groupWithLast({
          id: "m7",
          bot_id: "bot-a",
          bot_name: "Ala",
          text: "  \n\t ",
          created_at: "",
        }),
      ),
    ).toBeNull();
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

// ---------------------------------------------------------------------------
// 6. parseGroupMessage — persisted stream fields (plan/thought/narration/
//    synthesis/dm_id). All five are optional on the wire: absent when empty.
//    The parser is lenient — a wrong-typed field is dropped to undefined,
//    never a throw (only the pre-existing id/text validation throws).
// ---------------------------------------------------------------------------

describe("lib/botGroups parseGroupMessage stream fields — full meta", () => {
  it("keeps all five persisted fields when they are well-formed", () => {
    const msg = parseGroupMessage(
      baseMessage({
        plan: [
          { text: "Đọc file X", status: "done" },
          { text: "Viết test", status: "in_progress" },
          { text: "Chờ duyệt", status: "blocked" },
          { text: "Chưa làm", status: "pending" },
        ],
        thought: "đuôi reasoning của lượt",
        narration: "Đoạn trước tool 1\n\nĐoạn trước tool 2",
        synthesis: true,
        dm_id: "bdm_123",
      }),
    );
    expect(msg.plan).toEqual([
      { text: "Đọc file X", status: "done" },
      { text: "Viết test", status: "in_progress" },
      { text: "Chờ duyệt", status: "blocked" },
      { text: "Chưa làm", status: "pending" },
    ]);
    expect(msg.thought).toBe("đuôi reasoning của lượt");
    expect(msg.narration).toBe("Đoạn trước tool 1\n\nĐoạn trước tool 2");
    expect(msg.synthesis).toBe(true);
    expect(msg.dm_id).toBe("bdm_123");
  });

  it("keeps a failed step's status and recorded reason (outcome regression)", () => {
    // Before the outcome pass this parser's status list had no
    // "failed" and it dropped `error` entirely, so a step the harness
    // had settled as failed came back from a reload as a pending
    // hollow circle with no reason — indistinguishable from a step
    // that was never attempted.
    const msg = parseGroupMessage(
      baseMessage({
        plan: [
          { text: "Tìm sản phẩm", status: "done" },
          { text: "Tìm shop", status: "failed", error: "web_fetch: HTTP 403" },
          { text: "So giá", status: "blocked", error: "needs an API key" },
          { text: "Đang chạy", status: "in_progress", error: "web_search: timeout" },
        ],
      }),
    );
    expect(msg.plan).toEqual([
      { text: "Tìm sản phẩm", status: "done" },
      { text: "Tìm shop", status: "failed", error: "web_fetch: HTTP 403" },
      { text: "So giá", status: "blocked", error: "needs an API key" },
      { text: "Đang chạy", status: "in_progress", error: "web_search: timeout" },
    ]);
  });

  it("keeps the base fields untouched alongside the new ones", () => {
    const msg = parseGroupMessage(baseMessage({ thought: "t" }));
    expect(msg.id).toBe("m1");
    expect(msg.bot_id).toBe("bot-1");
    expect(msg.bot_name).toBe("EvalB");
    expect(msg.text).toBe("Câu trả lời cuối cùng");
    expect(msg.created_at).toBe("2026-01-01T00:00:00Z");
    expect(msg.reactions).toEqual([]);
    expect(msg.thought).toBe("t");
  });
});

describe("lib/botGroups parseGroupMessage attachments (voice memos)", () => {
  it("keeps well-formed attachments and drops malformed entries", () => {
    const msg = parseGroupMessage(
      baseMessage({
        attachments: [
          {
            name: "voice-memo-1.webm",
            mime: "audio/webm",
            dataUrl: "data:audio/webm;base64,AAAA",
          },
          { name: "broken", mime: "audio/webm" },
          "not-a-record",
          { dataUrl: "data:audio/ogg;base64,BBBB" },
        ],
      }),
    );
    expect(msg.attachments).toEqual([
      {
        name: "voice-memo-1.webm",
        mime: "audio/webm",
        dataUrl: "data:audio/webm;base64,AAAA",
      },
      { name: "", mime: "", dataUrl: "data:audio/ogg;base64,BBBB" },
    ]);
  });

  it("absent or empty attachments parse as undefined", () => {
    expect(parseGroupMessage(baseMessage({})).attachments).toBeUndefined();
    expect(
      parseGroupMessage(baseMessage({ attachments: [] })).attachments,
    ).toBeUndefined();
    expect(
      parseGroupMessage(baseMessage({ attachments: [{ name: "x" }] }))
        .attachments,
    ).toBeUndefined();
  });
});

describe("lib/botGroups parseGroupMessage created_at", () => {
  it("converts a numeric (epoch-seconds) created_at to ISO", () => {
    expect(parseGroupMessage(baseMessage({ created_at: 1761145200 })).created_at).toBe(
      "2025-10-22T15:00:00.000Z",
    );
  });

  it('maps a non-positive / missing created_at to "" and keeps ISO strings', () => {
    expect(parseGroupMessage(baseMessage({ created_at: 0 })).created_at).toBe("");
    expect(parseGroupMessage(baseMessage({ created_at: null })).created_at).toBe("");
    expect(
      parseGroupMessage(baseMessage({ created_at: "2026-01-01T00:00:00Z" })).created_at,
    ).toBe("2026-01-01T00:00:00Z");
  });
});

describe("lib/botGroups parseGroupMessage stream fields — partial meta", () => {
  it("keeps only thought when that is the only field present", () => {
    const msg = parseGroupMessage(baseMessage({ thought: "chỉ thought" }));
    expect(msg.thought).toBe("chỉ thought");
    expect(msg.plan).toBeUndefined();
    expect(msg.narration).toBeUndefined();
    expect(msg.synthesis).toBeUndefined();
    expect(msg.dm_id).toBeUndefined();
  });

  it("keeps only dm_id (handoff message) when that is the only field present", () => {
    const msg = parseGroupMessage(
      baseMessage({ bot_id: "__dm__", dm_id: "bdm_9" }),
    );
    expect(msg.dm_id).toBe("bdm_9");
    expect(msg.plan).toBeUndefined();
    expect(msg.thought).toBeUndefined();
    expect(msg.narration).toBeUndefined();
    expect(msg.synthesis).toBeUndefined();
  });

  it("keeps a single plan step and drops the absent fields", () => {
    const msg = parseGroupMessage(
      baseMessage({ plan: [{ text: "Bước duy nhất", status: "done" }] }),
    );
    expect(msg.plan).toEqual([{ text: "Bước duy nhất", status: "done" }]);
    expect(msg.thought).toBeUndefined();
    expect(msg.synthesis).toBeUndefined();
  });

  it("a message with none of the new fields equals the old shape", () => {
    const msg = parseGroupMessage(baseMessage());
    expect(msg).toEqual({
      id: "m1",
      bot_id: "bot-1",
      bot_name: "EvalB",
      text: "Câu trả lời cuối cùng",
      created_at: "2026-01-01T00:00:00Z",
      reactions: [],
    });
    expect(msg.plan).toBeUndefined();
    expect(msg.thought).toBeUndefined();
    expect(msg.narration).toBeUndefined();
    expect(msg.synthesis).toBeUndefined();
    expect(msg.dm_id).toBeUndefined();
  });
});

describe("lib/botGroups parseGroupMessage stream fields — wrong types are dropped", () => {
  it("maps every wrong-typed field to undefined without throwing", () => {
    const input = baseMessage({
      plan: "not-an-array",
      thought: 42,
      narration: { text: "x" },
      synthesis: "true",
      dm_id: 123,
    });
    expect(() => parseGroupMessage(input)).not.toThrow();
    const msg = parseGroupMessage(input);
    expect(msg.plan).toBeUndefined();
    expect(msg.thought).toBeUndefined();
    expect(msg.narration).toBeUndefined();
    expect(msg.synthesis).toBeUndefined();
    expect(msg.dm_id).toBeUndefined();
  });

  it("maps empty strings for thought/narration/dm_id to undefined", () => {
    const msg = parseGroupMessage(
      baseMessage({ thought: "", narration: "", dm_id: "" }),
    );
    expect(msg.thought).toBeUndefined();
    expect(msg.narration).toBeUndefined();
    expect(msg.dm_id).toBeUndefined();
  });

  it("maps null and boolean string-fields to undefined", () => {
    const msg = parseGroupMessage(
      baseMessage({ thought: null, narration: true, dm_id: null }),
    );
    expect(msg.thought).toBeUndefined();
    expect(msg.narration).toBeUndefined();
    expect(msg.dm_id).toBeUndefined();
  });

  it("only the literal true counts for synthesis (false/1/'true' stay undefined)", () => {
    expect(parseGroupMessage(baseMessage({ synthesis: true })).synthesis).toBe(true);
    expect(parseGroupMessage(baseMessage({ synthesis: false })).synthesis).toBeUndefined();
    expect(parseGroupMessage(baseMessage({ synthesis: 1 })).synthesis).toBeUndefined();
    expect(parseGroupMessage(baseMessage({ synthesis: "true" })).synthesis).toBeUndefined();
  });

  it("maps a non-array plan (object/number/null) to undefined", () => {
    expect(parseGroupMessage(baseMessage({ plan: { text: "x" } })).plan).toBeUndefined();
    expect(parseGroupMessage(baseMessage({ plan: 42 })).plan).toBeUndefined();
    expect(parseGroupMessage(baseMessage({ plan: null })).plan).toBeUndefined();
  });

  it("maps an empty plan array to undefined", () => {
    expect(parseGroupMessage(baseMessage({ plan: [] })).plan).toBeUndefined();
  });

  it("drops plan entries that are not records with a string text", () => {
    const msg = parseGroupMessage(
      baseMessage({
        plan: [
          { text: "Giữ bước này", status: "done" },
          { status: "done" },
          { text: 42, status: "done" },
          "bare string",
          null,
          42,
        ],
      }),
    );
    expect(msg.plan).toEqual([{ text: "Giữ bước này", status: "done" }]);
  });

  it("maps a plan whose every entry is invalid to undefined", () => {
    const msg = parseGroupMessage(
      baseMessage({ plan: [{ status: "done" }, null, "x"] }),
    );
    expect(msg.plan).toBeUndefined();
  });

  it('coerces an unknown or missing plan status to "pending" instead of dropping the step', () => {
    const msg = parseGroupMessage(
      baseMessage({
        plan: [
          { text: "Status lạ", status: "weird" },
          { text: "Thiếu status" },
          { text: "Status số", status: 7 },
        ],
      }),
    );
    expect(msg.plan).toEqual([
      { text: "Status lạ", status: "pending" },
      { text: "Thiếu status", status: "pending" },
      { text: "Status số", status: "pending" },
    ]);
  });

  it("a broken plan does not take the other valid fields down with it", () => {
    const msg = parseGroupMessage(
      baseMessage({ plan: "broken", thought: "vẫn giữ", synthesis: true }),
    );
    expect(msg.plan).toBeUndefined();
    expect(msg.thought).toBe("vẫn giữ");
    expect(msg.synthesis).toBe(true);
  });
});

// ---------------------------------------------------------------------------
// 7. parseGroupMessageResult — `delegated` (backend already sends it) drives
//    the synthesis marker on the chief reply of the LIVE result, so the UI
//    can badge the synthesis answer in the same turn, before any reload.
//    Replies also carry the same optional stream fields as GroupMessage.
// ---------------------------------------------------------------------------

function baseResult(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    replies: [],
    chief_reply: "Câu tổng hợp của chief",
    chief_id: "bot-chief",
    chief_name: "Chief",
    new_dms: [],
    ...overrides,
  };
}

describe("lib/botGroups parseGroupMessageResult delegated", () => {
  it("delegated: true → result.delegated is true and chief.synthesis is true", () => {
    const result = parseGroupMessageResult(baseResult({ delegated: true }));
    expect(result.delegated).toBe(true);
    expect(result.chief).toBeDefined();
    expect(result.chief?.synthesis).toBe(true);
    expect(result.chief?.bot_id).toBe("bot-chief");
    expect(result.chief?.reply).toBe("Câu tổng hợp của chief");
  });

  it("missing delegated → result.delegated and chief.synthesis are both undefined", () => {
    const result = parseGroupMessageResult(baseResult());
    expect(result.delegated).toBeUndefined();
    expect(result.chief).toBeDefined();
    expect(result.chief?.synthesis).toBeUndefined();
  });

  it("delegated: false → both stay undefined (no synthesis marker)", () => {
    const result = parseGroupMessageResult(baseResult({ delegated: false }));
    expect(result.delegated).toBeUndefined();
    expect(result.chief?.synthesis).toBeUndefined();
  });

  it("a wrong-typed delegated ('true' / 1) does not count as delegation", () => {
    expect(parseGroupMessageResult(baseResult({ delegated: "true" })).delegated).toBeUndefined();
    const result = parseGroupMessageResult(baseResult({ delegated: 1 }));
    expect(result.delegated).toBeUndefined();
    expect(result.chief?.synthesis).toBeUndefined();
  });

  it("delegated is still reported when there is no chief reply at all", () => {
    const result = parseGroupMessageResult({ replies: [], delegated: true });
    expect(result.delegated).toBe(true);
    expect(result.chief).toBeUndefined();
  });
});

describe("lib/botGroups parseGroupMessageResult reply stream fields", () => {
  it("keeps plan/thought/narration/synthesis on a reply when present", () => {
    const result = parseGroupMessageResult(
      baseResult({
        replies: [
          {
            bot_id: "bot-1",
            bot_name: "EvalB",
            reply: "Xong rồi",
            plan: [{ text: "Bước 1", status: "blocked" }],
            thought: "reasoning",
            narration: "trước tool",
            synthesis: true,
          },
        ],
      }),
    );
    expect(result.replies).toHaveLength(1);
    expect(result.replies[0].plan).toEqual([{ text: "Bước 1", status: "blocked" }]);
    expect(result.replies[0].thought).toBe("reasoning");
    expect(result.replies[0].narration).toBe("trước tool");
    expect(result.replies[0].synthesis).toBe(true);
  });

  it("drops wrong-typed reply stream fields to undefined without throwing", () => {
    const input = baseResult({
      replies: [
        {
          bot_id: "bot-1",
          bot_name: "EvalB",
          reply: "Xong rồi",
          plan: "broken",
          thought: "",
          narration: 42,
          synthesis: "true",
        },
      ],
    });
    expect(() => parseGroupMessageResult(input)).not.toThrow();
    const reply = parseGroupMessageResult(input).replies[0];
    expect(reply.reply).toBe("Xong rồi");
    expect(reply.plan).toBeUndefined();
    expect(reply.thought).toBeUndefined();
    expect(reply.narration).toBeUndefined();
    expect(reply.synthesis).toBeUndefined();
  });

  it("a plain reply without stream fields keeps them all undefined", () => {
    const result = parseGroupMessageResult(
      baseResult({
        replies: [{ bot_id: "bot-1", bot_name: "EvalB", reply: "Chào" }],
      }),
    );
    expect(result.replies[0].plan).toBeUndefined();
    expect(result.replies[0].thought).toBeUndefined();
    expect(result.replies[0].narration).toBeUndefined();
    expect(result.replies[0].synthesis).toBeUndefined();
  });
});

// ---------------------------------------------------------------------------
// 6. reconcileGroups / reconcilePreviews — F7 identity contract
// ---------------------------------------------------------------------------

describe("lib/botGroups reconcile (F7)", () => {
  it("sameGroupValue compares bot_ids by value, not reference", () => {
    const a = parseGroup(baseGroup());
    const b = parseGroup(baseGroup());
    expect(a.bot_ids).not.toBe(b.bot_ids);
    expect(sameGroupValue(a, b)).toBe(true);
    expect(sameGroupValue(a, parseGroup(baseGroup({ name: "Other" })))).toBe(false);
    expect(sameGroupValue(a, parseGroup(baseGroup({ bot_ids: ["a"] })))).toBe(false);
    expect(sameGroupValue(a, parseGroup(baseGroup({ chief_bot_id: "b" })))).toBe(false);
  });

  it("keeps the previous object for unchanged groups, takes fresh ones for changed", () => {
    const g1 = parseGroup(baseGroup());
    const g2 = parseGroup(baseGroup({ id: "g2", name: "Two" }));
    const g1Same = parseGroup(baseGroup());
    const g2Renamed = parseGroup(baseGroup({ id: "g2", name: "Two renamed" }));
    const out = reconcileGroups([g1, g2], [g1Same, g2Renamed]);
    expect(out[0]).toBe(g1);
    expect(out[1]).toBe(g2Renamed);
  });

  it("follows next order and drops removed groups", () => {
    const g1 = parseGroup(baseGroup());
    const g2 = parseGroup(baseGroup({ id: "g2" }));
    const out = reconcileGroups([g1, g2], [parseGroup(baseGroup({ id: "g2" }))]);
    expect(out).toHaveLength(1);
    expect(out[0]).toBe(g2);
  });

  it("a last_message-only change keeps group identity (previews reconcile separately)", () => {
    const before = groupWithLast({ bot_id: "a", bot_name: "A", text: "one", created_at: 1 });
    const after = groupWithLast({ bot_id: "a", bot_name: "A", text: "two", created_at: 2 });
    expect(sameGroupValue(before, after)).toBe(true);
    expect(reconcileGroups([before], [after])[0]).toBe(before);
  });

  it("reconcilePreviews keeps identity for unchanged previews only", () => {
    const pv1 = previewFromGroup(
      groupWithLast({ bot_id: "a", bot_name: "A", text: "hi", created_at: 10 }),
    )!;
    const pv1Same = previewFromGroup(
      groupWithLast({ bot_id: "a", bot_name: "A", text: "hi", created_at: 10 }),
    )!;
    const pv1New = previewFromGroup(
      groupWithLast({ bot_id: "a", bot_name: "A", text: "newer", created_at: 11 }),
    )!;
    expect(pv1).not.toBe(pv1Same);
    const out = reconcilePreviews({ g1: pv1 }, { g1: pv1Same });
    expect(out.g1).toBe(pv1);
    const out2 = reconcilePreviews({ g1: pv1 }, { g1: pv1New });
    expect(out2.g1).toBe(pv1New);
    expect(reconcilePreviews({ g1: pv1 }, {})).toEqual({});
  });
});

describe("lib/botGroups adoptServerIds (A4-H3 reconcile)", () => {
  const msg = (over: Partial<GroupMessage>): GroupMessage => ({
    id: "local",
    bot_id: "bot1",
    bot_name: "Bot One",
    text: "hello",
    created_at: "2026-01-01T00:00:00.000Z",
    reactions: [],
    ...over,
  });

  it("swaps server identity into the turn tail, in order", () => {
    const local = [
      msg({ id: "old-1", text: "earlier" }),
      msg({ id: "tmp-user", bot_id: "", bot_name: "You", text: "question" }),
      msg({ id: "tmp-reply", text: "answer" }),
    ];
    const server = [
      msg({ id: "srv-0", text: "earlier" }),
      msg({ id: "srv-1", bot_id: "", text: "question" }),
      msg({
        id: "srv-2",
        text: "answer",
        reply_to_id: "srv-1",
        reactions: [{ emoji: "👍", count: 1, reacted: false }],
      }),
    ];
    const out = adoptServerIds(local, server, 1);
    expect(out[0].id).toBe("old-1"); // before the tail: untouched
    expect(out[1].id).toBe("srv-1");
    expect(out[2].id).toBe("srv-2");
    expect(out[2].reply_to_id).toBe("srv-1");
    expect(out[2].reactions).toHaveLength(1);
  });

  it("matches handoff cards by dm_id even when the text differs", () => {
    const local = [
      msg({ id: "tmp-dm", bot_id: "__dm__", dm_id: "dm42", text: "[dm:dm42] rebuilt" }),
    ];
    const server = [
      msg({ id: "srv-dm", bot_id: "__dm__", dm_id: "dm42", text: "[dm:dm42] persisted form" }),
    ];
    const out = adoptServerIds(local, server, 0);
    expect(out[0].id).toBe("srv-dm");
    // The local (live) text is kept; only the identity is adopted.
    expect(out[0].text).toBe("[dm:dm42] rebuilt");
  });

  it("never adopts an id for client-only stopped partials", () => {
    const local = [msg({ id: "tmp-stop", text: "partial…", stopped: true })];
    const server = [msg({ id: "srv-x", text: "partial…" })];
    const out = adoptServerIds(local, server, 0);
    expect(out[0].id).toBe("tmp-stop");
  });

  it("keeps the local id when the server has no counterpart", () => {
    const local = [msg({ id: "tmp-1", text: "not persisted" })];
    const server = [msg({ id: "srv-1", text: "something else" })];
    expect(adoptServerIds(local, server, 0)[0].id).toBe("tmp-1");
  });

  it("does not let an identical older server message steal the match", () => {
    const filler = Array.from({ length: 8 }, (_, i) =>
      msg({ id: `srv-old-${i}`, text: `filler ${i}` }),
    );
    const local = [
      msg({ id: "keep", text: "anchor" }),
      msg({ id: "tmp-dup", text: "same words" }),
    ];
    const server = [
      msg({ id: "srv-dup-early", text: "same words" }),
      ...filler,
      msg({ id: "srv-anchor", text: "anchor" }),
      msg({ id: "srv-dup", text: "same words" }),
    ];
    const out = adoptServerIds(local, server, 1);
    expect(out[1].id).toBe("srv-dup");
  });

  it("returns the input unchanged for empty server or bad tailStart", () => {
    const local = [msg({ id: "a" })];
    expect(adoptServerIds(local, [], 0)).toBe(local);
    expect(adoptServerIds(local, [msg({ id: "b" })], 5)).toBe(local);
    expect(adoptServerIds(local, [msg({ id: "b" })], -1)).toBe(local);
  });
});
