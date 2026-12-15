/**
 * groupAudience.ts — pure derivation of "who will answer" for the group
 * composer. No React, no fetch, no side effects: given the draft text,
 * the member list and the (optional) send-as-bot id, it predicts the
 * INITIAL dispatch of a group message so the composer can say who will
 * reply before the user hits send.
 *
 * SOURCE OF TRUTH (read before changing this file — do not invent
 * routing here):
 *   - `dispatch_group_message` in
 *     braining/dias-core/src/server/routes/bot_groups.rs
 *     (called by `post_group_message`, POST /api/bot-groups/{id}/message):
 *       1. `from_bot_id` present -> fan-out: every group member EXCEPT
 *          the sender replies, in group order. Mentions and the chief
 *          play no part in this branch.
 *       2. No `from_bot_id` + at least one valid @mention -> only the
 *          mentioned bots reply directly, in mention order
 *          (`mentioned_flow`); chief triage is bypassed. Unknown @names
 *          are ignored.
 *       3. Otherwise -> chief triage (`chief_triage_flow`): the
 *          effective chief receives the message (and may delegate).
 *   - Effective chief: `BotGroupStore::effective_chief` in
 *     braining/dias-core/src/storage/bot_groups.rs — the designated
 *     `chief_bot_id` when it is still a member, otherwise the first
 *     member, otherwise none.
 *   - Mention parsing: backend `parse_mentions` in
 *     braining/dias-core/src/groups/mod.rs. This file deliberately reuses
 *     `findMentions` from ./botGroups — the same function the send path
 *     in the UI already uses — whose matching (longest name first,
 *     case-insensitive, word boundary, first-mention order, deduped)
 *     mirrors `parse_mentions`.
 *
 * SCOPE / LIMITS: this predicts only the initial dispatch.
 * Backend turns can add further replies afterwards (a fan-out or
 * mentioned bot may hand off one level, the chief may delegate to
 * specialists and then synthesizes) — those depend on what the bots
 * answer, so no pure function of the draft can list them. Callers must
 * word the UI as "will answer first / will receive this", not as an
 * exhaustive list of everyone who may eventually speak.
 *
 * WIRING CONDITION: this module is intentionally NOT imported by
 * GroupChatView (or anywhere else) yet. The main agent must wire it
 * into GroupChatView in the same integration batch that renders the
 * audience in the composer; do not merge this file on its own while it
 * is still unused ("no decorative code").
 */

import { findMentions, type BotRef } from "./botGroups";

/**
 * The effective chief of a group: the designated chief when it is
 * still a member, otherwise the first member, otherwise `null`.
 * Mirrors `BotGroupStore::effective_chief` (storage/bot_groups.rs).
 */
export function effectiveChief(
  members: BotRef[],
  chiefBotId: string | null | undefined,
): BotRef | null {
  if (chiefBotId) {
    const designated = members.find((m) => m.id === chiefBotId);
    if (designated) return designated;
  }
  return members[0] ?? null;
}

/** Who the backend will initially dispatch a group message to. */
export type GroupAudience =
  | { kind: "fanout"; sender: BotRef; recipients: BotRef[] }
  | { kind: "mentions"; targets: BotRef[] }
  | { kind: "chief"; chief: BotRef }
  | { kind: "empty" };

/**
 * Derive the audience for one draft message, in the backend's exact
 * branch order (see the header): empty group, then fan-out, then
 * mentions, then chief triage.
 *
 * `members` is the group's member list in group order (the order of
 * `BotGroup.bot_ids`, resolved to BotRefs); fan-out recipients keep
 * that order, mention targets keep first-mention order.
 *
 * Non-member `fromBotId` — deliberate safe choice: when `fromBotId`
 * does not resolve to a member, this function does NOT claim a fan-out
 * for a sender it cannot name; it falls through to the mention / chief
 * branches exactly like a plain user message. Rationale: the composer
 * only ever offers send-as for members, so a non-member id here means
 * stale UI state, and showing "the chief / the mentioned bots will
 * answer" is the least misleading prediction available locally.
 * (Backend divergence, for the record: `post_group_message` accepts a
 * known-but-external bot as sender and `dispatch_group_message` would
 * then fan out to ALL members. That path is unreachable from the
 * group composer UI, which is what this module models.)
 */
export function deriveGroupAudience(input: {
  fromBotId: string | null | undefined;
  text: string;
  members: BotRef[];
  chiefBotId?: string | null;
}): GroupAudience {
  const { fromBotId, text, members, chiefBotId } = input;

  if (members.length === 0) return { kind: "empty" };

  if (fromBotId) {
    const sender = members.find((m) => m.id === fromBotId);
    if (sender) {
      return {
        kind: "fanout",
        sender,
        recipients: members.filter((m) => m.id !== sender.id),
      };
    }
    // Non-member sender: fall through to mentions / chief (see docstring).
  }

  const targets = findMentions(text, members);
  if (targets.length > 0) return { kind: "mentions", targets };

  const chief = effectiveChief(members, chiefBotId);
  // members is non-empty here, so effectiveChief cannot be null; the
  // check only keeps the type honest without a non-null assertion.
  if (!chief) return { kind: "empty" };
  return { kind: "chief", chief };
}

/**
 * True when the draft mentions a member but those mentions will be
 * ignored: in the fan-out branch the backend never looks at mentions,
 * so a composer sending as a bot can warn "mentions don't apply when
 * sending as a bot" instead of silently misleading the user.
 * Kept because the composer UI has exactly that warning to render;
 * it is the one fan-out-specific fact `deriveGroupAudience` alone
 * does not surface.
 */
export function audienceHasIgnoredMentions(
  a: GroupAudience,
  text: string,
  members: BotRef[],
): boolean {
  return a.kind === "fanout" && findMentions(text, members).length > 0;
}
