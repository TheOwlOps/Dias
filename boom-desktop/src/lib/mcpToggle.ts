/**
 * Pure helpers for the McpServers per-tool toggle save path.
 *
 * The Rust contract for `disabled_tools` is RAW server-side tool
 * names (the names the MCP server itself reports, `McpServerTool.name`):
 * the backend compares them against `d.tool` when serving/calling.
 * Boom names (`mcp_<server>_<tool>`, `McpServerTool.boom_name`) are a
 * display/routing layer only and must never be persisted there —
 * persisted Boom names never match, so disabled tools stayed served.
 */
import type { McpServerConfig, McpServerStatus, McpServerTool } from "./types";

/**
 * Build the `disabled_tools` payload for a toggle save: the RAW
 * names of every tool that is disabled after `toggled` flips state.
 */
export function nextDisabledTools(
  tools: McpServerTool[],
  toggled: McpServerTool,
): string[] {
  const nextDisabled = !toggled.disabled;
  return tools
    .map((tl) => {
      const disabled = tl.name === toggled.name ? nextDisabled : tl.disabled;
      return disabled ? tl.name : null;
    })
    .filter((v): v is string => v !== null);
}

/**
 * Rebuild the writable config from a status row. Env and header
 * values never leave the backend, so both are resent as key → ""
 * (the backend's keep-stored-secret merge restores the stored
 * values for keys sent with an empty value). The status exposes
 * header keys via `header_keys`, exactly like `env_keys` for env —
 * omitting a stored header key would delete that header on save.
 */
export function configFromStatus(
  server: McpServerStatus,
  disabledTools: string[],
): McpServerConfig {
  return {
    command: server.command,
    args: server.args,
    env: Object.fromEntries(server.env_keys.map((k) => [k, ""])),
    headers: Object.fromEntries((server.header_keys ?? []).map((k) => [k, ""])),
    disabled: server.disabled,
    ...(server.transport === "http" || server.transport === "sse"
      ? { transport: server.transport }
      : {}),
    // Preserve the url whenever the status carries one, regardless of
    // transport: a stdio server whose entry also records a url (dual-
    // transport entries) silently lost it on every toggle save when
    // the url was only spread for http servers (C5).
    ...(server.url ? { url: server.url } : {}),
    disabled_tools: disabledTools,
  };
}
