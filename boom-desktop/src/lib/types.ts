/**
 * Shared contract types for the Boom desktop UI.
 * Shapes mirror `braining/boom-core (Rust)` responses (see API_CONTRACT.md).
 * Do not add fields — every property must exist on the wire.
 */

export interface Health {
  status: string;
  version: string;
  model: string;
}

export type Strategy = 'auto' | 'react' | 'dag' | 'mass';

export interface ChatRequest {
  prompt: string;
  session_id?: string;
  strategy?: Strategy;
  bot_id?: string;
  /**
   * Connector id the owner picked with @ in the composer: steer this
   * turn to that connected app (the core adds a focus note to the
   * turn's context). Steering only — never changes tool scope.
   */
  app_hint?: string;
  /** Images/videos attached to this message: the core splits the
   * array by mime — images go to vision, videos are stored as a
   * file for `video_analyze`. `name` is the original file name the
   * core reads for a stored video; ignored for images. */
  images?: { mime: string; data_base64: string; name?: string }[];
}

/** One sender-allowlist entry for admission at intake (IDEA 2). */
export interface AllowedSender {
  channel: string;
  sender_id: string;
}

/**
 * One custom bot. Every bot can use ALL tools: the
 * stored `allowed_tools` is legacy data that no longer gates
 * anything; `denied_tools` is the only per-bot tool restriction.
 */
export interface Bot {
  id: string;
  name: string;
  description: string;
  system_prompt: string;
  avatar_emoji: string;
  /** Chosen blob variant; null/undefined = derived from the id hash. */
  avatar_variant?: string | null;
  /** Chosen body color (#rrggbb); null/undefined = derived from id hash. */
  avatar_color?: string | null;
  allowed_tools: string[];
  denied_tools: string[];
  channel_bindings: string[];
  skill_names?: string[];
  /** Provider this bot calls; null/undefined = global active provider. */
  provider_id?: string | null;
  /** Model this bot uses; null/undefined = provider default. */
  model?: string | null;
  /** Sender allowlist for admission at intake (IDEA 2); empty/absent = not enforced. */
  sender_allowlist?: AllowedSender[];
  /** Initiative-lite per-bot override: true/false = explicit opt-in/out;
   * null/absent = follow the global default (itself default off). */
  initiative_enabled?: boolean | null;
  /** Proactive Messages per-bot override: true/false = explicit
   * opt-in/out; null/absent = follow the effective default (Super
   * Agent package → on, else the global proactive setting). */
  proactive_enabled?: boolean | null;
  /** Super Agent package flag: true/false = the full autonomy package
   * (Goal Runner + initiative + external-agent dispatch) is on/off for
   * this bot; null = legacy bot not yet migrated (the server upgrades
   * it at boot, so real responses always carry true/false). */
  super_agent?: boolean | null;
  /** Roster Primary Bot designation (server-joined `is_primary` on bot
   * responses): this bot is the team's main point of contact. */
  is_primary?: boolean;
  /** SSH host ids (host book) this bot may use; empty/absent = no SSH access. */
  ssh_host_ids?: string[];
  is_active: boolean;
}

/** Writable fields for create/update (id is server-assigned). */
export interface BotDraft {
  name: string;
  description: string;
  system_prompt: string;
  avatar_emoji: string;
  avatar_variant?: string | null;
  avatar_color?: string | null;
  allowed_tools: string[];
  denied_tools: string[];
  channel_bindings: string[];
  skill_names?: string[];
  provider_id?: string | null;
  model?: string | null;
  ssh_host_ids?: string[];
}

/** One SSH host-book entry from `GET /api/ssh/hosts` (no secret material, ever). */
export interface SshHost {
  id: string;
  label: string;
  hostname: string;
  port: number;
  username: string;
  auth: "key" | "password" | "agent";
  has_secret: boolean;
  key_fingerprint: string | null;
  host_key_fingerprint: string | null;
  host_key_type: string | null;
  jump_host_id: string | null;
  shell: "auto" | "sh" | "powershell" | "cmd";
  detected_shell: string | null;
  server_version: string | null;
  enabled: boolean;
  note: string | null;
  created_at: string;
  updated_at: string;
}

/** Writable fields for SSH host create/update. `secret` is the private
 * key PEM or the password; on update, omitting it keeps the stored one. */
export interface SshHostDraft {
  label?: string;
  hostname?: string;
  port?: number;
  username?: string;
  auth?: "key" | "password" | "agent";
  jump_host_id?: string | null;
  shell?: "auto" | "sh" | "powershell" | "cmd";
  enabled?: boolean;
  note?: string | null;
  secret?: string;
  passphrase?: string;
}

/** One stage of an SSH diagnostics report. */
export interface SshDiagStage {
  stage: string;
  ok: boolean;
  detail: string;
  kind?: string;
  presented_fingerprint?: string;
  expected_fingerprint?: string;
}

/** Staged connection diagnostics from `POST /api/ssh/hosts/{id}/test`. */
export interface SshDiagReport {
  host_id: string;
  label: string;
  address: string;
  dialed: string;
  ok: boolean;
  stages: SshDiagStage[];
  host_key_fingerprint?: string;
  host_key_state?: string;
  server_version?: string;
  detected_shell?: string;
}

/** Result of `POST /api/ssh/import-config`. */
export interface SshImportReport {
  created: SshHost[];
  warnings: string[];
  skipped: string[];
}

/** One starter bot template from `GET /api/bot-templates`. */
export interface BotTemplate {
  key: string;
  name: string;
  description: string;
  system_prompt: string;
  avatar_variant: string;
  avatar_color: string;
  allowed_tools: string[];
  skill_names: string[];
  author: string;
  category: string;
  featured: boolean;
  instructions: string;
  install_count: number;
  source: string;
  /** Community listings only (source === "community"): the
   * declared package version, license, author GitHub handle +
   * profile URL, and the (always zero) price. */
  version?: string;
  license?: string;
  author_handle?: string;
  author_url?: string;
  price?: { amount: number; currency: string };
  /** Discovery metadata from the catalog index (community
   * listings): search terms, and the hosts that suggest this
   * listing when a link is pasted into Marketplace search. */
  keywords?: string[];
  domains?: string[];
  /** What the listing contains, from the generated component
   * index — present only when the index record matches the
   * listing's current pin (the backend drops stale records). */
  components?: {
    skills: { name: string; description: string }[];
    routines: string[];
    requires: string[];
  };
}

/** The stripped-items report of a community export (§6 step 5). */
/** Per-bot marketplace state (W5): provenance, pending update,
 * withdrawal notice — GET /api/bots/{id}/marketplace. */
export interface BotMarketplaceInfo {
  installed: boolean;
  key?: string;
  version?: string;
  author_handle?: string;
  installed_at?: number;
  update_available?: string | null;
  withdrawal?: { reason: string; at: number } | null;
}

export interface MarketplaceUpdatePart {
  part: string;
  status: string; // apply | unchanged | kept_user_edit | new | removed
  publisher_changed: boolean;
  user_edited: boolean;
}

export interface MarketplaceUpdatePreview {
  key: string;
  from_version: string;
  to_version: string;
  parts: MarketplaceUpdatePart[];
}

export interface MarketplaceUpdateResult {
  applied: string[];
  skipped: Array<{ part: string; reason: string }>;
  flagged: string[];
  version: string;
}

export interface BotPackageExportReport {
  skills_included: number;
  routines_included: number;
  memory_facts_stripped: number;
  channel_bindings_stripped: number;
  provider_model_stripped: boolean;
  ssh_hosts_stripped: number;
  webhook_routines_skipped: string[];
  email_routines_skipped: string[];
  web_change_routines_skipped: string[];
  routine_delivery_dropped: number;
  source_bot_missing: boolean;
}

/**
 * A prepared community package from
 * `POST /api/bot-templates/export-package` — everything the two
 * submission doors need, precomputed server-side: the package
 * text, its repo path, and the ready-to-paste `bots.json` entry
 * with the SHA-256 pin.
 */
export interface BotPackageExport {
  package_text: string;
  package_path: string;
  bots_json_entry_text: string;
  sha256: string;
  warnings: string[];
  report: BotPackageExportReport;
}

/**
 * The verified package behind a community listing, from
 * `GET /api/bot-templates/package?key=` — everything the index
 * doesn't carry: the full instructions, the bundled skills and
 * routines by name, the `requires` list, and the tools the bot
 * refuses.
 */
export interface BotPackageDetail {
  key: string;
  name: string;
  description: string;
  instructions: string;
  example: string;
  does: string;
  does_not: string;
  avatar_variant: string;
  avatar_color: string;
  denied_tools: string[];
  skill_names: string[];
  skills: { name: string; description: string }[];
  routines: { name: string; kind: string }[];
  requires: string[];
  author: string;
  author_handle: string;
  author_url: string;
  category: string;
  version: string;
  license: string;
  price: { amount: number; currency: string };
  source: string;
}

/** MCP server status from `GET /api/mcp/servers` (env values never included). */
export interface McpServerStatus {
  name: string;
  command: string;
  args: string[];
  /** "stdio" (default) or "http" — carried so a full-config PUT round-trips. */
  transport: string;
  /**
   * Protocol era of the server's last known connection: "modern"
   * (2026-07-28) or "legacy". Absent when the server has not
   * connected since boot (older backends omit it too).
   */
  era?: string;
  /** Endpoint URL for http servers; "" for stdio servers. */
  url: string;
  env_keys: string[];
  header_keys: string[];
  /**
   * Raw tool names disabled in this server's config, in stored
   * order (Phase 1). Whole-config rebuilds resend them via
   * configFromStatus; omitting them would clear every disable.
   */
  disabled_tools: string[];
  disabled: boolean;
  running: boolean;
  tool_count: number;
  error: string | null;
  /** Whether the server-initiated SSE stream is connected (http only). */
  stream_connected: boolean;
  /** A tools/list_changed notification arrived since the last refresh. */
  tools_dirty: boolean;
  /** Recent streamed log lines from the server (oldest first). */
  recent_log: string[];
  /**
   * Approval state of the server's current config + tool set:
   * "approved" | "pending_changes" | "unapproved" (Phase 1). Servers
   * whose config/tools changed since the last approval sit in
   * "pending_changes" until the user reviews and approves the diff.
   */
  approval_state: string;
  /** Catalog entry this server was installed from; null/absent for manual installs. */
  catalog_id?: string | null;
  /** Publisher of the catalog entry, when installed from the catalog. */
  publisher?: string | null;
  /** License of the catalog entry, when installed from the catalog. */
  license?: string | null;
  /** Whether the catalog publisher is verified. */
  verified: boolean;
  /** Version recorded at install time, when installed from the catalog. */
  installed_version?: string | null;
  /** Current catalog version for this server, when known. */
  catalog_version?: string | null;
  /** Whether the catalog offers a newer version than the installed one. */
  update_available: boolean;
  /**
   * OAuth connection state for hosted remote servers. Absent for
   * every server OAuth does not apply to (stdio, or a remote with
   * a pasted Authorization header). Never carries token material.
   */
  auth?: McpAuthStatus;
}

/** OAuth state of one hosted MCP server (no secret material). */
export interface McpAuthStatus {
  /** Always "oauth". */
  kind: string;
  /** "connected" | "needs_connect" | "needs_reconnect" | "needs_client". */
  state: string;
  /** A client identity is stored (registered by Boom or pasted). */
  client_configured: boolean;
}

/** Writable MCP server config for `PUT /api/mcp/servers`. */
export interface McpServerConfig {
  command: string;
  args: string[];
  env: Record<string, string>;
  disabled: boolean;
  /** Set only when round-tripping an existing http server entry. */
  transport?: string;
  /** Set only when round-tripping an existing http server entry. */
  url?: string;
  /**
   * HTTP headers for http-transport servers (Phase 1). Must survive a
   * fetch → edit → save round-trip: the config parser/serializer in
   * api.ts carry it explicitly instead of relying on the backend's
   * keep-on-empty behaviour.
   */
  headers?: Record<string, string>;
  /** Raw tool names as the server reports them, for tools the user has disabled (Phase 1). */
  disabled_tools?: string[];
  /**
   * Name of a vendored server under `thirdparty/` whose code ships
   * inside Boom and is provisioned into $BOOM_HOME/thirdparty/<name>
   * by the backend at connect time. Set by the catalog only; must
   * survive the same round-trip as headers/disabled_tools.
   */
  vendored?: string;
}

/* ---------------- MCP Phase 1: catalog / import / approval -------------- */

/** A secret an MCP catalog entry needs the user to provide at install. */
export interface McpRequiredSecret {
  name: string;
  description: string;
  /** Where the value lands in the installed config: env var or HTTP header. */
  in: 'env' | 'header';
}

/** One entry of `GET /api/mcp/catalog`. */
export interface McpCatalogEntry {
  id: string;
  name: string;
  publisher: string;
  verified: boolean;
  featured: boolean;
  category: string;
  description: string;
  license: string;
  license_note?: string;
  key_badge: 'keyless' | 'free_key' | 'freemium' | 'paid';
  transport: 'stdio' | 'http' | 'sse';
  /** Pinned upstream version the template installs. */
  version: string;
  config_template: McpServerConfig;
  required_secrets: McpRequiredSecret[];
  risk_notes: string[];
  tool_count_estimate?: number;
  source_url?: string;
  /** Hosts that suggest this server when a link is pasted into
   * catalog search: declared in the catalog file, or derived by
   * the backend from the server's own remote endpoint. */
  domains?: string[];
}

export interface McpCatalog {
  version: number;
  entries: McpCatalogEntry[];
}

/** One server parsed out of a pasted config by POST /api/mcp/import/preview. */
export interface McpImportPreviewServer {
  name: string;
  config: McpServerConfig;
}

export interface McpImportWarning {
  server?: string;
  message: string;
}

/** A server the importer refused outright (never reaches the install path). */
export interface McpImportBlocked {
  server?: string;
  package: string;
  reason: string;
}

export interface McpImportPreview {
  dialect: string;
  servers: McpImportPreviewServer[];
  warnings: McpImportWarning[];
  blocked: McpImportBlocked[];
}

/** One tool of an installed server: GET /api/mcp/servers/{name}/tools. */
export interface McpServerTool {
  name: string;
  /** Fully-qualified Boom tool name (mcp_<server>_<tool>). */
  boom_name: string;
  description: string;
  disabled: boolean;
}

/** One field-level config change in an approval diff (values pre-redacted). */
export interface McpConfigChange {
  field: string;
  from: string;
  to: string;
}

export interface McpApprovalDiff {
  config_changes: McpConfigChange[];
  tools_added: string[];
  tools_removed: string[];
  tools_changed: string[];
}

/** GET /api/mcp/servers/{name}/approval. */
export interface McpApprovalInfo {
  state: string;
  diff?: McpApprovalDiff;
}

export interface ChatReply {
  reply: string;
  session_id: string;
  strategy: string;
  errors: Record<string, string>;
  /**
   * Parallel-chat (TurnPool): identity of the turn that produced
   * this reply. `reply_to` names the turn whose user message this
   * reply answers (the server stamps both with the same id), and
   * `seq` is the turn's per-conversation intake order. Absent on
   * older backends — clients pair replies positionally then.
   */
  turn_id?: string;
  seq?: number;
  reply_to?: string;
}

export interface Session {
  id: string;
  title: string | null;
  updated_at: string | null;
  message_count: number;
}

/**
 * Channel connection state from the backend (`GET /api/channels`).
 * - connected:     the channel adapter is authenticated and live
 * - disconnected:  adapter exists but is not connected right now
 * - not-configured: adapter exists but has no credentials configured
 * - unsupported:   the channel is known but not implemented in this build
 * - unknown:       backend did not report a state (defensive fallback)
 */
export type ChannelState =
  | 'connected'
  | 'disconnected'
  | 'not-configured'
  | 'unsupported'
  | 'risk-ack-required'
  | 'unknown';

/** Three-valued support level for a capability (BBP §5.1). */
export type SupportLevel = 'native' | 'degraded' | 'unsupported';

/** One support level per message segment kind. */
export interface ChannelSegmentSupport {
  text: SupportLevel;
  mention: SupportLevel;
  reply: SupportLevel;
  image: SupportLevel;
  voice: SupportLevel;
  video: SupportLevel;
  file: SupportLevel;
  sticker: SupportLevel;
  location: SupportLevel;
  contact: SupportLevel;
  link: SupportLevel;
  face: SupportLevel;
  poke: SupportLevel;
  forward: SupportLevel;
}

export type SegmentKind = keyof ChannelSegmentSupport;

/** Reaction capability: none, any emoji, or a fixed platform set. */
export type ReactionSupport = 'none' | 'any' | { fixed: string[] };

/** Proactive-send constraint of business channels. */
export interface ChannelReplyWindow {
  window_secs: number;
  outside_window: 'template_only' | 'forbidden';
}

/** Default send pacing for personal bridges. */
export interface ChannelPacingPolicy {
  min_interval_ms: number;
  jitter_ms: number;
  /** Absent when the policy has no daily soft cap. */
  daily_soft_cap?: number | null;
}

/**
 * A channel's declared capabilities (BBP §5.1), mirroring the Rust
 * `ChannelCapabilities` row carried additively on `GET /api/channels`.
 */
export interface ChannelCapabilities {
  direct_messages: boolean;
  groups: boolean;
  threads: boolean;
  /** Chars per single message; null = no known cap. */
  max_text_len: number | null;
  segments: ChannelSegmentSupport;
  edit: SupportLevel;
  delete_for_everyone: SupportLevel;
  reactions: ReactionSupport;
  typing: boolean;
  presence: boolean;
  receipt_delivered: boolean;
  receipt_read: boolean;
  reply_window: ChannelReplyWindow | null;
  media_max_bytes: number | null;
  history_backfill: SupportLevel;
  multi_account: boolean;
  pacing: ChannelPacingPolicy | null;
}

export interface ChannelStatus {
  /** Stable identifier, used in /api/channels/:id/* URLs. Falls back to `name` when the backend omits it. */
  id: string;
  name: string;
  /** New contract state; derived from the legacy `connected` boolean when absent. */
  state: ChannelState;
  detail: string | null;
  /** Legacy field from the old /api/channels/status contract — kept for compatibility. */
  connected: boolean;
  /** Bot bound to this channel for auto-replies (null = unbound). */
  bot_id: string | null;
  /** Auto-reply runner opt-in as stored on the channel. */
  auto_reply: boolean;
  /** Risk acknowledgement for unofficial channels (BBP P2; false when absent). */
  risk_acknowledged: boolean;
  /** When the risk acknowledgement was recorded (ISO), when in effect. */
  risk_acknowledged_at: string | null;
  /** Declared channel capabilities (BBP P7); absent on older backends or when malformed. */
  capabilities?: ChannelCapabilities;
  /** Per-binding sender allowlist (IDEA 2 admission); absent/empty = not enforced. */
  allowed_senders?: AllowedSender[];
}

/**
 * One non-image file carried by a chat message (client-only): a
 * voice memo's recorded clip. Rendered inline by MessageParts
 * (audio becomes a player); history reloads do not carry it — the
 * backend has no generic message-attachment model yet.
 */
export interface MessageAttachment {
  name: string;
  mime: string;
  dataUrl: string;
}

export interface ChatMessage {
  id: string;
  role: 'user' | 'assistant';
  text: string;
  strategy?: string;
  ts: number;
  /**
   * "Thoughts": phase timeline collected from SSE `status`
   * events during this message's turn. Rendered as a collapsible panel
   * above the assistant bubble. Empty/absent = no panel.
   */
  thoughts?: ThoughtStep[];
  /** Wall-clock ms the turn took (for the thoughts summary line). */
  turnMs?: number;
  /** The agent's step plan as of this message's turn (update_plan). */
  plan?: PlanStep[];
  /** Data URLs of images shown with this message. */
  images?: string[];
  /** Non-image attachments shown with this message (voice memos). */
  attachments?: MessageAttachment[];
  /**
   * Client-only (P2.3): the turn that produced this reply ended
   * early — "stopped" by the user or "error" mid-stream — so the
   * text is a PARTIAL answer and renders with an explicit stamp,
   * never as a normal completed reply. Not a wire field: history
   * reloads don't carry it (the backend drops cancelled partials).
   */
  incomplete?: "stopped" | "error";
  /**
   * Client-only (P2.10): earlier texts of this reply kept by
   * Regenerate, oldest first; `text` always equals
   * `versions[versionIdx]`. Session-local — the backend has no
   * message-version model, so a reload keeps only the latest reply.
   */
  versions?: string[];
  /** Client-only: index into `versions` of the displayed text. */
  versionIdx?: number;
  /**
   * Parallel-chat (TurnPool): the server turn this message belongs
   * to — for a user row, the turn its send opened; for an assistant
   * row, the turn that produced it. An assistant row's `replyTo`
   * equals the `turnId` of the user row it answers, so parallel
   * replies pair with their questions even when they settle out of
   * order. Client-stamped from the SSE/JSON turn identity; history
   * reloads don't carry it (the server persists no turn id on
   * session rows).
   */
  turnId?: string;
  /** Client-only: see `turnId` — the turn this reply answers. */
  replyTo?: string;
}

/**
 * A combo: a named fallback chain of "provider/model" members.
 * Used by naming the combo as the model of a provider or a bot.
 */
export interface ComboDef {
  name: string;
  members: string[];
  /** "fallback" (try in order) | "round_robin" (rotate). */
  strategy: string;
}

/** One step of an agent plan (see the update_plan tool). */
export interface PlanStep {
  text: string;
  /** `failed` is terminal and harness-recorded (a step that was in
   * progress, accumulated a tool failure, and never completed by
   * turn end) — the model itself only ever publishes the other four. */
  status: "pending" | "in_progress" | "blocked" | "done" | "failed";
  /** Why the step failed / is blocked, when a reason was recorded —
   * by the model, by the harness's tool-failure note on the
   * in-progress step, or by the end-of-turn settle. Absent for steps
   * that never failed. */
  error?: string;
}

/**
 * One step in a turn's "Thoughts" timeline — a backend phase observed
 * via SSE `status` events (e.g. thinking, tool_call, searching).
 */
export interface ThoughtStep {
  phase: string;
  /** ms since the turn started when this phase was first seen. */
  atMs: number;
  /** Extra detail from the backend, e.g. the tool name for tool_call. */
  detail?: string;
  /**
   * Structured step kind from the SSE status payload
   * ("search" | "fetch" | "browse" | "compute" | "other"). Only
   * present on steps collected live from a backend that emits it —
   * persisted/replayed steps simply lack it.
   */
  kind?: string;
  /**
   * Sanitized HOST the step is aimed at (search/fetch/browse kinds
   * only, backend-enforced). Never parsed out of `detail` client-side.
   */
  object?: string;
}

/** Payload of the SSE `event: status` emitted by POST /api/chat. */
export interface ChatStatus {
  phase: string;
  /** Extra detail, e.g. the tool name for tool_call/tool_result. */
  detail?: string;
  /** Structured step kind (see ThoughtStep.kind); absent on older backends. */
  kind?: string;
  /** Sanitized host for search/fetch/browse steps; absent otherwise. */
  object?: string;
  /**
   * Parallel-chat (TurnPool): the turn this status belongs to. The
   * first status event of a stream carries it, so the client learns
   * the turn's identity (for its per-turn Stop) before the reply
   * lands. Absent on older backends.
   */
  turn_id?: string;
  /** Per-conversation intake order of the turn; see ChatReply.seq. */
  seq?: number;
  /** The turn whose user message this turn answers (its own id). */
  reply_to?: string;
}
