/**
 * Shared connection-status reads for the Connections surfaces (the
 * sidebar pill's favicon strip and the ConnectionsDialog summary
 * line). Per DESIGN §7 there is deliberately NO aggregate backend
 * route: the two list endpoints below are local, cheap, and already
 * carry every field these surfaces need (`connected` on connectors,
 * `state` on channels).
 */
import { API_BASE, apiAuthHeaders, getChannels, listMcpServers } from "./api";
import type { McpServerStatus } from "./types";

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

/** GET /api/connectors → the summary list (empty on any failure). */
export async function fetchConnectorSummaries(): Promise<ConnectorSummaryLite[]> {
  try {
    const res = await fetch(`${API_BASE}/api/connectors`, {
      headers: { ...(await apiAuthHeaders()) },
    });
    if (!res.ok) return [];
    const body = (await res.json()) as { connectors?: unknown };
    if (!Array.isArray(body.connectors)) return [];
    return body.connectors.filter(isConnectorSummaryLite);
  } catch {
    return [];
  }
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
