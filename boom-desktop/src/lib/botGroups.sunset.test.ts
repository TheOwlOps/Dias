import { afterEach, describe, expect, it, vi } from "vitest";

import {
  apiContinueWithBot,
  apiSetGroupHidden,
  isGroupReadOnlyError,
  parseGroup,
} from "./botGroups";

/**
 * Group-sunset contract tests for lib/botGroups: the `hidden` field,
 * the continue-with-a-bot endpoint, the hide endpoint, and the
 * `group_read_only` error code the server refuses mutations with.
 * Fetch is stubbed at the global — the same level the real client
 * uses — so URL, method and body are all pinned.
 */

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("lib/botGroups parseGroup hidden (group sunset)", () => {
  const base = {
    id: "g1",
    name: "Team",
    bot_ids: ["a"],
    chief_bot_id: "a",
    created_at: "2026-01-01T00:00:00Z",
  };

  it("parses hidden: true as true", () => {
    expect(parseGroup({ ...base, hidden: true }).hidden).toBe(true);
  });

  it("parses hidden: false / absent as undefined (visible)", () => {
    expect(parseGroup({ ...base, hidden: false }).hidden).toBeUndefined();
    expect(parseGroup(base).hidden).toBeUndefined();
  });
});

describe("lib/botGroups isGroupReadOnlyError", () => {
  it("matches only the exact group_read_only code", () => {
    expect(isGroupReadOnlyError(new Error("group_read_only"))).toBe(true);
    expect(isGroupReadOnlyError(new Error("group_read_only_extra"))).toBe(false);
    expect(isGroupReadOnlyError(new Error("HTTP 403"))).toBe(false);
    expect(isGroupReadOnlyError("group_read_only")).toBe(false);
    expect(isGroupReadOnlyError(null)).toBe(false);
  });
});

describe("lib/botGroups apiContinueWithBot", () => {
  it("POSTs {bot_id} to /continue and returns the DM hand-off", async () => {
    const fetchMock = vi.fn(async () =>
      jsonResponse({
        ok: true,
        session_id: "sess-1",
        bot_id: "bot-a",
        group_id: "g1",
        carried: 4,
      }),
    );
    vi.stubGlobal("fetch", fetchMock);

    const result = await apiContinueWithBot("g1", "bot-a");
    expect(result).toEqual({
      session_id: "sess-1",
      bot_id: "bot-a",
      group_id: "g1",
      carried: 4,
    });
    const [url, init] = fetchMock.mock.calls[0] as unknown as [string, RequestInit];
    expect(url).toContain("/api/bot-groups/g1/continue");
    expect(init.method).toBe("POST");
    expect(JSON.parse(String(init.body))).toEqual({ bot_id: "bot-a" });
  });

  it("surfaces the server's group_read_only refusal as a typed-matchable error", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => jsonResponse({ error: "group_read_only" }, 403)),
    );
    await expect(apiContinueWithBot("g1", "bot-a")).rejects.toSatisfy(
      (err: unknown) => isGroupReadOnlyError(err),
    );
  });
});

describe("lib/botGroups apiSetGroupHidden", () => {
  it("POSTs {hidden} to /hidden", async () => {
    const fetchMock = vi.fn(async () => jsonResponse({ ok: true }));
    vi.stubGlobal("fetch", fetchMock);

    await apiSetGroupHidden("g1", true);
    const [url, init] = fetchMock.mock.calls[0] as unknown as [string, RequestInit];
    expect(url).toContain("/api/bot-groups/g1/hidden");
    expect(init.method).toBe("POST");
    expect(JSON.parse(String(init.body))).toEqual({ hidden: true });
  });
});
