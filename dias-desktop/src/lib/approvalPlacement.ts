/**
 * Wave 4 — transcript placement for approval pendings and routine
 * drafts. Pure derivation: given the DISPLAYED transcript (messages in
 * render order) and server state (pendings / drafts), decide where
 * each card renders in the flow. No placement is ever stored in UI
 * state — it is re-derived on every render from the server's pending
 * list + the linkage the pending itself carries, so it survives
 * scroll-back, bot switching and a full app restart (pendings and
 * drafts are server state).
 *
 * Pending anchoring rule. A broker/consent pending carries
 * `session_id` + `created_at` (epoch seconds). Core serializes turns
 * per session: `routes/chat.rs` takes the session turn lock (429 on a
 * concurrent turn) BEFORE appending the user message, and the
 * assistant reply is appended only after the turn settles — so while
 * a turn is parked, the user message that opened it is the LAST user
 * message with `created_at <= pending.created_at`, and no later user
 * message can exist in that session until the pending is decided.
 * Therefore:
 * - pending.session_id === displayed session AND such a user message
 *   exists → the card renders immediately after that message;
 * - anything else (channel-/routine-/ticket-born pendings, legacy
 *   gate pendings with no session at all, or a turn no longer in this
 *   transcript) → the card renders in-flow at the current end of the
 *   transcript.
 *
 * Draft anchoring uses the stricter SPAN rule: a draft is staged by a
 * tool call inside a turn, but drafts are listed per-bot with no
 * session, so a draft only anchors to a user message when its
 * created_at falls inside that turn's span — after the user message
 * and not after the FOLLOWING message was already written (a draft
 * staged by a channel turn must not glue itself to an unrelated DM
 * turn that merely happens to precede it).
 */

/**
 * The bot-less turn identity core stamps on broker/consent pendings
 * born from `/api/chat` turns with no bot ("main chat"): TurnRequest
 * carries bot_id None and ApprovalGatePolicy::identity() falls back
 * to the literal "main" (braining/dias-core/src/server/approvals.rs).
 * Real bot ids are generated as `bot_<epoch>_<n>` — never "main" —
 * so this id can never belong to a roster bot.
 */
export const MAIN_CHAT_BOT_ID = "main";

/**
 * The ORPHAN bucket (Wave 4 finisher, review F1): a pending/ticket
 * whose bot can never own a DM surface —
 * - bot_id null (legacy gate pendings, bot-less by construction), or
 * - bot_id "main" (bot-less main-chat turns), or
 * - a bot_id absent from the current roster (the bot was deleted
 *   while the decision was parked; its DM no longer exists).
 * `rosterBotIds === null` means the roster is not known yet: only
 * the definitional orphans (null / "main") qualify then — an unknown
 * id stays strict-scoped until the roster lands, so a real bot's
 * pending can never leak into another bot's DM during load.
 */
export function isOrphanBotId(
  botId: string | null,
  rosterBotIds: ReadonlySet<string> | null,
): boolean {
  if (botId === null) return true;
  if (botId === MAIN_CHAT_BOT_ID) return true;
  if (rosterBotIds === null) return false;
  return !rosterBotIds.has(botId);
}

/**
 * DM visibility for one pending/ticket: it renders in the open DM
 * when it belongs to that bot, or when it is an orphan (above) — in
 * which case it lands at the transcript end of whichever DM is open
 * (its session never matches the open DM's session, so
 * `placePendings` derives at-end placement for it). A pending of
 * another EXISTING bot stays visible only in that bot's own DM.
 */
export function pendingVisibleInDm(
  pendingBotId: string | null,
  currentBotId: string | null,
  rosterBotIds: ReadonlySet<string> | null,
): boolean {
  if (pendingBotId === currentBotId) return true;
  return isOrphanBotId(pendingBotId, rosterBotIds);
}

export interface TranscriptMessageLike {
  id: string;
  role: string;
  /** Milliseconds since epoch (ChatView's message `ts`). */
  ts: number;
}

export interface PendingPlacement<T> {
  /** message id -> items rendering immediately after that message,
   *  in created_at order. */
  byMessage: Map<string, T[]>;
  /** Items rendering in-flow at the current end of the transcript,
   *  in created_at order. */
  atEnd: T[];
}

function lastUserIndexAtOrBefore(
  messages: readonly TranscriptMessageLike[],
  createdAtSecs: number,
): number {
  let idx = -1;
  for (let i = 0; i < messages.length; i++) {
    const m = messages[i];
    if (m.role !== "user") continue;
    if (Math.floor(m.ts / 1000) <= createdAtSecs) idx = i;
  }
  return idx;
}

/** Place broker/consent pendings (anything carrying the approvals
 *  snapshot's session_id/created_at linkage). */
export function placePendings<T extends { session_id: string | null; created_at: number }>(
  messages: readonly TranscriptMessageLike[],
  sessionId: string,
  pendings: readonly T[],
): PendingPlacement<T> {
  const byMessage = new Map<string, T[]>();
  const atEnd: T[] = [];
  const sorted = [...pendings].sort((a, b) => a.created_at - b.created_at);
  for (const p of sorted) {
    let anchored: string | null = null;
    if (p.session_id !== null && p.session_id === sessionId && sessionId !== "") {
      const idx = lastUserIndexAtOrBefore(messages, p.created_at);
      if (idx >= 0) anchored = messages[idx].id;
    }
    if (anchored !== null) {
      const list = byMessage.get(anchored) ?? [];
      list.push(p);
      byMessage.set(anchored, list);
    } else {
      atEnd.push(p);
    }
  }
  return { byMessage, atEnd };
}

/** Place routine drafts (created_at only — the span rule above). */
export function placeByTurnSpan<T extends { created_at: number }>(
  messages: readonly TranscriptMessageLike[],
  items: readonly T[],
): PendingPlacement<T> {
  const byMessage = new Map<string, T[]>();
  const atEnd: T[] = [];
  const sorted = [...items].sort((a, b) => a.created_at - b.created_at);
  for (const item of sorted) {
    let anchored: string | null = null;
    const idx = lastUserIndexAtOrBefore(messages, item.created_at);
    if (idx >= 0) {
      const next = messages[idx + 1];
      // The following message must not already have existed when the
      // item was staged: it is either absent (the turn is still the
      // latest) or the reply that landed at/after staging time.
      if (!next || Math.floor(next.ts / 1000) >= item.created_at) {
        anchored = messages[idx].id;
      }
    }
    if (anchored !== null) {
      const list = byMessage.get(anchored) ?? [];
      list.push(item);
      byMessage.set(anchored, list);
    } else {
      atEnd.push(item);
    }
  }
  return { byMessage, atEnd };
}
