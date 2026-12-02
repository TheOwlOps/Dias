/**
 * Shared connection-status reads for the Connections surfaces (the
 * sidebar pill's favicon strip and the ConnectionsDialog summary
 * line). Per DESIGN §7 there is deliberately NO aggregate backend
 * route: the two list endpoints below are local, cheap, and already
 * carry every field these surfaces need (`connected` on connectors,
 * `state` on channels).
 */
import { API_BASE, apiAuthHeaders, getChannels, listMcpServers } from "./api";
import type { ChannelStatus, McpServerStatus } from "./types";

export interface ConnectorSummaryLite {
  id: string;
  connected: boolean;
}

export interface ConnectionStatus {
  /** Ids of connectors whose backend summary reports connected. */
  connectedConnectorIds: string[];
  /** Ids of channels whose backend status is state "connected". */
  connectedChannelIds: string[];
  connectorTotal: number;
  channelTotal: number;
  /** MCP servers currently enabled (the dialog summary's third leg). */
  mcpEnabled: number;
}

function isConnectorSummaryLite(v: unknown): v is ConnectorSummaryLite {
  if (typeof v !== "object" || v === null) return false;
  const o = v as Record<string, unknown>;
  return typeof o.id === "string" && typeof o.connected === "boolean";
}

/**
 * GET /api/connectors → the summary list, throwing on any hard
 * failure (network error, non-OK status, malformed body). The
 * lenient and strict status reads below share this one fetch; they
 * differ only in how they treat the throw.
 */
async function fetchConnectorSummariesRaw(): Promise<ConnectorSummaryLite[]> {
  const res = await fetch(`${API_BASE}/api/connectors`, {
    headers: { ...(await apiAuthHeaders()) },
  });
  if (!res.ok) {
    throw new Error(`connectors fetch failed: HTTP ${res.status}`);
  }
  const body = (await res.json()) as { connectors?: unknown };
  if (!Array.isArray(body.connectors)) {
    throw new Error("connectors fetch failed: malformed response body");
  }
  return body.connectors.filter(isConnectorSummaryLite);
}

/** GET /api/connectors → the summary list (empty on any failure). */
export async function fetchConnectorSummaries(): Promise<ConnectorSummaryLite[]> {
  try {
    return await fetchConnectorSummariesRaw();
  } catch {
    return [];
  }
}

function buildConnectionStatus(
  connectors: ConnectorSummaryLite[],
  channels: ChannelStatus[],
  servers: McpServerStatus[],
): ConnectionStatus {
  return {
    connectedConnectorIds: connectors
      .filter((c) => c.connected)
      .map((c) => c.id.toLowerCase()),
    connectedChannelIds: channels
      .filter((c) => c.state === "connected")
      .map((c) => c.id.toLowerCase()),
    connectorTotal: connectors.length,
    channelTotal: channels.length,
    mcpEnabled: servers.filter((srv) => !srv.disabled).length,
  };
}

/**
 * Connected ids + totals from the two list endpoints. Best-effort:
 * a failed leg contributes an empty list rather than failing the
 * whole status (the strip/summary are ambient surfaces).
 */
export async function fetchConnectionStatus(): Promise<ConnectionStatus> {
  const [connectors, channels, servers] = await Promise.all([
    fetchConnectorSummaries(),
    getChannels().catch(() => []),
    listMcpServers().catch(() => [] as McpServerStatus[]),
  ]);
  return buildConnectionStatus(connectors, channels, servers);
}

/**
 * Same status as {@link fetchConnectionStatus}, but rejects when
 * any leg fails hard: a connectors fetch that errors or answers
 * non-OK, or a `getChannels` / `listMcpServers` rejection, all
 * propagate. For surfaces that must distinguish "nothing is
 * connected" from "the backend could not be read at all" — the
 * ConnectionsDialog summary, which shows a persistent error banner
 * with a retry instead of a misleading all-zero line.
 */
export async function fetchConnectionStatusStrict(): Promise<ConnectionStatus> {
  const [connectors, channels, servers] = await Promise.all([
    fetchConnectorSummariesRaw(),
    getChannels(),
    listMcpServers(),
  ]);
  return buildConnectionStatus(connectors, channels, servers);
}
