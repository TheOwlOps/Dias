/**
 * Post-install settle detection for the installed-MCP-servers list.
 *
 * `POST /api/mcp/install` returns as soon as the config is upserted;
 * the first connect + approval baselining happens in a fire-and-forget
 * background refresh on the backend (see `McpManager::upsert_server`).
 * Until that refresh lands, `GET /api/mcp/servers` reports the new
 * server in a TRANSIENT state that reads exactly like a failed
 * install: `running: false`, `tool_count: 0`, `approval_state:
 * "unapproved"` (the backend derives "unapproved" from "no baseline
 * AND nothing seen yet" — i.e. never connected). A list that fetches
 * once at install time renders that stale row until the user reopens
 * the panel, so after an install the list polls until the row leaves
 * the transient state (or a timeout gives up and leaves the last
 * truthful render in place).
 *
 * What counts as SETTLED follows the backend's own state machine
 * (`approval_state_for` in plugins/dias-mcp):
 *   - "approved" once the first successful fetch has written the
 *     baseline — but a REINSTALLED server keeps its old baseline
 *     while its background re-connect is still in flight, so
 *     "approved" only counts once the server has actually connected
 *     in this state (running, or serving cached tool defs).
 *   - "pending_changes" is a REAL terminal state, not staleness:
 *     the server connected, but its config/tools hash differs from
 *     the approved baseline, so the backend PAUSED it for human
 *     review. Polling must stop and the row must show it truthfully
 *     (the "Review changes" action), never poll past it hoping it
 *     turns "approved" on its own — it cannot.
 *   - A connect failure records `error` on the status row; that is
 *     terminal too (nothing retries in the background after it), so
 *     polling stops and the error renders.
 *   - A user-disabled server never connects by design.
 */
import type { McpServerStatus } from "./types";

/** Settle-poll cadence — the same 2s the approvals poll uses. */
export const MCP_SETTLE_POLL_MS = 2_000;

/**
 * Give up after 60s of polling (30 fetches). A cold `npx` connect
 * normally settles in a few seconds; past a minute the row is left
 * showing whatever the last fetch reported rather than polling for
 * the panel's whole lifetime.
 */
export const MCP_SETTLE_TIMEOUT_MS = 60_000;

/** True when a status row no longer reflects a mid-connect install. */
export function isMcpServerSettled(server: McpServerStatus): boolean {
  // Disabled by the user: it will never connect, by design.
  if (server.disabled) return true;
  // A recorded connect error is terminal — the background refresh
  // already finished (badly) and nothing retries it on its own.
  if (server.error !== null && server.error !== "") return true;
  // Hash drift: connected, but paused for human review. Real state.
  if (server.approval_state === "pending_changes") return true;
  if (server.approval_state === "approved") {
    // Baseline resolved. For a fresh install that implies the first
    // fetch landed (running, real tool count). A reinstall still
    // shows its OLD baseline while stopped with an empty cache —
    // that window is not settled until the re-connect lands.
    return server.running || server.tool_count > 0;
  }
  // "unapproved" (or any future state): never connected, no error
  // recorded yet — the background refresh is still in flight.
  return false;
}
