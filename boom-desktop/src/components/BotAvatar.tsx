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
import { memo, useCallback, useEffect, useId, useMemo, useRef } from "react";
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

/** Mix a hex color toward white (amt > 0) or black (amt < 0). */
function shade(hex: string, amt: number): string {
  const m = /^#([0-9a-fA-F]{6})$/.exec(hex);
  if (!m) return hex;
  const n = parseInt(m[1], 16);
  const t = Math.min(1, Math.max(-1, amt));
  const mix = (c: number) =>
    t >= 0
      ? Math.round(c + (255 - c) * t)
      : Math.round(c * (1 + t));
  const r = mix((n >> 16) & 255),
    g = mix((n >> 8) & 255),
    b = mix(n & 255);
  return `#${((r << 16) | (g << 8) | b).toString(16).padStart(6, "0")}`;
}

/** `${hex}` + alpha → rgba() string, for the online glow. */
function hexGlow(hex: string): string {
  const m = /^#([0-9a-fA-F]{6})$/.exec(hex);
  if (!m) return "rgba(0,0,0,0.3)";
  const n = parseInt(m[1], 16);
  return `rgba(${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}, 0.45)`;
}

interface ShapeDef {
  /** Body silhouette primitives, filled/stroked with `paint`. */
  body: (paint: string) => React.ReactNode;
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
    body: () => (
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
    body: () => (
      <>
        <ellipse cx="32" cy="34" rx="19" ry="17" />
        <circle cx="20" cy="24" r="9" />
        <circle cx="44" cy="25" r="8" />
      </>
    ),
    eyes: { lx: 26, rx: 38, cy: 33, erx: 4.2, ery: 6.8 },
  },
  hat: {
    body: () => (
      <>
        <rect x="15" y="9" width="34" height="24" rx="11" />
        <ellipse cx="32" cy="43" rx="17" ry="13" />
      </>
    ),
    eyes: { lx: 26, rx: 38, cy: 38, erx: 4, ery: 6.5 },
  },
  amoeba: {
    body: () => (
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
    body: () => <rect x="10" y="10" width="44" height="44" rx="15" />,
    eyes: { lx: 25.5, rx: 38.5, cy: 32, erx: 4.2, ery: 6.8 },
  },
  drop: {
    body: (paint) => (
      <path d="M32 5 C40 16 52 30 52 41 C52 52 43 59 32 59 C21 59 12 52 12 41 C12 30 24 16 32 5 Z" />
    ),
    eyes: { lx: 26, rx: 38, cy: 42, erx: 4, ery: 6.2 },
  },
  gem: {
    body: (paint) => (
      <path
        d="M32 8 L49 24 L41 54 L23 54 L15 24 Z"
        stroke={paint}
        strokeWidth="7"
        strokeLinejoin="round"
      />
    ),
    eyes: { lx: 26, rx: 38, cy: 34, erx: 4, ery: 6.5 },
  },
  star: {
    body: (paint) => (
      <path
        d="M32 7 L39 20 L53 13 L46.5 27 L60 32 L46.5 37 L53 51 L39 44 L32 57 L25 44 L11 51 L17.5 37 L4 32 L17.5 27 L11 13 L25 20 Z"
        stroke={paint}
        strokeWidth="6"
        strokeLinejoin="round"
      />
    ),
    eyes: { lx: 26, rx: 38, cy: 33, erx: 4, ery: 6 },
  },
  cloud: {
    body: () => (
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
    body: () => <ellipse cx="32" cy="32" rx="16" ry="23" />,
    eyes: { lx: 25.5, rx: 38.5, cy: 32, erx: 4, ery: 6.8 },
  },
  wave: {
    body: () => (
      <>
        <ellipse cx="32" cy="34" rx="20" ry="16" />
        <circle cx="14" cy="29" r="7" />
        <circle cx="50" cy="39" r="7" />
      </>
    ),
    eyes: { lx: 26, rx: 38, cy: 33, erx: 4.2, ery: 6.8 },
  },
  puff: {
    body: () => (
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

/** Plain two-oval eyes with a glossy highlight dot — alive like Grokbot. */
function VariantFace({ variant }: { variant: BotAvatarVariant }) {
  const { lx, rx, cy, erx, ery } = SHAPES[variant].eyes;
  const eye = (cx: number) => (
    <g className="blob-eye">
      <ellipse cx={cx} cy={cy} rx={erx} ry={ery} />
      <circle
        className="blob-eye-gloss"
        cx={cx - erx * 0.32}
        cy={cy - ery * 0.34}
        r={Math.max(1.1, erx * 0.3)}
      />
    </g>
  );
  return (
    <g className="blob-eyes-follow">
      <g className="blob-eyes-dart">
        {eye(lx)}
        {eye(rx)}
      </g>
    </g>
  );
}

export const BotAvatar = memo(function BotAvatar({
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
  const ref = useRef<HTMLSpanElement>(null);

  // Derived render values in one memo: variant/bodyColor resolution
  // (hash + regex), eye/glow colors (hex parse), the motion + class
  // string, and the style object. Every prop is a primitive, so the
  // memo deps below are exact and `memo`'s shallow compare above is
  // sufficient — no custom comparator. `eyeColor`/`glow` are only
  // consumed folded into `style` (--blob-eye / --blob-glow).
  const { variant, bodyColor, cls, style } = useMemo(() => {
    const resolvedVariant = resolveAvatarVariant(botId, avatarVariant);
    const resolvedColor = botColor(botId, color);
    const eyeColor = eyeColorFor(resolvedColor);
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
      "--blob-bg": resolvedColor,
      "--blob-eye": eyeColor,
      "--blob-glow": glow,
    } as React.CSSProperties;
    return {
      variant: resolvedVariant,
      bodyColor: resolvedColor,
      eyeColor,
      glow,
      cls,
      style,
    };
  }, [botId, avatarVariant, color, status, animated, size, className]);

  /** Eyes follow the cursor within EYE_TRAVEL px of center. */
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

  // 3D paint: radial gradient (light top-left → base → darker rim) +
  // a soft gloss highlight and bottom shade, clipped to the shape.
  const uid = useId().replace(/[^a-zA-Z0-9]/g, "");
  const gradId = `blobg-${uid}`;
  const clipId = `blobc-${uid}`;
  const paint = `url(#${gradId})`;
  const body = SHAPES[variant].body(paint);

  // Idle glance: every few seconds the eyes look around on their own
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
            }, 800);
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
      <svg className="blob-avatar-svg" viewBox="0 0 64 64" aria-hidden="true">
        <defs>
          <radialGradient id={gradId} cx="35%" cy="28%" r="80%">
            <stop offset="0%" stopColor={shade(bodyColor, 0.42)} />
            <stop offset="52%" stopColor={bodyColor} />
            <stop offset="100%" stopColor={shade(bodyColor, -0.22)} />
          </radialGradient>
          <clipPath id={clipId}>{body}</clipPath>
        </defs>
        <g className="blob-avatar-body">
          <g fill={paint}>{body}</g>
          <g clipPath={`url(#${clipId})`}>
            <ellipse
              cx="23"
              cy="17"
              rx="15"
              ry="9"
              transform="rotate(-18 23 17)"
              fill="#ffffff"
              opacity="0.34"
            />
            <ellipse cx="32" cy="55" rx="21" ry="11" fill="#000000" opacity="0.13" />
          </g>
        </g>
        <VariantFace variant={variant} />
      </svg>
    </span>
  );
});

