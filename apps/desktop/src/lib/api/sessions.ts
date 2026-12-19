import { type Session } from "../types";
import {
  isRecord,
  reqString,
  nullableString,
  getJson,
  sendJson,
  parseOptionalDigestString,
  isFiniteNumber,
  parseStringList,
} from "./http";
import { parseSessionPlanResponse } from "../planState";

function parseSessions(v: unknown): Session[] {
  if (!isRecord(v) || !Array.isArray(v.sessions)) throw new Error('malformed response: /api/sessions');
  return v.sessions.map((s: unknown) => {
    if (!isRecord(s)) throw new Error('malformed response: session entry');
    return {
      id: reqString(s.id, 'session.id'),
      title: nullableString(s.title, 'session.title'),
      updated_at: nullableString(s.updated_at, 'session.updated_at'),
      message_count: typeof s.message_count === 'number' ? s.message_count : 0,
    };
  });
}

export function listSessions(): Promise<Session[]> { return getJson('/api/sessions', parseSessions); }

export interface SessionMessage {
  id: number;
  role: string;
  content: string;
  created_at: number;
}

function parseSessionMessages(v: unknown): SessionMessage[] {
  if (!isRecord(v) || !Array.isArray(v.messages)) return [];
  return v.messages
    .filter(isRecord)
    .map((m) => ({
      id: typeof m.id === "number" ? m.id : 0,
      role: typeof m.role === "string" ? m.role : "user",
      content: typeof m.content === "string" ? m.content : "",
      created_at: typeof m.created_at === "number" ? m.created_at : 0,
    }))
    .filter((m) => m.content.length > 0);
}

/** The agent's current plan for a session (update_plan), if any. */
/** All combo definitions (Settings → Plugins → Combos). */
export function getCombos(): Promise<import("../types").ComboDef[]> {
  return getJson(`/api/combos`, (v) => {
    if (!isRecord(v) || !Array.isArray(v.combos)) return [];
    return v.combos.filter(isRecord).map((c) => ({
      name: typeof c.name === "string" ? c.name : "",
      members: Array.isArray(c.members)
        ? c.members.filter((m): m is string => typeof m === "string")
        : [],
      strategy: typeof c.strategy === "string" ? c.strategy : "",
    }));
  });
}

/** Replace the whole combo set. Rejects with the backend's message. */
export function saveCombos(combos: import("../types").ComboDef[]): Promise<void> {
  return sendJson("PUT", "/api/combos", () => undefined, { combos });
}

export function getSessionPlan(sessionId: string): Promise<import("../types").PlanStep[] | null> {
  // The shared parser keeps every status in the PlanStep union —
  // the previous inline mapper whitelisted only in_progress/done and
  // silently rewrote "blocked" steps to "pending" on restore.
  return getJson(`/api/plans/${encodeURIComponent(sessionId)}`, parseSessionPlanResponse);
}

/** Load persisted history for a session (e.g. `botmsg_<bot_id>`). */
export function getSessionMessages(sessionId: string): Promise<SessionMessage[]> {
  return getJson(`/api/sessions/${encodeURIComponent(sessionId)}/messages`, parseSessionMessages);
}

/* ---------------- Last-turn digest (Q4 follow-up, C-G2) ----------------- */

/**
 * One browser action from a turn's digest (core `BrowserActionDigest`,
 * Q4 F5): metadata only — the target is a URL or an element
 * fingerprint, never typed text or snapshot content. `target`,
 * `duration_ms` and `correlation_id` are absent on the wire when the
 * core could not know them, and parse to `null` here.
 */
export interface BrowserActionDigest {
  tool: string;
  method: string;
  target: string | null;
  outcome: string;
  duration_ms: number | null;
  correlation_id: string | null;
}

/**
 * The evidence digest of one agent turn (core `TurnDigest`): what the
 * turn actually did, extracted mechanically from its recorded
 * trajectory. `browser_actions` is absent on the wire when the turn
 * made none and parses to an empty list here.
 */
export interface TurnDigest {
  session_id: string;
  ts: number;
  success: boolean;
  stop_reason: string;
  steps: number;
  tools_used: { name: string; count: number }[];
  files_touched: string[];
  urls_fetched: string[];
  errors: string[];
  subagents: number;
  browser_actions: BrowserActionDigest[];
}

function parseBrowserActionDigest(v: unknown): BrowserActionDigest {
  if (!isRecord(v)) throw new Error('malformed response: browser action entry');
  return {
    tool: reqString(v.tool, 'browser_action.tool'),
    method: reqString(v.method, 'browser_action.method'),
    target: parseOptionalDigestString(v.target),
    outcome: reqString(v.outcome, 'browser_action.outcome'),
    duration_ms: isFiniteNumber(v.duration_ms) ? v.duration_ms : null,
    correlation_id: parseOptionalDigestString(v.correlation_id),
  };
}

/** Parse `GET /api/sessions/{id}/last-turn` → the digest, or `null`
 * when no agent turn has been recorded for the session yet. */
export function parseLastTurnDigest(v: unknown): TurnDigest | null {
  if (!isRecord(v)) throw new Error('malformed response: /api/sessions/:id/last-turn');
  if (v.digest === null || v.digest === undefined) return null;
  if (!isRecord(v.digest)) throw new Error('malformed response: last-turn digest');
  const d = v.digest;
  return {
    session_id: reqString(d.session_id, 'digest.session_id'),
    ts: isFiniteNumber(d.ts) ? d.ts : 0,
    success: d.success === true,
    stop_reason: typeof d.stop_reason === 'string' ? d.stop_reason : '',
    steps: isFiniteNumber(d.steps) ? d.steps : 0,
    tools_used: Array.isArray(d.tools_used)
      ? d.tools_used.filter(isRecord).map((u) => ({
          name: typeof u.name === 'string' ? u.name : '',
          count: isFiniteNumber(u.count) ? u.count : 0,
        }))
      : [],
    files_touched: parseStringList(d.files_touched),
    urls_fetched: parseStringList(d.urls_fetched),
    errors: parseStringList(d.errors),
    subagents: isFiniteNumber(d.subagents) ? d.subagents : 0,
    browser_actions: Array.isArray(d.browser_actions)
      ? d.browser_actions.map(parseBrowserActionDigest)
      : [],
  };
}

/**
 * The most recent agent turn's digest for a session. Resolves `null`
 * when the session has no recorded agent turn (chitchat fast-path
 * turns record none). Auxiliary evidence — callers treat failures as
 * "no digest", never as a chat error.
 */
export function getLastTurnDigest(sessionId: string): Promise<TurnDigest | null> {
  return getJson(`/api/sessions/${encodeURIComponent(sessionId)}/last-turn`, parseLastTurnDigest);
}

/* ---------------- Per-message feedback (like / dislike) ----------------- */

/** One viewer's verdict on a message. The backend has no "clear": re-posting replaces. */
export type MessageFeedbackValue = 'like' | 'dislike';

function parseMessageFeedback(v: unknown): MessageFeedbackValue | null {
  if (!isRecord(v) || !isRecord(v.feedback)) {
    throw new Error('malformed response: /api/messages/:id/feedback');
  }
  const value = v.feedback.value;
  if (value === null || value === undefined) return null;
  if (value === 'like' || value === 'dislike') return value;
  throw new Error('malformed response: feedback.value must be "like", "dislike" or null');
}

/**
 * Current feedback for one message: GET /api/messages/:id/feedback →
 * `{ok: true, feedback: {message_id, value, updated_at}}`, where `value`
 * is null when the message has no feedback yet. Feedback is keyed by
 * the message id exactly as given (DM and group ids both work).
 */
export function getMessageFeedback(messageId: string): Promise<MessageFeedbackValue | null> {
  return getJson(`/api/messages/${encodeURIComponent(messageId)}/feedback`, parseMessageFeedback);
}

/**
 * Store (or replace) the feedback verdict for one message:
 * POST /api/messages/:id/feedback with `{value}`. There is no delete —
 * posting the other value is how a verdict changes.
 */
export function postMessageFeedback(messageId: string, value: MessageFeedbackValue): Promise<void> {
  return sendJson('POST', `/api/messages/${encodeURIComponent(messageId)}/feedback`, () => undefined, { value });
}

/** Compact a session: LLM summarizes history, replaces it with the summary. */
export function compactSession(sessionId: string): Promise<{ ok: boolean; summary?: string; reason?: string }> {
  return sendJson('POST', `/api/sessions/${encodeURIComponent(sessionId)}/compact`, (v) => {
    if (!isRecord(v)) throw new Error("malformed response");
    return {
      ok: v.ok === true,
      summary: typeof v.summary === "string" ? v.summary : undefined,
      reason: typeof v.reason === "string" ? v.reason : undefined,
    };
  });
}
