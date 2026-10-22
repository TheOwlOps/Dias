/**
 * botGroups.ts — shared API client for bot groups.
 *
 * Extracted from components/BotGroupManager.tsx so both the sidebar list
 * and the full-page GroupChatView can share one implementation.
 *
 * Endpoints (backed by the gateway bot-groups routes):
 *   POST   /api/bot-groups               {name, bot_ids[]} -> 201 {ok, group}
 *   GET    /api/bot-groups               -> {groups: [...], count}
 *   GET    /api/bot-groups/:id           -> {ok, group, messages: [...]}
 *   DELETE /api/bot-groups/:id           -> {ok: true}
 *   POST   /api/bot-groups/:id/bots      {bot_id} -> {ok, group}
 *   DELETE /api/bot-groups/:id/bots/:bot -> {ok, group}
 *   POST   /api/bot-groups/:id/message   {text, from_bot_id?} -> {ok, replies: [...]}
 *
 * All responses are validated at runtime (unknown + narrowing); malformed
 * shapes throw instead of rendering garbage.
 */
import { API_BASE } from "./api";
import type { PlanStep } from "./types";

/* ------------------------------------------------------------------ types */

/** One bot group. */
export interface BotGroup {
  id: string;
  name: string;
  bot_ids: string[];
  chief_bot_id?: string | null;
  created_at: string;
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
  /** Plan steps of the turn that produced this message (persisted). */
  plan?: PlanStep[];
  /** Tail of the bot's reasoning for this turn (persisted). */
  thought?: string;
  /** Sealed pre-tool narration segments of this turn (persisted). */
  narration?: string;
  /** True when this is the chief's consolidated synthesis answer. */
  synthesis?: boolean;
  /** DM conversation id, present only on DM-handoff messages. */
  dm_id?: string;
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

/** Last-message preview for a sidebar group row. */
export interface GroupPreview {
  groupId: string;
  text: string;
  created_at: string;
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
    steps.push({ text: entry.text, status });
  }
  return steps.length > 0 ? steps : undefined;
}

export function parseGroup(v: unknown): BotGroup {
  if (!isRecord(v)) throw new Error("malformed response: bot group entry");
  return {
    id: reqString(v.id, "group.id"),
    name: reqString(v.name, "group.name"),
    bot_ids: stringList(v.bot_ids),
    chief_bot_id: typeof v.chief_bot_id === "string" ? v.chief_bot_id : null,
    created_at: optString(v.created_at),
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

export function parseGroupMessage(v: unknown): GroupMessage {
  if (!isRecord(v)) throw new Error("malformed response: group message entry");
  return {
    id: reqString(v.id, "message.id"),
    bot_id: optString(v.bot_id),
    bot_name: optString(v.bot_name),
    text: reqString(v.text, "message.text"),
    created_at: optString(v.created_at),
    reactions: Array.isArray(v.reactions) ? v.reactions.map(parseReaction) : [],
    images: Array.isArray(v.images)
      ? v.images.filter((x): x is string => typeof x === "string")
      : undefined,
    plan: parsePlanSteps(v.plan),
    thought: optNonEmptyString(v.thought),
    narration: optNonEmptyString(v.narration),
    synthesis: v.synthesis === true ? true : undefined,
    dm_id: optNonEmptyString(v.dm_id),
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
    throw new Error(msg);
  }
  if (isRecord(body) && body.ok === false) {
    throw new Error(typeof body.error === "string" ? body.error : "request failed");
  }
  return body;
}

/* ------------------------------------------------------------- api helpers */

export async function getGroups(): Promise<BotGroup[]> {
  const res = await fetch(`${API_BASE}/api/bot-groups`);
  const body = await parseJsonBody(res, "GET /api/bot-groups");
  if (!isRecord(body) || !Array.isArray(body.groups)) {
    throw new Error("malformed response: GET /api/bot-groups");
  }
  return body.groups.map(parseGroup);
}

export async function getBotsRef(): Promise<BotRef[]> {
  const res = await fetch(`${API_BASE}/api/bots`);
  const body = await parseJsonBody(res, "GET /api/bots");
  if (!isRecord(body) || !Array.isArray(body.bots)) {
    throw new Error("malformed response: GET /api/bots");
  }
  return body.bots.map(parseBotRef);
}

export async function apiCreateGroup(name: string, botIds: string[]): Promise<BotGroup> {
  const res = await fetch(`${API_BASE}/api/bot-groups`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ name, bot_ids: botIds }),
  });
  const body = await parseJsonBody(res, "POST /api/bot-groups");
  if (!isRecord(body) || !isRecord(body.group)) {
    throw new Error("malformed response: POST /api/bot-groups");
  }
  return parseGroup(body.group);
}

export async function apiGetGroupDetail(id: string): Promise<{ group: BotGroup; messages: GroupMessage[] }> {
  const res = await fetch(`${API_BASE}/api/bot-groups/${encodeURIComponent(id)}`);
  const body = await parseJsonBody(res, "GET /api/bot-groups/:id");
  if (!isRecord(body) || !isRecord(body.group) || !Array.isArray(body.messages)) {
    throw new Error("malformed response: GET /api/bot-groups/:id");
  }
  return { group: parseGroup(body.group), messages: body.messages.map(parseGroupMessage) };
}

export async function apiDeleteGroup(id: string): Promise<void> {
  const res = await fetch(`${API_BASE}/api/bot-groups/${encodeURIComponent(id)}`, {
    method: "DELETE",
  });
  await parseJsonBody(res, "DELETE /api/bot-groups/:id");
}

/** Wipe a group's message history server-side (the group itself stays). */
export async function apiClearGroupMessages(id: string): Promise<void> {
  const res = await fetch(`${API_BASE}/api/bot-groups/${encodeURIComponent(id)}/messages`, {
    method: "DELETE",
  });
  await parseJsonBody(res, "DELETE /api/bot-groups/:id/messages");
}

export async function apiAddBotToGroup(groupId: string, botId: string): Promise<BotGroup> {
  const res = await fetch(`${API_BASE}/api/bot-groups/${encodeURIComponent(groupId)}/bots`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ bot_id: botId }),
  });
  const body = await parseJsonBody(res, "POST /api/bot-groups/:id/bots");
  if (!isRecord(body) || !isRecord(body.group)) {
    throw new Error("malformed response: POST /api/bot-groups/:id/bots");
  }
  return parseGroup(body.group);
}

export async function apiRemoveBotFromGroup(groupId: string, botId: string): Promise<BotGroup> {
  const res = await fetch(
    `${API_BASE}/api/bot-groups/${encodeURIComponent(groupId)}/bots/${encodeURIComponent(botId)}`,
    { method: "DELETE" },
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
    {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ bot_id: botId }),
    },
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
    replies: body.replies.map(parseGroupReply),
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
  images?: { mime: string; data_base64: string }[],
): Promise<GroupMessageResult> {
  const payload: Record<string, unknown> = { text };
  if (fromBotId) payload.from_bot_id = fromBotId;
  if (images && images.length > 0) payload.images = images;
  const res = await fetch(`${API_BASE}/api/bot-groups/${encodeURIComponent(groupId)}/message`, {
    method: "POST",
    headers: { "Content-Type": "application/json", Accept: "text/event-stream" },
    body: JSON.stringify(payload),
  });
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
  const res = await fetch(`${API_BASE}/api/bot-groups/${encodeURIComponent(groupId)}/message`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(fromBotId ? { text, from_bot_id: fromBotId } : { text }),
  });
  const body = await parseJsonBody(res, "POST /api/bot-groups/:id/message");
  if (!isRecord(body) || !Array.isArray(body.replies)) {
    throw new Error("malformed response: POST /api/bot-groups/:id/message");
  }
  return body.replies.map(parseGroupReply);
}

export async function apiToggleReaction(
  groupId: string,
  messageId: string,
  emoji: string,
): Promise<MessageReaction[]> {
  const res = await fetch(
    `${API_BASE}/api/bot-groups/${encodeURIComponent(groupId)}/messages/${encodeURIComponent(messageId)}/reactions`,
    {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ emoji }),
    },
  );
  const body = await parseJsonBody(res, "POST /api/bot-groups/:id/messages/:msg_id/reactions");
  if (!isRecord(body) || !Array.isArray(body.reactions)) {
    throw new Error("malformed response: POST /api/bot-groups/:id/messages/:msg_id/reactions");
  }
  return body.reactions.map(parseReaction);
}

/**
 * One bot-to-bot DM record (Grok Bot style async DM).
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
  );
  const body = await parseJsonBody(res, "GET /api/bot-groups/:id/dms");
  if (!isRecord(body) || !Array.isArray(body.dms)) {
    throw new Error("malformed response: GET /api/bot-groups/:id/dms");
  }
  return body.dms as BotDM[];
}

/**
 * List global DMs (`GET /api/bot-dms`) — the DM inbox for DMs where the
 * bots share no group. Oldest first.
 */
export async function apiGetGlobalDms(): Promise<BotDM[]> {
  const res = await fetch(`${API_BASE}/api/bot-dms`);
  const body = await parseJsonBody(res, "GET /api/bot-dms");
  if (!isRecord(body) || !Array.isArray(body.dms)) {
    throw new Error("malformed response: GET /api/bot-dms");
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

/**
 * Last-message preview for one group. Returns null when the group has no
 * messages or the detail fetch fails — callers render a member-based
 * fallback instead.
 */
export async function getGroupPreview(groupId: string): Promise<GroupPreview | null> {
  try {
    const { messages } = await apiGetGroupDetail(groupId);
    if (messages.length === 0) return null;
    const last = messages[messages.length - 1];
    return { groupId, text: last.text, created_at: last.created_at };
  } catch {
    return null;
  }
}
