/**
 * Wave 4 placement derivation: pendings anchor to the user message
 * that opened their turn (session + created_at linkage, sound under
 * core's per-session turn lock); everything else lands in-flow at the
 * end of the transcript. Drafts use the stricter span rule.
 */
import { describe, expect, it } from "vitest";
import {
  isOrphanBotId,
  pendingVisibleInDm,
  placeByTurnSpan,
  placePendings,
  type TranscriptMessageLike,
} from "./approvalPlacement";

const S = 1_700_000_000; // base epoch seconds

function msg(id: string, role: string, secs: number): TranscriptMessageLike {
  return { id, role, ts: secs * 1000 };
}

/** Two settled turns + the parked third turn (user msg, no reply yet). */
function transcript(): TranscriptMessageLike[] {
  return [
    msg("h-1", "user", S),
    msg("h-2", "assistant", S + 5),
    msg("h-3", "user", S + 60),
    msg("h-4", "assistant", S + 65),
    msg("h-5", "user", S + 120),
  ];
}

describe("placePendings", () => {
  it("anchors a pending to the user message that opened its parked turn", () => {
    const out = placePendings(transcript(), "botmsg_b1", [
      { id: "p1", session_id: "botmsg_b1", created_at: S + 130 },
    ]);
    expect(out.atEnd).toEqual([]);
    expect(out.byMessage.get("h-5")?.map((p) => p.id)).toEqual(["p1"]);
  });

  it("anchors to the correct EARLIER turn when its reply never landed in this transcript", () => {
    // Turn 2's pending was decided long ago in this scenario's data —
    // placement is purely derived: created_at inside turn 2's span
    // anchors after turn 2's user message.
    const out = placePendings(transcript(), "botmsg_b1", [
      { id: "p1", session_id: "botmsg_b1", created_at: S + 62 },
    ]);
    expect(out.byMessage.get("h-3")?.map((p) => p.id)).toEqual(["p1"]);
    expect(out.atEnd).toEqual([]);
  });

  it("sends channel-/routine-born pendings (other session) to the end", () => {
    const out = placePendings(transcript(), "botmsg_b1", [
      { id: "p1", session_id: "chan_telegram_42", created_at: S + 130 },
      { id: "p2", session_id: "ticket_tkt_1", created_at: S + 125 },
    ]);
    expect(out.byMessage.size).toBe(0);
    expect(out.atEnd.map((p) => p.id)).toEqual(["p2", "p1"]);
  });

  it("sends legacy pendings (no session) to the end", () => {
    const out = placePendings(transcript(), "botmsg_b1", [
      { id: "p1", session_id: null, created_at: S + 130 },
    ]);
    expect(out.atEnd.map((p) => p.id)).toEqual(["p1"]);
  });

  it("keeps multiple pendings of one turn in created_at order after the same message", () => {
    const out = placePendings(transcript(), "botmsg_b1", [
      { id: "p2", session_id: "botmsg_b1", created_at: S + 140 },
      { id: "p1", session_id: "botmsg_b1", created_at: S + 130 },
      { id: "p3", session_id: "botmsg_b1", created_at: S + 150 },
    ]);
    expect(out.byMessage.get("h-5")?.map((p) => p.id)).toEqual(["p1", "p2", "p3"]);
  });

  it("falls back to the end when the turn predates every transcript message", () => {
    const out = placePendings(transcript(), "botmsg_b1", [
      { id: "p1", session_id: "botmsg_b1", created_at: S - 10 },
    ]);
    expect(out.atEnd.map((p) => p.id)).toEqual(["p1"]);
  });

  it("falls back to the end when the displayed session is empty", () => {
    const out = placePendings(transcript(), "", [
      { id: "p1", session_id: "botmsg_b1", created_at: S + 130 },
    ]);
    expect(out.atEnd.map((p) => p.id)).toEqual(["p1"]);
  });

  it("placement survives a restart: history ids + timestamps re-derive the same anchor", () => {
    // Before restart the live user message has a local id; after a
    // restart the same turn is history row h-5 — the anchor follows
    // whichever message represents that turn in THIS transcript.
    const live = [
      msg("h-1", "user", S),
      msg("h-2", "assistant", S + 5),
      msg("local-u1", "user", S + 120),
    ];
    const pending = { id: "p1", session_id: "botmsg_b1", created_at: S + 130 };
    expect(placePendings(live, "botmsg_b1", [pending]).byMessage.get("local-u1"))
      .toHaveLength(1);
    expect(placePendings(transcript(), "botmsg_b1", [pending]).byMessage.get("h-5"))
      .toHaveLength(1);
  });
});

describe("placeByTurnSpan (routine drafts)", () => {
  it("anchors a draft staged during the latest (still open) turn", () => {
    const out = placeByTurnSpan(transcript(), [{ id: "d1", created_at: S + 130 }]);
    expect(out.byMessage.get("h-5")?.map((d) => d.id)).toEqual(["d1"]);
    expect(out.atEnd).toEqual([]);
  });

  it("anchors a draft staged during a settled turn (reply landed after staging)", () => {
    const out = placeByTurnSpan(transcript(), [{ id: "d1", created_at: S + 63 }]);
    expect(out.byMessage.get("h-3")?.map((d) => d.id)).toEqual(["d1"]);
  });

  it("does NOT anchor a draft staged after that turn's reply already existed", () => {
    // created_at S+70 is after turn 2's reply (S+65) and before turn
    // 3's user message (S+120): no turn span contains it → end.
    const out = placeByTurnSpan(transcript(), [{ id: "d1", created_at: S + 70 }]);
    expect(out.byMessage.size).toBe(0);
    expect(out.atEnd.map((d) => d.id)).toEqual(["d1"]);
  });
});

describe("pendingVisibleInDm — orphan bucket (Wave 4 finisher, review F1)", () => {
  const roster = new Set(["bot-7", "bot-9"]);

  it("shows this bot's own pending", () => {
    expect(pendingVisibleInDm("bot-7", "bot-7", roster)).toBe(true);
  });

  it("shows legacy bot-less pendings (bot_id null) in any DM", () => {
    expect(pendingVisibleInDm(null, "bot-7", roster)).toBe(true);
    expect(pendingVisibleInDm(null, null, roster)).toBe(true);
  });

  it("shows bot-less main-chat pendings (bot_id 'main') in any DM — even before the roster loads", () => {
    // 'main' is core's bot-less turn identity (bot ids are generated
    // as bot_<epoch>_<n>, never 'main'), so it is definitional orphan.
    expect(pendingVisibleInDm("main", "bot-7", roster)).toBe(true);
    expect(pendingVisibleInDm("main", null, roster)).toBe(true);
    expect(pendingVisibleInDm("main", "bot-7", null)).toBe(true);
  });

  it("shows a deleted bot's pending (id not in the roster) in the open DM", () => {
    expect(pendingVisibleInDm("bot-gone", "bot-7", roster)).toBe(true);
  });

  it("hides another EXISTING bot's pending (no cross-bot leak)", () => {
    expect(pendingVisibleInDm("bot-9", "bot-7", roster)).toBe(false);
  });

  it("stays strict for unknown ids while the roster is unknown (null)", () => {
    expect(pendingVisibleInDm("bot-gone", "bot-7", null)).toBe(false);
    expect(pendingVisibleInDm("bot-9", "bot-7", null)).toBe(false);
  });

  it("isOrphanBotId pins the bucket definition", () => {
    expect(isOrphanBotId(null, roster)).toBe(true);
    expect(isOrphanBotId("main", roster)).toBe(true);
    expect(isOrphanBotId("bot-gone", roster)).toBe(true);
    expect(isOrphanBotId("bot-7", roster)).toBe(false);
    expect(isOrphanBotId("bot-gone", null)).toBe(false);
  });
});
