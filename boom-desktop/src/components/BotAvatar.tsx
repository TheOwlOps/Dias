/**
 * BotAvatar — per-bot avatar, Grok-style (like the reference design).
 *
 * 12 organic blob SHAPES (flower, blob, hat, amoeba, squircle, drop,
 * gem, star, cloud, oval, wave, puff) drawn as inline SVG, a plain pair
 * of dark oval eyes, and a freely chosen body COLOR. Shape + color are
 * stored per bot (`avatar_variant` / `avatar_color`); when unset they
 * derive deterministically from the bot id hash.
 *
 * Eyes auto-contrast against the body color (dark eyes on light bodies,
 * light eyes on dark bodies). Status layers: online glow, thinking
 * (rock + eye dart), speaking, working, waiting, blocked, happy,
 * streaming, offline. Eyes blink and follow the cursor; all motion is
 * transform/opacity only, disabled under prefers-reduced-motion.
 */
import { useRef } from "react";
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

/** The 12 avatar shapes, in hash order. */
export const BOT_AVATAR_VARIANTS = [
  "flower",
  "blob",
  "hat",
  "amoeba",
  "squircle",
  "drop",
  "gem",
  "star",
  "cloud",
  "oval",
  "wave",
  "puff",
] as const;

/** Body colors the picker offers; also the hash palette for bots
 *  without a stored color. */
export const BOT_AVATAR_COLORS = [
  "#ffffff", "#8b5a2b", "#ef4444", "#f97316", "#eab308", "#22c55e",
  "#14b8a6", "#3b82f6", "#a855f7", "#ec4899", "#6b7280",
];

export type BotAvatarVariant = (typeof BOT_AVATAR_VARIANTS)[number];

/** True when the string names one of the 12 avatar shapes. */
export function isAvatarVariant(v: unknown): v is BotAvatarVariant {
  return typeof v === "string" && (BOT_AVATAR_VARIANTS as readonly string[]).includes(v);
}

/** Resolve the blob variant: explicit choice wins, else hash the bot id. */
export function resolveAvatarVariant(botId: string, override?: string | null): BotAvatarVariant {
  return isAvatarVariant(override) ? override : botVariant(botId);
}

interface BotAvatarProps {
  /** Stable bot id — hashed into a deterministic variant. */
  botId: string;
  /**
   * Explicit avatar choice (`bot.avatar_variant`). When set to a known
   * variant it wins over the id hash; null/unknown falls back to hash.
   */
  avatarVariant?: string | null;
  /** Bot display name — aria-label. */
  name: string;
  /** Bot emoji (bot.avatar_emoji). Kept for API compat; the blob design
   *  does not render emoji — identity comes from the variant. */
  emoji?: string;
  /** Pixel size of the avatar. Defaults to 36. */
  size?: number;
  /** Motion/glow variant. Defaults to "idle". */
  status?: BotAvatarStatus;
  /** When false, render statically (no CSS animation). Defaults to true. */
  animated?: boolean;
  className?: string;
  /** Custom body color — overrides the variant palette. */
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

/** Deterministic blob variant for a bot id. */
export function botVariant(botId: string): BotAvatarVariant {
  return BOT_AVATAR_VARIANTS[botHue(botId) % BOT_AVATAR_VARIANTS.length];
}

/** Accent stops for a bot id. Kept for compat (unused by the blob design). */
export function botAccent(botId: string): { from: string; to: string; glow: string } {
  const hue = botHue(botId);
  return {
    from: `hsl(${hue}, 78%, 62%)`,
    to: `hsl(${(hue + 28) % 360}, 72%, 44%)`,
    glow: `hsla(${hue}, 85%, 60%, 0.45)`,
  };
}

/** Max px the eyes travel toward the cursor. */
const EYE_TRAVEL = 5;

const BG = "var(--blob-bg)";

/** Resolve a bot's body color: explicit color wins, else hash the id
 *  into the picker palette. */
export function botColor(botId: string, override?: string | null): string {
  if (override && /^#[0-9a-fA-F]{6}$/.test(override)) return override;
  return BOT_AVATAR_COLORS[botHue(botId) % BOT_AVATAR_COLORS.length];
}

/** Eye color with readable contrast against a body color. */
export function eyeColorFor(bodyHex: string): string {
  const m = /^#([0-9a-fA-F]{6})$/.exec(bodyHex);
  if (!m) return "#18181b";
  const n = parseInt(m[1], 16);
  const r = (n >> 16) & 255, g = (n >> 8) & 255, b = n & 255;
  const lum = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255;
  return lum > 0.55 ? "#18181b" : "#fafafa";
}

/** `${hex}` + alpha → rgba() string, for the online glow. */
function hexGlow(hex: string): string {
  const m = /^#([0-9a-fA-F]{6})$/.exec(hex);
  if (!m) return "rgba(0,0,0,0.3)";
  const n = parseInt(m[1], 16);
  return `rgba(${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}, 0.45)`;
}

interface ShapeDef {
  /** Body silhouette primitives (all filled with the body color). */
  body: React.ReactNode;
  /** Eye placement: left/right centers + vertical center + radii. */
  eyes: { lx: number; rx: number; cy: number; erx: number; ery: number };
}

/**
 * The 12 Grok-style shapes. Silhouettes are composed from overlapping
 * primitives (one fill) or a single path — like the reference design:
 * organic blobs, plain oval eyes, nothing else.
 */
const SHAPES: Record<BotAvatarVariant, ShapeDef> = {
  flower: {
    body: (
      <>
        <circle cx="32" cy="19.5" r="10.5" />
        <circle cx="42.8" cy="25.8" r="10.5" />
        <circle cx="42.8" cy="38.2" r="10.5" />
        <circle cx="32" cy="44.5" r="10.5" />
        <circle cx="21.2" cy="38.2" r="10.5" />
        <circle cx="21.2" cy="25.8" r="10.5" />
        <circle cx="32" cy="32" r="12.5" />
      </>
    ),
    eyes: { lx: 26.5, rx: 37.5, cy: 32, erx: 4, ery: 6.5 },
  },
  blob: {
    body: (
      <>
        <ellipse cx="32" cy="34" rx="19" ry="17" />
        <circle cx="20" cy="24" r="9" />
        <circle cx="44" cy="25" r="8" />
      </>
    ),
    eyes: { lx: 26, rx: 38, cy: 33, erx: 4.2, ery: 6.8 },
  },
  hat: {
    body: (
      <>
        <rect x="15" y="9" width="34" height="24" rx="11" />
        <ellipse cx="32" cy="43" rx="17" ry="13" />
      </>
    ),
    eyes: { lx: 26, rx: 38, cy: 38, erx: 4, ery: 6.5 },
  },
  amoeba: {
    body: (
      <>
        <circle cx="24" cy="28" r="13" />
        <circle cx="38" cy="25" r="11" />
        <circle cx="31" cy="42" r="12" />
        <circle cx="43" cy="40" r="9" />
        <circle cx="19" cy="41" r="8" />
      </>
    ),
    eyes: { lx: 27, rx: 39, cy: 32, erx: 4, ery: 6.5 },
  },
  squircle: {
    body: <rect x="10" y="10" width="44" height="44" rx="15" />,
    eyes: { lx: 25.5, rx: 38.5, cy: 32, erx: 4.2, ery: 6.8 },
  },
  drop: {
    body: (
      <path d="M32 5 C40 16 52 30 52 41 C52 52 43 59 32 59 C21 59 12 52 12 41 C12 30 24 16 32 5 Z" />
    ),
    eyes: { lx: 26, rx: 38, cy: 42, erx: 4, ery: 6.2 },
  },
  gem: {
    body: (
      <path
        d="M32 8 L49 24 L41 54 L23 54 L15 24 Z"
        stroke={BG}
        strokeWidth="7"
        strokeLinejoin="round"
      />
    ),
    eyes: { lx: 26, rx: 38, cy: 34, erx: 4, ery: 6.5 },
  },
  star: {
    body: (
      <path
        d="M32 7 L39 20 L53 13 L46.5 27 L60 32 L46.5 37 L53 51 L39 44 L32 57 L25 44 L11 51 L17.5 37 L4 32 L17.5 27 L11 13 L25 20 Z"
        stroke={BG}
        strokeWidth="6"
        strokeLinejoin="round"
      />
    ),
    eyes: { lx: 26, rx: 38, cy: 33, erx: 4, ery: 6 },
  },
  cloud: {
    body: (
      <>
        <circle cx="22" cy="37" r="10" />
        <circle cx="34" cy="28" r="13" />
        <circle cx="46" cy="37" r="9" />
        <rect x="13" y="34" width="40" height="13" rx="6" />
      </>
    ),
    eyes: { lx: 27, rx: 39, cy: 37, erx: 4, ery: 6.2 },
  },
  oval: {
    body: <ellipse cx="32" cy="32" rx="16" ry="23" />,
    eyes: { lx: 25.5, rx: 38.5, cy: 32, erx: 4, ery: 6.8 },
  },
  wave: {
    body: (
      <>
        <ellipse cx="32" cy="34" rx="20" ry="16" />
        <circle cx="14" cy="29" r="7" />
        <circle cx="50" cy="39" r="7" />
      </>
    ),
    eyes: { lx: 26, rx: 38, cy: 33, erx: 4.2, ery: 6.8 },
  },
  puff: {
    body: (
      <>
        <ellipse cx="32" cy="37" rx="23" ry="15" />
        <circle cx="20" cy="27" r="8" />
        <circle cx="32" cy="23" r="9" />
        <circle cx="44" cy="27" r="8" />
      </>
    ),
    eyes: { lx: 26, rx: 38, cy: 35, erx: 4, ery: 6.2 },
  },
};

/** Plain two-oval eyes — the reference design has nothing else. */
function VariantFace({ variant }: { variant: BotAvatarVariant }) {
  const { lx, rx, cy, erx, ery } = SHAPES[variant].eyes;
  return (
    <g className="blob-eyes-follow">
      <g className="blob-eyes-dart">
        <ellipse className="blob-eye" cx={lx} cy={cy} rx={erx} ry={ery} />
        <ellipse className="blob-eye" cx={rx} cy={cy} rx={erx} ry={ery} />
      </g>
    </g>
  );
}

export function BotAvatar({
  botId,
  avatarVariant,
  name,
  emoji: _emoji,
  size = 36,
  status = "idle",
  animated = true,
  className = "",
  color,
}: BotAvatarProps) {
  void _emoji;
  const variant = resolveAvatarVariant(botId, avatarVariant);
  const bodyColor = botColor(botId, color);
  const ref = useRef<HTMLSpanElement>(null);

  const motion =
    !animated || status === "offline" ? "static" : status === "thinking" ? "thinking" : variant;

  const cls = [
    "blob-avatar",
    `blob-avatar--${variant}`,
    `blob-avatar--${motion}`,
    status === "offline" ? "blob-avatar--offline" : "",
    status === "online" ? "blob-avatar--glow" : "",
    className,
  ]
    .filter(Boolean)
    .join(" ");

  /** Eyes follow the cursor within EYE_TRAVEL px of center. */
  const trackCursor = (e: React.MouseEvent) => {
    const el = ref.current;
    if (!el || !animated || status === "offline") return;
    const r = el.getBoundingClientRect();
    const dx = e.clientX - (r.left + r.width / 2);
    const dy = e.clientY - (r.top + r.height / 2);
    const dist = Math.hypot(dx, dy) || 1;
    const mag = Math.min(EYE_TRAVEL, dist / 6);
    el.style.setProperty("--ex", `${((dx / dist) * mag).toFixed(1)}px`);
    el.style.setProperty("--ey", `${((dy / dist) * mag).toFixed(1)}px`);
  };

  const resetEyes = () => {
    const el = ref.current;
    if (!el) return;
    el.style.removeProperty("--ex");
    el.style.removeProperty("--ey");
  };

  return (
    <span
      ref={ref}
      className={cls}
      style={{
        width: size,
        height: size,
        "--blob-bg": bodyColor,
        "--blob-eye": eyeColorFor(bodyColor),
        "--blob-glow": hexGlow(bodyColor),
      } as React.CSSProperties}
      role="img"
      aria-label={`${name} avatar`}
      onMouseMove={trackCursor}
      onMouseLeave={resetEyes}
    >
      <svg className="blob-avatar-svg" viewBox="0 0 64 64" aria-hidden="true">
        <g className="blob-avatar-body" fill="var(--blob-bg)">
          {SHAPES[variant].body}
        </g>
        <VariantFace variant={variant} />
      </svg>
    </span>
  );
}

