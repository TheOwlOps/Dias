// Unit tests for pure bridge helpers — no server, no Zalo account.

import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { Reactions } from "zca-js";

process.env.BOOM_HOME = fs.mkdtempSync(path.join(os.tmpdir(), "boom-zalo-unit-"));

const {
  REACTIONS,
  reactionIcon,
  parseStyledText,
  buildMentions,
  SendQueue,
  loadConfig,
} = await import("../src/util.js");
const { BridgeState } = await import("../src/state.js");
const { rawMethodDenied } = await import("../src/actions.js");

test("reaction map: all 14 advertised emojis map to the correct enum", () => {
  const expected = {
    "❤️": Reactions.HEART,
    "👍": Reactions.LIKE,
    "😂": Reactions.HAHA,
    "😆": Reactions.BIG_LAUGH,
    "😮": Reactions.WOW,
    "😭": Reactions.CRY,
    "😡": Reactions.ANGRY,
    "💩": Reactions.SHIT,
    "🌹": Reactions.ROSE,
    "💔": Reactions.BROKEN_HEART,
    "👎": Reactions.DISLIKE,
    "😍": Reactions.LOVE,
    "🤔": Reactions.CONFUSED,
    "😉": Reactions.WINK,
  };
  assert.equal(REACTIONS.length, 14);
  for (const emoji of REACTIONS) {
    assert.equal(reactionIcon(emoji), expected[emoji], `emoji ${emoji}`);
    assert.notEqual(
      reactionIcon(emoji),
      Reactions.HEART === expected[emoji] ? "___" : undefined,
    );
  }
  // The historical bug: 💩 must NOT fall back to HEART.
  assert.notEqual(reactionIcon("💩"), Reactions.HEART);
  // Keyword aliases + fallback behaviour.
  assert.equal(reactionIcon("shit"), Reactions.SHIT);
  assert.equal(reactionIcon("heart"), Reactions.HEART);
  assert.equal(reactionIcon("something-unknown"), Reactions.HEART);
  assert.equal(reactionIcon(""), Reactions.HEART);
});

test("parseStyledText extracts styles with correct offsets", () => {
  const { msg, styles } = parseStyledText("**bold** plain *it*");
  assert.equal(msg, "bold plain it");
  assert.deepEqual(styles, [
    { start: 0, len: 4, st: "b" },
    { start: 11, len: 2, st: "i" },
  ]);
  const plain = parseStyledText("no markup");
  assert.equal(plain.msg, "no markup");
  assert.equal(plain.styles, undefined);
});

test("buildMentions appends @tags and computes positions", () => {
  const { text, mentions } = buildMentions("hi", [{ uid: "12345", name: "An" }]);
  assert.equal(text, "hi @An");
  assert.deepEqual(mentions, [{ pos: 3, len: 3, uid: "12345" }]);
  const none = buildMentions("hi", []);
  assert.equal(none.text, "hi");
  assert.equal(none.mentions, undefined);
  const bad = buildMentions("hi", [{ uid: "not-a-number", name: "X" }]);
  assert.equal(bad.mentions, undefined);
});

test("access lists: block/allow behaviour", () => {
  const state = new BridgeState(loadConfig());
  const msg = (author_id, thread_type, thread_id) => ({
    id: null, cli_msg_id: null, thread_id, thread_type,
    author_id, author_name: "", text: "x", ts: 0,
  });
  assert.equal(state.accessAllows(msg("111", "user", "111")), true);
  state.blockUser("111");
  assert.equal(state.accessAllows(msg("111", "user", "111")), false);
  state.unblockUser("111");
  assert.equal(state.accessAllows(msg("111", "user", "111")), true);
  // Group allowlist: once non-empty, only listed authors pass.
  state.allowUserInGroup("222", "555");
  assert.equal(state.accessAllows(msg("222", "group", "555")), true);
  assert.equal(state.accessAllows(msg("333", "group", "555")), false);
  // Group block wins even for allowed users.
  state.blockUserInGroup("222", "555");
  assert.equal(state.accessAllows(msg("222", "group", "555")), false);
  // Other groups are unaffected.
  assert.equal(state.accessAllows(msg("333", "group", "777")), true);
});

test("SendQueue serialises per thread but not across threads", async () => {
  const q = new SendQueue(0, 4);
  const order = [];
  const job = (label, delay) => async () => {
    await new Promise((r) => setTimeout(r, delay));
    order.push(label);
    return label;
  };
  const p1 = q.run("t1", job("a", 30));
  const p2 = q.run("t1", job("b", 0));
  const p3 = q.run("t2", job("c", 0));
  await Promise.all([p1, p2, p3]);
  // Same-thread order is submission order even though b was faster.
  assert.deepEqual(order.filter((x) => x !== "c"), ["a", "b"]);
  // A failing job does not poison the thread's chain.
  await assert.rejects(q.run("t1", async () => { throw new Error("boom"); }));
  assert.equal(await q.run("t1", job("d", 0)), "d");
});

test("raw denylist blocks session methods and variants", () => {
  for (const m of ["getCookie", "getContext", "custom", "getcookie", "GETCONTEXT", "fetchCookieJar", "getContextAsync", ""]) {
    assert.equal(rawMethodDenied(m), true, m);
  }
  for (const m of ["sendMessage", "getAllFriends", "findUser", "undo"]) {
    assert.equal(rawMethodDenied(m), false, m);
  }
});
