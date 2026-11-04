/**
 * Wave 0 item 5 — the roster needs-attention set: bots with a pending
 * approval or a needs_human ticket, reduced from the same two API
 * payloads the ApprovalCard surface polls (no new core endpoint).
 */
import { describe, expect, it } from "vitest";
import { buildAttentionBotIds, hasOrphanAttention } from "./Sidebar";

describe("buildAttentionBotIds", () => {
  it("includes bots with pending approvals", () => {
    expect([...buildAttentionBotIds([{ bot_id: "bot_a" }], [])]).toEqual(["bot_a"]);
  });

  it("includes bots with needs_human tickets", () => {
    expect([...buildAttentionBotIds([], [{ bot_id: "bot_b" }])]).toEqual(["bot_b"]);
  });

  it("merges + dedupes both sources, skipping null bot ids", () => {
    const out = buildAttentionBotIds(
      [{ bot_id: "bot_a" }, { bot_id: null }, { bot_id: "bot_a" }],
      [{ bot_id: "bot_a" }, { bot_id: "bot_c" }],
    );
    expect([...out].sort()).toEqual(["bot_a", "bot_c"]);
  });

  it("is empty when nothing waits on the user", () => {
    expect(buildAttentionBotIds([], []).size).toBe(0);
  });
});

describe("hasOrphanAttention (Wave 4 finisher, review F1)", () => {
  const roster = new Set(["bot_a", "bot_b"]);

  it("flags a bot-less main-chat pending (bot_id 'main')", () => {
    expect(hasOrphanAttention([{ bot_id: "main" }], [], roster)).toBe(true);
  });

  it("flags a deleted bot's pending and ticket", () => {
    expect(hasOrphanAttention([{ bot_id: "bot_gone" }], [], roster)).toBe(true);
    expect(hasOrphanAttention([], [{ bot_id: "bot_gone" }], roster)).toBe(true);
  });

  it("flags a legacy bot-less pending (bot_id null)", () => {
    expect(hasOrphanAttention([{ bot_id: null }], [], roster)).toBe(true);
  });

  it("does not flag pendings/tickets of existing roster bots", () => {
    expect(
      hasOrphanAttention([{ bot_id: "bot_a" }], [{ bot_id: "bot_b" }], roster),
    ).toBe(false);
  });

  it("is quiet when nothing waits", () => {
    expect(hasOrphanAttention([], [], roster)).toBe(false);
  });
});
