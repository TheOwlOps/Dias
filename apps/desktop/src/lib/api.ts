/// <reference types="vite/client" />
/**
 * Thin HTTP client for the Dias gateway API (`braining/core (Rust)`, see API_CONTRACT.md).
 * No retries, no caching — failures surface honestly.
 * Every response is validated at runtime (unknown + narrowing); wrong shapes throw.
 * Failure taxonomy: transport failures (network errors, timeouts — the
 * backend never answered) throw `BackendUnreachableError`; non-2xx HTTP
 * responses (the backend DID answer) throw `ApiHttpError` carrying the
 * status, the server's message and its machine-readable code when one
 * is present. Components should detect them with
 * `isBackendUnreachableError()` / `isApiHttpError()` and render a
 * fallback instead of crashing.
 */
export {
  API_BASE,
  getApiToken,
  apiAuthHeaders,
  BACKEND_UNREACHABLE_MESSAGE,
  getBackendHelpText,
  BackendUnreachableError,
  isBackendUnreachableError,
  AgentBusyError,
  isAgentBusyError,
  ApiHttpError,
  isApiHttpError,
} from "./api/http";
export * from "./api/sessions";
export * from "./api/channels";
export * from "./api/chat";
export * from "./api/settings";
export {
  parseBot,
  listBots,
  parseSshHost,
  listSshHosts,
  createSshHost,
  updateSshHost,
  deleteSshHost,
  testSshHost,
  trustSshHostKey,
  importSshConfig,
  createBot,
  updateBot,
  deleteBot,
  setActiveBot,
  listBotTemplates,
  publishBotTemplate,
  getBotTemplatePackage,
  getBotMarketplace,
  getMarketplaceUpdate,
  applyMarketplaceUpdate,
  exportBotPackage,
  useCommunityBotTemplate,
  useBotTemplate,
} from "./api/bots";
export * from "./api/mcp";
export * from "./api/skills";
export * from "./api/agents";
export * from "./api/work";
export * from "./api/desktop";
export * from "./api/pages";
export * from "./api/browser";
export * from "./api/approvals";
export * from "./api/goals";
