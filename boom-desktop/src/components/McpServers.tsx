/**
 * McpServers — management list for INSTALLED MCP servers (Phase 1).
 *
 * There was no installed-server UI before Phase 1 (servers were only
 * probed by the channel panels), so this list lives in the Marketplace
 * MCP section next to the catalog it installs from. Per server:
 *   - approval chip from McpServerStatus.approval_state; a
 *     "pending_changes" server gets a "Review changes" action that
 *     loads the approval diff (config changes with the backend's
 *     already-redacted from/to strings, tools added/removed/changed)
 *     and an Approve button (POST …/approve) that refreshes the list.
 *   - an expandable tool list (GET …/tools) where each tool has a
 *     toggle. Toggling saves `disabled_tools` through the per-server
 *     PUT (saveMcpServer), rebuilding the rest of the config from the
 *     status row: env and header values never leave the backend, so
 *     both are resent as key → "" from the status's `env_keys` /
 *     `header_keys` (the backend's keep-stored-secret rule, the same
 *     convention FacebookPersonalConnect uses for env) — omitting a
 *     stored header key would delete that header on save. The
 *     `disabled_tools` payload carries RAW server-side tool names
 *     (see lib/mcpToggle). When the client holds a full config
 *     (install/review flows) headers round-trip explicitly via
 *     api.ts's serializer.
 *   - disabled tools render struck-through and dimmed.
 *   - after an install (`settleName` prop), the list polls until the
 *     new server's row settles — the install call returns before the
 *     backend's async connect/baseline lands, and a single fetch
 *     would strand the transient "stopped · 0 tools · unapproved"
 *     row on screen (see lib/mcpSettle for what "settled" means).
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { Check, ChevronDown, ChevronRight, Eye } from "lucide-react";
import {
  approveMcpServer,
  getMcpApproval,
  getMcpServerTools,
  listMcpServers,
  saveMcpServer,
} from "../lib/api";
import type {
  McpApprovalInfo,
  McpServerStatus,
  McpServerTool,
} from "../lib/types";
import { configFromStatus, nextDisabledTools } from "../lib/mcpToggle";
import {
  isMcpServerSettled,
  MCP_SETTLE_POLL_MS,
  MCP_SETTLE_TIMEOUT_MS,
} from "../lib/mcpSettle";
import { useLanguage } from "../lib/language";

export function McpServers({
  refreshTick = 0,
  settleName = null,
}: {
  refreshTick?: number;
  /**
   * Name of the server that was JUST installed (set together with a
   * `refreshTick` bump by the install flow). The install call returns
   * before the backend's background connect/baseline settles, so the
   * first reload can render the transient "stopped · 0 tools ·
   * unapproved" row; while `settleName` is set this list keeps
   * re-fetching until that server's row settles (see lib/mcpSettle)
   * or the settle timeout elapses.
   */
  settleName?: string | null;
}) {
  const { t } = useLanguage();
  const [servers, setServers] = useState<McpServerStatus[] | null>(null);
  const [loadFailed, setLoadFailed] = useState(false);
  const [toolsByServer, setToolsByServer] = useState<Record<string, McpServerTool[]>>({});
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set());
  const [approvalByServer, setApprovalByServer] = useState<Record<string, McpApprovalInfo>>({});
  const [reviewing, setReviewing] = useState<ReadonlySet<string>>(new Set());
  const [busy, setBusy] = useState<ReadonlySet<string>>(new Set());
  const [rowError, setRowError] = useState<Record<string, string>>({});

  /** Latest rendered rows, mirrored for the settle poll's
   *  check-before-fetch (avoids a redundant fetch when the initial
   *  reload already shows the settled state). */
  const serversRef = useRef<McpServerStatus[] | null>(null);

  /** Reload the list; resolves to the fresh rows (null on failure)
   *  so the settle poll can judge the state it just rendered. */
  const reload = useCallback(async (): Promise<McpServerStatus[] | null> => {
    try {
      const list = await listMcpServers();
      serversRef.current = list;
      setServers(list);
      setLoadFailed(false);
      return list;
    } catch {
      setLoadFailed(true);
      return null;
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload, refreshTick]);

  // Post-install settle polling (install-dialog fix): after an
  // install, re-fetch on the approvals-poll cadence until the
  // just-installed server's row reaches a settled state — running
  // with its real tool count, paused-for-review on hash drift
  // ("pending_changes" is a real state and stops the poll), or a
  // recorded connect error — or the settle timeout elapses. A failed
  // fetch keeps the current rows; the next tick retries.
  useEffect(() => {
    if (settleName === null) return;
    let cancelled = false;
    const deadline = Date.now() + MCP_SETTLE_TIMEOUT_MS;
    const iv = window.setInterval(() => {
      if (Date.now() >= deadline) {
        window.clearInterval(iv);
        return;
      }
      // Pause while the tab is hidden (the ApprovalCard pattern);
      // the deadline above still applies on the next visible tick.
      if (typeof document !== "undefined" && document.hidden) return;
      // Already settled in the latest rendered rows (e.g. the
      // initial reload landed in the drift pause): stop without
      // spending a fetch. An ABSENT row proves nothing here — the
      // mirrored list may predate the install — so absence falls
      // through to a fresh fetch, whose result decides.
      const current = serversRef.current?.find((s) => s.name === settleName);
      if (current !== undefined && isMcpServerSettled(current)) {
        window.clearInterval(iv);
        return;
      }
      void (async () => {
        const list = await reload();
        if (cancelled || list === null) return;
        const srv = list.find((s) => s.name === settleName);
        // Gone from the list (uninstalled meanwhile) or settled:
        // either way there is no stale row left to converge.
        if (srv === undefined || isMcpServerSettled(srv)) {
          window.clearInterval(iv);
        }
      })();
    }, MCP_SETTLE_POLL_MS);
    return () => {
      cancelled = true;
      window.clearInterval(iv);
    };
  }, [settleName, refreshTick, reload]);

  const setBusyFor = (name: string, on: boolean) =>
    setBusy((prev) => {
      const next = new Set(prev);
      if (on) next.add(name);
      else next.delete(name);
      return next;
    });

  const toggleExpanded = async (server: McpServerStatus) => {
    const isOpen = expanded.has(server.name);
    setExpanded((prev) => {
      const next = new Set(prev);
      if (isOpen) next.delete(server.name);
      else next.add(server.name);
      return next;
    });
    if (!isOpen && toolsByServer[server.name] === undefined) {
      try {
        const tools = await getMcpServerTools(server.name);
        setToolsByServer((prev) => ({ ...prev, [server.name]: tools }));
      } catch (e) {
        setRowError((prev) => ({
          ...prev,
          [server.name]: e instanceof Error ? e.message : String(e),
        }));
      }
    }
  };

  const openReview = async (server: McpServerStatus) => {
    setRowError((prev) => ({ ...prev, [server.name]: "" }));
    try {
      const info = await getMcpApproval(server.name);
      setApprovalByServer((prev) => ({ ...prev, [server.name]: info }));
      setReviewing((prev) => new Set(prev).add(server.name));
    } catch (e) {
      setRowError((prev) => ({
        ...prev,
        [server.name]: e instanceof Error ? e.message : String(e),
      }));
    }
  };

  const approve = async (server: McpServerStatus) => {
    setBusyFor(server.name, true);
    setRowError((prev) => ({ ...prev, [server.name]: "" }));
    try {
      await approveMcpServer(server.name);
      setReviewing((prev) => {
        const next = new Set(prev);
        next.delete(server.name);
        return next;
      });
      await reload();
    } catch (e) {
      setRowError((prev) => ({
        ...prev,
        [server.name]: e instanceof Error ? e.message : String(e),
      }));
    } finally {
      setBusyFor(server.name, false);
    }
  };

  const toggleTool = async (server: McpServerStatus, tool: McpServerTool) => {
    const tools = toolsByServer[server.name] ?? [];
    const nextDisabled = !tool.disabled;
    const disabledTools = nextDisabledTools(tools, tool);
    setBusyFor(server.name, true);
    setRowError((prev) => ({ ...prev, [server.name]: "" }));
    try {
      await saveMcpServer(server.name, configFromStatus(server, disabledTools));
      setToolsByServer((prev) => ({
        ...prev,
        [server.name]: (prev[server.name] ?? []).map((tl) =>
          tl.name === tool.name ? { ...tl, disabled: nextDisabled } : tl,
        ),
      }));
    } catch (e) {
      setRowError((prev) => ({
        ...prev,
        [server.name]: e instanceof Error ? e.message : String(e),
      }));
    } finally {
      setBusyFor(server.name, false);
    }
  };

  if (servers === null) {
    return <p className="py-6 text-sm text-[var(--muted)]">{t("mcp.installed.loading")}</p>;
  }
  if (loadFailed) {
    return <p className="py-6 text-sm text-red-300">{t("mcp.installed.loadFailed")}</p>;
  }
  if (servers.length === 0) {
    return <p className="py-6 text-sm text-[var(--muted)]">{t("mcp.empty")}</p>;
  }

  return (
    <ul className="space-y-3">
      {servers.map((server) => {
        const isOpen = expanded.has(server.name);
        const tools = toolsByServer[server.name];
        const approval = approvalByServer[server.name];
        const isReviewing = reviewing.has(server.name);
        const isBusy = busy.has(server.name);
        return (
          <li
            key={server.name}
            className="rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-4"
          >
            <div className="flex flex-wrap items-center gap-2">
              <span className="text-sm font-semibold text-[var(--text)]">{server.name}</span>
              <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--muted)]">
                {server.transport}
              </span>
              <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--muted)]">
                {server.disabled
                  ? t("mcp.disabled")
                  : server.running
                    ? t("mcp.running")
                    : t("mcp.stopped")}
                {" · "}
                {server.tool_count} {t("mcp.tools")}
              </span>
              {server.approval_state === "pending_changes" ? (
                <span className="rounded-full bg-amber-500/15 px-2 py-0.5 text-[11px] font-semibold text-amber-300">
                  {t("mcp.approval.pending")}
                </span>
              ) : server.approval_state === "unapproved" ? (
                <span className="rounded-full bg-red-500/15 px-2 py-0.5 text-[11px] font-semibold text-red-300">
                  {t("mcp.approval.unapproved")}
                </span>
              ) : (
                <span className="rounded-full bg-emerald-500/10 px-2 py-0.5 text-[11px] font-medium text-emerald-400">
                  {t("mcp.approval.approved")}
                </span>
              )}
              <span className="ml-auto flex items-center gap-2">
                {server.approval_state === "pending_changes" && (
                  <button
                    type="button"
                    onClick={() => void openReview(server)}
                    className="inline-flex items-center gap-1 rounded-full bg-amber-500/15 px-3 py-1 text-xs font-semibold text-amber-200 transition hover:bg-amber-500/25"
                  >
                    <Eye className="h-3.5 w-3.5" aria-hidden="true" />
                    {t("mcp.approval.reviewChanges")}
                  </button>
                )}
                <button
                  type="button"
                  onClick={() => void toggleExpanded(server)}
                  aria-expanded={isOpen}
                  className="inline-flex items-center gap-1 rounded-full border border-[var(--border)] px-3 py-1 text-xs font-medium text-[var(--text)] transition hover:bg-[var(--surface-2)]"
                >
                  {isOpen ? (
                    <ChevronDown className="h-3.5 w-3.5" aria-hidden="true" />
                  ) : (
                    <ChevronRight className="h-3.5 w-3.5" aria-hidden="true" />
                  )}
                  {t("mcp.installed.toolsToggle")}
                </button>
              </span>
            </div>

            {server.error && (
              <p className="mt-2 text-[13px] text-red-300">{server.error}</p>
            )}
            {rowError[server.name] && (
              <p className="mt-2 text-[13px] text-red-300">{rowError[server.name]}</p>
            )}

            {isReviewing && approval?.diff && (
              <div className="mt-3 rounded-xl border border-amber-500/30 bg-amber-500/5 p-3.5">
                <h4 className="text-xs font-semibold uppercase tracking-wide text-amber-300">
                  {t("mcp.approval.diffTitle")}
                </h4>
                {approval.diff.config_changes.length > 0 && (
                  <table className="mt-2 w-full text-[13px]">
                    <tbody>
                      {approval.diff.config_changes.map((change, i) => (
                        <tr key={i} className="align-top">
                          <td className="py-1 pr-3 font-mono font-medium text-[var(--text)]">
                            {change.field}
                          </td>
                          <td className="py-1 pr-3 font-mono text-red-300 line-through">
                            {change.from}
                          </td>
                          <td className="py-1 font-mono text-emerald-300">{change.to}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                )}
                {approval.diff.tools_added.length > 0 && (
                  <p className="mt-2 text-[13px] text-[var(--text)]">
                    <span className="font-medium text-emerald-300">
                      {t("mcp.approval.toolsAdded")}:
                    </span>{" "}
                    <span className="font-mono">{approval.diff.tools_added.join(", ")}</span>
                  </p>
                )}
                {approval.diff.tools_removed.length > 0 && (
                  <p className="mt-1 text-[13px] text-[var(--text)]">
                    <span className="font-medium text-red-300">
                      {t("mcp.approval.toolsRemoved")}:
                    </span>{" "}
                    <span className="font-mono">{approval.diff.tools_removed.join(", ")}</span>
                  </p>
                )}
                {approval.diff.tools_changed.length > 0 && (
                  <p className="mt-1 text-[13px] text-[var(--text)]">
                    <span className="font-medium text-amber-300">
                      {t("mcp.approval.toolsChanged")}:
                    </span>{" "}
                    <span className="font-mono">{approval.diff.tools_changed.join(", ")}</span>
                  </p>
                )}
                <div className="mt-3 flex justify-end">
                  <button
                    type="button"
                    disabled={isBusy}
                    onClick={() => void approve(server)}
                    className="inline-flex items-center gap-1 rounded-full bg-[var(--accent)] px-4 py-1.5 text-[13px] font-semibold text-[var(--accent-fg)] transition hover:opacity-90 disabled:opacity-50"
                  >
                    <Check className="h-4 w-4" aria-hidden="true" />
                    {t("mcp.approval.approve")}
                  </button>
                </div>
              </div>
            )}

            {isOpen && (
              <div className="mt-3 border-t border-[var(--border)] pt-3">
                {tools === undefined ? (
                  <p className="text-[13px] text-[var(--muted)]">{t("mcp.installed.loading")}</p>
                ) : tools.length === 0 ? (
                  <p className="text-[13px] text-[var(--muted)]">{t("mcp.installed.noTools")}</p>
                ) : (
                  <ul className="space-y-1.5">
                    {tools.map((tool) => (
                      <li key={tool.name} className="flex items-center gap-3">
                        <span
                          className={`min-w-0 flex-1 ${
                            tool.disabled ? "opacity-50" : ""
                          }`}
                        >
                          <span
                            className={`block truncate font-mono text-[13px] text-[var(--text)] ${
                              tool.disabled ? "line-through" : ""
                            }`}
                          >
                            {tool.boom_name || tool.name}
                          </span>
                          {tool.description && (
                            <span className="block truncate text-xs text-[var(--muted)]">
                              {tool.description}
                            </span>
                          )}
                        </span>
                        <button
                          type="button"
                          role="switch"
                          aria-checked={!tool.disabled}
                          aria-label={tool.boom_name || tool.name}
                          disabled={isBusy}
                          onClick={() => void toggleTool(server, tool)}
                          className={`relative h-6 w-11 flex-none rounded-full transition disabled:opacity-50 ${
                            tool.disabled ? "bg-[var(--surface-2)]" : "bg-emerald-500"
                          }`}
                        >
                          <span
                            className={`absolute top-0.5 h-5 w-5 rounded-full bg-white transition-all ${
                              tool.disabled ? "left-0.5" : "left-[22px]"
                            }`}
                          />
                        </button>
                      </li>
                    ))}
                  </ul>
                )}
              </div>
            )}
          </li>
        );
      })}
    </ul>
  );
}
