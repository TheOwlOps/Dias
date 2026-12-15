/**
 * Pure helpers for the MCP add/edit server form (Wave 1).
 *
 * The form edits the same fields the orphaned locale keys describe:
 * args one per line, env as `KEY=value` per line (a blank value keeps
 * the stored secret, the backend's keep-on-empty rule). These helpers
 * are the parse/build half — pure and unit-tested; the component is a
 * thin shell over them.
 */
import type { McpServerConfig, McpServerStatus } from "./types";

export type McpFormTransport = "stdio" | "http" | "sse";

export interface McpFormState {
  name: string;
  transport: McpFormTransport;
  command: string;
  /** One argument per line. */
  argsText: string;
  url: string;
  /** `KEY=value` per line; blank value = keep the stored secret. */
  envText: string;
  /** `Name=value` per line; blank value = keep the stored secret. */
  headersText: string;
  disabled: boolean;
}

export function emptyMcpForm(): McpFormState {
  return {
    name: "",
    transport: "stdio",
    command: "",
    argsText: "",
    url: "",
    envText: "",
    headersText: "",
    disabled: false,
  };
}

/**
 * Prefill the edit form from a status row. Env/header VALUES never
 * leave the backend, so the lines are seeded as `KEY=` (blank value),
 * which the backend's keep-on-empty merge reads as "keep the stored
 * secret"; deleting a line deletes the key, typing a value replaces
 * it.
 */
export function formFromStatus(server: McpServerStatus): McpFormState {
  const transport: McpFormTransport =
    server.transport === "http" || server.transport === "sse"
      ? server.transport
      : "stdio";
  return {
    name: server.name,
    transport,
    command: server.command,
    argsText: server.args.join("\n"),
    url: server.url,
    envText: server.env_keys.map((k) => `${k}=`).join("\n"),
    headersText: (server.header_keys ?? []).map((k) => `${k}=`).join("\n"),
    disabled: server.disabled,
  };
}

/** One argument per non-blank line, trimmed. */
export function parseArgsText(text: string): string[] {
  return text
    .split("\n")
    .map((l) => l.trim())
    .filter((l) => l !== "");
}

/**
 * Parse `KEY=value` lines into a record. Blank lines are skipped; a
 * line without `=` (or with an empty key) is an error naming the
 * line. A repeated key is an error too — silently keeping the last
 * one would hide typos in a security-relevant field.
 */
export function parseKeyValueText(
  text: string,
  field: string,
): { values: Record<string, string> } | { error: string } {
  const values: Record<string, string> = {};
  for (const raw of text.split("\n")) {
    const line = raw.trim();
    if (line === "") continue;
    const eq = line.indexOf("=");
    if (eq <= 0) {
      return { error: `${field}: "${line}" is not KEY=value` };
    }
    const key = line.slice(0, eq).trim();
    if (key === "") {
      return { error: `${field}: "${line}" has an empty key` };
    }
    if (key in values) {
      return { error: `${field}: duplicate key "${key}"` };
    }
    values[key] = line.slice(eq + 1).trim();
  }
  return { values };
}

export type McpFormBuild =
  | { ok: true; name: string; config: McpServerConfig }
  | { ok: false; error: string };

/**
 * Build the writable config from form state, with the form-level
 * validation the backend cannot phrase as nicely (the install gate
 * still re-runs server-side on save/install — this is UX, not the
 * security boundary). `disabledTools` carries over from the existing
 * server in edit mode so a config edit never silently re-enables
 * tools the user turned off.
 */
export function buildFromForm(
  state: McpFormState,
  opts: { requireName: boolean; disabledTools?: string[] },
): McpFormBuild {
  const name = state.name.trim();
  if (opts.requireName && name === "") {
    return { ok: false, error: "name-required" };
  }
  const env = parseKeyValueText(state.envText, "env");
  if ("error" in env) return { ok: false, error: env.error };
  const headers = parseKeyValueText(state.headersText, "headers");
  if ("error" in headers) return { ok: false, error: headers.error };

  const base: McpServerConfig = {
    command: "",
    args: [],
    env: env.values,
    disabled: state.disabled,
    ...(opts.disabledTools !== undefined
      ? { disabled_tools: [...opts.disabledTools] }
      : {}),
  };
  if (state.transport === "stdio") {
    const command = state.command.trim();
    if (command === "") return { ok: false, error: "command-required" };
    return {
      ok: true,
      name,
      config: { ...base, command, args: parseArgsText(state.argsText) },
    };
  }
  const url = state.url.trim();
  if (url === "") return { ok: false, error: "url-required" };
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return { ok: false, error: "url-invalid" };
  }
  if (parsed.protocol !== "https:" && parsed.protocol !== "http:") {
    return { ok: false, error: "url-invalid" };
  }
  return {
    ok: true,
    name,
    config: {
      ...base,
      transport: state.transport,
      url,
      headers: headers.values,
    },
  };
}
