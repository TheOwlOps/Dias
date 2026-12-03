import { useEffect, useMemo, useRef, useState } from "react";

import { API_BASE, apiAuthHeaders, getApiToken } from "../lib/api";
import { useLanguage } from "../lib/language";
import ChannelAccordion from "./ChannelAccordion";
import ConnectorCard from "./ConnectorCard";
import type { ConnectorCardData } from "./ConnectorCard";
import { connectorLabel } from "./connectorLabels";
import { SkeletonText } from "./Skeleton";
import { BoomiEmptyState } from "./BoomiEmptyState";

/** One tool as returned by GET /api/tools. */
interface ToolDef {
  name: string;
  description: string;
  group: string;
}

interface ToolsResponse {
  tools?: unknown;
  count?: number;
}

interface ConnectorSummary {
  id: string;
  name: string;
  description?: string;
  connected: boolean;
  /** Backend auth kind ("oauth2" | "api_key" | …), when reported. */
  auth_kind?: string;
}

interface ConnectorsResponse {
  connectors?: unknown;
}

/** Map a connector tool name → connector id. Most tools are
 *  `<connectorId>_<action>`; the exceptions are listed explicitly
 *  below. Returns null for non-connector tools.
 *
 *  The candidate id set is the LIVE registry from GET /api/connectors
 *  (passed in once loaded) unioned with the built-in fallback list —
 *  a connector the backend ships must group under its own card even
 *  before the registry fetch lands, and a future connector must not
 *  silently vanish from the dialog because a hardcoded prefix list
 *  on the desktop went stale (the Q7/Q8 connectors — Search Console,
 *  Analytics, Ads, QuickBooks — were missing from exactly such a
 *  list, so their tools never appeared under their cards). */
export function toolToConnectorId(
  toolName: string,
  liveIds?: ReadonlySet<string>,
): string | null {
  const n = toolName.toLowerCase();
  // Explicit exceptions first.
  if (n === "flight_search") return "duffel";
  if (n === "flight_status") return "flightaware";
  if (n.startsWith("plaid_") || n.startsWith("finance_")) return "finances";
  if (n.startsWith("event")) return "ticketmaster"; // events_search, event_details
  // Default: <connectorId>_rest — check against known connector ids.
  // Longest first so a longer id wins over a shorter one that is a
  // prefix of it.
  const FALLBACK_IDS = [
    "gmail", "gcalendar", "gdrive", "github", "spotify", "social",
    "places", "health", "gsearchconsole", "ganalytics", "gads", "canva", "meta_ads", "shopify", "stripe", "tailscale", "qbooks", "email",
  ];
  const candidates = new Set<string>(FALLBACK_IDS);
  if (liveIds) for (const id of liveIds) candidates.add(id.toLowerCase());
  const sorted = [...candidates].sort((a, b) => b.length - a.length);
  for (const id of sorted) {
    if (n === id || n.startsWith(id + "_")) return id;
  }
  return null;
}

function isToolDef(v: unknown): v is ToolDef {
  if (typeof v !== "object" || v === null) return false;
  const o = v as Record<string, unknown>;
  return (
    typeof o.name === "string" &&
    typeof o.description === "string" &&
    typeof o.group === "string"
  );
}

function isConnectorSummary(v: unknown): v is ConnectorSummary {
  if (typeof v !== "object" || v === null) return false;
  const o = v as Record<string, unknown>;
  return typeof o.id === "string" && typeof o.connected === "boolean";
}

/** Tool trial-run modal: enter JSON args, calls POST /api/tools/run.
 *  When the tool's connector is not connected, shows a clear "connect first"
 *  message instead of the args form — running would only return a
 *  "not connected" error from the backend. */
function RunModal({
  tool,
  connectorName,
  connectorConnected,
  onClose,
}: {
  tool: ToolDef;
  connectorName: string | null;
  connectorConnected: boolean;
  onClose(): void;
}) {
  const { t } = useLanguage();
  const [args, setArgs] = useState("{}");
  const [result, setResult] = useState<string | null>(null);
  const [running, setRunning] = useState(false);
  // Exit motion (house pattern, cf. CreateBotDialog): closing plays
  // the fade/pop-out pair, then the parent unmounts us.
  const [closing, setClosing] = useState(false);
  const closeTimer = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (closeTimer.current !== null) window.clearTimeout(closeTimer.current);
    },
    [],
  );
  const requestClose = () => {
    if (closing) return;
    setClosing(true);
    closeTimer.current = window.setTimeout(onClose, 140);
  };

  const run = async () => {
    setRunning(true);
    setResult(null);
    try {
      const parsed: unknown = JSON.parse(args); // surface JSON errors immediately instead of sending garbage
      // /api/tools/run is token-mandatory (secret-shield F1): a trusted
      // Origin alone no longer passes, so attach the per-install token
      // (Tauri `api_token` command in the app; VITE_BOOM_API_TOKEN /
      // localStorage in the vite dev rig — see lib/api getApiToken).
      const token = await getApiToken();
      const res = await fetch(`${API_BASE}/api/tools/run`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          ...(token ? { Authorization: `Bearer ${token}` } : {}),
        },
        // Send both field names: the backend accepts `tool` (canonical) and `name` (alias).
        body: JSON.stringify({ tool: tool.name, name: tool.name, args: parsed }),
      });
      const body: unknown = await res.json().catch(() => null);
      setResult(res.ok ? JSON.stringify(body, null, 2) : `Error ${res.status}: ${JSON.stringify(body)}`);
    } catch (err) {
      setResult(err instanceof Error ? `${t("tools.errorPrefix")}: ${err.message}` : t("tools.unknownError"));
    } finally {
      setRunning(false);
    }
  };

  return (
    <div className={`${closing ? "fade-out" : "fade-in"} fixed inset-0 z-50 flex items-center justify-center bg-black/60`} onClick={requestClose}>
      <div className={`${closing ? "dialog-pop-out" : "dialog-pop-in"} w-full max-w-lg rounded-[var(--radius-modal)] bg-[var(--surface)] p-5`} onClick={(e) => e.stopPropagation()}>
        <h3 className="mb-1 font-semibold text-[var(--text)]">{t("tools.run")}: {tool.name}</h3>
        <p className="mb-3 text-sm text-[var(--muted)]">{tool.description}</p>
        {connectorName !== null && !connectorConnected ? (
          <div className="mb-3 rounded border border-[var(--border)] bg-[var(--bg)] p-3">
            <p className="text-sm font-medium text-[var(--text)]">
              {connectorName} {t("tools.connectorNotConnected")}
            </p>
            <p className="mt-1 text-sm text-[var(--muted)]">
              {t("tools.toolNeedsConnector")} {connectorName} {t("tools.connectorRequiredToWork")}
              {" "}{t("tools.pressConnectOnCard")} {connectorName} {t("tools.thenRetry")}
            </p>
          </div>
        ) : (
          <>
            <label className="mb-1 block text-xs text-[var(--muted)]">{t("tools.argsLabel")}</label>
            <textarea
              value={args}
              onChange={(e) => setArgs(e.target.value)}
              rows={5}
              spellCheck={false}
              className="mb-3 w-full rounded border border-[var(--border)] bg-[var(--bg)] p-2 font-mono text-sm text-[var(--text)]"
            />
          </>
        )}
        {result !== null && (
          <pre className="mb-3 max-h-48 overflow-auto rounded bg-[var(--bg)] p-2 font-mono text-xs text-[var(--text)]">
            {result}
          </pre>
        )}
        <div className="flex justify-end gap-2">
          <button onClick={requestClose} className="rounded border border-[var(--border)] px-3 py-1.5 text-sm text-[var(--text)]">
            {t("common.close")}
          </button>
          {connectorConnected && (
            <button
              onClick={() => void run()}
              disabled={running}
              className="rounded bg-[var(--accent)] px-3 py-1.5 text-sm text-[var(--bg)] hover:bg-[var(--accent-hover)] disabled:opacity-50"
            >
              {running ? t("tools.running") : t("tools.run")}
            </button>
          )}
        </div>
      </div>
    </div>
  );
}

/** Which of ToolManager's two sections render (Connections dialog chips). */
export type ToolManagerSections = "all" | "channels" | "services";

/** Tool manager: channels subsection first, then connectors as
 *  full-width rows (Connections Wave 1 replaced the 3-column card
 *  grid). The component stays the state/handler holder (connect /
 *  disconnect / OAuth refresh / the tool RunModal host) wherever it
 *  is mounted — the Marketplace Connections tab (until Wave 3) and
 *  the ConnectionsDialog. The dialog drives it with a controlled
 *  `query` (its own search box) plus `sections`/`filter`; the legacy
 *  mount leaves those unset and keeps the internal search box. */
export default function ToolManager({
  view = "connections",
  query: controlledQuery,
  onQueryChange,
  sections = "all",
  filter = "all",
}: {
  view?: "connections";
  query?: string;
  onQueryChange?: (query: string) => void;
  sections?: ToolManagerSections;
  filter?: "all" | "connected";
}) {
  const { t, locale } = useLanguage();
  const [internalQuery, setInternalQuery] = useState("");
  const query = controlledQuery ?? internalQuery;
  const setQuery = onQueryChange ?? setInternalQuery;
  const [tools, setTools] = useState<ToolDef[] | null>(null);
  const [connectors, setConnectors] = useState<ConnectorSummary[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [retryTick, setRetryTick] = useState(0);
  const [active, setActive] = useState<ToolDef | null>(null);
  const [busyIds, setBusyIds] = useState<Set<string>>(new Set());
  const [notes, setNotes] = useState<Record<string, string>>({});

  // The tool list comes from the live backend (GET /api/tools). There is no
  // static fallback catalog on purpose: a stale catalog would show tools the
  // backend does not have, and every Run click on one would 404.
  // Connector list + connection status comes from GET /api/connectors.
  useEffect(() => {
    let cancelled = false;
    setLoadError(null);
    const load = async () => {
      try {
        const res = await fetch(`${API_BASE}/api/tools`, {
          headers: { ...(await apiAuthHeaders()) },
        });
        if (!res.ok) throw new Error(`GET /api/tools → ${res.status}`);
        const body = (await res.json()) as ToolsResponse;
        const list = Array.isArray(body.tools) ? body.tools.filter(isToolDef) : [];
        if (!cancelled) setTools(list);
      } catch (err: unknown) {
        if (cancelled) return;
        setLoadError(err instanceof Error ? err.message : "Could not reach the backend.");
        setTools([]);
      }
      try {
        const res = await fetch(`${API_BASE}/api/connectors`, {
          headers: { ...(await apiAuthHeaders()) },
        });
        if (!res.ok) return;
        const body = (await res.json()) as ConnectorsResponse;
        if (!Array.isArray(body.connectors)) return;
        const list = body.connectors.filter(isConnectorSummary);
        if (!cancelled) setConnectors(list);
      } catch {
        // Connection status is best-effort: tools still list without it.
      }
    };
    void load();
    return () => {
      cancelled = true;
    };
  }, [retryTick]);

  /** Connector status lookup by id. */
  const connectorById = (id: string): ConnectorSummary | null => {
    if (!connectors) return null;
    return connectors.find((c) => c.id.toLowerCase() === id.toLowerCase()) ?? null;
  };

  // Group connector tools by connector id, filtered by search query.
  // A tool belongs to a connector exactly when toolToConnectorId
  // resolves it — there is deliberately no second prefix gate: two
  // sources of truth are how the newest connectors lost their tool
  // lists here.
  const connectorGroups = useMemo(() => {
    const liveIds = new Set((connectors ?? []).map((c) => c.id.toLowerCase()));
    const q = query.trim().toLowerCase();
    const byConnector = new Map<string, ToolDef[]>();
    for (const tool of tools ?? []) {
      const cid = toolToConnectorId(tool.name, liveIds);
      if (!cid) continue;
      // Search matches connector label, id, or tool name.
      if (q) {
        const { label } = connectorLabel(cid, t);
        const hay = `${label} ${cid} ${tool.name} ${tool.description}`.toLowerCase();
        if (!hay.includes(q)) continue;
      }
      const list = byConnector.get(cid);
      if (list) list.push(tool);
      else byConnector.set(cid, [tool]);
    }
    // Sort by localized label.
    return [...byConnector.entries()].sort((a, b) =>
      connectorLabel(a[0], t).label.localeCompare(connectorLabel(b[0], t).label, locale),
    );
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tools, query, connectors, t, locale]);

  /** Connectors with no tools (or not yet loaded) still show as cards. */
  const allConnectorIds = useMemo(() => {
    const ids = new Set<string>();
    for (const [cid] of connectorGroups) ids.add(cid);
    for (const c of connectors ?? []) ids.add(c.id.toLowerCase());
    return [...ids].sort((a, b) =>
      connectorLabel(a, t).label.localeCompare(connectorLabel(b, t).label, locale),
    );
  }, [connectorGroups, connectors, t, locale]);

  const handleConnect = async (id: string) => {
    setBusyIds((prev) => new Set(prev).add(id));
    setNotes((prev) => ({ ...prev, [id]: "" }));
    try {
      const res = await fetch(`${API_BASE}/api/connectors/${id}/connect`, {
        method: "POST",
        headers: { ...(await apiAuthHeaders()) },
      });
      const body = (await res.json().catch(() => null)) as {
        connect_url?: string;
        instructions?: string;
      } | null;
      if (!res.ok) {
        throw new Error(
          (body as { error?: string } | null)?.error ?? `Connect failed (${res.status})`,
        );
      }
      if (body?.connect_url) {
        window.open(body.connect_url, "_blank", "noopener");
      }
      setNotes((prev) => ({
        ...prev,
        [id]: body?.instructions ?? t("tools.finishInBrowser"),
      }));
    } catch (e) {
      setNotes((prev) => ({
        ...prev,
        [id]: e instanceof Error ? e.message : t("tools.connectFailed"),
      }));
    } finally {
      setBusyIds((prev) => {
        const next = new Set(prev);
        next.delete(id);
        return next;
      });
    }
  };

  const handleDisconnect = async (id: string) => {
    setBusyIds((prev) => new Set(prev).add(id));
    setNotes((prev) => ({ ...prev, [id]: "" }));
    try {
      const res = await fetch(`${API_BASE}/api/connectors/${id}/disconnect`, {
        method: "POST",
        headers: { ...(await apiAuthHeaders()) },
      });
      if (!res.ok) throw new Error(`Disconnect failed (${res.status})`);
      // Refresh connector list.
      const listRes = await fetch(`${API_BASE}/api/connectors`, { headers: { ...(await apiAuthHeaders()) } });
      if (listRes.ok) {
        const body = (await listRes.json()) as ConnectorsResponse;
        if (Array.isArray(body.connectors)) {
          setConnectors(body.connectors.filter(isConnectorSummary));
        }
      }
    } catch (e) {
      setNotes((prev) => ({
        ...prev,
        [id]: e instanceof Error ? e.message : t("tools.disconnectFailed"),
      }));
    } finally {
      setBusyIds((prev) => {
        const next = new Set(prev);
        next.delete(id);
        return next;
      });
    }
  };

  const cardData = (cid: string): ConnectorCardData => {
    const cs = connectorById(cid);
    return {
      id: cid,
      name: cs?.name ?? cid,
      description: cs?.description ?? "",
      connected: cs?.connected ?? false,
      authKind: cs?.auth_kind,
    };
  };

  const connectedCount = (connectors ?? []).filter((c) => c.connected).length;

  // Search filters the rendered rows by connector label / id /
  // descriptions, OR by a matching tool inside the connector (the
  // connectorGroups haystack above). The pre-dialog ToolManager only
  // filtered the tool groups, so its search box never narrowed the
  // card list at all; DESIGN §5.2 requires the dialog's one search
  // box to filter channels AND connectors.
  const searchedConnectorIds = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return allConnectorIds;
    const groupIds = new Set(connectorGroups.map(([cid]) => cid));
    return allConnectorIds.filter((cid) => {
      if (groupIds.has(cid)) return true;
      const { label, description } = connectorLabel(cid, t);
      const cs = connectorById(cid);
      const hay =
        `${label} ${cid} ${description} ${cs?.name ?? ""} ${cs?.description ?? ""}`.toLowerCase();
      return hay.includes(q);
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [allConnectorIds, connectorGroups, query, connectors, t]);

  // The "Connected" view (Connections dialog chip) renders only the
  // connectors that are actually connected; totals in the section
  // header below always describe the full set.
  const renderedConnectorIds =
    filter === "connected"
      ? searchedConnectorIds.filter((cid) => connectorById(cid)?.connected)
      : searchedConnectorIds;

  const showChannels = view === "connections" && sections !== "services";
  const showServices = view === "connections" && sections !== "channels";

  return (
    <div>
      {view === "connections" && controlledQuery === undefined && (
      <input
        value={query}
        onChange={(e) => setQuery(e.target.value)}
        placeholder={t("tools.searchPlaceholder")}
        className="mb-4 w-full rounded border border-[var(--border)] bg-[var(--bg)] px-3 py-2 text-sm text-[var(--text)] placeholder:text-[var(--muted)]"
      />
      )}
      {showChannels && (
        <ChannelAccordion query={query} connectedOnly={filter === "connected"} />
      )}
      {showServices && (
      <>
      {tools === null ? (
        <SkeletonText lines={6} label={t("tools.loadingServices")} />
      ) : loadError !== null ? (
        <BoomiEmptyState
          animation="error"
          title={t("tools.loadFailedTitle")}
          description={`${t("tools.backendListFailed")} (${loadError}).`}
          actionLabel={t("common.retry")}
          onAction={() => {
            setTools(null);
            setRetryTick((t) => t + 1);
          }}
        />
      ) : allConnectorIds.length === 0 ? (
        <BoomiEmptyState
          animation="idle"
          title={query.trim() === "" ? t("tools.noServices") : t("tools.noServiceFound")}
          description={
            query.trim() === ""
              ? t("tools.emptyListDesc")
              : undefined
          }
        />
      ) : (
        <section className="mb-5">
          <h3 className="mb-2 text-xs font-semibold uppercase tracking-wider text-[var(--muted)]">
            {t("tools.servicesConnected")} ({connectedCount}/{allConnectorIds.length} {t("tools.connectedSuffix")})
          </h3>
          {renderedConnectorIds.length === 0 ? (
            filter === "connected" ? (
              <p className="py-2 text-sm text-[var(--muted)]">
                {t("connections.noServicesConnected")}
              </p>
            ) : (
              <BoomiEmptyState
                animation="idle"
                title={t("tools.noServiceFound")}
              />
            )
          ) : (
            <div className="divide-y divide-[var(--border)] rounded-2xl border border-[var(--border)] bg-[var(--surface)]">
              {renderedConnectorIds.map((cid) => {
                const toolsForConnector =
                  connectorGroups.find(([g]) => g === cid)?.[1] ?? [];
                return (
                  <ConnectorCard
                    key={cid}
                    connector={cardData(cid)}
                    tools={toolsForConnector.map((t) => ({
                      name: t.name,
                      description: t.description,
                    }))}
                    onRunTool={(name, description) =>
                      setActive({ name, description, group: cid })
                    }
                    onConnect={handleConnect}
                    onDisconnect={handleDisconnect}
                    onOAuthConnected={async () => {
                      // One-click OAuth finished — refresh connector statuses.
                      try {
                        const listRes = await fetch(`${API_BASE}/api/connectors`, { headers: { ...(await apiAuthHeaders()) } });
                        if (listRes.ok) {
                          const body = (await listRes.json()) as ConnectorsResponse;
                          if (Array.isArray(body.connectors)) {
                            setConnectors(body.connectors.filter(isConnectorSummary));
                          }
                        }
                      } catch {
                        // Best-effort refresh.
                      }
                    }}
                    busy={busyIds.has(cid)}
                    note={notes[cid] || undefined}
                  />
                );
              })}
            </div>
          )}
        </section>
      )}
      </>
      )}
      {active &&
        (() => {
          const cid = toolToConnectorId(active.name);
          const cs = cid ? connectorById(cid) : null;
          return (
            <RunModal
              tool={active}
              connectorName={cs ? connectorLabel(cs.id, t).label : null}
              connectorConnected={cs?.connected ?? true}
              onClose={() => setActive(null)}
            />
          );
        })()}
    </div>
  );
}
