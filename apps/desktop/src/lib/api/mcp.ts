import {
  type McpServerStatus,
  type McpServerConfig,
  type McpCatalogEntry,
  type McpCatalog,
  type McpImportPreview,
  type McpServerTool,
  type McpApprovalInfo,
  type McpApprovalDiff,
} from "../types";
import { isRecord, reqString, isStringArray, parseStringRecord, optStringRecord, getJson, sendJson } from "./http";

/* ---------------- MCP servers ------------------------------------------- */
function parseMcpServerStatus(v: unknown): McpServerStatus {
  if (!isRecord(v)) throw new Error('malformed response: mcp server entry');
  return {
    name: reqString(v.name, 'mcp.name'),
    command: typeof v.command === 'string' ? v.command : '',
    args: isStringArray(v.args) ? v.args : [],
    transport: typeof v.transport === 'string' ? v.transport : 'stdio',
    ...(typeof v.era === 'string' ? { era: v.era } : {}),
    url: typeof v.url === 'string' ? v.url : '',
    env_keys: isStringArray(v.env_keys) ? v.env_keys : [],
    header_keys: isStringArray(v.header_keys) ? v.header_keys : [],
    // Pre-Phase-1 backends omit disabled_tools — default to [].
    disabled_tools: isStringArray(v.disabled_tools) ? v.disabled_tools : [],
    disabled: v.disabled === true,
    running: v.running === true,
    tool_count: typeof v.tool_count === 'number' ? v.tool_count : 0,
    error: typeof v.error === 'string' ? v.error : null,
    stream_connected: v.stream_connected === true,
    tools_dirty: v.tools_dirty === true,
    recent_log: isStringArray(v.recent_log) ? v.recent_log : [],
    // Phase 1: pre-Phase-1 backends omit the field — those servers were
    // implicitly approved, so default to "approved", never to a state
    // that would nag the user over nothing.
    approval_state: typeof v.approval_state === 'string' ? v.approval_state : 'approved',
    catalog_id: typeof v.catalog_id === 'string' ? v.catalog_id : null,
    publisher: typeof v.publisher === 'string' ? v.publisher : null,
    license: typeof v.license === 'string' ? v.license : null,
    verified: v.verified === true,
    installed_version: typeof v.installed_version === 'string' ? v.installed_version : null,
    catalog_version: typeof v.catalog_version === 'string' ? v.catalog_version : null,
    update_available: v.update_available === true,
    // OAuth: absent unless the server is a hosted remote in the
    // OAuth flow; older backends omit it entirely.
    ...(isRecord(v.auth) && typeof v.auth.state === 'string'
      ? {
          auth: {
            kind: typeof v.auth.kind === 'string' ? v.auth.kind : 'oauth',
            state: v.auth.state,
            client_configured: v.auth.client_configured === true,
          },
        }
      : {}),
  };
}

function parseMcpServers(v: unknown): McpServerStatus[] {
  if (!isRecord(v) || !Array.isArray(v.servers)) throw new Error('malformed response: /api/mcp/servers');
  return v.servers.map(parseMcpServerStatus);
}

/**
 * Parse a raw MCP server config object (catalog template, import-preview
 * result, deeplink payload) into an McpServerConfig. Phase 1: `headers`
 * and `disabled_tools` are carried EXPLICITLY — before this they survived
 * a round-trip only because the backend kept stored headers when the
 * field was empty. Unknown fields are dropped; missing core fields get
 * their transport-appropriate defaults (an http template has no command).
 */
export function parseMcpServerConfig(v: unknown): McpServerConfig {
  if (!isRecord(v)) throw new Error('malformed response: mcp server config');
  const cfg: McpServerConfig = {
    command: typeof v.command === 'string' ? v.command : '',
    args: isStringArray(v.args) ? [...v.args] : [],
    env: v.env === undefined || v.env === null ? {} : parseStringRecord(v.env, 'mcp.config.env'),
    disabled: v.disabled === true,
  };
  if (typeof v.transport === 'string') cfg.transport = v.transport;
  if (typeof v.url === 'string') cfg.url = v.url;
  const headers = optStringRecord(v.headers, 'mcp.config.headers');
  if (headers !== undefined) cfg.headers = headers;
  if (v.disabled_tools !== undefined && v.disabled_tools !== null) {
    if (!isStringArray(v.disabled_tools)) {
      throw new Error('malformed response: mcp.config.disabled_tools must be a string array');
    }
    cfg.disabled_tools = [...v.disabled_tools];
  }
  if (typeof v.vendored === 'string') cfg.vendored = v.vendored;
  return cfg;
}

/**
 * Serialize an McpServerConfig for a PUT/install body. The exact inverse
 * of parseMcpServerConfig: every field the config carries — including
 * `headers` and `disabled_tools` — is emitted, so a fetch → edit → save
 * round-trip is byte-for-value equal instead of silently dropping the
 * Phase 1 fields. Absent optionals stay absent (an omitted `headers`
 * means "keep the stored headers" to the backend, never "clear them").
 */
export function serializeMcpServerConfig(cfg: McpServerConfig): Record<string, unknown> {
  const out: Record<string, unknown> = {
    command: cfg.command,
    args: [...cfg.args],
    env: { ...cfg.env },
    disabled: cfg.disabled,
  };
  if (cfg.transport !== undefined) out.transport = cfg.transport;
  if (cfg.url !== undefined) out.url = cfg.url;
  if (cfg.headers !== undefined) out.headers = { ...cfg.headers };
  if (cfg.disabled_tools !== undefined) out.disabled_tools = [...cfg.disabled_tools];
  if (cfg.vendored !== undefined) out.vendored = cfg.vendored;
  return out;
}

export function listMcpServers(): Promise<McpServerStatus[]> {
  return getJson('/api/mcp/servers', parseMcpServers);
}

/**
 * Export the whole MCP setup as the ecosystem-standard
 * `{mcpServers: {…}}` document: GET /api/mcp/servers/export.
 * The backend blanks every env/header value (key names only), so
 * the document is safe to share or paste into another MCP client.
 */
export function exportMcpServers(): Promise<Record<string, unknown>> {
  return getJson('/api/mcp/servers/export', (v) => {
    if (!isRecord(v) || !isRecord(v.mcpServers)) throw new Error('malformed response: mcp export');
    return v;
  });
}

/**
 * Per-server config save: PUT /api/mcp/servers/{name} with ONE config
 * object (Phase 0 route). Carries `headers` + `disabled_tools` via the
 * serializer — this is the save path for tool toggles and approval-era
 * edits of EXISTING servers.
 */
export function saveMcpServer(name: string, config: McpServerConfig): Promise<void> {
  return sendJson('PUT', `/api/mcp/servers/${encodeURIComponent(name)}`, () => undefined,
    serializeMcpServerConfig(config));
}

export function saveMcpServers(servers: Record<string, McpServerConfig>): Promise<void> {
  return sendJson('PUT', '/api/mcp/servers', () => undefined, { mcp_servers: servers });
}

export function deleteMcpServer(name: string): Promise<void> {
  return sendJson('DELETE', `/api/mcp/servers/${encodeURIComponent(name)}`, () => undefined);
}

/**
 * Start the OAuth connect flow for a hosted MCP server:
 * GET /api/mcp/oauth/url → the vendor authorize URL to open in the
 * system browser. Rejects with the backend's message when the
 * vendor offers no dynamic registration and no client credentials
 * are stored yet (the row then shows the credentials form).
 */
export function getMcpOAuthUrl(name: string): Promise<string> {
  return getJson(`/api/mcp/oauth/url?server=${encodeURIComponent(name)}`, (v) => {
    if (!isRecord(v) || typeof v.url !== 'string') throw new Error('malformed response: mcp oauth url');
    return v.url;
  });
}

/** Store owner-supplied OAuth client credentials for a hosted server. */
export function postMcpOAuthClient(
  name: string,
  clientId: string,
  clientSecret: string,
): Promise<void> {
  return sendJson('POST', '/api/mcp/oauth/client', () => undefined, {
    server: name,
    client_id: clientId,
    client_secret: clientSecret,
  });
}

export function refreshMcpServer(name: string): Promise<number> {
  return sendJson('POST', `/api/mcp/servers/${encodeURIComponent(name)}/refresh`, (v) => {
    if (!isRecord(v) || typeof v.tool_count !== 'number') throw new Error('malformed response: mcp refresh');
    return v.tool_count;
  });
}

/* ---------------- MCP Phase 1: catalog / import / approval -------------- */
function parseMcpCatalogEntry(v: unknown): McpCatalogEntry {
  if (!isRecord(v)) throw new Error('malformed response: mcp catalog entry');
  const badge = typeof v.key_badge === 'string' ? v.key_badge : 'keyless';
  return {
    id: reqString(v.id, 'mcp.catalog.id'),
    name: reqString(v.name, 'mcp.catalog.name'),
    publisher: typeof v.publisher === 'string' ? v.publisher : '',
    verified: v.verified === true,
    featured: v.featured === true,
    category: typeof v.category === 'string' ? v.category : '',
    description: typeof v.description === 'string' ? v.description : '',
    license: typeof v.license === 'string' ? v.license : '',
    ...(typeof v.license_note === 'string' ? { license_note: v.license_note } : {}),
    key_badge: (['keyless', 'free_key', 'freemium', 'paid'] as const).includes(badge as never)
      ? (badge as McpCatalogEntry['key_badge'])
      : 'keyless',
    transport: v.transport === 'http' ? 'http' : v.transport === 'sse' ? 'sse' : 'stdio',
    version: typeof v.version === 'string' ? v.version : '',
    config_template: parseMcpServerConfig(v.config_template),
    required_secrets: Array.isArray(v.required_secrets)
      ? v.required_secrets.filter(isRecord).map((s) => ({
          name: reqString(s.name, 'mcp.catalog.secret.name'),
          description: typeof s.description === 'string' ? s.description : '',
          in: (s.in === 'header' ? 'header' : 'env') as 'env' | 'header',
        }))
      : [],
    risk_notes: isStringArray(v.risk_notes) ? v.risk_notes : [],
    ...(typeof v.tool_count_estimate === 'number' ? { tool_count_estimate: v.tool_count_estimate } : {}),
    ...(typeof v.source_url === 'string' ? { source_url: v.source_url } : {}),
    ...(isStringArray(v.domains) ? { domains: v.domains } : {}),
  };
}

function parseMcpCatalog(v: unknown): McpCatalog {
  if (!isRecord(v) || !Array.isArray(v.entries)) throw new Error('malformed response: /api/mcp/catalog');
  return {
    version: typeof v.version === 'number' ? v.version : 0,
    entries: v.entries.map(parseMcpCatalogEntry),
  };
}

/** The curated MCP catalog: GET /api/mcp/catalog. */
export function getMcpCatalog(): Promise<McpCatalog> {
  return getJson('/api/mcp/catalog', parseMcpCatalog);
}

function parseMcpImportPreview(v: unknown): McpImportPreview {
  if (!isRecord(v)) throw new Error('malformed response: /api/mcp/import/preview');
  return {
    dialect: typeof v.dialect === 'string' ? v.dialect : '',
    servers: Array.isArray(v.servers)
      ? v.servers.filter(isRecord).map((s) => ({
          name: reqString(s.name, 'mcp.import.server.name'),
          config: parseMcpServerConfig(s.config),
        }))
      : [],
    warnings: Array.isArray(v.warnings)
      ? v.warnings.filter(isRecord).map((w) => ({
          ...(typeof w.server === 'string' ? { server: w.server } : {}),
          message: typeof w.message === 'string' ? w.message : '',
        }))
      : [],
    blocked: Array.isArray(v.blocked)
      ? v.blocked.filter(isRecord).map((b) => ({
          ...(typeof b.server === 'string' ? { server: b.server } : {}),
          package: typeof b.package === 'string' ? b.package : '',
          reason: typeof b.reason === 'string' ? b.reason : '',
        }))
      : [],
  };
}

/**
 * Preview a pasted MCP config (any supported dialect, or a
 * dias://mcp/install deeplink — the backend accepts the deeplink text
 * directly): POST /api/mcp/import/preview. Malformed input rejects with
 * the backend's `{error}` message verbatim (via ApiHttpError),
 * exactly like every other sendJson failure in this file.
 */
export function previewMcpImport(text: string): Promise<McpImportPreview> {
  return sendJson('POST', '/api/mcp/import/preview', parseMcpImportPreview, { text });
}

/**
 * Install one NEW MCP server: POST /api/mcp/install. This must only ever
 * be called from the mandatory review modal (McpInstallReview) after the
 * user has seen the full command/URL, secrets and risk notes.
 */
export function installMcpServer(name: string, config: McpServerConfig): Promise<string[]> {
  return sendJson('POST', '/api/mcp/install', (v) => {
    if (!isRecord(v) || v.ok !== true) throw new Error('malformed response: /api/mcp/install');
    return isStringArray(v.warnings) ? v.warnings : [];
  }, { name, config: serializeMcpServerConfig(config) });
}

/* ---------------- CVE gate + 1-click install (plugin-install wave) -- */

/** One OSV finding, as the core's CVE gate reports it. */
export interface CveFinding {
  id: string;
  summary: string;
  /** Severity band: "critical" | "high" | "medium" | "low" | "unknown". */
  band: string;
  fixed_version?: string;
}

/**
 * CVE verdict for one installable config (mirrors the core's
 * `CveCheck`, tagged by `status`). `unchecked` means the check could
 * not be completed — it is never a pass.
 */
export interface CveCheck {
  status: "clean" | "warnings" | "blocked" | "not_applicable" | "unchecked";
  findings?: CveFinding[];
  reason?: string;
}

export function parseCveCheck(v: unknown): CveCheck {
  if (!isRecord(v)) return { status: "unchecked", reason: "malformed CVE response" };
  const status = (["clean", "warnings", "blocked", "not_applicable", "unchecked"] as const).includes(
    v.status as never,
  )
    ? (v.status as CveCheck["status"])
    : "unchecked";
  return {
    status,
    ...(Array.isArray(v.findings)
      ? {
          findings: v.findings.filter(isRecord).map((f) => ({
            id: typeof f.id === "string" ? f.id : "",
            summary: typeof f.summary === "string" ? f.summary : "",
            band: typeof f.band === "string" ? f.band : "unknown",
            ...(typeof f.fixed_version === "string" ? { fixed_version: f.fixed_version } : {}),
          })),
        }
      : {}),
    ...(typeof v.reason === "string" ? { reason: v.reason } : {}),
  };
}

/** Result of POST /api/mcp/install/preflight (200 even when blocked). */
export interface McpPreflight {
  ok: boolean;
  blocked: boolean;
  block_reason?: string;
  warnings: string[];
  cve: CveCheck;
}

function parseMcpPreflight(v: unknown): McpPreflight {
  if (!isRecord(v)) throw new Error('malformed response: /api/mcp/install/preflight');
  return {
    ok: v.ok === true,
    blocked: v.blocked === true,
    ...(typeof v.block_reason === "string" ? { block_reason: v.block_reason } : {}),
    warnings: isStringArray(v.warnings) ? v.warnings : [],
    cve: parseCveCheck(v.cve),
  };
}

/**
 * Preflight for the install review card: hygiene + CVE verdict for a
 * config, installing nothing. POST /api/mcp/install/preflight.
 */
export function preflightMcpInstall(name: string, config: McpServerConfig): Promise<McpPreflight> {
  return sendJson('POST', '/api/mcp/install/preflight', parseMcpPreflight, {
    name,
    config: serializeMcpServerConfig(config),
  });
}

/** Result of POST /api/mcp/install/oneclick. */
export interface McpOneClickResult {
  warnings: string[];
  enabled_for_bot?: string;
}

/**
 * Install through the strict 1-click gate (hygiene + CVE; blocked →
 * 403, unchecked → 409) and, when `botId` is given, enable the server
 * for that bot. POST /api/mcp/install/oneclick. Only ever called from
 * the mandatory review modal, after preflight.
 */
export function installMcpOneClick(
  name: string,
  config: McpServerConfig,
  botId?: string,
): Promise<McpOneClickResult> {
  return sendJson('POST', '/api/mcp/install/oneclick', (v) => {
    if (!isRecord(v) || v.ok !== true) throw new Error('malformed response: /api/mcp/install/oneclick');
    return {
      warnings: isStringArray(v.warnings) ? v.warnings : [],
      ...(typeof v.enabled_for_bot === "string" ? { enabled_for_bot: v.enabled_for_bot } : {}),
    };
  }, {
    name,
    config: serializeMcpServerConfig(config),
    ...(botId ? { bot_id: botId } : {}),
  });
}

/* ---------------- Official MCP Registry ----------------------------- */
export interface RegistryPackage {
  /** "npm" | "pypi" | "oci" | other. */
  ecosystem: string;
  identifier: string;
  version: string;
  transport: string;
  env_names: string[];
}

export interface RegistryRemote {
  transport: string;
  url: string;
  header_names: string[];
}

export interface RegistryServer {
  id: string;
  name?: string;
  description: string;
  repo_url?: string;
  version?: string;
  license?: string;
  packages: RegistryPackage[];
  remotes: RegistryRemote[];
  typosquat_warning?: string;
}

function parseRegistryServer(v: Record<string, unknown>): RegistryServer {
  return {
    id: reqString(v.id, 'mcp.registry.id'),
    ...(typeof v.name === "string" ? { name: v.name } : {}),
    description: typeof v.description === "string" ? v.description : '',
    ...(typeof v.repo_url === "string" ? { repo_url: v.repo_url } : {}),
    ...(typeof v.version === "string" ? { version: v.version } : {}),
    ...(typeof v.license === "string" && v.license !== '' ? { license: v.license } : {}),
    packages: Array.isArray(v.packages)
      ? v.packages.filter(isRecord).map((p) => ({
          ecosystem: typeof p.ecosystem === "string" ? p.ecosystem : '',
          identifier: typeof p.identifier === "string" ? p.identifier : '',
          version: typeof p.version === "string" ? p.version : '',
          transport: typeof p.transport === "string" ? p.transport : '',
          env_names: isStringArray(p.env_names) ? p.env_names : [],
        }))
      : [],
    remotes: Array.isArray(v.remotes)
      ? v.remotes.filter(isRecord).map((r) => ({
          transport: typeof r.transport === "string" ? r.transport : 'http',
          url: typeof r.url === "string" ? r.url : '',
          header_names: isStringArray(r.header_names) ? r.header_names : [],
        }))
      : [],
    ...(typeof v.typosquat_warning === "string" ? { typosquat_warning: v.typosquat_warning } : {}),
  };
}

/** Search the official MCP registry: GET /api/mcp/registry/search. */
export function searchMcpRegistry(query: string, limit = 20): Promise<RegistryServer[]> {
  const qs = `q=${encodeURIComponent(query)}&limit=${encodeURIComponent(String(limit))}`;
  return getJson(`/api/mcp/registry/search?${qs}`, (v) => {
    if (!isRecord(v) || !Array.isArray(v.results)) {
      throw new Error('malformed response: /api/mcp/registry/search');
    }
    return v.results.filter(isRecord).map(parseRegistryServer);
  });
}

/* ---------------- Plugin packages (dias.plugin manifests) ----------- */
export interface PluginComponent {
  name: string;
  /** "mcp" | "skill" | "instructions" | other, as the core labels it. */
  kind: string;
  cve?: CveCheck;
  /** Free-form scan verdict for non-MCP components (skills). */
  verdict?: string;
  detail?: string;
}

export interface PluginPreview {
  name?: string;
  version?: string;
  license?: string;
  description?: string;
  instructions?: string;
  components: PluginComponent[];
}

function parsePluginComponent(v: Record<string, unknown>): PluginComponent {
  const cveRaw = v.cve;
  const verdict =
    typeof v.verdict === "string"
      ? v.verdict
      : typeof v.scan_verdict === "string"
        ? v.scan_verdict
        : typeof v.status === "string"
          ? v.status
          : undefined;
  return {
    name: typeof v.name === "string" ? v.name : '',
    kind: typeof v.kind === "string" ? v.kind : typeof v.type === "string" ? v.type : '',
    ...(isRecord(cveRaw) ? { cve: parseCveCheck(cveRaw) } : {}),
    ...(verdict ? { verdict } : {}),
    ...(typeof v.detail === "string" ? { detail: v.detail } : {}),
  };
}

function parsePluginPreview(v: unknown): PluginPreview {
  if (!isRecord(v)) throw new Error('malformed response: plugin package');
  return {
    ...(typeof v.name === "string" ? { name: v.name } : {}),
    ...(typeof v.version === "string" ? { version: v.version } : {}),
    ...(typeof v.license === "string" ? { license: v.license } : {}),
    ...(typeof v.description === "string" ? { description: v.description } : {}),
    ...(typeof v.instructions === "string" ? { instructions: v.instructions } : {}),
    components: Array.isArray(v.components) ? v.components.filter(isRecord).map(parsePluginComponent) : [],
  };
}

/** Preview a plugin package manifest by URL: POST /api/plugins/preview. */
export function previewPluginPackage(url: string, botId: string): Promise<PluginPreview> {
  return sendJson('POST', '/api/plugins/preview', parsePluginPreview, { url, bot_id: botId });
}

/** Install a plugin package by URL (re-checked server-side): POST /api/plugins/install. */
export function installPluginPackage(url: string, botId: string): Promise<PluginPreview> {
  return sendJson('POST', '/api/plugins/install', parsePluginPreview, { url, bot_id: botId });
}

/** Result of POST /api/mcp/validate: a live connect + tools/list check. */
export interface McpValidation {
  ok: boolean;
  transport: string;
  /** Negotiated protocol era ("modern" | "legacy") when a connection was established. */
  era?: string;
  tools: string[];
  tool_count: number;
  warnings: string[];
  error?: string;
}

function parseMcpValidation(v: unknown, route: string): McpValidation {
  if (!isRecord(v)) throw new Error(`malformed response: ${route}`);
  return {
    ok: v.ok === true,
    transport: typeof v.transport === 'string' ? v.transport : '',
    ...(typeof v.era === 'string' ? { era: v.era } : {}),
    tools: isStringArray(v.tools) ? v.tools : [],
    tool_count: typeof v.tool_count === 'number' ? v.tool_count : 0,
    warnings: isStringArray(v.warnings) ? v.warnings : [],
    ...(typeof v.error === 'string' ? { error: v.error } : {}),
  };
}

/**
 * Live-validate one server config BEFORE install (real connect +
 * initialize + tools/list + schema sanity server-side; installs
 * nothing, writes no approval baseline): POST /api/mcp/validate.
 */
export function validateMcpServer(name: string, config: McpServerConfig): Promise<McpValidation> {
  return sendJson('POST', '/api/mcp/validate', (v) => parseMcpValidation(v, '/api/mcp/validate'),
    { name, config: serializeMcpServerConfig(config) });
}

/**
 * Health-check one INSTALLED server (live connect + tools/list
 * against its stored config): POST /api/mcp/servers/{name}/health.
 * Returns the same shape as validateMcpServer.
 */
export function testMcpServerInstalled(name: string): Promise<McpValidation> {
  return sendJson('POST', `/api/mcp/servers/${encodeURIComponent(name)}/health`,
    (v) => parseMcpValidation(v, '/api/mcp/servers/:name/health'));
}

function parseMcpServerTools(v: unknown): McpServerTool[] {
  if (!isRecord(v) || !Array.isArray(v.tools)) throw new Error('malformed response: mcp server tools');
  return v.tools.filter(isRecord).map((t) => ({
    name: reqString(t.name, 'mcp.tool.name'),
    dias_name: typeof t.dias_name === 'string' ? t.dias_name : '',
    description: typeof t.description === 'string' ? t.description : '',
    disabled: t.disabled === true,
  }));
}

/** Tools of one installed server, with per-tool disabled state. */
export function getMcpServerTools(name: string): Promise<McpServerTool[]> {
  return getJson(`/api/mcp/servers/${encodeURIComponent(name)}/tools`, parseMcpServerTools);
}

function parseMcpApproval(v: unknown): McpApprovalInfo {
  if (!isRecord(v)) throw new Error('malformed response: mcp server approval');
  let diff: McpApprovalDiff | undefined;
  if (isRecord(v.diff)) {
    const d = v.diff;
    diff = {
      config_changes: Array.isArray(d.config_changes)
        ? d.config_changes.filter(isRecord).map((c) => ({
            field: typeof c.field === 'string' ? c.field : '',
            from: typeof c.from === 'string' ? c.from : '',
            to: typeof c.to === 'string' ? c.to : '',
          }))
        : [],
      tools_added: isStringArray(d.tools_added) ? d.tools_added : [],
      tools_removed: isStringArray(d.tools_removed) ? d.tools_removed : [],
      tools_changed: isStringArray(d.tools_changed) ? d.tools_changed : [],
    };
  }
  return { state: typeof v.state === 'string' ? v.state : 'approved', ...(diff ? { diff } : {}) };
}

/** Approval state + pending diff for one installed server. */
export function getMcpApproval(name: string): Promise<McpApprovalInfo> {
  return getJson(`/api/mcp/servers/${encodeURIComponent(name)}/approval`, parseMcpApproval);
}

/** Approve the pending config/tool changes of one installed server. */
export function approveMcpServer(name: string): Promise<void> {
  return sendJson('POST', `/api/mcp/servers/${encodeURIComponent(name)}/approve`, (v) => {
    if (!isRecord(v) || v.ok !== true) throw new Error('malformed response: mcp approve');
  });
}
