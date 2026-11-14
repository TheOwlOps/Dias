/**
 * Chat-phase faces, ported from Rogue's CHAT_PHASE_EXPRESSIONS
 * (packages/avatar-core/src/chat.ts, main dd57fb2): the FACE each
 * chat phase wears on top of its motion. A phase that only moves
 * reads as a loading spinner with good choreography; a phase that
 * also changes expression reads as a mood.
 *
 * A phase only BORROWS its face. `null` restores the avatar's own
 * resting expression — the one from its stored look — never a
 * global default and never another bot's face. The engine applies
 * an expression only on baseFace states (idle, swirl), exactly as
 * upstream: the borrowed face is the engine's current expression
 * and surfaces whenever a baseFace state is on screen, while pure
 * animation states keep their own eyes.
 */
import { EXPRESSION_BY_ID, type BotExpression } from './expressions'

export type ChatPhase =
  | 'offline'
  | 'sleeping'
  | 'idle'
  | 'listening'
  | 'thinking'
  | 'working'
  | 'typing'
  | 'speaking'
  | 'happy'
  | 'celebrating'
  | 'error'

export const CHAT_PHASE_EXPRESSIONS: Record<ChatPhase, string | null> = {
  offline: null,
  sleeping: 'dodo',
  idle: null,
  listening: 'curieux',
  thinking: 'penseur',
  working: 'determine',
  typing: 'attentif',
  speaking: 'heureux',
  happy: 'heureux',
  celebrating: 'hilare',
  error: 'degoute',
}

/** The borrowed face for a phase, or null when the phase keeps the
 * bot's own resting face. */
export function chatPhaseExpression(phase: ChatPhase): BotExpression | null {
  const id = CHAT_PHASE_EXPRESSIONS[phase]
  return id ? (EXPRESSION_BY_ID.get(id) ?? null) : null
}
