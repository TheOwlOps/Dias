/**
 * botGroups.ts — shared API client for bot groups.
 *
 * Extracted from components/BotGroupManager.tsx so both the sidebar list
 * and the full-page GroupChatView can share one implementation.
 *
 * Endpoints (backed by the gateway bot-groups routes):
 *   GET    /api/bot-groups               -> {groups: [...], count}
 *   GET    /api/bot-groups/:id           -> {ok, group, messages: [...]}
 *   DELETE /api/bot-groups/:id           -> {ok: true}
 *   POST   /api/bot-groups/:id/bots      {bot_id} -> {ok, group}
 *   DELETE /api/bot-groups/:id/bots/:bot -> {ok, group}
 *   POST   /api/bot-groups/:id/message   {text, from_bot_id?} -> {ok, replies: [...]}
 *   POST   /api/bot-groups/:id/continue  {bot_id} -> {ok, session_id, bot_id, group_id, carried}
 *   POST   /api/bot-groups/:id/hidden    {hidden} -> {ok, group}
 *
 * Group sunset: groups are READ-ONLY and can no longer be created.
 * Creating a group and every mutating group call are refused by the
 * server with the error code `group_read_only` (see
 * isGroupReadOnlyError); the supported ways forward are continuing
 * with a member bot 1:1 (continue) and hiding the group (hidden).
 *
 * All responses are validated at runtime (unknown + narrowing); malformed
 * shapes throw instead of rendering garbage.
 */
import { API_BASE, AgentBusyError, apiAuthHeaders } from "./api";
import type { MessageAttachment, PlanStep } from "./types";

/** Every core call carries the per-install token (global gate, auth-tighten). */
async function authedInit(init: RequestInit = {}): Promise<RequestInit> {
  return {
    ...init,
    headers: {
      ...((init.headers as Record<string, string> | undefined) ?? {}),
      ...(await apiAuthHeaders()),
    },
  };
}

/* ------------------------------------------------------------------ types */

/** Last persisted message of a group, embedded by GET list/detail. */
export interface BotGroupLastMessage {
  id: string;
  bot_id: string;
  bot_name: string;
  text: string;
  /** Normalized ISO string (backend sends epoch seconds — see parse). */
  created_at: string;
}

/** One bot group. */
export interface BotGroup {
  id: string;
  name: string;
  bot_ids: string[];
  chief_bot_id?: string | null;
  created_at: string;
  /**
   * True when the owner hid this group (group sunset): hidden groups
   * stay on the server but never render in the sidebar. Absent/false
   * on pre-feature backends means visible.
   */
  hidden?: boolean;
  /**
   * undefined = field absent (pre-feature backend) → legacy fallback;
   * null      = backend computed it: group has no messages (or the
   *             value came from a non-authoritative response);
   * object    = last message.
   */
  last_message?: BotGroupLastMessage | null;
}

/** One message in a group conversation. */
export interface GroupMessage {
  id: string;
  bot_id: string;
  bot_name: string;
  text: string;
  created_at: string;
  reactions: MessageReaction[];
  /** Attached images as data URLs (local echo of a just-sent message). */
  images?: string[];
  /** Non-image attachments carried with this message (voice memos). */
  attachments?: MessageAttachment[];
  /** Plan steps of the turn that produced this message (persisted). */
  plan?: PlanStep[];
  /** Tail of the bot's reasoning for this turn (persisted). */
  thought?: string;
  /** Sealed pre-tool narration segments of this turn (persisted). */
  narration?: string;
  /** True when this is the chief's consolidated synthesis answer. */
  synthesis?: boolean;
  /**
   * Client-only (P2.3): this entry is the preserved partial text of
   * a bot whose turn was stopped/errored mid-stream — rendered with
   * an explicit "stopped — incomplete" stamp. Never persisted.
   */
  stopped?: boolean;
  /** DM conversation id, present only on DM-handoff messages. */
  dm_id?: string;
  /** The message this one replies to (threading), when threaded. */
  reply_to_id?: string;
}

/** One emoji reaction aggregate on a group message. */
export interface MessageReaction {
  emoji: string;
  count: number;
  reacted: boolean;
}

/** One reply from a group member after sending a group message. */
export interface GroupReply {
  bot_id: string;
  bot_name: string;
  reply: string;
  /** Plan steps of the turn that produced this reply, when sent. */
  plan?: PlanStep[];
  /** Tail of the bot's reasoning for this turn, when sent. */
  thought?: string;
  /** Sealed pre-tool narration segments of this turn, when sent. */
  narration?: string;
  /** True when this entry only marks a user-stopped turn (no message). */
  cancelled?: boolean;
  /** True when this reply is the chief's consolidated synthesis answer. */
  synthesis?: boolean;
}

/** Slim bot reference: only what the group UI needs. */
export interface BotRef {
  id: string;
  name: string;
  avatar_emoji: string;
  avatar_variant?: string | null;
  avatar_color?: string | null;
}

export type GroupPreviewKind = "text" | "dm" | "photo";

/** Last-message preview for a sidebar group row. */
export interface GroupPreview {
  groupId: string;
  /** Display-ready text (normalized per §5) — except kind "photo", where
   *  the raw text is kept and the row renders a localized label instead. */
  text: string;
  /** ISO string, already normalized by the parser. */
  created_at: string;
  kind: GroupPreviewKind;
  bot_id: string;
  bot_name: string;
}

/* ------------------------------------------------------- runtime validation */

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null;
}

function reqString(v: unknown, field: string): string {
  if (typeof v !== "string") throw new Error(`malformed response: ${field} must be a string`);
  return v;
}

function optString(v: unknown): string {
  return typeof v === "string" ? v : "";
}

/** Lenient string-list parser: non-array or non-string entries are dropped. */
function stringList(v: unknown): string[] {
  if (!Array.isArray(v)) return [];
  return v.filter((x): x is string => typeof x === "string");
}

/**
 * Lenient optional-string parser for persisted trace fields: only a
 * non-empty string is kept; anything else becomes undefined so the field
 * stays absent (unlike optString, which would surface "").
 */
function optNonEmptyString(v: unknown): string | undefined {
  return typeof v === "string" && v !== "" ? v : undefined;
}

const PLAN_STEP_STATUSES: readonly PlanStep["status"][] = [
  "pending",
  "in_progress",
  "blocked",
  "done",
  "failed",
];

/**
 * Lenient plan parser for persisted messages: a non-array becomes
 * undefined; entries that are not records with a string `text` are
 * dropped; an unknown status is coerced to "pending" rather than
 * dropping the step; an empty result becomes undefined.
 */
function parsePlanSteps(v: unknown): PlanStep[] | undefined {
  if (!Array.isArray(v)) return undefined;
  const steps: PlanStep[] = [];
  for (const entry of v) {
    if (!isRecord(entry) || typeof entry.text !== "string") continue;
    const status = PLAN_STEP_STATUSES.includes(entry.status as PlanStep["status"])
      ? (entry.status as PlanStep["status"])
      : "pending";
    const step: PlanStep = { text: entry.text, status };
    // The recorded failure/block reason survives the round trip too —
    // dropping it (and coercing "failed" away) is what made a failed
    // step indistinguishable from an untouched one after a reload.
    const error = optNonEmptyString(entry.error);
    if (error !== undefined) step.error = error;
    steps.push(step);
  }
  return steps.length > 0 ? steps : undefined;
}

function epochOrIsoToIso(v: unknown): string {
  if (typeof v === "number" && Number.isFinite(v) && v > 0)
    return new Date(v * 1000).toISOString();
  if (typeof v === "string") return v;
  return "";
}

function parseLastMessage(
  v: unknown,
): BotGroupLastMessage | null | undefined {
  if (v === undefined) return undefined;
  if (!isRecord(v)) return null;
  if (typeof v.text !== "string") return null;
  return {
    id: optString(v.id),
    bot_id: optString(v.bot_id),
    bot_name: optString(v.bot_name),
    text: v.text,
    created_at: epochOrIsoToIso(v.created_at),
  };
}

export function parseGroup(v: unknown): BotGroup {
  if (!isRecord(v)) throw new Error("malformed response: bot group entry");
  return {
    id: reqString(v.id, "group.id"),
    name: reqString(v.name, "group.name"),
    bot_ids: stringList(v.bot_ids),
    chief_bot_id: typeof v.chief_bot_id === "string" ? v.chief_bot_id : null,
    created_at: epochOrIsoToIso(v.created_at),
    hidden: v.hidden === true ? true : undefined,
    last_message: parseLastMessage(v.last_message),
  };
}

function parseReaction(v: unknown): MessageReaction {
  if (!isRecord(v)) throw new Error("malformed response: reaction entry");
  return {
    emoji: reqString(v.emoji, "reaction.emoji"),
    count: typeof v.count === "number" ? v.count : 0,
    reacted: v.reacted === true,
  };
}

/**
 * Attachments on a group message (voice memos): records with a
 * string `dataUrl` survive; anything malformed is dropped rather
 * than failing the whole message. Absent/empty → undefined.
 */
function parseMessageAttachments(v: unknown): MessageAttachment[] | undefined {
  if (!Array.isArray(v)) return undefined;
  const out: MessageAttachment[] = [];
  for (const x of v) {
    if (!isRecord(x)) continue;
    const dataUrl = optString(x.dataUrl);
    if (!dataUrl) continue;
    out.push({ name: optString(x.name), mime: optString(x.mime), dataUrl });
  }
  return out.length > 0 ? out : undefined;
}

export function parseGroupMessage(v: unknown): GroupMessage {
  if (!isRecord(v)) throw new Error("malformed response: group message entry");
  return {
    id: reqString(v.id, "message.id"),
    bot_id: optString(v.bot_id),
    bot_name: optString(v.bot_name),
    text: reqString(v.text, "message.text"),
    created_at: epochOrIsoToIso(v.created_at),
    reactions: Array.isArray(v.reactions) ? v.reactions.map(parseReaction) : [],
    images: Array.isArray(v.images)
      ? v.images.filter((x): x is string => typeof x === "string")
      : undefined,
    attachments: parseMessageAttachments(v.attachments),
    plan: parsePlanSteps(v.plan),
    thought: optNonEmptyString(v.thought),
    narration: optNonEmptyString(v.narration),
    synthesis: v.synthesis === true ? true : undefined,
    dm_id: optNonEmptyString(v.dm_id),
    reply_to_id: optNonEmptyString(v.reply_to_id),
  };
}

function parseGroupReply(v: unknown): GroupReply {
  if (!isRecord(v)) throw new Error("malformed response: group reply entry");
  return {
    bot_id: reqString(v.bot_id, "reply.bot_id"),
    bot_name: optString(v.bot_name),
    reply: reqString(v.reply, "reply.reply"),
    plan: parsePlanSteps(v.plan),
    thought: optNonEmptyString(v.thought),
    narration: optNonEmptyString(v.narration),
    cancelled: v.cancelled === true ? true : undefined,
    synthesis: v.synthesis === true ? true : undefined,
  };
}

function parseBotRef(v: unknown): BotRef {
  if (!isRecord(v)) throw new Error("malformed response: bot entry");
  return {
    id: reqString(v.id, "bot.id"),
    name: reqString(v.name, "bot.name"),
    avatar_emoji: optString(v.avatar_emoji),
    avatar_variant:
      typeof v.avatar_variant === "string" ? v.avatar_variant : null,
    avatar_color:
      typeof v.avatar_color === "string" ? v.avatar_color : null,
  };
}

async function parseJsonBody(res: Response, path: string): Promise<unknown> {
  let body: unknown;
  try {
    body = (await res.json()) as unknown;
  } catch {
    throw new Error(`malformed response: ${path} did not return JSON`);
  }
  // NOTE: the body is already consumed above — extract the error from the
  // parsed JSON instead of re-reading the response (which would throw and
  // hide the real message behind a generic "HTTP 404 Not Found").
  if (!res.ok) {
    const msg =
      isRecord(body) && typeof body.error === "string"
        ? body.error
        : `HTTP ${res.status} ${res.statusText}`.trim();
    // 429 = the group's turn lock refusing a second concurrent turn:
    // surface it as the typed busy error (never a generic failure) so
    // the group view can switch into its busy presentation.
    if (res.status === 429) throw new AgentBusyError(msg);
    throw new Error(msg);
  }
  if (isRecord(body) && body.ok === false) {
    throw new Error(typeof body.error === "string" ? body.error : "request failed");
  }
  return body;
}

/* ------------------------------------------------------------- api helpers */

export async function getGroups(): Promise<BotGroup[]> {
  const res = await fetch(`${API_BASE}/api/bot-groups`, await authedInit());
  const body = await parseJsonBody(res, "GET /api/bot-groups");
  if (!isRecord(body) || !Array.isArray(body.groups)) {
    throw new Error("malformed response: GET /api/bot-groups");
  }
  return body.groups.map(parseGroup);
}

export async function getBotsRef(): Promise<BotRef[]> {
  const res = await fetch(`${API_BASE}/api/bots`, await authedInit());
  const body = await parseJsonBody(res, "GET /api/bots");
  if (!isRecord(body) || !Array.isArray(body.bots)) {
    throw new Error("malformed response: GET /api/bots");
  }
  return body.bots.map(parseBotRef);
}

/** Server error code refusing every mutating group call (group sunset). */
export const GROUP_READ_ONLY_ERROR = "group_read_only";

/**
 * True when `err` is the server's read-only refusal. parseJsonBody
 * surfaces the body's `error` string as the Error message, so the
 * code survives as the message; views translate it into the localized
 * read-only notice instead of showing the raw code.
 */
export function isGroupReadOnlyError(err: unknown): boolean {
  return err instanceof Error && err.message === GROUP_READ_ONLY_ERROR;
}

/** Outcome of continuing a group with one member bot (1:1 DM). */
export interface GroupContinueResult {
  session_id: string;
  bot_id: string;
  group_id: string;
  /** How much group context was carried into the DM (server-defined). */
  carried: unknown;
}

/**
 * Continue this group 1:1 with a member bot: the server opens (or
 * creates) the owner's DM session with that bot and seeds it with the
 * group's context. The caller navigates to the bot's DM with the
 * returned bot_id.
 */
export async function apiContinueWithBot(
  groupId: string,
  botId: string,
): Promise<GroupContinueResult> {
  const res = await fetch(
    `${API_BASE}/api/bot-groups/${encodeURIComponent(groupId)}/continue`,
    await authedInit({
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ bot_id: botId }),
    }),
  );
  const body = await parseJsonBody(res, "POST /api/bot-groups/:id/continue");
  if (!isRecord(body) || typeof body.session_id !== "string" || typeof body.bot_id !== "string") {
    throw new Error("malformed response: POST /api/bot-groups/:id/continue");
  }
  return {
    session_id: body.session_id,
    bot_id: body.bot_id,
    group_id: typeof body.group_id === "string" ? body.group_id : groupId,
    carried: body.carried,
  };
}

/** Hide (or unhide) a group: hidden groups leave the sidebar. */
export async function apiSetGroupHidden(groupId: string, hidden: boolean): Promise<void> {
  const res = await fetch(
    `${API_BASE}/api/bot-groups/${encodeURIComponent(groupId)}/hidden`,
    await authedInit({
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ hidden }),
    }),
  );
  await parseJsonBody(res, "POST /api/bot-groups/:id/hidden");
}

export async function apiGetGroupDetail(id: string): Promise<{ group: BotGroup; messages: GroupMessage[] }> {
  const res = await fetch(`${API_BASE}/api/bot-groups/${encodeURIComponent(id)}`, await authedInit());
  const body = await parseJsonBody(res, "GET /api/bot-groups/:id");
  if (!isRecord(body) || !isRecord(body.group) || !Array.isArray(body.messages)) {
    throw new Error("malformed response: GET /api/bot-groups/:id");
  }
  return { group: parseGroup(body.group), messages: body.messages.map(parseGroupMessage) };
}

export async function apiDeleteGroup(id: string): Promise<void> {
  const res = await fetch(`${API_BASE}/api/bot-groups/${encodeURIComponent(id)}`, await authedInit({
    method: "DELETE",
  }));
  await parseJsonBody(res, "DELETE /api/bot-groups/:id");
}

/** Wipe a group's message history server-side (the group itself stays). */
export async function apiClearGroupMessages(id: string): Promise<void> {
  const res = await fetch(`${API_BASE}/api/bot-groups/${encodeURIComponent(id)}/messages`, await authedInit({
    method: "DELETE",
  }));
  await parseJsonBody(res, "DELETE /api/bot-groups/:id/messages");
}

export async function apiAddBotToGroup(groupId: string, botId: string): Promise<BotGroup> {
  const res = await fetch(`${API_BASE}/api/bot-groups/${encodeURIComponent(groupId)}/bots`, await authedInit({
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ bot_id: botId }),
  }));
  const body = await parseJsonBody(res, "POST /api/bot-groups/:id/bots");
  if (!isRecord(body) || !isRecord(body.group)) {
    throw new Error("malformed response: POST /api/bot-groups/:id/bots");
  }
  return parseGroup(body.group);
}

export async function apiRemoveBotFromGroup(groupId: string, botId: string): Promise<BotGroup> {
  const res = await fetch(
    `${API_BASE}/api/bot-groups/${encodeURIComponent(groupId)}/bots/${encodeURIComponent(botId)}`,
    await authedInit({ method: "DELETE" }),
  );
  const body = await parseJsonBody(res, "DELETE /api/bot-groups/:id/bots/:bot_id");
  if (!isRecord(body) || !isRecord(body.group)) {
    throw new Error("malformed response: DELETE /api/bot-groups/:id/bots/:bot_id");
  }
  return parseGroup(body.group);
}

export async function apiSetGroupChief(groupId: string, botId: string): Promise<BotGroup> {
  const res = await fetch(
    `${API_BASE}/api/bot-groups/${encodeURIComponent(groupId)}/chief`,
    await authedInit({
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ bot_id: botId }),
    }),
  );
  const body = await parseJsonBody(res, "PUT /api/bot-groups/:id/chief");
  if (!isRecord(body) || !isRecord(body.group)) {
    throw new Error("malformed response: PUT /api/bot-groups/:id/chief");
  }
  return parseGroup(body.group);
}

/** One live status event from a streaming group turn. */
export interface GroupStreamStatus {
  phase: string;
  detail?: string;
  bot_id?: string;
  bot_name?: string;
}

/** The full outcome of a group message (streaming or plain). */
/**
 * A4-H3 reconcile: entries appended by a live turn carry fabricated
 * local ids — the message endpoint's reply JSON has no id (the
 * backend's `persist_reply` discards the persisted row it created),
 * but reactions and threading are keyed by the SERVER id. After a
 * turn settles, the caller refetches the group detail and this
 * helper swaps the server identity into the turn's tail: entries
 * from index `tailStart` are matched, in order, against the server
 * list on (bot_id, text) — or on `dm_id` for handoff cards, whose
 * local text is a rebuilt marker — and adopt the server's `id`,
 * `reply_to_id`, `created_at` and `reactions`. Client-only entries
 * (`stopped` partials) have no server counterpart and are skipped;
 * unmatched entries keep their local id until the next full load.
 * The server scan starts near the tail so an identical older message
 * cannot steal the match.
 */
export function adoptServerIds(
  local: GroupMessage[],
  server: GroupMessage[],
  tailStart: number,
): GroupMessage[] {
  if (tailStart < 0 || tailStart >= local.length || server.length === 0) {
    return local;
  }
  const out = [...local];
  let cursor = Math.max(
    0,
    server.length - (local.length - tailStart) - 4,
  );
  for (let i = tailStart; i < out.length; i++) {
    const entry = out[i];
    if (entry.stopped) continue;
    for (let j = cursor; j < server.length; j++) {
      const s = server[j];
      const match = entry.dm_id
        ? s.dm_id === entry.dm_id
        : s.bot_id === entry.bot_id && s.text === entry.text;
      if (match) {
        out[i] = {
          ...entry,
          id: s.id,
          reply_to_id: s.reply_to_id ?? entry.reply_to_id,
          created_at: s.created_at || entry.created_at,
          reactions: s.reactions,
        };
        cursor = j + 1;
        break;
      }
    }
  }
  return out;
}

export interface GroupMessageResult {
  replies: GroupReply[];
  /** The chief's consolidated final answer (chief flow only). */
  chief?: GroupReply;
  /** Bot-to-bot DMs created during this turn. */
  newDms: BotDM[];
  /** True when the chief delegated to specialists this turn. */
  delegated?: boolean;
}

export function parseGroupMessageResult(body: unknown): GroupMessageResult {
  if (!isRecord(body) || !Array.isArray(body.replies)) {
    throw new Error("malformed response: POST /api/bot-groups/:id/message");
  }
  const delegated = body.delegated === true ? true : undefined;
  const chief: GroupReply | undefined =
    typeof body.chief_reply === "string" &&
    typeof body.chief_id === "string" &&
    typeof body.chief_name === "string"
      ? {
          bot_id: body.chief_id,
          bot_name: body.chief_name,
          reply: body.chief_reply,
          // A delegated chief turn ends in a synthesis answer, so the
          // live result carries the same marker the persisted message
          // will have after reload.
          synthesis: delegated,
        }
      : undefined;
  return {
    // Cancelled entries are control markers for stopped turns, not
    // messages — never render them as (empty) bubbles.
    replies: body.replies.map(parseGroupReply).filter((r) => !r.cancelled),
    chief,
    newDms: Array.isArray(body.new_dms) ? (body.new_dms as BotDM[]) : [],
    delegated,
  };
}

/**
 * Send a group message with live streaming: per-bot phases and tokens
 * arrive through `onStatus` (tagged with the acting bot), then the
 * promise resolves with the full result. Falls back to the plain
 * JSON response when the server does not stream.
 */
export async function apiMessageGroupStream(
  groupId: string,
  text: string,
  fromBotId: string | undefined,
  onStatus: (s: GroupStreamStatus) => void,
  images?: { mime: string; data_base64: string; name?: string }[],
  replyToId?: string,
): Promise<GroupMessageResult> {
  const payload: Record<string, unknown> = { text };
  if (fromBotId) payload.from_bot_id = fromBotId;
  if (images && images.length > 0) payload.images = images;
  if (replyToId) payload.reply_to_id = replyToId;
  const res = await fetch(`${API_BASE}/api/bot-groups/${encodeURIComponent(groupId)}/message`, await authedInit({
    method: "POST",
    headers: { "Content-Type": "application/json", Accept: "text/event-stream" },
    body: JSON.stringify(payload),
  }));
  if (!res.ok) {
    const body = await parseJsonBody(res, "POST /api/bot-groups/:id/message");
    throw new Error(
      isRecord(body) && typeof body.error === "string" ? body.error : `group message failed (${res.status})`,
    );
  }
  if (!(res.headers.get("content-type") ?? "").includes("text/event-stream") || !res.body) {
    return parseGroupMessageResult(await parseJsonBody(res, "POST /api/bot-groups/:id/message"));
  }
  const reader = res.body.getReader();
  const decoder = new TextDecoder();
  let buffer = "";
  let eventName = "";
  let dataLines: string[] = [];
  let result: GroupMessageResult | null = null;
  const dispatch = (): void => {
    const raw = dataLines.join("\n");
    dataLines = [];
    const name = eventName;
    eventName = "";
    if (!name || !raw) return;
    let data: unknown;
    try {
      data = JSON.parse(raw) as unknown;
    } catch {
      return;
    }
    if (name === "status" && isRecord(data) && typeof data.phase === "string") {
      onStatus({
        phase: data.phase,
        detail: typeof data.detail === "string" ? data.detail : undefined,
        bot_id: typeof data.bot_id === "string" ? data.bot_id : undefined,
        bot_name: typeof data.bot_name === "string" ? data.bot_name : undefined,
      });
    } else if (name === "result") {
      result = parseGroupMessageResult(data);
    } else if (name === "error") {
      throw new Error(isRecord(data) && typeof data.error === "string" ? data.error : "agent error");
    }
  };
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    buffer += decoder.decode(value, { stream: true });
    const lines = buffer.split("\n");
    buffer = lines.pop() ?? "";
    for (const rawLine of lines) {
      const line = rawLine.endsWith("\r") ? rawLine.slice(0, -1) : rawLine;
      if (line === "") dispatch();
      else if (line.startsWith("event:")) eventName = line.slice(6).trim();
      else if (line.startsWith("data:")) dataLines.push(line.startsWith("data: ") ? line.slice(6) : line.slice(5));
    }
  }
  dispatch();
  if (!result) throw new Error("group stream ended without a result");
  return result;
}

export async function apiMessageGroup(groupId: string, text: string, fromBotId?: string): Promise<GroupReply[]> {
  const res = await fetch(`${API_BASE}/api/bot-groups/${encodeURIComponent(groupId)}/message`, await authedInit({
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(fromBotId ? { text, from_bot_id: fromBotId } : { text }),
  }));
  const body = await parseJsonBody(res, "POST /api/bot-groups/:id/message");
  if (!isRecord(body) || !Array.isArray(body.replies)) {
    throw new Error("malformed response: POST /api/bot-groups/:id/message");
  }
  return body.replies.map(parseGroupReply).filter((r) => !r.cancelled);
}

export async function apiToggleReaction(
  groupId: string,
  messageId: string,
  emoji: string,
): Promise<MessageReaction[]> {
  const res = await fetch(
    `${API_BASE}/api/bot-groups/${encodeURIComponent(groupId)}/messages/${encodeURIComponent(messageId)}/reactions`,
    await authedInit({
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ emoji }),
    }),
  );
  const body = await parseJsonBody(res, "POST /api/bot-groups/:id/messages/:msg_id/reactions");
  if (!isRecord(body) || !Array.isArray(body.reactions)) {
    throw new Error("malformed response: POST /api/bot-groups/:id/messages/:msg_id/reactions");
  }
  return body.reactions.map(parseReaction);
}

/**
 * One bot-to-bot DM record (async DM).
 */
export interface BotDM {
  id: string;
  group_id: string | null;
  from_bot_id: string;
  from_bot_name: string;
  to_bot_id: string;
  to_bot_name: string;
  task: string;
  context: string;
  reply: string | null;
  status: "pending" | "replied" | "timeout" | "failed";
  depth: number;
  reply_to_msg_id: string | null;
  created_at: number;
}

/**
 * List DMs for a group (`GET /api/bot-groups/:id/dms`), oldest first.
 */
export async function apiGetGroupDms(groupId: string): Promise<BotDM[]> {
  const res = await fetch(
    `${API_BASE}/api/bot-groups/${encodeURIComponent(groupId)}/dms`,
    await authedInit(),
  );
  const body = await parseJsonBody(res, "GET /api/bot-groups/:id/dms");
  if (!isRecord(body) || !Array.isArray(body.dms)) {
    throw new Error("malformed response: GET /api/bot-groups/:id/dms");
  }
  return body.dms as BotDM[];
}

/**
 * Find `@name` mentions of group members in `text` (case-insensitive).
 * Returns the matched members in order of first mention, deduplicated.
 * Used for the typing indicator ("X is replying…").
 */
export function findMentions(text: string, members: BotRef[]): BotRef[] {
  if (!text.includes("@") || members.length === 0) return [];
  const sorted = [...members].sort((a, b) => b.name.length - a.name.length);
  // Escape regex chars in names.
  const alt = sorted.map((m) => m.name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join("|");
  if (!alt) return [];
  const re = new RegExp(`(?:^|[\\s(\\["'@])@(${alt})\\b`, "giu");
  const seen = new Set<string>();
  const out: BotRef[] = [];
  for (const m of text.matchAll(re)) {
    const name = m[1];
    const member = sorted.find((x) => x.name.toLowerCase() === name.toLowerCase());
    if (member && !seen.has(member.id)) {
      seen.add(member.id);
      out.push(member);
    }
  }
  return out;
}

/* ------------------------------------------------------- preview mapping */

/** Backend placeholder persisted for an image-only group message. */
const PHOTO_PLACEHOLDER = "[đính kèm hình ảnh]";

/**
 * Plain-text cleanup shared by normal and DM previews (§5.3): newlines
 * collapse to single spaces and `**` bold markers are stripped. Nothing
 * else is stripped and the text is never truncated in JS — the sidebar
 * CSS ellipsis handles overflow.
 */
function cleanPreviewText(raw: string): string {
  return raw
    .replace(/\r?\n/g, " ")
    .replace(/\*\*/g, "")
    .replace(/\s+/g, " ")
    .trim();
}

/**
 * Build a display preview from a raw last message. Returns null when
 * there is nothing displayable (blank text, or a DM marker with no
 * route) — callers render a member-based fallback instead.
 */
function previewFromParts(
  groupId: string,
  botId: string,
  botName: string,
  text: string,
  createdAt: string,
): GroupPreview | null {
  // Image-only message: keep the raw text; GroupRow renders the
  // localized sidebar.photoPreview label for kind "photo".
  if (text.trim() === PHOTO_PLACEHOLDER) {
    return {
      groupId,
      text,
      created_at: createdAt,
      kind: "photo",
      bot_id: botId,
      bot_name: botName,
    };
  }
  // DM handoff marker — reuse DmHandoffCard's two strip regexes so the
  // sidebar and the transcript card read identically: drop the
  // "[dm:<id>]" marker, then the "💬 Private DM (depth N):" prefix, and
  // take the route from bot_name ("🤖 Coder → Writer").
  if (botId === "__dm__" || text.startsWith("[dm:")) {
    const stripped = text
      .replace(/^\[dm:[^\]]+\]\s*/, "")
      .replace(/^\s*(?:💬\s*)?Private DM \(depth \d+\):\s*/i, "");
    const task = cleanPreviewText(stripped);
    const route = botName.replace(/^🤖\s*/, "").trim();
    if (!route) return null;
    return {
      groupId,
      text: task ? `${route}: ${task}` : route,
      created_at: createdAt,
      kind: "dm",
      bot_id: botId,
      bot_name: botName,
    };
  }
  const cleaned = cleanPreviewText(text);
  if (!cleaned) return null;
  return {
    groupId,
    text: cleaned,
    created_at: createdAt,
    kind: "text",
    bot_id: botId,
    bot_name: botName,
  };
}

/**
 * Map thuần, không I/O: BotGroup (đã parse) → preview cho sidebar.
 * Returns null when the group carries no last message (`null` or
 * `undefined`) or its text normalizes to nothing.
 */
export function previewFromGroup(group: BotGroup): GroupPreview | null {
  const last = group.last_message;
  if (last === null || last === undefined) return null;
  return previewFromParts(
    group.id,
    last.bot_id,
    last.bot_name,
    last.text,
    last.created_at,
  );
}

/**
 * Value equality for the group fields a sidebar row actually renders
 * (F7, perf-sidebar-audit). `last_message` is deliberately excluded:
 * previews flow through the preview map, whose own reconciliation
 * below handles their identity — a group whose only change is a new
 * last message keeps its object and lets the preview prop drive the
 * row's re-render.
 */
export function sameGroupValue(a: BotGroup, b: BotGroup): boolean {
  return (
    a.id === b.id &&
    a.name === b.name &&
    a.chief_bot_id === b.chief_bot_id &&
    a.created_at === b.created_at &&
    (a.hidden === true) === (b.hidden === true) &&
    a.bot_ids.length === b.bot_ids.length &&
    a.bot_ids.every((id, i) => id === b.bot_ids[i])
  );
}

/**
 * F7: keep the previous object for every group unchanged by value, so
 * memoized rows skip re-rendering after a reload that changed nothing
 * for them. New or changed groups take the fresh object; order follows
 * `next`.
 */
export function reconcileGroups(prev: BotGroup[], next: BotGroup[]): BotGroup[] {
  const byId = new Map(prev.map((g) => [g.id, g]));
  return next.map((g) => {
    const p = byId.get(g.id);
    return p && sameGroupValue(p, g) ? p : g;
  });
}

/** F7, preview twin of reconcileGroups (same identity contract). */
export function reconcilePreviews(
  prev: Record<string, GroupPreview>,
  next: Record<string, GroupPreview>,
): Record<string, GroupPreview> {
  const out: Record<string, GroupPreview> = {};
  for (const [id, pv] of Object.entries(next)) {
    const p = prev[id];
    out[id] =
      p &&
      p.groupId === pv.groupId &&
      p.text === pv.text &&
      p.created_at === pv.created_at &&
      p.kind === pv.kind &&
      p.bot_id === pv.bot_id &&
      p.bot_name === pv.bot_name
        ? p
        : pv;
  }
  return out;
}

/**
 * LEGACY fallback for backends that predate `last_message` (§4.4 of the
 * preview design). Fetches full detail — never call per-group when the
 * list response already carries `last_message`. Only invoked when the
 * field is absent (`undefined`); a present `null` never triggers it.
 * Removal condition: delete this function and its App.tsx branch once
 * no pre-feature backend is supported anymore (a release containing
 * both sides has shipped).
 */
export async function getGroupPreviewLegacy(
  groupId: string,
): Promise<GroupPreview | null> {
  try {
    const { messages } = await apiGetGroupDetail(groupId);
    if (messages.length === 0) return null;
    const last = messages[messages.length - 1];
    return previewFromParts(
      groupId,
      last.bot_id,
      last.bot_name,
      last.text,
      last.created_at,
    );
  } catch {
    return null;
  }
}
