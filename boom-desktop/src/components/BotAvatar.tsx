/**
 * BotAvatar — per-bot avatar, Grok Bot style (GROK_CLONE_SPEC).
 *
 * A squircle (border-radius ~34%) filled with the bot's color, with a
 * simple face drawn on top: two dot eyes + a smile arc. Face styles
 * (smile / grin / sleepy / happy arc-eyes) come from `avatar_variant`,
 * or derive deterministically from the bot id hash when unset.
 *
 * When `avatar_emoji` is set to anything other than the default owl,
 * the emoji renders centered on the colored squircle instead of the
 * face (Grok's icon avatars).
 *
 * Status layers: working gets a soft pulsing ring in --status-working;
 * thinking/speaking/streaming animate the eyes/face gently; offline is
 * desaturated and frozen. Eyes blink and follow the cursor; all motion
 * is transform/opacity only, disabled under prefers-reduced-motion.
 */
import { memo, useCallback, useEffect, useMemo, useRef } from "react";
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

/** The face styles, in hash order (Grok blob faces). */
export const BOT_AVATAR_VARIANTS = [
  "smile",
  "grin",
  "sleepy",
  "happy",
] as const;

/** Body colors (GROK_CLONE_SPEC palette); the picker offers these and
 *  the hash picks from them for bots without a stored color. */
export const BOT_AVATAR_COLORS = [
  "#4f8ff7", "#ff7a59", "#3ecf8e", "#a882ff", "#ff8fb2",
  "#ffb020", "#2dd4bf", "#ff5c5c", "#7c6cf7", "#45c4b0",
];

/** The stock bot emoji. Bots still carrying it get the drawn face;
 *  any other emoji is treated as a chosen icon avatar. */
export const DEFAULT_BOT_EMOJI = "🦉";

export type BotAvatarVariant = (typeof BOT_AVATAR_VARIANTS)[number];

/** True when the string names one of the face styles. */
export function isAvatarVariant(v: unknown): v is BotAvatarVariant {
  return typeof v === "string" && (BOT_AVATAR_VARIANTS as readonly string[]).includes(v);
}

/** Resolve the face style: explicit choice wins, else hash the bot id. */
export function resolveAvatarVariant(botId: string, override?: string | null): BotAvatarVariant {
  return isAvatarVariant(override) ? override : botVariant(botId);
}

interface BotAvatarProps {
  /** Stable bot id — hashed into a deterministic variant. */
  botId: string;
  /**
   * Explicit avatar choice (`bot.avatar_variant`). When set to a known
   * face style it wins over the id hash; null/unknown falls back to hash.
   */
  avatarVariant?: string | null;
  /** Bot display name — aria-label. */
  name: string;
  /** Bot emoji (bot.avatar_emoji). Rendered centered on the squircle
   *  when set to anything other than the default owl; the owl (or no
   *  emoji) falls through to the drawn face. */
  emoji?: string;
  /** Pixel size of the avatar. Defaults to 36. */
  size?: number;
  /** Motion/glow variant. Defaults to "idle". */
  status?: BotAvatarStatus;
  /** When false, render statically (no CSS animation). Defaults to true. */
  animated?: boolean;
  className?: string;
  /** Custom body color — overrides the hash palette. */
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

/** Deterministic face style for a bot id. */
export function botVariant(botId: string): BotAvatarVariant {
  return BOT_AVATAR_VARIANTS[botHue(botId) % BOT_AVATAR_VARIANTS.length];
}

/** Accent stops for a bot id. Kept for compat (unused by the face design). */
export function botAccent(botId: string): { from: string; to: string; glow: string } {
  const hue = botHue(botId);
  return {
    from: `hsl(${hue}, 78%, 62%)`,
    to: `hsl(${(hue + 28) % 360}, 72%, 44%)`,
    glow: `hsla(${hue}, 85%, 60%, 0.45)`,
  };
}

/** Max px the face travels toward the cursor. */
const EYE_TRAVEL = 5;

/**
 * Statuses that get their OWN motion layer (BotAvatar.css). Every
 * other animated status falls back to the variant's own motion.
 * Hoisted to module scope: the set is constant, so building it inside
 * the component allocated a fresh Set on every render.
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

/** Resolve a bot's body color: explicit color wins, else hash the id
 *  into the spec palette. */
export function botColor(botId: string, override?: string | null): string {
  if (override && /^#[0-9a-fA-F]{6}$/.test(override)) return override;
  return BOT_AVATAR_COLORS[botHue(botId) % BOT_AVATAR_COLORS.length];
}

/** Face color with readable contrast against a body color. */
export function eyeColorFor(bodyHex: string): string {
  const m = /^#([0-9a-fA-F]{6})$/.exec(bodyHex);
  if (!m) return "#18181b";
  const n = parseInt(m[1], 16);
  const r = (n >> 16) & 255, g = (n >> 8) & 255, b = n & 255;
  const lum = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255;
  return lum > 0.5 ? "#18181b" : "#fafafa";
}

/** `${hex}` + alpha → rgba() string, for the online glow. */
function hexGlow(hex: string): string {
  const m = /^#([0-9a-fA-F]{6})$/.exec(hex);
  if (!m) return "rgba(0,0,0,0.3)";
  const n = parseInt(m[1], 16);
  return `rgba(${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}, 0.45)`;
}

/**
 * The four Grok-style faces on a 64×64 canvas. Dot eyes blink (CSS);
 * arc eyes (sleepy/happy) are strokes. All parts take the face color
 * from the --blob-eye var so contrast is handled in one place.
 */
function VariantFace({ variant }: { variant: BotAvatarVariant }) {
  const dotEyes = (
    <>
      <circle className="blob-eye" cx="25" cy="27" r="3.4" />
      <circle className="blob-eye" cx="39" cy="27" r="3.4" />
    </>
  );
  return (
    <g className="blob-face-follow">
      <g className="blob-eyes-dart">
        {variant === "smile" && (
          <>
            {dotEyes}
            <path
              className="blob-face-stroke"
              d="M24 37 Q32 45 40 37"
              strokeWidth="3.4"
            />
          </>
        )}
        {variant === "grin" && (
          <>
            {dotEyes}
            {/* Open grin: a filled half-disc under the chord. */}
            <path
              className="blob-face-fill"
              d="M22 35 Q32 48 42 35 Q32 41 22 35 Z"
            />
          </>
        )}
        {variant === "sleepy" && (
          <>
            {/* Closed, drooping eyes + a tiny resting mouth + Zzz. */}
            <path
              className="blob-face-stroke"
              d="M20.5 27 Q25 30.5 29.5 27"
              strokeWidth="3"
            />
            <path
              className="blob-face-stroke"
              d="M34.5 27 Q39 30.5 43.5 27"
              strokeWidth="3"
            />
            <path
              className="blob-face-stroke"
              d="M28.5 39.5 Q32 41.5 35.5 39.5"
              strokeWidth="2.6"
            />
            <text className="blob-face-fill blob-face-zzz" x="45" y="19" fontSize="9">
              z
            </text>
            <text className="blob-face-fill blob-face-zzz" x="51" y="12" fontSize="7">
              z
            </text>
          </>
        )}
        {variant === "happy" && (
          <>
            {/* Arc eyes (∩) + a wide smile. */}
            <path
              className="blob-face-stroke"
              d="M20.5 29.5 Q25 22.5 29.5 29.5"
              strokeWidth="3.2"
            />
            <path
              className="blob-face-stroke"
              d="M34.5 29.5 Q39 22.5 43.5 29.5"
              strokeWidth="3.2"
            />
            <path
              className="blob-face-stroke"
              d="M23 36 Q32 46 41 36"
              strokeWidth="3.4"
            />
          </>
        )}
      </g>
    </g>
  );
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
  const ref = useRef<HTMLSpanElement>(null);

  // An emoji only counts as an icon avatar when the user actually
  // picked one — the stock owl (and empty values) mean "drawn face".
  const iconEmoji =
    emoji && emoji.trim() !== "" && emoji !== DEFAULT_BOT_EMOJI ? emoji : null;

  // Derived render values in one memo: variant/bodyColor resolution
  // (hash + regex), face/glow colors (hex parse), the motion + class
  // string, and the style object. Every prop is a primitive, so the
  // memo deps below are exact and `memo`'s shallow compare above is
  // sufficient — no custom comparator. `faceColor`/`glow` are only
  // consumed folded into `style` (--blob-eye / --blob-glow).
  const { variant, cls, style } = useMemo(() => {
    const resolvedVariant = resolveAvatarVariant(botId, avatarVariant);
    const resolvedColor = botColor(botId, color);
    const faceColor = eyeColorFor(resolvedColor);
    const glow = hexGlow(resolvedColor);
    const motion =
      !animated || status === "offline"
        ? "static"
        : STATUS_MOTIONS.has(status)
          ? status
          : resolvedVariant;
    const cls = [
      "blob-avatar",
      `blob-avatar--${resolvedVariant}`,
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
      "--blob-eye": faceColor,
      "--blob-glow": glow,
    } as React.CSSProperties;
    return { variant: resolvedVariant, cls, style };
  }, [botId, avatarVariant, color, status, animated, size, className]);

  /** Face follows the cursor within EYE_TRAVEL px of center. */
  const trackCursor = useCallback(
    (e: React.MouseEvent) => {
      const el = ref.current;
      if (!el || !animated || status === "offline") return;
      const r = el.getBoundingClientRect();
      const dx = e.clientX - (r.left + r.width / 2);
      const dy = e.clientY - (r.top + r.height / 2);
      const dist = Math.hypot(dx, dy) || 1;
      const mag = Math.min(EYE_TRAVEL, dist / 6);
      el.style.setProperty("--ex", `${((dx / dist) * mag).toFixed(1)}px`);
      el.style.setProperty("--ey", `${((dy / dist) * mag).toFixed(1)}px`);
    },
    [animated, status],
  );

  const resetEyes = useCallback(() => {
    const el = ref.current;
    if (!el) return;
    el.style.removeProperty("--ex");
    el.style.removeProperty("--ey");
  }, []);

  // Idle glance: every few seconds the face looks around on its own
  // (Grokbot-style liveliness). Skipped while the user hovers.
  const hovering = useRef(false);
  useEffect(() => {
    if (!animated || (status !== "idle" && status !== "online")) return;
    let alive = true;
    let t1: ReturnType<typeof setTimeout> | undefined;
    let t2: ReturnType<typeof setTimeout> | undefined;
    const loop = () => {
      t1 = setTimeout(
        () => {
          if (!alive) return;
          const el = ref.current;
          if (el && !hovering.current) {
            const gx = (Math.random() * 8 - 4).toFixed(1);
            const gy = (Math.random() * 3 - 1).toFixed(1);
            el.style.setProperty("--ex", `${gx}px`);
            el.style.setProperty("--ey", `${gy}px`);
            t2 = setTimeout(() => {
              if (el && !hovering.current) {
                el.style.removeProperty("--ex");
                el.style.removeProperty("--ey");
              }
              loop();
            }, 1500);
          } else {
            loop();
          }
        },
        2400 + Math.random() * 3400,
      );
    };
    loop();
    return () => {
      alive = false;
      if (t1) clearTimeout(t1);
      if (t2) clearTimeout(t2);
    };
  }, [animated, status]);

  return (
    <span
      ref={ref}
      className={cls}
      style={style}
      role="img"
      aria-label={`${name} avatar`}
      onMouseMove={(e) => {
        hovering.current = true;
        trackCursor(e);
      }}
      onMouseLeave={() => {
        hovering.current = false;
        resetEyes();
      }}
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
          <VariantFace variant={variant} />
        </svg>
      )}
    </span>
  );
});
