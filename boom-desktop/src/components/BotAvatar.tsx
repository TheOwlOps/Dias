/**
 * BotAvatar — per-bot avatar, Grok style.
 *
 * Grok's bots do NOT have cartoon faces. Every bot avatar is a flat,
 * solid-color CIRCLE with a single white pictogram icon centered on
 * it (observed in the Quân IT Grok video: "Video analysis" = blue
 * disc + white robot head; "Video Editor" = amber disc + white
 * clapperboard; different bots differ by color + icon, same format).
 * No gradients, borders, shadows, or rings on the disc itself.
 *
 * The icon key travels in the existing `avatar_variant` field (the
 * backend stores it opaquely), so no API/storage change was needed.
 * Legacy values are mapped, not dropped: the retired face names
 * (smile/grin/sleepy/happy) and the builtin-template words
 * (blob/cloud/puff/...) resolve to the hash-derived icon, except
 * "star", which is a real icon now.
 *
 * A chosen emoji still renders centered on the disc when set to
 * anything other than the default owl (back-compat for bots created
 * before the icon picker); new bots pick an icon instead.
 *
 * Status layers: working gets a soft pulsing ring in
 * --status-working; thinking/speaking/streaming gently move the
 * glyph; offline is desaturated and frozen. Idle motion is only the
 * slow breathing swell (Grok's avatars are static in the video) —
 * plus the working ring while a turn runs. All motion is
 * transform/opacity only, disabled under prefers-reduced-motion.
 */
import { memo, useMemo } from "react";
import "./BotAvatar.css";

export type BotAvatarStatus =
  | "online"
  | "offline"
  | "thinking"
  | "idle"
  | "speaking"
  | "working"
  | "waiting"
  | "blocked"
  | "happy"
  | "streaming";

/** The icon choices, in picker order (robot first = Grok's default). */
export const BOT_AVATAR_VARIANTS = [
  "robot",
  "clapper",
  "camera",
  "ghost",
  "flame",
  "bell",
  "play",
  "scissors",
  "chart",
  "pen",
  "music",
  "star",
] as const;

/**
 * Grok's creation-dialog palette, left to right as observed in the
 * video: dark brown, red, orange, amber, green, teal, light blue,
 * blue, purple, magenta/pink, charcoal, light gray. Hexes are
 * approximations (the video never exposed measured values); the
 * picker offers these and the hash picks from them for bots without
 * a stored color.
 */
export const BOT_AVATAR_COLORS = [
  "#6b4a2f", "#e5484d", "#f76b15", "#ffb224", "#30a46c", "#12a594",
  "#0091ff", "#2f7cf6", "#8e4ec6", "#d6409f", "#404040", "#b8b8b8",
];

/** The stock bot emoji. Bots still carrying it get the icon glyph;
 *  any other emoji is treated as a chosen icon avatar. */
export const DEFAULT_BOT_EMOJI = "🦉";

export type BotAvatarVariant = (typeof BOT_AVATAR_VARIANTS)[number];

/** True when the string names one of the icon choices. */
export function isAvatarVariant(v: unknown): v is BotAvatarVariant {
  return typeof v === "string" && (BOT_AVATAR_VARIANTS as readonly string[]).includes(v);
}

/** Resolve the icon: explicit choice wins, else hash the bot id. */
export function resolveAvatarVariant(botId: string, override?: string | null): BotAvatarVariant {
  return isAvatarVariant(override) ? override : botVariant(botId);
}

interface BotAvatarProps {
  /** Stable bot id — hashed into a deterministic icon. */
  botId: string;
  /**
   * Explicit icon choice (`bot.avatar_variant`). When set to a known
   * icon key it wins over the id hash; null/unknown falls back to hash.
   */
  avatarVariant?: string | null;
  /** Bot display name — aria-label. */
  name: string;
  /** Bot emoji (bot.avatar_emoji). Rendered centered on the disc
   *  when set to anything other than the default owl; the owl (or no
   *  emoji) falls through to the icon glyph. */
  emoji?: string;
  /** Pixel size of the avatar. Defaults to 36. */
  size?: number;
  /** Motion/glow variant. Defaults to "idle". */
  status?: BotAvatarStatus;
  /** When false, render statically (no CSS animation). Defaults to true. */
  animated?: boolean;
  className?: string;
  /** Custom disc color — overrides the hash palette. */
  color?: string;
}

/** djb2 hash → hue 0..359. Deterministic per bot id. Kept for compat. */
export function botHue(botId: string): number {
  let h = 5381;
  for (let i = 0; i < botId.length; i++) {
    h = ((h << 5) + h + botId.charCodeAt(i)) | 0;
  }
  return Math.abs(h) % 360;
}

/** Deterministic icon for a bot id. */
export function botVariant(botId: string): BotAvatarVariant {
  return BOT_AVATAR_VARIANTS[botHue(botId) % BOT_AVATAR_VARIANTS.length];
}

/** Accent stops for a bot id. Kept for compat (unused by the disc design). */
export function botAccent(botId: string): { from: string; to: string; glow: string } {
  const hue = botHue(botId);
  return {
    from: `hsl(${hue}, 78%, 62%)`,
    to: `hsl(${(hue + 28) % 360}, 72%, 44%)`,
    glow: `hsla(${hue}, 85%, 60%, 0.45)`,
  };
}

/**
 * Statuses that get their OWN motion layer (BotAvatar.css). Every
 * other animated status falls back to plain idle breathing.
 */
const STATUS_MOTIONS: ReadonlySet<string> = new Set([
  "thinking",
  "working",
  "waiting",
  "blocked",
  "streaming",
  "speaking",
  "happy",
]);

/** Resolve a bot's disc color: explicit color wins, else hash the id
 *  into the palette. */
export function botColor(botId: string, override?: string | null): string {
  if (override && /^#[0-9a-fA-F]{6}$/.test(override)) return override;
  return BOT_AVATAR_COLORS[botHue(botId) % BOT_AVATAR_COLORS.length];
}

/** `${hex}` + alpha → rgba() string, for the online glow. */
function hexGlow(hex: string): string {
  const m = /^#([0-9a-fA-F]{6})$/.exec(hex);
  if (!m) return "rgba(0,0,0,0.3)";
  const n = parseInt(m[1], 16);
  return `rgba(${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}, 0.45)`;
}

/**
 * The twelve white pictograms on a 64×64 canvas. Glyphs are chunky
 * (they must read at 16px) and occupy roughly the middle 55% of the
 * disc. Cutouts (robot eyes, ghost eyes) use --blob-bg — the disc
 * color, set inline — so the negative space matches the disc.
 */
function IconGlyph({ icon }: { icon: BotAvatarVariant }) {
  const W = "#ffffff";
  const B = "var(--blob-bg)";
  switch (icon) {
    case "robot":
      // Rounded head + two negative-space dot eyes (Video analysis).
      return (
        <g fill={W}>
          <rect x="17" y="19" width="30" height="26" rx="9" />
          <circle cx="27" cy="32" r="3.4" fill={B} />
          <circle cx="37" cy="32" r="3.4" fill={B} />
        </g>
      );
    case "clapper":
      // Clapperboard (Video Editor): slanted top bar + body.
      return (
        <g fill={W}>
          <path d="M16 22 L48 16 L48 24 L16 30 Z" />
          <rect x="16" y="32" width="32" height="16" rx="3" />
          <rect x="22" y="36" width="6" height="8" fill={B} />
          <rect x="34" y="36" width="6" height="8" fill={B} />
        </g>
      );
    case "camera":
      // Video camera: body + lens wedge.
      return (
        <g fill={W}>
          <rect x="13" y="22" width="26" height="20" rx="4" />
          <path d="M39 28 L51 22 L51 42 L39 36 Z" />
        </g>
      );
    case "ghost":
      return (
        <g fill={W}>
          <path d="M32 15 C22 15 17 22 17 31 L17 46 L22 41 L27 46 L32 41 L37 46 L42 41 L47 46 L47 31 C47 22 42 15 32 15 Z" />
          <circle cx="26" cy="29" r="3" fill={B} />
          <circle cx="38" cy="29" r="3" fill={B} />
        </g>
      );
    case "flame":
      return (
        <path
          fill={W}
          d="M32 14 C36 21 44 25 44 34 C44 42 39 48 32 48 C25 48 20 42 20 34 C20 29 23 26 25 22 C26 26 28 27 29 27 C29 23 30 18 32 14 Z"
        />
      );
    case "bell":
      return (
        <g fill={W}>
          <path d="M32 15 C25 15 20 21 20 29 L20 38 L18 43 L46 43 L44 38 L44 29 C44 21 39 15 32 15 Z" />
          <circle cx="32" cy="46" r="3.4" />
        </g>
      );
    case "play":
      return <path fill={W} d="M24 18 L46 32 L24 46 Z" />;
    case "scissors":
      return (
        <g fill="none" stroke={W} strokeWidth="4" strokeLinecap="round">
          <circle cx="23" cy="22" r="5" />
          <circle cx="23" cy="42" r="5" />
          <path d="M27 25 L45 40 M27 39 L45 24" />
        </g>
      );
    case "chart":
      return (
        <g fill={W}>
          <rect x="16" y="34" width="8" height="14" rx="2" />
          <rect x="28" y="27" width="8" height="21" rx="2" />
          <rect x="40" y="19" width="8" height="29" rx="2" />
        </g>
      );
    case "pen":
      return (
        <path
          fill={W}
          d="M40 16 L48 24 L26 46 L17 48 L19 39 Z M38 19 L45 26"
        />
      );
    case "music":
      return (
        <g fill={W}>
          <ellipse cx="24" cy="42" rx="6" ry="5" />
          <rect x="28" y="17" width="3.5" height="25" />
          <path d="M28 17 C34 17 40 20 43 25 L43 19 C39 16 34 15 28 15 Z" />
        </g>
      );
    case "star":
      return (
        <path
          fill={W}
          d="M32 15 L37.5 27 L50 27.5 L40 35.5 L43.5 48 L32 40.5 L20.5 48 L24 35.5 L14 27.5 L26.5 27 Z"
        />
      );
  }
}

export const BotAvatar = memo(function BotAvatar({
  botId,
  avatarVariant,
  name,
  emoji,
  size = 36,
  status = "idle",
  animated = true,
  className = "",
  color,
}: BotAvatarProps) {
  // An emoji only counts as an icon avatar when the user actually
  // picked one — the stock owl (and empty values) mean "icon glyph".
  const iconEmoji =
    emoji && emoji.trim() !== "" && emoji !== DEFAULT_BOT_EMOJI ? emoji : null;

  const { icon, cls, style } = useMemo(() => {
    const resolvedIcon = resolveAvatarVariant(botId, avatarVariant);
    const resolvedColor = botColor(botId, color);
    const glow = hexGlow(resolvedColor);
    const motion =
      !animated || status === "offline"
        ? "static"
        : STATUS_MOTIONS.has(status)
          ? status
          : "idle";
    const cls = [
      "blob-avatar",
      `blob-avatar--${resolvedIcon}`,
      `blob-avatar--${motion}`,
      status === "offline" ? "blob-avatar--offline" : "",
      status === "online" ? "blob-avatar--glow" : "",
      className,
    ]
      .filter(Boolean)
      .join(" ");
    const style = {
      width: size,
      height: size,
      backgroundColor: resolvedColor,
      "--blob-bg": resolvedColor,
      "--blob-glow": glow,
    } as React.CSSProperties;
    return { icon: resolvedIcon, cls, style };
  }, [botId, avatarVariant, color, status, animated, size, className]);

  return (
    <span
      className={cls}
      style={style}
      role="img"
      aria-label={`${name} avatar`}
    >
      {iconEmoji ? (
        <span
          className="blob-avatar-emoji"
          style={{ fontSize: Math.round(size * 0.52) }}
          aria-hidden="true"
        >
          {iconEmoji}
        </span>
      ) : (
        <svg className="blob-avatar-svg" viewBox="0 0 64 64" aria-hidden="true">
          <IconGlyph icon={icon} />
        </svg>
      )}
    </span>
  );
});
