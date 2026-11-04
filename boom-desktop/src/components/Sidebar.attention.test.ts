/**
 * Wave 0 item 5 — the roster needs-attention set: bots with a pending
 * approval or a needs_human ticket, reduced from the same two API
 * payloads the ApprovalCard surface polls (no new core endpoint).
 */
import { describe, expect, it } from "vitest";
import { buildAttentionBotIds } from "./Sidebar";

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
