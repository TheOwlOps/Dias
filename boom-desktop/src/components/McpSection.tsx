/**
 * McpSection — the MCP servers surface, extracted from Marketplace
 * (Connections Wave 2). It owns everything the Marketplace's MCP
 * segment used to hold inline (~1,230 lines lived in Marketplace):
 *
 *  - the installed-server list (McpServers) + Add-custom-server form;
 *  - the curated catalog (featured shelf + community list) with its
 *    own client-side search;
 *  - the paste-import box and the redacted export panel;
 *  - THE mandatory install review queue: catalog installs, paste
 *    imports, form-built configs, and boom:// deeplink previews
 *    (lib/mcpReviewBus) ALL land here, and every one goes through
 *    McpInstallReview before anything installs. The section is the
 *    review queue's single consumer — it drains the bus on mount
 *    and on every queue notification while mounted.
 *
 * Variants: "full" (default) renders everything; "installed" renders
 * only the installed list (the Connections dialog's Connected view)
 * — the review machinery stays mounted in both.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { AlertTriangle, BadgeCheck, Plus, Search, X } from "lucide-react";
import { useLanguage } from "../lib/language";
import {
  exportMcpServers,
  getMcpCatalog,
  installPluginPackage,
  listBots,
  previewMcpImport,
  previewPluginPackage,
  searchMcpRegistry,
} from "../lib/api";
import type {
  PluginPreview,
  RegistryPackage,
  RegistryRemote,
  RegistryServer,
} from "../lib/api";
import type {
  Bot,
  McpCatalogEntry,
  McpImportBlocked,
  McpImportPreview,
  McpRequiredSecret,
  McpServerConfig,
} from "../lib/types";
import { McpInstallReview } from "./McpInstallReview";
import { McpServerForm } from "./McpServerForm";
import { McpServers } from "./McpServers";
import { drainMcpReviews, subscribeMcpReviews } from "../lib/mcpReviewBus";
import { domainsSuggest, hostFromLinkLikeQuery } from "../lib/catalogMatch";

/** One pending mandatory review, from any entry point. */
export interface McpPendingReview {
  name: string;
  config: McpServerConfig;
  requiredSecrets?: McpRequiredSecret[];
  riskNotes?: string[];
  warnings?: string[];
  blockedReason?: string;
  toolCountEstimate?: number;
  meta?: { publisher?: string; license?: string; licenseNote?: string; version?: string };
}

/** Build the runnable config for one registry package, or null when
 *  the ecosystem has no 1-click install in this wave (OCI). */
export function registryPackageConfig(pkg: RegistryPackage): McpServerConfig | null {
  const spec = pkg.version ? `${pkg.identifier}@${pkg.version}` : pkg.identifier;
  if (pkg.ecosystem === "npm") {
    return { command: "npx", args: ["-y", spec], env: {}, disabled: false };
  }
  if (pkg.ecosystem === "pypi") {
    return { command: "uvx", args: [spec], env: {}, disabled: false };
  }
  return null;
}

/** Build the runnable config for one registry remote endpoint. */
export function registryRemoteConfig(remote: RegistryRemote): McpServerConfig {
  return {
    command: "",
    args: [],
    env: {},
    disabled: false,
    transport: remote.transport !== "" ? remote.transport : "http",
    url: remote.url,
  };
}

interface Props {
  /**
   * A review was just enqueued (paste-import or a drained deeplink
   * preview). Transitional hosts (the Marketplace, until Wave 3) use
   * it to navigate to this section; the ConnectionsDialog needs
   * nothing — the review modal renders right here.
   */
  onReviewEnqueued?: () => void;
  variant?: "full" | "installed";
}

export function McpSection({ onReviewEnqueued, variant = "full" }: Props) {
  const { t } = useLanguage();
  const [catalog, setCatalog] = useState<McpCatalogEntry[] | null>(null);
  /** Client-side filter for the MCP catalog list (featured +
   *  community). At ~224 catalog entries the unfiltered list is
   *  unusable; this filters the already-loaded catalog — no new
   *  API calls. */
  const [catalogQuery, setCatalogQuery] = useState("");
  const [importText, setImportText] = useState("");
  const [importBusy, setImportBusy] = useState(false);
  const [importError, setImportError] = useState<string | null>(null);
  const [importBlocked, setImportBlocked] = useState<McpImportBlocked[]>([]);
  const [reviewQueue, setReviewQueue] = useState<McpPendingReview[]>([]);
  /** Add-custom-server form visibility. */
  const [addingServer, setAddingServer] = useState(false);
  /** Exported config document (mcpServers JSON, secrets blanked). */
  const [exportText, setExportText] = useState<string | null>(null);
  const [exportBusy, setExportBusy] = useState(false);
  const [exportCopied, setExportCopied] = useState(false);
  const [installedTick, setInstalledTick] = useState(0);
  /** Official Registry search (only fetched on an explicit search). */
  const [registryQuery, setRegistryQuery] = useState("");
  const [registryResults, setRegistryResults] = useState<RegistryServer[] | null>(null);
  const [registryBusy, setRegistryBusy] = useState(false);
  const [registryError, setRegistryError] = useState<string | null>(null);
  /** Plugin-package install from a manifest URL. */
  const [bots, setBots] = useState<Bot[]>([]);
  const [pluginUrl, setPluginUrl] = useState("");
  const [pluginBotId, setPluginBotId] = useState("");
  const [pluginPreview, setPluginPreview] = useState<PluginPreview | null>(null);
  const [pluginBusy, setPluginBusy] = useState(false);
  const [pluginError, setPluginError] = useState<string | null>(null);
  const [pluginDone, setPluginDone] = useState(false);
  // Exit motion for the plugin preview modal (house pattern, cf.
  // CreateBotDialog): closing plays the fade/pop-out pair, then the
  // preview state clears. The install-success path in
  // runPluginInstall still clears the preview immediately.
  const [pluginClosing, setPluginClosing] = useState(false);
  const pluginCloseTimer = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (pluginCloseTimer.current !== null)
        window.clearTimeout(pluginCloseTimer.current);
    },
    [],
  );
  const requestClosePluginPreview = () => {
    if (pluginClosing) return;
    setPluginClosing(true);
    pluginCloseTimer.current = window.setTimeout(() => {
      setPluginPreview(null);
      setPluginClosing(false);
    }, 140);
  };
  /** Name of the most recently installed server: handed to
   *  McpServers so its list polls until that server's row settles
   *  (the install call returns before the async connect/baseline
   *  does — see lib/mcpSettle). */
  const [justInstalled, setJustInstalled] = useState<string | null>(null);

  /** Turn a finished import preview into queued mandatory reviews. */
  const enqueuePreview = useCallback(
    (preview: McpImportPreview) => {
      if (preview.blocked.length > 0) {
        setImportBlocked((prev) => [...prev, ...preview.blocked]);
      }
      if (preview.servers.length > 0) {
        onReviewEnqueued?.();
        setReviewQueue((prev) => [
          ...prev,
          ...preview.servers.map((srv) => ({
            name: srv.name,
            config: srv.config,
            warnings: preview.warnings
              .filter((w) => w.server === undefined || w.server === srv.name)
              .map((w) => w.message),
          })),
        ]);
      }
    },
    [onReviewEnqueued],
  );

  useEffect(() => {
    let live = true;
    getMcpCatalog()
      .then((cat) => {
        if (live) setCatalog(cat.entries);
      })
      .catch(() => {
        if (live) setCatalog([]);
      });
    return () => {
      live = false;
    };
  }, []);

  // Roster for the plugin-package bot picker (first bot by default).
  useEffect(() => {
    let live = true;
    listBots()
      .then((list) => {
        if (!live) return;
        setBots(list);
        setPluginBotId((prev) => prev || list[0]?.id || "");
      })
      .catch(() => {
        if (live) setBots([]);
      });
    return () => {
      live = false;
    };
  }, []);

  const runRegistrySearch = async () => {
    const q = registryQuery.trim();
    if (q === "" || registryBusy) return;
    setRegistryBusy(true);
    setRegistryError(null);
    try {
      setRegistryResults(await searchMcpRegistry(q));
    } catch (e) {
      setRegistryResults(null);
      setRegistryError(e instanceof Error ? e.message : String(e));
    } finally {
      setRegistryBusy(false);
    }
  };

  const reviewFromRegistryPackage = (server: RegistryServer, pkg: RegistryPackage) => {
    const config = registryPackageConfig(pkg);
    if (config === null) return;
    onReviewEnqueued?.();
    setReviewQueue((prev) => [
      ...prev,
      {
        name: pkg.identifier,
        config,
        meta: { license: server.license, version: pkg.version },
      },
    ]);
  };

  const reviewFromRegistryRemote = (server: RegistryServer, remote: RegistryRemote) => {
    onReviewEnqueued?.();
    setReviewQueue((prev) => [
      ...prev,
      {
        name: server.name ?? server.id,
        config: registryRemoteConfig(remote),
        meta: { license: server.license, version: server.version },
      },
    ]);
  };

  const runPluginPreview = async () => {
    const url = pluginUrl.trim();
    if (url === "" || pluginBotId === "" || pluginBusy) return;
    if (pluginCloseTimer.current !== null) {
      window.clearTimeout(pluginCloseTimer.current);
      pluginCloseTimer.current = null;
    }
    setPluginClosing(false);
    setPluginBusy(true);
    setPluginError(null);
    setPluginDone(false);
    try {
      setPluginPreview(await previewPluginPackage(url, pluginBotId));
    } catch (e) {
      setPluginError(e instanceof Error ? e.message : String(e));
    } finally {
      setPluginBusy(false);
    }
  };

  const runPluginInstall = async () => {
    const url = pluginUrl.trim();
    if (url === "" || pluginBotId === "" || pluginBusy) return;
    setPluginBusy(true);
    setPluginError(null);
    try {
      await installPluginPackage(url, pluginBotId);
      if (pluginCloseTimer.current !== null) {
        window.clearTimeout(pluginCloseTimer.current);
        pluginCloseTimer.current = null;
      }
      setPluginClosing(false);
      setPluginPreview(null);
      setPluginDone(true);
      setInstalledTick((n) => n + 1);
    } catch (e) {
      setPluginError(e instanceof Error ? e.message : String(e));
    } finally {
      setPluginBusy(false);
    }
  };

  // Deeplink reviews queued by App.tsx (boom://mcp/install): drain on
  // mount (cold start — App queued before we existed) and on every new
  // queue notification while mounted (warm start).
  useEffect(() => {
    const drain = () => {
      for (const preview of drainMcpReviews()) enqueuePreview(preview);
    };
    drain();
    return subscribeMcpReviews(drain);
  }, [enqueuePreview]);

  const runImportPreview = async () => {
    const text = importText.trim();
    if (text === "" || importBusy) return;
    setImportBusy(true);
    setImportError(null);
    try {
      const preview = await previewMcpImport(text);
      setImportText("");
      enqueuePreview(preview);
    } catch (e) {
      // Verbatim backend error — the user pasted it, they debug it.
      setImportError(e instanceof Error ? e.message : String(e));
    } finally {
      setImportBusy(false);
    }
  };

  /** Fetch the redacted mcpServers export document for display. */
  const runExport = async () => {
    if (exportBusy) return;
    setExportBusy(true);
    setExportCopied(false);
    try {
      const doc = await exportMcpServers();
      setExportText(JSON.stringify(doc, null, 2));
    } catch (e) {
      setExportText(e instanceof Error ? e.message : String(e));
    } finally {
      setExportBusy(false);
    }
  };

  const reviewFromCatalog = (entry: McpCatalogEntry) => {
    onReviewEnqueued?.();
    setReviewQueue((prev) => [
      ...prev,
      {
        name: entry.name,
        config: entry.config_template,
        requiredSecrets: entry.required_secrets,
        riskNotes: entry.risk_notes,
        toolCountEstimate: entry.tool_count_estimate,
        meta: {
          publisher: entry.publisher,
          license: entry.license,
          licenseNote: entry.license_note,
          version: entry.version,
        },
      },
    ]);
  };

  /** Update chip on an installed row: resolve the catalog id to
   *  its entry and route it through the SAME mandatory review as a
   *  fresh install (the backend keeps the union of disabled_tools
   *  on reinstall). Unknown ids are ignored quietly. */
  const requestCatalogUpdate = (catalogId: string) => {
    const entry = (catalog ?? []).find((e) => e.id === catalogId);
    if (entry) reviewFromCatalog(entry);
  };

  const keyBadgeLabel = (badge: McpCatalogEntry["key_badge"]): string =>
    t(`mcp.badge.${badge}`);

  const catalogQ = catalogQuery.trim().toLowerCase();
  const catalogHost = hostFromLinkLikeQuery(catalogQuery);
  const catalogMatches = (entry: McpCatalogEntry): boolean =>
    !catalogQ ||
    [entry.name, entry.description, entry.publisher, entry.id, ...(entry.domains ?? [])]
      .join(" ")
      .toLowerCase()
      .includes(catalogQ) ||
    // A pasted link also matches the servers whose declared (or
    // endpoint-derived) domains cover the link's host.
    domainsSuggest(entry.domains, catalogHost);
  const featuredEntries = (catalog ?? []).filter(
    (e) => e.featured && catalogMatches(e),
  );
  const communityEntries = (catalog ?? []).filter(
    (e) => !e.featured && catalogMatches(e),
  );

  const catalogCard = (entry: McpCatalogEntry) => (
    <div
      key={entry.id}
      className="flex flex-col gap-2.5 rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-4 text-left"
    >
      <span className="flex items-center gap-2">
        <span className="min-w-0 flex-1 truncate text-sm font-semibold text-[var(--text)]">
          {entry.name}
        </span>
        {/* C8: hosted entries legitimately carry version:"" — only
            render the badge when a version exists (no bare "v"). */}
        {entry.version ? (
          <span className="flex-none rounded-full bg-[var(--surface-2)] px-2 py-0.5 text-[11px] font-medium text-[var(--muted)]">
            v{entry.version}
          </span>
        ) : null}
      </span>
      <span className="flex items-center gap-1 text-xs text-[var(--muted)]">
        {t("marketplace.by")} {entry.publisher}
        {entry.verified && (
          <BadgeCheck className="h-3.5 w-3.5 flex-none text-[var(--link)]" aria-label={t("mcp.verified")} />
        )}
      </span>
      <span className="line-clamp-2 block text-[13px] leading-snug text-[var(--muted)]">
        {entry.description}
      </span>
      <span className="flex flex-wrap items-center gap-1.5">
        <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--text)]">
          {keyBadgeLabel(entry.key_badge)}
        </span>
        <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--text)]">
          {entry.license}
        </span>
        <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--muted)]">
          {entry.transport}
        </span>
        {!entry.verified && (
          <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--muted)]">
            {t("mcp.catalog.community")}
          </span>
        )}
      </span>
      {entry.required_secrets.length > 0 && (
        <span className="block text-xs leading-snug text-[var(--muted)]">
          {t("mcp.catalog.needs", {
            names: entry.required_secrets.map((s) => s.name).join(", "),
          })}
        </span>
      )}
      {entry.risk_notes.length > 0 && (
        <span className="flex items-start gap-1.5 rounded-lg bg-[rgb(var(--warning-rgb)/0.1)] px-2.5 py-2 text-xs font-medium leading-snug text-[var(--warning)]">
          <AlertTriangle className="mt-0.5 h-3.5 w-3.5 flex-none" aria-hidden="true" />
          <span className="line-clamp-2">
            {entry.risk_notes[0]}
            {entry.risk_notes.length > 1 ? ` (+${entry.risk_notes.length - 1} more)` : ""}
          </span>
        </span>
      )}
      {entry.license_note && (
        <span className="block rounded-lg bg-[rgb(var(--warning-rgb)/0.1)] px-2.5 py-2 text-xs font-medium leading-snug text-[var(--warning)]">
          {entry.license_note}
        </span>
      )}
      {/* Install only when the entry carries an install hint
          (a served config_template with a command or a url);
          hint-less entries (e.g. source-only Community rows) get
          no button — as before, now shared by Featured + Community. */}
      {(entry.config_template.command || entry.config_template.url) ? (
        <span className="mt-auto pt-1">
          <button
            type="button"
            onClick={() => reviewFromCatalog(entry)}
            className="inline-flex h-[30px] items-center gap-1 rounded-full bg-[var(--accent)] px-3.5 text-[13px] font-semibold text-[var(--accent-fg)] transition hover:opacity-90"
          >
            <Plus className="h-4 w-4" />
            {t("mcp.catalog.install")}
          </button>
        </span>
      ) : (
        <span className="mt-auto" />
      )}
      {/* The catalog entry's source_url stays in the data (search and
          provenance bookkeeping use it) but is deliberately NOT rendered:
          the owner asked for the raw git link off the card — the card
          speaks in name, publisher and license instead. */}
    </div>
  );

  return (
    <div>
      <div className="flex items-center justify-between gap-3">
        <h2 className="text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
          {t("mcp.installed.title")}
        </h2>
        <button
          type="button"
          onClick={() => setAddingServer(true)}
          className="inline-flex items-center gap-1 rounded-full bg-[var(--accent)] px-4 py-1.5 text-[13px] font-semibold text-[var(--accent-fg)] transition hover:opacity-90"
        >
          <Plus className="h-4 w-4" aria-hidden="true" />
          {t("mcp.add")}
        </button>
      </div>
      <div className="mt-3">
        <McpServers
          refreshTick={installedTick}
          settleName={justInstalled}
          onRequestUpdate={requestCatalogUpdate}
        />
      </div>

      {variant === "full" && (
        <>
          <div className="relative mt-8">
            <Search
              className="pointer-events-none absolute top-1/2 left-3 h-4 w-4 -translate-y-1/2 text-[var(--muted)]"
              aria-hidden="true"
            />
            <input
              type="search"
              value={catalogQuery}
              onChange={(e) => setCatalogQuery(e.target.value)}
              placeholder={t("marketplace.searchPlugins")}
              aria-label={t("marketplace.searchPlugins")}
              className="w-full rounded-xl bg-[var(--surface-2)] py-2.5 pr-3 pl-9 text-sm text-[var(--text)] outline-none placeholder:text-[var(--muted)]"
            />
          </div>

          <h2 className="mt-4 text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
            {t("mcp.catalog.featuredTitle")}
          </h2>
          {catalog === null ? (
            <p className="py-8 text-sm text-[var(--muted)]">{t("mcp.catalog.loading")}</p>
          ) : featuredEntries.length === 0 ? (
            <p className="py-8 text-sm text-[var(--muted)]">
              {catalogQ ? t("marketplace.noPlugins") : t("mcp.catalog.empty")}
            </p>
          ) : (
            <div className="mt-3 grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
              {featuredEntries.map((entry) => catalogCard(entry))}
            </div>
          )}

          <h2 className="mt-8 text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
            {t("mcp.catalog.communityTitle")}
          </h2>
          <p className="mt-1 text-[13px] text-[var(--warning)]">{t("mcp.catalog.communityWarning")}</p>
          {communityEntries.length === 0 ? (
            <p className="py-6 text-sm text-[var(--muted)]">
              {catalogQ ? t("marketplace.noPlugins") : t("mcp.catalog.empty")}
            </p>
          ) : (
            <div className="mt-3 grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
              {communityEntries.map((entry) => catalogCard(entry))}
            </div>
          )}
          <p className="mt-2 text-[13px] text-[var(--muted)]">
            {t("mcp.catalog.communityHint")}
          </p>

          <h2 className="mt-8 text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
            {t("mcp.registry.title")}
          </h2>
          <p className="mt-1 text-[13px] text-[var(--muted)]">{t("mcp.registry.hint")}</p>
          <form
            className="mt-3 flex gap-2"
            onSubmit={(e) => {
              e.preventDefault();
              void runRegistrySearch();
            }}
          >
            <input
              type="search"
              value={registryQuery}
              onChange={(e) => setRegistryQuery(e.target.value)}
              placeholder={t("mcp.registry.searchPlaceholder")}
              aria-label={t("mcp.registry.title")}
              className="min-w-0 flex-1 rounded-xl bg-[var(--surface-2)] px-3 py-2.5 text-sm text-[var(--text)] outline-none placeholder:text-[var(--muted)]"
            />
            <button
              type="submit"
              disabled={registryBusy || registryQuery.trim() === ""}
              className="rounded-full bg-[var(--accent)] px-5 py-2 text-sm font-semibold text-[var(--accent-fg)] transition hover:opacity-90 disabled:opacity-40"
            >
              {registryBusy ? t("mcp.registry.searching") : t("mcp.registry.search")}
            </button>
          </form>
          {registryError !== null && (
            <p className="mt-2 rounded-xl bg-[rgb(var(--danger-rgb)/0.1)] px-3.5 py-2.5 text-[13px] text-[var(--danger)]">
              {registryError}
            </p>
          )}
          {registryResults !== null && registryResults.length === 0 && (
            <p className="py-6 text-sm text-[var(--muted)]">{t("mcp.registry.empty")}</p>
          )}
          {registryResults !== null && registryResults.length > 0 && (
            <div className="mt-3 grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
              {registryResults.map((server) => (
                <div
                  key={server.id}
                  className="flex flex-col gap-2.5 rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-4 text-left"
                >
                  <span className="min-w-0 truncate text-sm font-semibold text-[var(--text)]">
                    {server.name ?? server.id}
                  </span>
                  <span className="line-clamp-2 block text-[13px] leading-snug text-[var(--muted)]">
                    {server.description}
                  </span>
                  <span className="flex flex-wrap items-center gap-1.5">
                    {server.packages.map((pkg, i) => (
                      <span
                        key={`pkg-${i}`}
                        className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--text)]"
                      >
                        {pkg.ecosystem}
                        {pkg.version ? `@${pkg.version}` : ""}
                      </span>
                    ))}
                    {server.remotes.map((remote, i) => (
                      <span
                        key={`remote-${i}`}
                        className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--text)]"
                      >
                        {remote.transport || "http"}
                      </span>
                    ))}
                    <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--muted)]">
                      {server.license ?? t("mcp.registry.licenseUnknown")}
                    </span>
                  </span>
                  {server.typosquat_warning && (
                    <span className="flex items-start gap-1.5 rounded-lg bg-[rgb(var(--warning-rgb)/0.1)] px-2.5 py-2 text-xs font-medium leading-snug text-[var(--warning)]">
                      <AlertTriangle className="mt-0.5 h-3.5 w-3.5 flex-none" aria-hidden="true" />
                      <span>{server.typosquat_warning}</span>
                    </span>
                  )}
                  {/* server.repo_url stays in the registry payload but
                      is not rendered — same owner call as the catalog
                      cards: no raw git links on MCP surfaces. */}
                  <span className="mt-auto flex flex-wrap gap-2 pt-1">
                    {server.packages.map((pkg, i) => {
                      const config = registryPackageConfig(pkg);
                      return config === null ? (
                        <span key={`install-${i}`} className="inline-flex items-center gap-2">
                          <button
                            type="button"
                            disabled
                            className="inline-flex h-[30px] items-center gap-1 rounded-full bg-[var(--accent)] px-3.5 text-[13px] font-semibold text-[var(--accent-fg)] opacity-40"
                          >
                            <Plus className="h-4 w-4" />
                            {t("mcp.catalog.install")}
                          </button>
                          <span className="text-xs text-[var(--muted)]">
                            {t("mcp.registry.ociUnsupported")}
                          </span>
                        </span>
                      ) : (
                        <button
                          key={`install-${i}`}
                          type="button"
                          onClick={() => reviewFromRegistryPackage(server, pkg)}
                          className="inline-flex h-[30px] items-center gap-1 rounded-full bg-[var(--accent)] px-3.5 text-[13px] font-semibold text-[var(--accent-fg)] transition hover:opacity-90"
                        >
                          <Plus className="h-4 w-4" />
                          {t("mcp.catalog.install")}
                        </button>
                      );
                    })}
                    {server.remotes.map((remote, i) => (
                      <button
                        key={`install-remote-${i}`}
                        type="button"
                        onClick={() => reviewFromRegistryRemote(server, remote)}
                        className="inline-flex h-[30px] items-center gap-1 rounded-full bg-[var(--accent)] px-3.5 text-[13px] font-semibold text-[var(--accent-fg)] transition hover:opacity-90"
                      >
                        <Plus className="h-4 w-4" />
                        {t("mcp.catalog.install")}
                      </button>
                    ))}
                  </span>
                </div>
              ))}
            </div>
          )}

          <h2 className="mt-8 text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
            {t("mcp.plugin.title")}
          </h2>
          <p className="mt-1 text-[13px] text-[var(--muted)]">{t("mcp.plugin.hint")}</p>
          <div className="mt-3 flex flex-wrap gap-2">
            <input
              type="url"
              value={pluginUrl}
              onChange={(e) => setPluginUrl(e.target.value)}
              placeholder={t("mcp.plugin.urlPlaceholder")}
              aria-label={t("mcp.plugin.title")}
              className="min-w-0 flex-1 rounded-xl bg-[var(--surface-2)] px-3 py-2.5 text-sm text-[var(--text)] outline-none placeholder:text-[var(--muted)]"
            />
            {bots.length > 0 && (
              <select
                aria-label={t("mcp.review.enableForBot")}
                value={pluginBotId}
                onChange={(e) => setPluginBotId(e.target.value)}
                className="rounded-xl bg-[var(--surface-2)] px-3 py-2.5 text-sm text-[var(--text)] outline-none"
              >
                {bots.map((bot) => (
                  <option key={bot.id} value={bot.id}>
                    {bot.name}
                  </option>
                ))}
              </select>
            )}
            <button
              type="button"
              disabled={pluginBusy || pluginUrl.trim() === "" || pluginBotId === ""}
              onClick={() => void runPluginPreview()}
              className="rounded-full bg-[var(--accent)] px-5 py-2 text-sm font-semibold text-[var(--accent-fg)] transition hover:opacity-90 disabled:opacity-40"
            >
              {pluginBusy ? t("mcp.plugin.previewing") : t("mcp.plugin.preview")}
            </button>
          </div>
          {pluginError !== null && pluginPreview === null && (
            <p className="mt-2 rounded-xl bg-[rgb(var(--danger-rgb)/0.1)] px-3.5 py-2.5 text-[13px] text-[var(--danger)]">
              {pluginError}
            </p>
          )}
          {pluginDone && (
            <p className="mt-2 rounded-xl bg-emerald-500/10 px-3.5 py-2.5 text-[13px] font-medium text-emerald-300">
              {t("mcp.plugin.installed")}
            </p>
          )}

          <h2 className="mt-8 text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
            {t("mcp.import.title")}
          </h2>
          <p className="mt-1 text-[13px] text-[var(--muted)]">{t("mcp.import.hint")}</p>
          <textarea
            value={importText}
            onChange={(e) => setImportText(e.target.value)}
            rows={6}
            spellCheck={false}
            placeholder={t("mcp.import.placeholder")}
            aria-label={t("mcp.import.title")}
            className="mt-3 w-full rounded-xl bg-[var(--surface-2)] p-3 font-mono text-[13px] text-[var(--text)] outline-none placeholder:text-[var(--muted)]"
          />
          {importError !== null && (
            <p className="mt-2 rounded-xl bg-[rgb(var(--danger-rgb)/0.1)] px-3.5 py-2.5 text-[13px] whitespace-pre-wrap text-[var(--danger)]">
              {importError}
            </p>
          )}
          {importBlocked.length > 0 && (
            <div className="mt-3 rounded-xl border border-[rgb(var(--danger-rgb)/0.3)] bg-[rgb(var(--danger-rgb)/0.05)] px-3.5 py-3">
              <p className="text-[13px] font-semibold text-[var(--danger)]">
                {t("mcp.import.blockedTitle")}
              </p>
              <ul className="mt-1.5 space-y-1 text-[13px] text-[var(--text)]">
                {importBlocked.map((b, i) => (
                  <li key={i}>
                    <span className="font-mono">{b.server ?? b.package}</span>
                    {b.package && b.server ? (
                      <span className="font-mono text-[var(--muted)]"> ({b.package})</span>
                    ) : null}
                    {": "}
                    {b.reason}
                  </li>
                ))}
              </ul>
            </div>
          )}
          <div className="mt-3 flex justify-end">
            <button
              type="button"
              disabled={importBusy || importText.trim() === ""}
              onClick={() => void runImportPreview()}
              className="rounded-full bg-[var(--accent)] px-5 py-2 text-sm font-semibold text-[var(--accent-fg)] transition hover:opacity-90 disabled:opacity-40"
            >
              {importBusy ? t("mcp.import.reviewing") : t("mcp.import.review")}
            </button>
          </div>

          <h2 className="mt-8 text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
            {t("mcp.export.title")}
          </h2>
          <p className="mt-1 text-[13px] text-[var(--muted)]">{t("mcp.export.hint")}</p>
          {exportText !== null && (
            <textarea
              value={exportText}
              readOnly
              rows={8}
              spellCheck={false}
              aria-label={t("mcp.export.title")}
              className="mt-3 w-full rounded-xl bg-[var(--surface-2)] p-3 font-mono text-[13px] text-[var(--text)] outline-none"
            />
          )}
          <div className="mt-3 flex justify-end gap-2">
            {exportText !== null && (
              <button
                type="button"
                onClick={() => {
                  void navigator.clipboard
                    .writeText(exportText)
                    .then(() => setExportCopied(true))
                    .catch(() => setExportCopied(false));
                }}
                className="rounded-full border border-[var(--border)] px-4 py-2 text-sm font-medium text-[var(--text)] transition hover:bg-[var(--surface-2)]"
              >
                {exportCopied ? t("mcp.export.copied") : t("mcp.export.copy")}
              </button>
            )}
            <button
              type="button"
              disabled={exportBusy}
              onClick={() => void runExport()}
              className="rounded-full bg-[var(--accent)] px-5 py-2 text-sm font-semibold text-[var(--accent-fg)] transition hover:opacity-90 disabled:opacity-40"
            >
              {t("mcp.export.button")}
            </button>
          </div>
        </>
      )}

      {/* Add-custom-server form: builds a config and hands it to the
          SAME mandatory review queue below — the form itself
          installs nothing. */}
      {addingServer && (
        <div onClick={(e) => e.stopPropagation()}>
          <McpServerForm
            onCancel={() => setAddingServer(false)}
            onReview={(name, config) => {
              setAddingServer(false);
              onReviewEnqueued?.();
              setReviewQueue((prev) => [...prev, { name, config }]);
            }}
            onSaved={() => undefined}
          />
        </div>
      )}

      {/* Plugin package preview modal: every component with its own
          CVE / scan verdict, plus a shortened instructions preview,
          before anything installs. */}
      {pluginPreview !== null && (
        <div
          className={`fixed inset-0 z-[60] flex items-stretch justify-center bg-black/70 p-4 sm:items-center ${pluginClosing ? "fade-out" : "fade-in"}`}
          role="dialog"
          aria-modal="true"
          aria-label={t("mcp.plugin.previewTitle")}
          onClick={requestClosePluginPreview}
        >
          <div
            className={`flex max-h-full w-full max-w-[560px] flex-col overflow-hidden rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--surface)] shadow-2xl ${pluginClosing ? "dialog-pop-out" : "dialog-pop-in"}`}
            onClick={(e) => e.stopPropagation()}
          >
            <header className="flex items-center gap-2.5 px-6 pt-5 pb-3">
              <h2 className="min-w-0 flex-1 truncate text-base font-semibold text-[var(--text)]">
                {t("mcp.plugin.previewTitle")}
                {pluginPreview.name ? `: ${pluginPreview.name}` : ""}
                {pluginPreview.version ? ` v${pluginPreview.version}` : ""}
              </h2>
              <button
                type="button"
                onClick={requestClosePluginPreview}
                aria-label={t("common.close")}
                className="rounded-full p-1.5 text-[var(--muted)] transition hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
              >
                <X className="h-5 w-5" />
              </button>
            </header>
            <div className="min-h-0 flex-1 overflow-y-auto px-6 pb-4">
              {pluginPreview.license && (
                <p className="text-[13px] text-[var(--muted)]">
                  {t("botPanel.customSkills.license")}: {pluginPreview.license}
                </p>
              )}
              {pluginPreview.description && (
                <p className="mt-2 text-[13px] leading-relaxed text-[var(--muted)]">
                  {pluginPreview.description}
                </p>
              )}
              <h3 className="mt-5 text-xs font-semibold uppercase tracking-wide text-[var(--muted)]">
                {t("mcp.plugin.components")}
              </h3>
              <ul className="mt-2 space-y-2">
                {pluginPreview.components.map((component, i) => (
                  <li
                    key={`${component.name}-${i}`}
                    className="rounded-xl border border-[var(--border)] bg-[var(--surface-2)] px-3.5 py-2.5"
                  >
                    <span className="flex items-center gap-2">
                      <span className="min-w-0 flex-1 truncate text-[13px] font-semibold text-[var(--text)]">
                        {component.name}
                      </span>
                      {component.kind && (
                        <span className="flex-none rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--muted)]">
                          {component.kind}
                        </span>
                      )}
                      <span className="flex-none text-xs font-medium text-[var(--muted)]">
                        {component.cve
                          ? `CVE: ${component.cve.status}`
                          : (component.verdict ?? "")}
                      </span>
                    </span>
                    {component.cve?.reason && (
                      <span className="mt-1 block text-xs text-[var(--muted)]">
                        {component.cve.reason}
                      </span>
                    )}
                    {component.detail && (
                      <span className="mt-1 block text-xs text-[var(--muted)]">
                        {component.detail}
                      </span>
                    )}
                  </li>
                ))}
              </ul>
              {pluginPreview.instructions && (
                <>
                  <h3 className="mt-5 text-xs font-semibold uppercase tracking-wide text-[var(--muted)]">
                    {t("mcp.plugin.instructions")}
                  </h3>
                  <p className="mt-1.5 text-[13px] leading-relaxed text-[var(--muted)]">
                    {pluginPreview.instructions.length > 240
                      ? `${pluginPreview.instructions.slice(0, 240)}…`
                      : pluginPreview.instructions}
                  </p>
                </>
              )}
              {pluginError !== null && (
                <p className="mt-4 rounded-xl bg-[rgb(var(--danger-rgb)/0.1)] px-3.5 py-2.5 text-[13px] text-[var(--danger)]">
                  {pluginError}
                </p>
              )}
            </div>
            <footer className="flex items-center justify-end gap-2 px-6 pb-5 pt-2">
              <button
                type="button"
                onClick={requestClosePluginPreview}
                className="rounded-full border border-[var(--border)] px-4 py-2 text-sm font-medium text-[var(--text)] transition hover:bg-[var(--surface-2)]"
              >
                {t("mcp.review.cancel")}
              </button>
              <button
                type="button"
                disabled={pluginBusy}
                onClick={() => void runPluginInstall()}
                className="rounded-full bg-[var(--accent)] px-5 py-2 text-sm font-semibold text-[var(--accent-fg)] transition hover:opacity-90 disabled:opacity-40"
              >
                {pluginBusy ? t("mcp.plugin.installing") : t("mcp.plugin.install")}
              </button>
            </footer>
          </div>
        </div>
      )}

      {/* Mandatory MCP install review — queued one at a time from the
          catalog, paste-import, the form, or a boom:// deeplink.
          Rendered inside this section's subtree so the host dialog's
          nested-overlay Escape machinery dismisses it first. */}
      {reviewQueue.length > 0 && (
        <div onClick={(e) => e.stopPropagation()}>
          <McpInstallReview
            key={`${reviewQueue[0].name}-${reviewQueue.length}`}
            {...reviewQueue[0]}
            onCancel={() => setReviewQueue((prev) => prev.slice(1))}
            onDone={(name) => {
              setReviewQueue((prev) => prev.slice(1));
              setJustInstalled(name);
              setInstalledTick((n) => n + 1);
            }}
          />
        </div>
      )}
    </div>
  );
}
