import {
  type Bot,
  type BotTemplate,
  type SshHost,
  type SshHostDraft,
  type SshDiagReport,
  type SshImportReport,
  type BotDraft,
  type BotPackageDetail,
  type BotPackageExport,
  type BotMarketplaceInfo,
  type MarketplaceUpdatePreview,
  type MarketplaceUpdateResult,
} from "../types";
import { isRecord, reqString, isStringArray, getJson, sendJson } from "./http";
import { parseAllowedSenders } from "./channels";

/* ---------------- Custom bots ------------------------------------------- */
export function parseBot(v: unknown): Bot {
  if (!isRecord(v)) throw new Error('malformed response: bot entry');
  return {
    id: reqString(v.id, 'bot.id'),
    name: reqString(v.name, 'bot.name'),
    description: typeof v.description === 'string' ? v.description : '',
    system_prompt: typeof v.system_prompt === 'string' ? v.system_prompt : '',
    avatar_emoji: typeof v.avatar_emoji === 'string' ? v.avatar_emoji : '',
    avatar_variant: typeof v.avatar_variant === 'string' ? v.avatar_variant : null,
    avatar_color: typeof v.avatar_color === 'string' ? v.avatar_color : null,
    allowed_tools: isStringArray(v.allowed_tools) ? v.allowed_tools : [],
    denied_tools: isStringArray(v.denied_tools) ? v.denied_tools : [],
    channel_bindings: isStringArray(v.channel_bindings) ? v.channel_bindings : [],
    ssh_host_ids: isStringArray(v.ssh_host_ids) ? v.ssh_host_ids : [],
    skill_names: isStringArray(v.skill_names) ? v.skill_names : [],
    // Per-bot provider/model pinning must round-trip: BotPanel seeds its
    // editor from these and saves them back, where "" means "clear the
    // pin" — dropping them here silently unpinned the bot on any save.
    provider_id: typeof v.provider_id === 'string' ? v.provider_id : null,
    model: typeof v.model === 'string' ? v.model : null,
    sender_allowlist: parseAllowedSenders(v.sender_allowlist),
    initiative_enabled: typeof v.initiative_enabled === 'boolean' ? v.initiative_enabled : null,
    proactive_enabled: typeof v.proactive_enabled === 'boolean' ? v.proactive_enabled : null,
    super_agent: typeof v.super_agent === 'boolean' ? v.super_agent : null,
    is_primary: v.is_primary === true,
    is_active: v.is_active === true,
  };
}

function parseBotTemplate(v: unknown): BotTemplate {
  if (!isRecord(v)) throw new Error('malformed response: bot template entry');
  const systemPrompt = typeof v.system_prompt === 'string' ? v.system_prompt : '';
  return {
    key: reqString(v.key, 'template.key'),
    name: reqString(v.name, 'template.name'),
    description: typeof v.description === 'string' ? v.description : '',
    system_prompt: systemPrompt,
    avatar_variant: typeof v.avatar_variant === 'string' ? v.avatar_variant : 'blob',
    avatar_color: typeof v.avatar_color === 'string' ? v.avatar_color : '#6b7280',
    allowed_tools: isStringArray(v.allowed_tools) ? v.allowed_tools : [],
    skill_names: isStringArray(v.skill_names) ? v.skill_names : [],
    author: typeof v.author === 'string' ? v.author : '',
    category: typeof v.category === 'string' ? v.category : '',
    featured: v.featured === true,
    instructions: typeof v.instructions === 'string' && v.instructions !== '' ? v.instructions : systemPrompt,
    install_count: typeof v.install_count === 'number' ? v.install_count : 0,
    source: typeof v.source === 'string' && v.source !== '' ? v.source : 'builtin',
    version: typeof v.version === 'string' ? v.version : undefined,
    license: typeof v.license === 'string' ? v.license : undefined,
    author_handle: typeof v.author_handle === 'string' ? v.author_handle : undefined,
    author_url: typeof v.author_url === 'string' ? v.author_url : undefined,
    price: isRecord(v.price) && typeof v.price.amount === 'number'
      ? { amount: v.price.amount, currency: typeof v.price.currency === 'string' ? v.price.currency : 'USD' }
      : undefined,
    keywords: isStringArray(v.keywords) ? v.keywords : undefined,
    domains: isStringArray(v.domains) ? v.domains : undefined,
    components: isRecord(v.components)
      ? {
          skills: Array.isArray(v.components.skills)
            ? v.components.skills
                .filter(isRecord)
                .map((s) => ({
                  name: typeof s.name === 'string' ? s.name : '',
                  description: typeof s.description === 'string' ? s.description : '',
                }))
                .filter((s) => s.name !== '')
            : [],
          routines: isStringArray(v.components.routines) ? v.components.routines : [],
          requires: isStringArray(v.components.requires) ? v.components.requires : [],
        }
      : undefined,
  };
}

function parsePublishBotTemplateBody(v: unknown): BotTemplate {
  if (!isRecord(v) || !isRecord(v.template)) throw new Error('malformed response: POST /api/bot-templates/publish');
  return parseBotTemplate(v.template);
}

function parseBotTemplates(v: unknown): BotTemplate[] {
  if (!isRecord(v) || !Array.isArray(v.templates)) throw new Error('malformed response: /api/bot-templates');
  return v.templates.map(parseBotTemplate);
}

/** Parse `GET /api/bots` -> `{bots: Bot[]}`. */
function parseBots(v: unknown): Bot[] {
  if (!isRecord(v) || !Array.isArray(v.bots)) throw new Error('malformed response: /api/bots');
  return v.bots.map(parseBot);
}

/** Parse `{bot: Bot}` bodies returned by POST/PUT /api/bots[/:id]. */
export function parseBotBody(v: unknown, path: string): Bot {
  if (!isRecord(v) || !isRecord(v.bot)) throw new Error(`malformed response: ${path}`);
  return parseBot(v.bot);
}

export function listBots(): Promise<Bot[]> {
  return getJson('/api/bots', parseBots);
}

/* ---------------- SSH host book ------------------------------------------- */
export function parseSshHost(v: unknown): SshHost {
  if (!isRecord(v)) throw new Error('malformed response: ssh host entry');
  const auth = v.auth === 'password' || v.auth === 'agent' ? v.auth : 'key';
  const shell =
    v.shell === 'sh' || v.shell === 'powershell' || v.shell === 'cmd' ? v.shell : 'auto';
  const str = (x: unknown): string | null => (typeof x === 'string' && x !== '' ? x : null);
  return {
    id: reqString(v.id, 'sshHost.id'),
    label: reqString(v.label, 'sshHost.label'),
    hostname: reqString(v.hostname, 'sshHost.hostname'),
    port: typeof v.port === 'number' ? v.port : 22,
    username: reqString(v.username, 'sshHost.username'),
    auth,
    has_secret: v.has_secret === true,
    key_fingerprint: str(v.key_fingerprint),
    host_key_fingerprint: str(v.host_key_fingerprint),
    host_key_type: str(v.host_key_type),
    jump_host_id: str(v.jump_host_id),
    shell,
    detected_shell: str(v.detected_shell),
    server_version: str(v.server_version),
    enabled: v.enabled !== false,
    note: str(v.note),
    created_at: typeof v.created_at === 'string' ? v.created_at : '',
    updated_at: typeof v.updated_at === 'string' ? v.updated_at : '',
  };
}

function parseSshHostsBody(v: unknown): SshHost[] {
  if (!isRecord(v) || !Array.isArray(v.hosts)) throw new Error('malformed response: GET /api/ssh/hosts');
  return v.hosts.map(parseSshHost);
}

function parseSshHostBody(v: unknown): SshHost {
  if (!isRecord(v)) throw new Error('malformed response: ssh host');
  return parseSshHost(v.host);
}

/** GET /api/ssh/hosts — the whole host book (never any secret material). */
export function listSshHosts(): Promise<SshHost[]> {
  return getJson('/api/ssh/hosts', parseSshHostsBody);
}

/** POST /api/ssh/hosts — create a host; `draft.secret` goes to the core secret store. */
export function createSshHost(draft: SshHostDraft): Promise<SshHost> {
  return sendJson('POST', '/api/ssh/hosts', parseSshHostBody, draft, { auth: true });
}

/** PUT /api/ssh/hosts/{id} — update; omitting `secret` keeps the stored credential. */
export function updateSshHost(id: string, draft: SshHostDraft): Promise<SshHost> {
  return sendJson('PUT', `/api/ssh/hosts/${encodeURIComponent(id)}`, parseSshHostBody, draft, { auth: true });
}

/** DELETE /api/ssh/hosts/{id} — removes the host and its stored credentials. */
export function deleteSshHost(id: string): Promise<void> {
  return sendJson('DELETE', `/api/ssh/hosts/${encodeURIComponent(id)}`, () => undefined, undefined, { auth: true });
}

/** POST /api/ssh/hosts/{id}/test — staged diagnostics (dns → tcp → handshake → auth → exec). */
export function testSshHost(id: string): Promise<SshDiagReport> {
  return sendJson('POST', `/api/ssh/hosts/${encodeURIComponent(id)}/test`, (v) => v as SshDiagReport, {}, { auth: true });
}

/** POST /api/ssh/hosts/{id}/trust-key — record a new host key after a mismatch (owner decision). */
export function trustSshHostKey(id: string, fingerprint: string): Promise<SshHost> {
  return sendJson('POST', `/api/ssh/hosts/${encodeURIComponent(id)}/trust-key`, parseSshHostBody, { fingerprint }, { auth: true });
}

/** POST /api/ssh/import-config — import `~/.ssh/config` (or the given path) into the host book. */
export function importSshConfig(path?: string): Promise<SshImportReport> {
  return sendJson('POST', '/api/ssh/import-config', (v) => v as SshImportReport, path ? { path } : {}, { auth: true });
}

export function createBot(draft: BotDraft): Promise<Bot> {
  return sendJson('POST', '/api/bots', (v) => parseBotBody(v, 'POST /api/bots'), draft);
}

export function updateBot(id: string, draft: BotDraft): Promise<Bot> {
  // sendJson attaches the token unconditionally (global gate).
  return sendJson('PUT', `/api/bots/${encodeURIComponent(id)}`, (v) => parseBotBody(v, 'PUT /api/bots/:id'), draft, { auth: true });
}

export function deleteBot(id: string): Promise<void> {
  return sendJson('DELETE', `/api/bots/${encodeURIComponent(id)}`, () => undefined);
}

export function setActiveBot(id: string): Promise<void> {
  return sendJson('POST', '/api/bots/active', () => undefined, { bot_id: id });
}

export function listBotTemplates(): Promise<BotTemplate[]> {
  return getJson('/api/bot-templates', parseBotTemplates);
}

/** Publish one of the user's bots as a marketplace template: POST /api/bot-templates/publish. */
export function publishBotTemplate(botId: string, name: string, category: string): Promise<BotTemplate> {
  return sendJson(
    'POST',
    '/api/bot-templates/publish',
    parsePublishBotTemplateBody,
    { bot_id: botId, name, category },
  );
}

function parseBotPackageDetail(v: unknown): BotPackageDetail {
  if (!isRecord(v)) throw new Error('malformed response: bot package detail');
  const named = (arr: unknown, withDescription: boolean) =>
    Array.isArray(arr)
      ? arr.filter(isRecord).map((r) => ({
          name: typeof r.name === 'string' ? r.name : '',
          ...(withDescription
            ? { description: typeof r.description === 'string' ? r.description : '' }
            : { kind: typeof r.kind === 'string' ? r.kind : '' }),
        }))
      : [];
  return {
    key: reqString(v.key, 'package.key'),
    name: typeof v.name === 'string' ? v.name : '',
    description: typeof v.description === 'string' ? v.description : '',
    instructions: typeof v.instructions === 'string' ? v.instructions : '',
    example: typeof v.example === 'string' ? v.example : '',
    does: typeof v.does === 'string' ? v.does : '',
    does_not: typeof v.does_not === 'string' ? v.does_not : '',
    avatar_variant: typeof v.avatar_variant === 'string' ? v.avatar_variant : 'blob',
    avatar_color: typeof v.avatar_color === 'string' ? v.avatar_color : '#6b7280',
    denied_tools: isStringArray(v.denied_tools) ? v.denied_tools : [],
    skill_names: isStringArray(v.skill_names) ? v.skill_names : [],
    skills: named(v.skills, true) as BotPackageDetail['skills'],
    routines: named(v.routines, false) as BotPackageDetail['routines'],
    requires: isStringArray(v.requires) ? v.requires : [],
    author: typeof v.author === 'string' ? v.author : '',
    author_handle: typeof v.author_handle === 'string' ? v.author_handle : '',
    author_url: typeof v.author_url === 'string' ? v.author_url : '',
    category: typeof v.category === 'string' ? v.category : '',
    version: typeof v.version === 'string' ? v.version : '',
    license: typeof v.license === 'string' ? v.license : '',
    price: isRecord(v.price) && typeof v.price.amount === 'number'
      ? { amount: v.price.amount, currency: typeof v.price.currency === 'string' ? v.price.currency : 'USD' }
      : { amount: 0, currency: 'USD' },
    source: typeof v.source === 'string' ? v.source : 'community',
  };
}

/** The verified package behind a community listing: GET /api/bot-templates/package?key= */
export function getBotTemplatePackage(key: string): Promise<BotPackageDetail> {
  return getJson(`/api/bot-templates/package?key=${encodeURIComponent(key)}`, parseBotPackageDetail);
}

function parseBotPackageExport(v: unknown): BotPackageExport {
  if (!isRecord(v) || !isRecord(v.report)) throw new Error('malformed response: bot package export');
  const r = v.report;
  return {
    package_text: reqString(v.package_text, 'export.package_text'),
    package_path: reqString(v.package_path, 'export.package_path'),
    bots_json_entry_text: reqString(v.bots_json_entry_text, 'export.bots_json_entry_text'),
    sha256: reqString(v.sha256, 'export.sha256'),
    warnings: isStringArray(v.warnings) ? v.warnings : [],
    report: {
      skills_included: typeof r.skills_included === 'number' ? r.skills_included : 0,
      routines_included: typeof r.routines_included === 'number' ? r.routines_included : 0,
      memory_facts_stripped: typeof r.memory_facts_stripped === 'number' ? r.memory_facts_stripped : 0,
      channel_bindings_stripped: typeof r.channel_bindings_stripped === 'number' ? r.channel_bindings_stripped : 0,
      provider_model_stripped: r.provider_model_stripped === true,
      ssh_hosts_stripped: typeof r.ssh_hosts_stripped === 'number' ? r.ssh_hosts_stripped : 0,
      webhook_routines_skipped: isStringArray(r.webhook_routines_skipped) ? r.webhook_routines_skipped : [],
      email_routines_skipped: isStringArray(r.email_routines_skipped) ? r.email_routines_skipped : [],
      web_change_routines_skipped: isStringArray(r.web_change_routines_skipped) ? r.web_change_routines_skipped : [],
      routine_delivery_dropped: typeof r.routine_delivery_dropped === 'number' ? r.routine_delivery_dropped : 0,
      source_bot_missing: r.source_bot_missing === true,
    },
  };
}

/**
 * Prepare a community package for a locally published template:
 * POST /api/bot-templates/export-package. The server assembles the
 * package from the template + its source bot, scans it with the
 * seller-side shield (a Block finding fails the request with the
 * finding labels), and returns the package text, the pinned
 * bots.json entry, and the stripped-items report.
 */
function parseBotMarketplace(v: unknown): BotMarketplaceInfo {
  if (!isRecord(v) || v.installed !== true) return { installed: false };
  const withdrawal = isRecord(v.withdrawal)
    ? {
        reason: reqString(v.withdrawal, "reason"),
        at: typeof v.withdrawal.at === "number" ? v.withdrawal.at : 0,
      }
    : null;
  return {
    installed: true,
    key: typeof v.key === "string" ? v.key : undefined,
    version: typeof v.version === "string" ? v.version : undefined,
    author_handle: typeof v.author_handle === "string" ? v.author_handle : undefined,
    installed_at: typeof v.installed_at === "number" ? v.installed_at : undefined,
    update_available: typeof v.update_available === "string" ? v.update_available : null,
    withdrawal,
  };
}

export function getBotMarketplace(botId: string): Promise<BotMarketplaceInfo> {
  return getJson(`/api/bots/${encodeURIComponent(botId)}/marketplace`, parseBotMarketplace);
}

function parseMarketplaceUpdatePreview(v: unknown): MarketplaceUpdatePreview {
  if (!isRecord(v)) throw new Error("invalid marketplace update preview");
  return {
    key: reqString(v, "key"),
    from_version: reqString(v, "from_version"),
    to_version: reqString(v, "to_version"),
    parts: Array.isArray(v.parts)
      ? v.parts.filter(isRecord).map((p) => ({
          part: reqString(p, "part"),
          status: reqString(p, "status"),
          publisher_changed: p.publisher_changed === true,
          user_edited: p.user_edited === true,
        }))
      : [],
  };
}

export function getMarketplaceUpdate(botId: string): Promise<MarketplaceUpdatePreview> {
  return getJson(
    `/api/bots/${encodeURIComponent(botId)}/marketplace-update`,
    parseMarketplaceUpdatePreview,
  );
}

function parseMarketplaceUpdateResult(v: unknown): MarketplaceUpdateResult {
  if (!isRecord(v)) throw new Error("invalid marketplace update result");
  return {
    applied: isStringArray(v.applied) ? v.applied : [],
    skipped: Array.isArray(v.skipped)
      ? v.skipped.filter(isRecord).map((s) => ({
          part: reqString(s, "part"),
          reason: reqString(s, "reason"),
        }))
      : [],
    flagged: isStringArray(v.flagged) ? v.flagged : [],
    version: reqString(v, "version"),
  };
}

export function applyMarketplaceUpdate(botId: string): Promise<MarketplaceUpdateResult> {
  return sendJson("POST", "/api/bot-templates/apply-update", parseMarketplaceUpdateResult, {
    bot_id: botId,
  });
}

export function exportBotPackage(
  key: string,
  opts: { handle: string; authorName?: string; slug?: string; version?: string; license?: string; category?: string },
): Promise<BotPackageExport> {
  return sendJson(
    'POST',
    '/api/bot-templates/export-package',
    parseBotPackageExport,
    {
      key,
      handle: opts.handle,
      author_name: opts.authorName,
      slug: opts.slug,
      version: opts.version,
      license: opts.license,
      category: opts.category,
    },
  );
}

/**
 * Install a community listing: POST /api/bot-templates/use-community
 * {key} → the created bot. The server re-verifies the package
 * (SHA-256 pin, format, safety scan) and lands it with safe
 * defaults — skills/routines off, no connections.
 */
export function useCommunityBotTemplate(key: string): Promise<Bot> {
  return sendJson(
    'POST',
    '/api/bot-templates/use-community',
    (v) => parseBotBody(v, 'POST /api/bot-templates/use-community'),
    { key },
  );
}

/** Add a bot from a marketplace template: POST /api/bot-templates/{key}/use → the created bot. */
export function useBotTemplate(key: string): Promise<Bot> {
  return sendJson(
    'POST',
    `/api/bot-templates/${encodeURIComponent(key)}/use`,
    (v) => parseBotBody(v, 'POST /api/bot-templates/:key/use'),
  );
}
