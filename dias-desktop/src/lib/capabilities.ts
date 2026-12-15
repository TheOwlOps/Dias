/**
 * Pure helpers over a channel's declared capabilities row (BBP P7).
 *
 * These consume the `ChannelCapabilities` object parsed from
 * `GET /api/channels` (see lib/api.ts `parseChannelCapabilities`) and
 * answer the questions a UI surface needs — without any per-channel
 * branching. Every helper tolerates a missing row (`null`/`undefined`,
 * i.e. an older backend or a malformed payload dropped by the parser):
 * booleans answer `false`, `maxTextLen` answers `null`, and
 * `affordanceStates` answers `null` so the caller renders nothing.
 */
import type { ChannelCapabilities, SegmentKind, SupportLevel } from './types';

/** Support for one message segment kind; missing caps → "unsupported". */
export function segmentSupport(
  caps: ChannelCapabilities | null | undefined,
  kind: SegmentKind,
): SupportLevel {
  return caps?.segments?.[kind] ?? 'unsupported';
}

/** True when the channel accepts at least one reaction ("any" or a fixed set). */
export function canReact(caps: ChannelCapabilities | null | undefined): boolean {
  return caps != null && caps.reactions !== 'none';
}

/** True when the channel can show a typing indicator. */
export function canType(caps: ChannelCapabilities | null | undefined): boolean {
  return caps?.typing === true;
}

/** True when own messages can be edited (native, or degraded via conversion). */
export function canEdit(caps: ChannelCapabilities | null | undefined): boolean {
  return caps != null && caps.edit !== 'unsupported';
}

/** True when history backfill is available (native or degraded). */
export function canBackfill(caps: ChannelCapabilities | null | undefined): boolean {
  return caps != null && caps.history_backfill !== 'unsupported';
}

/** Max chars per single message, or null when unknown / caps are missing. */
export function maxTextLen(caps: ChannelCapabilities | null | undefined): number | null {
  return caps?.max_text_len ?? null;
}

/** The affordances the channel-card strip renders, in display order. */
export const AFFORDANCE_KEYS = [
  'image',
  'voice',
  'video',
  'file',
  'sticker',
  'react',
  'typing',
  'edit',
  'history',
] as const;

export type AffordanceKey = (typeof AFFORDANCE_KEYS)[number];

/**
 * One affordance's UI state. `support` extends the wire SupportLevel
 * with "none" for affordances modelled as an off switch on the wire
 * (reactions "none", typing false). `enabled` is true for native AND
 * degraded — degraded still works, via conversion.
 */
export interface AffordanceState {
  enabled: boolean;
  support: SupportLevel | 'none';
}

function fromSupport(support: SupportLevel): AffordanceState {
  return { enabled: support === 'native' || support === 'degraded', support };
}

function fromBool(on: boolean): AffordanceState {
  return on ? { enabled: true, support: 'native' } : { enabled: false, support: 'none' };
}

/**
 * Affordance states for the channel-card strip, keyed by affordance.
 * Returns `null` when there is no capabilities row — the caller
 * renders no strip at all in that case.
 *
 * Mapping:
 * - image/voice/video/file/sticker ← the matching segment support
 * - react   ← reactions: "none" → {false, "none"}; "any"/{fixed} → {true, "native"}
 * - typing  ← typing bool: true → {true, "native"}; false → {false, "none"}
 * - edit    ← edit support
 * - history ← history_backfill support
 */
export function affordanceStates(
  caps: ChannelCapabilities | null | undefined,
): Record<AffordanceKey, AffordanceState> | null {
  if (caps == null) return null;
  return {
    image: fromSupport(segmentSupport(caps, 'image')),
    voice: fromSupport(segmentSupport(caps, 'voice')),
    video: fromSupport(segmentSupport(caps, 'video')),
    file: fromSupport(segmentSupport(caps, 'file')),
    sticker: fromSupport(segmentSupport(caps, 'sticker')),
    react: caps.reactions === 'none'
      ? { enabled: false, support: 'none' }
      : { enabled: true, support: 'native' },
    typing: fromBool(canType(caps)),
    edit: fromSupport(caps.edit),
    history: fromSupport(caps.history_backfill),
  };
}
