/**
 * Unified login flows client (BBP P6) — the generic contract the core
 * serves for every channel that declares login flows, consumed by
 * `components/LoginFlowRenderer.tsx`. This is an ADDITIONAL login path
 * (Amendment A): the bespoke per-channel connect panels keep working
 * untouched beside it.
 *
 * Contract (fixed, built by the core worker):
 *   GET  /api/channels/login-flows
 *     -> { channels: [{ id, display_name, unofficial, flows: [...] }] }
 *   POST /api/channels/{id}/login/submit
 *     body { flow_id, step_kind, field?, values }
 *     -> { ok, state, detail }
 *   GET  /api/channels/{id}/login/status
 *     -> { state, risk_acknowledged, display, detail }
 *   POST /api/channels/facebook-personal/login/cookies
 *     body { cookies_json } -> { ok, state, detail }
 *   POST /api/channels/facebook-personal/setup
 *     body { bot_id, auto_reply } -> stored row + { ok: true }
 *
 * Transport mirrors lib/api.ts conventions (API_BASE, 10s timeout,
 * BackendUnreachableError carrying the server's {"error"} message):
 * api.ts does not export its getJson/sendJson helpers, so the pattern
 * is reproduced here rather than editing api.ts.
 */
import { API_BASE, BackendUnreachableError, apiAuthHeaders } from "./api";

/* ---------------- Step + flow types (the contract, verbatim) ------------ */

export interface UserInputStep {
  kind: "user_input";
  field: string;
  input: "secret" | "text";
  label_i18n: string;
  help_i18n?: string;
  required: boolean;
}

export interface ExternalLink {
  label_i18n: string;
  url: string;
}

export interface ExternalInstructionsStep {
  kind: "external_instructions";
  topic: string;
  steps_i18n: string[];
  links: ExternalLink[];
}

export type DisplayKind = "qr_png" | "qr_text" | "code" | "invite_url" | "socket_status";

export interface DisplayAndWaitStep {
  kind: "display_and_wait";
  display: DisplayKind;
  poll_interval_ms?: number;
}

export interface CookiesImportStep {
  kind: "cookies_import";
  hint_i18n: string;
  required_cookies: string[];
  server_action: "bridge_import" | "unavailable";
  unavailable_reason_i18n?: string;
}

export interface RiskAckStep {
  kind: "risk_ack";
  label_i18n: string;
  help_i18n: string;
  checkbox_i18n: string;
}

export interface VerifyStep {
  kind: "verify";
}

export type LoginFlowStep =
  | UserInputStep
  | ExternalInstructionsStep
  | DisplayAndWaitStep
  | CookiesImportStep
  | RiskAckStep
  | VerifyStep;

export interface LoginFlow {
  id: string;
  label_i18n: string;
  steps: LoginFlowStep[];
}

export interface LoginChannelFlows {
  id: string;
  display_name: string;
  unofficial: boolean;
  flows: LoginFlow[];
}

export interface LoginFlowsResponse {
  channels: LoginChannelFlows[];
}

/* ---------------- Status / submit result types -------------------------- */

export type LoginDisplay =
  | { kind: "qr_png"; asset_url: string }
  | { kind: "qr_text"; value: string }
  | { kind: "invite_url"; value: string };

export type LoginState = "connected" | "waiting" | "not_configured" | "error";

export interface LoginStatus {
  state: LoginState;
  risk_acknowledged: boolean;
  display: LoginDisplay | null;
  detail: string | null;
}

export interface LoginSubmitBody {
  flow_id: string;
  step_kind: string;
  field?: string;
  values: Record<string, unknown>;
}

export interface LoginSubmitResult {
  ok: boolean;
  state: string;
  detail: string | null;
}

export interface FacebookCookiesResult {
  ok: boolean;
  state: "imported" | "rejected" | "unavailable";
  detail: string | null;
}

export interface FacebookSetupResult {
  ok: boolean;
  [key: string]: unknown;
}

/* ---------------- Transport (mirrors lib/api.ts) ------------------------ */

const DEFAULT_TIMEOUT_MS = 10_000;

async function fetchWithTimeout(url: string, init: RequestInit, timeoutMs: number): Promise<Response> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    return await fetch(url, { ...init, signal: controller.signal });
  } catch (err) {
    if (err instanceof Error && err.name === "AbortError") {
      throw new BackendUnreachableError(`request timed out after ${timeoutMs / 1000}s`);
    }
    throw new BackendUnreachableError(err instanceof Error ? err.message : String(err));
  } finally {
    clearTimeout(timer);
  }
}

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null;
}

async function readErrorMessage(res: Response): Promise<string> {
  try {
    const body: unknown = await res.json();
    if (isRecord(body) && typeof body.error === "string") return body.error;
  } catch { /* body was not JSON */ }
  return `HTTP ${res.status} ${res.statusText}`.trim();
}

async function getJson<T>(path: string, parse: (v: unknown) => T): Promise<T> {
  const res = await fetchWithTimeout(
    `${API_BASE}${path}`,
    { headers: { ...(await apiAuthHeaders()) } },
    DEFAULT_TIMEOUT_MS,
  );
  if (!res.ok) throw new BackendUnreachableError(await readErrorMessage(res));
  let body: unknown;
  try {
    body = (await res.json()) as unknown;
  } catch {
    throw new Error(`malformed response: ${path} did not return JSON`);
  }
  return parse(body);
}

async function sendJson<T>(path: string, parse: (v: unknown) => T, payload: unknown): Promise<T> {
  const res = await fetchWithTimeout(`${API_BASE}${path}`, {
    method: "POST",
    headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
    body: JSON.stringify(payload),
  }, DEFAULT_TIMEOUT_MS);
  if (!res.ok) throw new BackendUnreachableError(await readErrorMessage(res));
  let body: unknown;
  try {
    body = (await res.json()) as unknown;
  } catch {
    throw new Error(`malformed response: ${path} did not return JSON`);
  }
  return parse(body);
}

/* ---------------- Parsers (exported for tests) -------------------------- */

function reqString(v: unknown, field: string): string {
  if (typeof v !== "string") throw new Error(`malformed response: ${field} must be a string`);
  return v;
}

function optString(v: unknown): string | undefined {
  return typeof v === "string" ? v : undefined;
}

function parseStep(v: unknown): LoginFlowStep | null {
  if (!isRecord(v)) throw new Error("malformed response: login flow step");
  switch (v.kind) {
    case "user_input":
      return {
        kind: "user_input",
        field: reqString(v.field, "step.field"),
        input: v.input === "secret" ? "secret" : "text",
        label_i18n: reqString(v.label_i18n, "step.label_i18n"),
        ...(optString(v.help_i18n) ? { help_i18n: optString(v.help_i18n) } : {}),
        required: v.required === true,
      };
    case "external_instructions":
      return {
        kind: "external_instructions",
        topic: reqString(v.topic, "step.topic"),
        steps_i18n: Array.isArray(v.steps_i18n)
          ? v.steps_i18n.filter((s): s is string => typeof s === "string")
          : [],
        links: Array.isArray(v.links)
          ? v.links.filter(isRecord).map((l) => ({
              label_i18n: reqString(l.label_i18n, "step.link.label_i18n"),
              url: reqString(l.url, "step.link.url"),
            }))
          : [],
      };
    case "display_and_wait": {
      // Forward-compat (reviewer note): the server passes future
      // display kinds through verbatim; an unknown one degrades to
      // the generic status-wait instead of failing the whole
      // login-flows response for every channel.
      const display =
        v.display === "qr_png" || v.display === "qr_text" || v.display === "code" ||
        v.display === "invite_url" || v.display === "socket_status"
          ? v.display
          : "socket_status";
      return {
        kind: "display_and_wait",
        display,
        ...(typeof v.poll_interval_ms === "number" ? { poll_interval_ms: v.poll_interval_ms } : {}),
      };
    }
    case "cookies_import":
      return {
        kind: "cookies_import",
        hint_i18n: reqString(v.hint_i18n, "step.hint_i18n"),
        required_cookies: Array.isArray(v.required_cookies)
          ? v.required_cookies.filter((s): s is string => typeof s === "string")
          : [],
        server_action: v.server_action === "bridge_import" ? "bridge_import" : "unavailable",
        ...(optString(v.unavailable_reason_i18n)
          ? { unavailable_reason_i18n: optString(v.unavailable_reason_i18n) }
          : {}),
      };
    case "risk_ack":
      return {
        kind: "risk_ack",
        label_i18n: reqString(v.label_i18n, "step.label_i18n"),
        help_i18n: reqString(v.help_i18n, "step.help_i18n"),
        checkbox_i18n: reqString(v.checkbox_i18n, "step.checkbox_i18n"),
      };
    case "verify":
      return { kind: "verify" };
    default:
      // Forward-compat (reviewer note): the server passes future
      // step kinds through as {kind:"unknown"} so the UI can skip
      // them; an unknown kind must not fail parsing for every
      // channel. Known kinds with malformed fields still throw.
      return null;
  }
}

export function parseLoginFlows(v: unknown): LoginChannelFlows[] {
  if (!isRecord(v) || !Array.isArray(v.channels)) {
    throw new Error("malformed response: /api/channels/login-flows");
  }
  return v.channels.map((c: unknown) => {
    if (!isRecord(c)) throw new Error("malformed response: login-flows channel entry");
    return {
      id: reqString(c.id, "channel.id"),
      display_name: reqString(c.display_name, "channel.display_name"),
      unofficial: c.unofficial === true,
      flows: Array.isArray(c.flows)
        ? c.flows.map((f: unknown) => {
            if (!isRecord(f)) throw new Error("malformed response: login flow entry");
            if (!Array.isArray(f.steps)) throw new Error("malformed response: login flow steps");
            return {
              id: reqString(f.id, "flow.id"),
              label_i18n: reqString(f.label_i18n, "flow.label_i18n"),
              steps: f.steps
                .map(parseStep)
                .filter((s): s is LoginFlowStep => s !== null),
            };
          })
        : [],
    };
  });
}

function parseDisplay(v: unknown): LoginDisplay | null {
  if (!isRecord(v)) return null;
  switch (v.kind) {
    case "qr_png":
      return typeof v.asset_url === "string" ? { kind: "qr_png", asset_url: v.asset_url } : null;
    case "qr_text":
      return typeof v.value === "string" ? { kind: "qr_text", value: v.value } : null;
    case "invite_url":
      return typeof v.value === "string" ? { kind: "invite_url", value: v.value } : null;
    default:
      return null;
  }
}

export function parseLoginStatus(v: unknown): LoginStatus {
  if (!isRecord(v)) throw new Error("malformed response: login status");
  const state = v.state;
  if (state !== "connected" && state !== "waiting" && state !== "not_configured" && state !== "error") {
    throw new Error("malformed response: login status state");
  }
  return {
    state,
    risk_acknowledged: v.risk_acknowledged === true,
    display: parseDisplay(v.display),
    detail: typeof v.detail === "string" ? v.detail : null,
  };
}

export function parseLoginSubmitResult(v: unknown): LoginSubmitResult {
  if (!isRecord(v)) throw new Error("malformed response: login submit");
  return {
    ok: v.ok === true,
    state: typeof v.state === "string" ? v.state : "",
    detail: typeof v.detail === "string" ? v.detail : null,
  };
}

export function parseFacebookCookiesResult(v: unknown): FacebookCookiesResult {
  if (!isRecord(v)) throw new Error("malformed response: facebook cookies import");
  const state = v.state;
  if (state !== "imported" && state !== "rejected" && state !== "unavailable") {
    throw new Error("malformed response: facebook cookies import state");
  }
  return {
    ok: v.ok === true,
    state,
    detail: typeof v.detail === "string" ? v.detail : null,
  };
}

/* ---------------- API functions ----------------------------------------- */

/** GET /api/channels/login-flows — every channel's declared login flows. */
export function getLoginFlows(): Promise<LoginChannelFlows[]> {
  return getJson("/api/channels/login-flows", parseLoginFlows);
}

/** POST /api/channels/{id}/login/submit — one step submission. */
export function submitLoginStep(channelId: string, body: LoginSubmitBody): Promise<LoginSubmitResult> {
  return sendJson(
    `/api/channels/${encodeURIComponent(channelId)}/login/submit`,
    parseLoginSubmitResult,
    body,
  );
}

/** GET /api/channels/{id}/login/status — poll target for display_and_wait. */
export function getLoginStatus(channelId: string): Promise<LoginStatus> {
  return getJson(
    `/api/channels/${encodeURIComponent(channelId)}/login/status`,
    parseLoginStatus,
  );
}

/** POST /api/channels/facebook-personal/login/cookies — cookie import. */
export function importFacebookCookies(cookiesJson: string): Promise<FacebookCookiesResult> {
  return sendJson(
    "/api/channels/facebook-personal/login/cookies",
    parseFacebookCookiesResult,
    { cookies_json: cookiesJson },
  );
}

/**
 * POST /api/channels/facebook-personal/setup — create/refresh the stored
 * Facebook Personal config row. Idempotent on the backend; the unified
 * renderer calls it once when a facebook-personal flow reaches
 * "connected" so UI users get the stored config without the old
 * risk-ack bootstrap detour.
 */
export function setupFacebookPersonal(
  botId: string | null,
  autoReply: boolean,
): Promise<FacebookSetupResult> {
  return sendJson(
    "/api/channels/facebook-personal/setup",
    (v) => {
      if (!isRecord(v) || v.ok !== true) {
        throw new Error("malformed response: facebook-personal setup");
      }
      return v as FacebookSetupResult;
    },
    { bot_id: botId, auto_reply: autoReply },
  );
}

/* ---------------- Polling (design §6.3: 2s poll, 5min cap) -------------- */

export const LOGIN_POLL_INTERVAL_MS = 2_000;
export const LOGIN_POLL_TIMEOUT_MS = 5 * 60 * 1_000;

export type LoginPollOutcome = "connected" | "timeout";

export interface PollLoginStatusOptions {
  intervalMs?: number;
  timeoutMs?: number;
  /** Injectable status fetcher (tests); defaults to getLoginStatus. */
  fetchStatus?: (channelId: string) => Promise<LoginStatus>;
  /** Called with every status received, including the final one. */
  onStatus?: (status: LoginStatus) => void;
  /** Called when a poll request fails; polling continues until the cap. */
  onError?: (err: unknown) => void;
}

/**
 * Poll the login status: immediately, then every `intervalMs`, until
 * the channel reports `connected` or `timeoutMs` has elapsed. Elapsed
 * time is accumulated from the interval (not the wall clock) so fake
 * timers drive it deterministically in tests. Individual poll failures
 * are reported via `onError` and do not end the wait — the honest
 * outcome of a dead backend is the timeout state, not a fake success.
 */
export async function pollLoginStatus(
  channelId: string,
  opts: PollLoginStatusOptions = {},
): Promise<LoginPollOutcome> {
  const intervalMs = opts.intervalMs ?? LOGIN_POLL_INTERVAL_MS;
  const timeoutMs = opts.timeoutMs ?? LOGIN_POLL_TIMEOUT_MS;
  const fetchStatus = opts.fetchStatus ?? getLoginStatus;
  let elapsed = 0;
  for (;;) {
    try {
      const status = await fetchStatus(channelId);
      opts.onStatus?.(status);
      if (status.state === "connected") return "connected";
    } catch (err) {
      opts.onError?.(err);
    }
    if (elapsed >= timeoutMs) return "timeout";
    await new Promise<void>((resolve) => setTimeout(resolve, intervalMs));
    elapsed += intervalMs;
  }
}
