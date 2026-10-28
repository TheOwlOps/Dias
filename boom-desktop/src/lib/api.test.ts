/**
 * Tests for lib/api error mapping + turn status (switch-session fix).
 *
 * The behavior pinned here is the M3 fix: an HTTP 429 from the chat
 * route is the server's per-conversation turn lock saying "agent
 * busy" — it must surface as the typed AgentBusyError, NEVER as
 * BackendUnreachableError (whose copy tells the user the backend is
 * dead and to restart the app). Genuine connectivity failures (fetch
 * throwing) and other HTTP failures keep the BackendUnreachableError
 * mapping. On the pre-fix tree AgentBusyError/getTurnStatus do not
 * exist, so this suite fails there at import time.
 */
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  AgentBusyError,
  BackendUnreachableError,
  getTurnStatus,
  isAgentBusyError,
  isBackendUnreachableError,
  parseTurnStatus,
  postChat,
} from "./api";

function jsonResponse(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("postChat error mapping", () => {
  it("maps HTTP 429 'agent busy' to AgentBusyError, not BackendUnreachableError", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => jsonResponse(429, { error: "agent busy" })),
    );
    const err: unknown = await postChat({ prompt: "hi" }).then(
      () => null,
      (e: unknown) => e,
    );
    expect(err).toBeInstanceOf(AgentBusyError);
    expect(isAgentBusyError(err)).toBe(true);
    expect(isBackendUnreachableError(err)).toBe(false);
    expect(err).not.toBeInstanceOf(BackendUnreachableError);
    expect((err as AgentBusyError).detail).toBe("agent busy");
  });

  it("still maps a network failure (fetch throws) to BackendUnreachableError", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => {
        throw new TypeError("fetch failed");
      }),
    );
    const err: unknown = await postChat({ prompt: "hi" }).then(
      () => null,
      (e: unknown) => e,
    );
    expect(err).toBeInstanceOf(BackendUnreachableError);
    expect(isBackendUnreachableError(err)).toBe(true);
    expect(isAgentBusyError(err)).toBe(false);
  });

  it("still maps HTTP 500 to BackendUnreachableError, not AgentBusyError", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => jsonResponse(500, { error: "chat turn failed" })),
    );
    const err: unknown = await postChat({ prompt: "hi" }).then(
      () => null,
      (e: unknown) => e,
    );
    expect(err).toBeInstanceOf(BackendUnreachableError);
    expect(isAgentBusyError(err)).toBe(false);
  });
});

describe("getTurnStatus", () => {
  it("queries /api/turns/status with the given ids and parses running", async () => {
    const fetchMock = vi.fn(async (input: unknown) => {
      void input;
      return jsonResponse(200, { running: true });
    });
    vi.stubGlobal("fetch", fetchMock);
    const status = await getTurnStatus({ session_id: "botmsg_b1", bot_id: "b1" });
    expect(status).toEqual({ running: true });
    const url = String(fetchMock.mock.calls[0]?.[0] ?? "");
    expect(url).toContain("/api/turns/status?");
    expect(url).toContain("session_id=botmsg_b1");
    expect(url).toContain("bot_id=b1");
  });

  it("parses a not-running answer for an unknown conversation", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => jsonResponse(200, { running: false })),
    );
    await expect(getTurnStatus({ group_id: "nope" })).resolves.toEqual({
      running: false,
    });
  });
});

describe("parseTurnStatus", () => {
  it("reads the running flag strictly", () => {
    expect(parseTurnStatus({ running: true })).toEqual({ running: true });
    expect(parseTurnStatus({ running: false })).toEqual({ running: false });
    expect(parseTurnStatus({})).toEqual({ running: false });
    expect(() => parseTurnStatus(null)).toThrow();
  });
});
