import { useCallback, useEffect, useState } from "react";
import { Check, Loader2, Pencil, Plus, RefreshCw, Trash2, X } from "lucide-react";
import {
  deleteMcpServer,
  getBoomMcpServer,
  getNodeStatus,
  installNode,
  listMcpServers,
  refreshMcpServer,
  saveMcpServers,
} from "../lib/api";
import type { McpServerConfig, McpServerStatus, NodeStatus } from "../lib/types";
import { useLanguage } from "../lib/language";

const EMPTY_FORM: McpServerConfig & { name: string } = {
  name: "",
  command: "",
  args: [],
  env: {},
  disabled: false,
};

function argsToText(args: string[]): string {
  return args.join("\n");
}

function textToArgs(text: string): string[] {
  return text
    .split("\n")
    .map((l) => l.trim())
    .filter((l) => l.length > 0);
}

function envToText(envKeys: string[]): string {
  // Values are never sent to the UI (secrets) — empty value means "keep".
  return envKeys.map((k) => `${k}=`).join("\n");
}

function textToEnv(text: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const line of text.split("\n")) {
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith("#")) continue;
    const idx = trimmed.indexOf("=");
    if (idx <= 0) continue;
    out[trimmed.slice(0, idx).trim()] = trimmed.slice(idx + 1);
  }
  return out;
}

/**
 * McpManager — MCP server configuration UI (Settings → Tools).
 *
 * Lists configured servers with live status, and lets the user add, edit,
 * enable/disable, restart, or remove them. Env values are never displayed
 * (the backend only reports key names); leaving a value blank keeps the
 * stored secret.
 */
export default function McpManager() {
  const { t } = useLanguage();
  const [servers, setServers] = useState<McpServerStatus[] | null>(null);
  const [boomCmd, setBoomCmd] = useState<string | null>(null);
  const [boomBusy, setBoomBusy] = useState(false);

  useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        const info = await getBoomMcpServer();
        if (!cancelled && info.available) setBoomCmd(info.command);
      } catch {
        // Sidecar info is best-effort; the manager works without it.
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  const boomEnabled = (servers ?? []).some((sv) => sv.command === boomCmd);

  const enableBoom = async () => {
    if (!boomCmd || boomBusy) return;
    setBoomBusy(true);
    try {
      const current = servers ?? [];
      const next: Record<string, McpServerConfig> = {};
      for (const sv of current) {
        next[sv.name] = {
          command: sv.command,
          args: sv.args,
          env: Object.fromEntries(sv.env_keys.map((k: string): [string, string] => [k, ""])),
          disabled: sv.disabled,
        };
      }
      const name = next["boom-connectors"] ? "boom-mcp" : "boom-connectors";
      next[name] = { command: boomCmd, args: [], env: {}, disabled: false };
      await saveMcpServers(next);
      await load();
    } catch {
      // The server list below still shows the real state.
    } finally {
      setBoomBusy(false);
    }
  };
  const [loadError, setLoadError] = useState<string | null>(null);
  const [node, setNode] = useState<NodeStatus | null>(null);
  const [editing, setEditing] = useState<(McpServerConfig & { name: string }) | null>(null);
  const [envText, setEnvText] = useState("");
  const [argsText, setArgsText] = useState("");
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [busy, setBusy] = useState<Set<string>>(new Set());

  const load = useCallback(async () => {
    try {
      setServers(await listMcpServers());
      setLoadError(null);
    } catch (e) {
      setLoadError(e instanceof Error ? e.message : String(e));
    }
    try {
      setNode(await getNodeStatus());
    } catch {
      // Node status is best-effort; the server list is what matters.
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  // Poll Node install progress while it's running.
  useEffect(() => {
    if (!node?.installing) return;
    const id = setInterval(() => {
      getNodeStatus()
        .then(setNode)
        .catch(() => {});
    }, 1500);
    return () => clearInterval(id);
  }, [node?.installing]);

  const doInstallNode = async () => {
    try {
      await installNode();
      setNode(await getNodeStatus());
    } catch (e) {
      setLoadError(e instanceof Error ? e.message : String(e));
    }
  };

  const startAdd = () => {
    setEditing({ ...EMPTY_FORM });
    setArgsText("");
    setEnvText("");
    setSaveError(null);
  };

  const startEdit = (s: McpServerStatus) => {
    setEditing({
      name: s.name,
      command: s.command,
      args: s.args,
      env: {},
      disabled: s.disabled,
    });
    setArgsText(argsToText(s.args));
    setEnvText(envToText(s.env_keys));
    setSaveError(null);
  };

  const save = async () => {
    if (!editing || saving) return;
    const name = editing.name.trim();
    if (!name) {
      setSaveError(t("mcp.nameRequired"));
      return;
    }
    if (!editing.disabled && !editing.command.trim()) {
      setSaveError(t("mcp.commandRequired"));
      return;
    }
    setSaving(true);
    setSaveError(null);
    try {
      // Merge with existing servers: full replace, but env values left
      // blank keep their stored secrets (backend merge rule).
      const current = servers ?? [];
      const next: Record<string, McpServerConfig> = {};
      for (const s of current) {
        if (s.name === editing.name) continue; // replaced below
        next[s.name] = {
          command: s.command,
          args: s.args,
          env: Object.fromEntries(s.env_keys.map((k: string): [string, string] => [k, ""])),
          disabled: s.disabled,
        };
      }
      next[name] = {
        command: editing.command.trim(),
        args: textToArgs(argsText),
        env: textToEnv(envText),
        disabled: editing.disabled,
      };
      await saveMcpServers(next);
      setEditing(null);
      await load();
    } catch (e) {
      setSaveError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  const toggleDisabled = async (s: McpServerStatus) => {
    setBusy((p) => new Set(p).add(s.name));
    try {
      const current = servers ?? [];
      const next: Record<string, McpServerConfig> = {};
      for (const o of current) {
        next[o.name] = {
          command: o.command,
          args: o.args,
          env: Object.fromEntries(o.env_keys.map((k: string): [string, string] => [k, ""])),
          disabled: o.name === s.name ? !o.disabled : o.disabled,
        };
      }
      await saveMcpServers(next);
      await load();
    } catch (e) {
      setLoadError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy((p) => {
        const n = new Set(p);
        n.delete(s.name);
        return n;
      });
    }
  };

  const doRefresh = async (s: McpServerStatus) => {
    setBusy((p) => new Set(p).add(s.name));
    try {
      await refreshMcpServer(s.name);
      await load();
    } catch (e) {
      setLoadError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy((p) => {
        const n = new Set(p);
        n.delete(s.name);
        return n;
      });
    }
  };

  const doDelete = async (s: McpServerStatus) => {
    if (!window.confirm(t("mcp.deleteConfirm"))) return;
    setBusy((p) => new Set(p).add(s.name));
    try {
      await deleteMcpServer(s.name);
      await load();
    } catch (e) {
      setLoadError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy((p) => {
        const n = new Set(p);
        n.delete(s.name);
        return n;
      });
    }
  };

  return (
    <section className="mb-5">
      <div className="mb-2 flex items-center justify-between">
        <h3 className="text-xs font-semibold uppercase tracking-wider text-[var(--muted)]">
          {t("mcp.title")}
        </h3>
        <button
          type="button"
          onClick={startAdd}
          className="flex items-center gap-1.5 rounded-lg px-2.5 py-1.5 text-[13px] font-medium text-[var(--muted)] hover:bg-[var(--bg)] hover:text-[var(--text)]"
        >
          <Plus className="h-3.5 w-3.5" />
          {t("mcp.add")}
        </button>
      </div>
      <p className="mb-3 text-[13px] text-[var(--muted)]">{t("mcp.subtitle")}</p>

      {/* Portable Node.js runtime: one-click install so users never need
          to install Node.js themselves for npx-based MCP servers. */}
      {node && (
        <div className="mb-3 flex items-center gap-3 rounded-lg border border-[var(--border)] bg-[var(--bg)] px-3 py-2.5">
          <span
            className={`h-2.5 w-2.5 shrink-0 rounded-full ${
              node.installed ? "bg-green-400" : node.error ? "bg-red-400" : "bg-yellow-400"
            }`}
          />
          <div className="min-w-0 flex-1">
            <div className="text-[13px] font-medium text-[var(--text)]">
              {node.installed
                ? `Node.js ${node.version} ${t("mcp.nodeReady")}`
                : t("mcp.nodeNeeded")}
            </div>
            {!node.installed && !node.installing && (
              <div className="text-xs text-[var(--muted)]">{t("mcp.nodeHint")}</div>
            )}
            {node.installing && (
              <div className="mt-1.5 h-1.5 w-full overflow-hidden rounded-full bg-[var(--surface)]">
                <div
                  className="h-full rounded-full bg-[var(--accent)] transition-all"
                  style={{ width: `${Math.round(node.progress_pct ?? 0)}%` }}
                />
              </div>
            )}
            {node.error && (
              <div className="mt-1 text-xs text-red-400">{node.error}</div>
            )}
          </div>
          {!node.installed && !node.installing && (
            <button
              type="button"
              onClick={() => void doInstallNode()}
              className="shrink-0 rounded-xl bg-[var(--accent)] px-3.5 py-1.5 text-[13px] font-semibold text-[var(--bg)]"
            >
              {t("mcp.nodeInstall")}
            </button>
          )}
          {node.installing && (
            <span className="flex shrink-0 items-center gap-1.5 text-[13px] text-[var(--muted)]">
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
              {Math.round(node.progress_pct ?? 0)}%
            </span>
          )}
        </div>
      )}

      {/* Boom's own MCP server: the bundled boom-mcp sidecar exposes
          every connected service (Email, Facebook, Gmail, …) as
          standard MCP tools. One click registers it. */}
      {boomCmd && !boomEnabled && (
        <div className="mb-3 flex items-center gap-3 rounded-lg border border-[var(--border)] bg-[var(--bg)] px-3 py-2.5">
          <span className="h-2.5 w-2.5 shrink-0 rounded-full bg-emerald-400" />
          <div className="min-w-0 flex-1">
            <div className="text-[13px] font-medium text-[var(--text)]">
              {t("mcp.boomTitle")}
            </div>
            <div className="text-xs text-[var(--muted)]">{t("mcp.boomDesc")}</div>
          </div>
          <button
            type="button"
            onClick={() => void enableBoom()}
            disabled={boomBusy}
            className="shrink-0 rounded-xl bg-[var(--accent)] px-3.5 py-1.5 text-[13px] font-semibold text-[var(--bg)] disabled:opacity-50"
          >
            {boomBusy ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : t("mcp.boomEnable")}
          </button>
        </div>
      )}

      {loadError && <p className="mb-2 text-[13px] text-red-400">{loadError}</p>}

      {!servers && !loadError && (
        <div className="flex items-center gap-2 py-4 text-sm text-[var(--muted)]">
          <Loader2 className="h-4 w-4 animate-spin" />
          {t("common.loading")}
        </div>
      )}

      {servers && servers.length === 0 && !editing && (
        <p className="rounded-lg border border-dashed border-[var(--border)] px-4 py-6 text-center text-[13px] text-[var(--muted)]">
          {t("mcp.empty")}
        </p>
      )}

      {servers && servers.length > 0 && (
        <ul className="divide-y divide-[var(--border)] rounded-lg border border-[var(--border)]">
          {servers.map((s) => {
            const isBusy = busy.has(s.name);
            return (
              <li key={s.name} className="px-3 py-2.5">
                <div className="flex items-center gap-3">
                  <span
                    className={`h-2.5 w-2.5 shrink-0 rounded-full ${
                      s.disabled
                        ? "bg-[var(--muted)] opacity-40"
                        : s.error
                          ? "bg-red-400"
                          : s.running
                            ? "bg-green-400"
                            : "bg-yellow-400"
                    }`}
                    title={
                      s.disabled
                        ? t("mcp.disabled")
                        : s.error ?? (s.running ? t("mcp.running") : t("mcp.stopped"))
                    }
                  />
                  <div className="min-w-0 flex-1">
                    <div className="flex items-baseline gap-2">
                      <span className="truncate text-sm font-semibold text-[var(--text)]">
                        {s.name}
                      </span>
                      <span className="truncate font-mono text-xs text-[var(--muted)]">
                        {s.command} {s.args.join(" ")}
                      </span>
                    </div>
                    <div className="text-xs text-[var(--muted)]">
                      {s.tool_count} {t("mcp.tools")}
                      {s.env_keys.length > 0 && ` · ${s.env_keys.length} ${t("mcp.envVars")}`}
                      {s.error && <span className="text-red-400"> · {s.error}</span>}
                    </div>
                  </div>
                  <div className="flex shrink-0 items-center gap-1">
                    <button
                      type="button"
                      onClick={() => void doRefresh(s)}
                      disabled={isBusy || s.disabled}
                      title={t("mcp.refresh")}
                      className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--muted)] hover:bg-[var(--bg)] hover:text-[var(--text)] disabled:opacity-40"
                    >
                      {isBusy ? (
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                      ) : (
                        <RefreshCw className="h-3.5 w-3.5" />
                      )}
                    </button>
                    <button
                      type="button"
                      onClick={() => void toggleDisabled(s)}
                      disabled={isBusy}
                      title={s.disabled ? t("mcp.enable") : t("mcp.disable")}
                      className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--muted)] hover:bg-[var(--bg)] hover:text-[var(--text)] disabled:opacity-40"
                    >
                      {s.disabled ? <Plus className="h-3.5 w-3.5" /> : <X className="h-3.5 w-3.5" />}
                    </button>
                    <button
                      type="button"
                      onClick={() => startEdit(s)}
                      title={t("common.edit")}
                      className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--muted)] hover:bg-[var(--bg)] hover:text-[var(--text)]"
                    >
                      <Pencil className="h-3.5 w-3.5" />
                    </button>
                    <button
                      type="button"
                      onClick={() => void doDelete(s)}
                      disabled={isBusy}
                      title={t("common.delete")}
                      className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--muted)] hover:bg-[var(--bg)] hover:text-red-400 disabled:opacity-40"
                    >
                      <Trash2 className="h-3.5 w-3.5" />
                    </button>
                  </div>
                </div>
              </li>
            );
          })}
        </ul>
      )}

      {editing && (
        <div className="mt-3 rounded-lg border border-[var(--border)] bg-[var(--bg)] p-4">
          <h4 className="mb-3 text-sm font-semibold text-[var(--text)]">
            {servers?.some((s) => s.name === editing.name)
              ? t("mcp.editTitle")
              : t("mcp.addTitle")}
          </h4>
          <div className="grid gap-3">
            <label className="block">
              <span className="mb-1 block text-[13px] text-[var(--muted)]">{t("mcp.name")}</span>
              <input
                value={editing.name}
                onChange={(e) => setEditing({ ...editing, name: e.target.value })}
                placeholder="github"
                className="w-full rounded-lg border border-[var(--border)] bg-[var(--surface)] px-3 py-2 text-sm text-[var(--text)] outline-none focus:border-[var(--accent)]"
              />
            </label>
            <label className="block">
              <span className="mb-1 block text-[13px] text-[var(--muted)]">{t("mcp.command")}</span>
              <input
                value={editing.command}
                onChange={(e) => setEditing({ ...editing, command: e.target.value })}
                placeholder="npx"
                className="w-full rounded-lg border border-[var(--border)] bg-[var(--surface)] px-3 py-2 font-mono text-sm text-[var(--text)] outline-none focus:border-[var(--accent)]"
              />
            </label>
            <label className="block">
              <span className="mb-1 block text-[13px] text-[var(--muted)]">
                {t("mcp.args")} <span className="opacity-70">({t("mcp.argsHint")})</span>
              </span>
              <textarea
                value={argsText}
                onChange={(e) => setArgsText(e.target.value)}
                placeholder={"-y\n@modelcontextprotocol/server-github"}
                rows={2}
                className="w-full rounded-lg border border-[var(--border)] bg-[var(--surface)] px-3 py-2 font-mono text-sm text-[var(--text)] outline-none focus:border-[var(--accent)]"
              />
            </label>
            <label className="block">
              <span className="mb-1 block text-[13px] text-[var(--muted)]">
                {t("mcp.env")} <span className="opacity-70">({t("mcp.envHint")})</span>
              </span>
              <textarea
                value={envText}
                onChange={(e) => setEnvText(e.target.value)}
                placeholder="GITHUB_PERSONAL_ACCESS_TOKEN="
                rows={2}
                className="w-full rounded-lg border border-[var(--border)] bg-[var(--surface)] px-3 py-2 font-mono text-sm text-[var(--text)] outline-none focus:border-[var(--accent)]"
              />
            </label>
            <label className="flex cursor-pointer items-center gap-2 text-sm text-[var(--text)]">
              <button
                type="button"
                role="checkbox"
                aria-checked={editing.disabled}
                onClick={() => setEditing({ ...editing, disabled: !editing.disabled })}
                className={`flex h-5 w-5 items-center justify-center rounded-md border ${
                  editing.disabled
                    ? "border-[var(--accent)] bg-[var(--accent)] text-[var(--bg)]"
                    : "border-[var(--border)] text-transparent"
                }`}
              >
                <Check className="h-3.5 w-3.5" />
              </button>
              {t("mcp.disabledLabel")}
            </label>
          </div>
          {saveError && <p className="mt-2 text-[13px] text-red-400">{saveError}</p>}
          <div className="mt-4 flex justify-end gap-2">
            <button
              type="button"
              onClick={() => setEditing(null)}
              disabled={saving}
              className="rounded-xl px-4 py-2 text-sm font-medium text-[var(--muted)] hover:bg-[var(--surface)] hover:text-[var(--text)] disabled:opacity-50"
            >
              {t("common.cancel")}
            </button>
            <button
              type="button"
              onClick={() => void save()}
              disabled={saving}
              className="flex items-center gap-2 rounded-xl bg-[var(--accent)] px-4 py-2 text-sm font-semibold text-[var(--bg)] disabled:opacity-50"
            >
              {saving && <Loader2 className="h-4 w-4 animate-spin" />}
              {t("common.save")}
            </button>
          </div>
        </div>
      )}
    </section>
  );
}
