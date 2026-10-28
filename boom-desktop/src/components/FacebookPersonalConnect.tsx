import { useCallback, useEffect, useState } from "react";
import { Loader2, Plug, RefreshCw, Unplug } from "lucide-react";
import {
  deleteMcpServer,
  getDataDir,
  getFacebookPersonalServer,
  listMcpServers,
  refreshMcpServer,
  saveMcpServers,
  type FacebookPersonalServerInfo,
} from "../lib/api";
import type { McpServerConfig, McpServerStatus } from "../lib/types";
import { configFromStatus } from "../lib/mcpToggle";
import { useLanguage } from "../lib/language";

const btnCls =
  "inline-flex flex-1 items-center justify-center gap-1 whitespace-nowrap rounded-md border border-[var(--border)] bg-[var(--surface-2)] px-2 py-1.5 text-xs font-medium text-[var(--text)] hover:bg-[color-mix(in_srgb,var(--surface-2)_70%,var(--text))] disabled:opacity-50";

/** MCP server name the facebook-personal bridge registers under. */
const SERVER_NAME = "facebook-personal";

type Phase =
  | "checking"
  | "unavailable"
  | "not-registered"
  | "no-session"
  | "connected"
  | "error";

/**
 * Facebook Personal connect panel.
 *
 * Unlike the token channels, this bridge is an MCP stdio server (the
 * bundled `facebook-personal-bridge` binary) that drives a *personal*
 * Facebook account from a saved cookie session (appstate.json). The
 * panel only registers/unregisters that MCP server and reports the
 * session state — it cannot sign the user in: Facebook login must
 * happen in a browser outside the app (captcha / two-step checks),
 * then the session is imported for the bridge. The copy says exactly
 * that; there is deliberately no "one-click connect" promise here.
 *
 * Registration is a merge, never a bare PUT: `PUT /api/mcp/servers`
 * replaces the WHOLE MCP config, so the current server list is read
 * first, every other entry is carried over, and only the
 * "facebook-personal" entry is added/replaced. Env and header values
 * never leave the backend (statuses expose key names only), so other
 * servers are rebuilt with `configFromStatus`: env/headers resent as
 * key → "" — the backend's merge rule keeps the stored secret for an
 * empty value — and each server's `disabled_tools` carried over, so
 * this registration cannot wipe another server's headers or re-enable
 * tools the user disabled.
 */
export default function FacebookPersonalConnect({
  onChanged,
}: {
  onChanged(): void;
}) {
  const { t } = useLanguage();
  const [phase, setPhase] = useState<Phase>("checking");
  const [info, setInfo] = useState<FacebookPersonalServerInfo | null>(null);
  const [toolCount, setToolCount] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const probe = useCallback(async () => {
    try {
      const [srv, servers] = await Promise.all([
        getFacebookPersonalServer(),
        listMcpServers(),
      ]);
      const entry: McpServerStatus | undefined = servers.find(
        (s) => s.name === SERVER_NAME,
      );
      const registered = !!entry && !entry.disabled;
      setInfo(srv);
      if (entry) setToolCount(entry.tool_count);
      else setToolCount(null);
      setErrorMsg(null);
      if (registered) {
        setPhase(srv.session_present ? "connected" : "no-session");
      } else if (!srv.available) {
        // Honest dead end: never write a config that cannot spawn.
        setPhase("unavailable");
      } else {
        setPhase("not-registered");
      }
    } catch (e) {
      setPhase("error");
      setErrorMsg(
        e instanceof Error ? e.message : t("facebookPersonal.loadFailed"),
      );
    }
  }, [t]);

  useEffect(() => {
    void probe();
  }, [probe]);

  /** Register the bundled bridge as an MCP server (merge, never a bare PUT). */
  const register = useCallback(async () => {
    if (!info?.path) return;
    setBusy(true);
    setErrorMsg(null);
    try {
      const home = await getDataDir();
      const servers = await listMcpServers();
      const merged: Record<string, McpServerConfig> = {};
      for (const s of servers) {
        // Rebuild via the shared helper: env AND header values never
        // leave the backend, so both are resent as key → "" (the
        // backend keeps the stored secrets), and the server's
        // disabled_tools ride along — a hand-rolled rebuild that
        // omitted either would wipe them on this whole-config save.
        merged[s.name] = configFromStatus(s, s.disabled_tools);
      }
      merged[SERVER_NAME] = {
        command: info.path,
        args: [],
        env: { BOOM_HOME: home },
        disabled: false,
      };
      await saveMcpServers(merged);
      // The registration write succeeded, but that alone is NOT success:
      // if the bridge fails to spawn, refresh throws or reports 0 tools.
      // Surface that as a phase error instead of a false "registered"
      // state (previously the catch here swallowed the failure and the
      // probe below painted connected/no-session regardless).
      let refreshedCount: number;
      try {
        refreshedCount = await refreshMcpServer(SERVER_NAME);
      } catch (e) {
        setPhase("error");
        setErrorMsg(
          t("facebookPersonal.refreshFailed", {
            error: e instanceof Error ? e.message : String(e),
          }),
        );
        onChanged();
        return;
      }
      setToolCount(refreshedCount);
      if (!refreshedCount || refreshedCount <= 0) {
        setPhase("error");
        setErrorMsg(t("facebookPersonal.noToolsAfterRegister"));
        onChanged();
        return;
      }
      await probe();
      onChanged();
    } catch (e) {
      setErrorMsg(
        e instanceof Error
          ? `${t("facebookPersonal.registerFailed")}: ${e.message}`
          : t("facebookPersonal.registerFailed"),
      );
    } finally {
      setBusy(false);
    }
  }, [info, probe, onChanged, t]);

  const unregister = useCallback(async () => {
    setBusy(true);
    setErrorMsg(null);
    try {
      await deleteMcpServer(SERVER_NAME);
      setToolCount(null);
      await probe();
      onChanged();
    } catch (e) {
      setErrorMsg(
        e instanceof Error
          ? `${t("facebookPersonal.unregisterFailed")}: ${e.message}`
          : t("facebookPersonal.unregisterFailed"),
      );
    } finally {
      setBusy(false);
    }
  }, [probe, onChanged, t]);

  if (phase === "checking") {
    return (
      <p className="flex items-center gap-1.5 text-xs text-[var(--muted)]">
        <Loader2 className="h-3.5 w-3.5 animate-spin" />{" "}
        {t("facebookPersonal.checking")}
      </p>
    );
  }

  if (phase === "error") {
    return (
      <div className="space-y-2">
        <p className="text-xs text-[var(--muted)]" role="alert">
          {errorMsg ?? t("facebookPersonal.loadFailed")}
        </p>
        <div className="flex gap-1.5 pt-0.5">
          <button type="button" onClick={() => void probe()} className={btnCls}>
            <RefreshCw className="h-3.5 w-3.5" />
            {t("facebookPersonal.recheck")}
          </button>
        </div>
      </div>
    );
  }

  if (phase === "unavailable") {
    return (
      <div className="space-y-2">
        <p className="text-xs text-[var(--muted)]">
          {t("facebookPersonal.unavailable")}
        </p>
        <div className="flex gap-1.5 pt-0.5">
          <button type="button" onClick={() => void probe()} className={btnCls}>
            <RefreshCw className="h-3.5 w-3.5" />
            {t("facebookPersonal.recheck")}
          </button>
        </div>
        <p className="text-[11px] text-[var(--muted)]">
          {t("facebookPersonal.unofficialWarning")}
        </p>
      </div>
    );
  }

  if (phase === "not-registered") {
    return (
      <div className="space-y-2">
        <p className="text-xs text-[var(--muted)]">
          {t("facebookPersonal.notRegisteredDesc")}
        </p>
        <div className="flex gap-1.5 pt-0.5">
          <button
            type="button"
            onClick={() => void register()}
            disabled={busy}
            className={btnCls}
          >
            {busy ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
            ) : (
              <Plug className="h-3.5 w-3.5" />
            )}
            {busy
              ? t("facebookPersonal.registering")
              : t("facebookPersonal.register")}
          </button>
          <button type="button" onClick={() => void probe()} className={btnCls}>
            <RefreshCw className="h-3.5 w-3.5" />
            {t("facebookPersonal.recheck")}
          </button>
        </div>
        {errorMsg && (
          <p className="text-[11px] text-[var(--muted)]" role="alert">
            {errorMsg}
          </p>
        )}
        <p className="text-[11px] text-[var(--muted)]">
          {t("facebookPersonal.unofficialWarning")}
        </p>
      </div>
    );
  }

  // Registered: session state decides between no-session and connected.
  const connected = phase === "connected";
  return (
    <div className="space-y-2">
      <p className="flex items-center gap-1.5 text-xs text-[var(--text)]">
        <span
          aria-hidden
          className={`h-1.5 w-1.5 rounded-full ${
            connected ? "bg-emerald-500" : "bg-[var(--border)]"
          }`}
        />
        {connected
          ? t("facebookPersonal.sessionPresent")
          : t("facebookPersonal.sessionMissing")}
      </p>
      <p className="text-[11px] text-[var(--muted)]">
        {t("facebookPersonal.registeredNote")}
        {toolCount !== null && toolCount > 0
          ? ` ${t("facebookPersonal.toolsAvailable", { count: toolCount })}`
          : ""}
      </p>
      {connected ? (
        <p className="text-xs text-[var(--muted)]">
          {t("facebookPersonal.connectedDesc")}
        </p>
      ) : (
        <>
          <p className="text-xs text-[var(--muted)]">
            {t("facebookPersonal.noSessionDesc")}
          </p>
          <p className="text-xs font-medium text-[var(--text)]">
            {t("facebookPersonal.loginStepsTitle")}
          </p>
          <p className="text-xs text-[var(--muted)]">
            {t("facebookPersonal.loginStep1")}
          </p>
          <p className="text-xs text-[var(--muted)]">
            {t("facebookPersonal.loginStep2")}
          </p>
          <p className="text-xs text-[var(--muted)]">
            {t("facebookPersonal.loginStep3")}
          </p>
        </>
      )}
      <div className="flex gap-1.5 pt-0.5">
        <button type="button" onClick={() => void probe()} className={btnCls}>
          <RefreshCw className="h-3.5 w-3.5" />
          {t("facebookPersonal.recheck")}
        </button>
        <button
          type="button"
          onClick={() => void unregister()}
          disabled={busy}
          className={btnCls}
        >
          {busy ? (
            <Loader2 className="h-3.5 w-3.5 animate-spin" />
          ) : (
            <Unplug className="h-3.5 w-3.5" />
          )}
          {t("facebookPersonal.unregister")}
        </button>
      </div>
      {errorMsg && (
        <p className="text-[11px] text-[var(--muted)]" role="alert">
          {errorMsg}
        </p>
      )}
      <p className="text-[11px] text-[var(--muted)]">
        {t("facebookPersonal.unofficialWarning")}
      </p>
    </div>
  );
}
