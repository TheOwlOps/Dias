/**
 * The bot colour primitives: the avatar swatch palette, the id hash,
 * and the per-bot colour resolution. Pure data + math (no React, no
 * component imports) so any layer — components, the identity-colour
 * resolver (lib/botIdentity), tests — can use them without pulling
 * the avatar renderer into its module graph.
 *
 * BotAvatar re-exports these for its existing consumers; new code
 * should import from here.
 */

/** The colour swatches: the original 12 (the engine's base
 *  palette, same order) plus the expansion pack's 24, appended so the
 *  hash-derived colour of an existing bot never shifts. */
export const BOT_AVATAR_COLORS = [
  "#0a0a0c", "#8b5e3c", "#e8483f", "#f08a24", "#f0b429", "#3ecf8e",
  "#2fbfa0", "#3b93f0", "#8b5cf6", "#e152b0", "#a3a3a3", "#f1efe9",
  "#ff6f61", "#fa8072", "#f2a65a", "#3ddc97", "#6ec6e8", "#b39ddb",
  "#c86dd7", "#d6339c", "#8e2434", "#7d8c46", "#a8a24a", "#d9b382",
  "#5c3a21", "#64748b", "#25407a", "#22c3e6", "#e0218a", "#b8cc18",
  "#6c3483", "#c3cbd2", "#c9a227", "#b87333", "#0fa36b", "#2456c8",
];

/** djb2 hash of the bot id. Deterministic per bot. */
export function botHue(botId: string): number {
  let h = 5381;
  for (let i = 0; i < botId.length; i++) h = ((h << 5) + h + botId.charCodeAt(i)) | 0;
  return Math.abs(h);
}

/** The bot's colour: stored colour wins, else the hash picks one
 *  of the ORIGINAL 12 swatches (the modulo stays 12 on purpose —
 *  see HASH_SHAPE_POOL in BotAvatar: the expansion colours are
 *  picker-only, so an existing bot's derived colour never shifts). */
export function botColor(botId: string, override?: string | null): string {
  if (override && /^#[0-9a-fA-F]{6}$/.test(override)) return override;
  return BOT_AVATAR_COLORS[botHue(botId) % 12];
}
