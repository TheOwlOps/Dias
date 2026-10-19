/**
 * BotAvatar — per-bot blob avatar, Grok-style.
 *
 * Design (following xAI's "Designing Grok Bot" philosophy): consistent
 * simple-shape construction + *expressive* eyes + one distinguishing
 * accessory per variant, drawn as inline SVG — no image assets, no
 * dependencies. Each bot is deterministically assigned one of 8 variants
 * (color + face + signature motion) from its id hash:
 *
 *   ghost  white blob        curious round eyes + sprout      — breathe
 *   ink    black blob        sleepy lidded eyes + antenna     — rock
 *   slate  gray blob         happy closed eyes + blush        — wiggle
 *   peach  pastel peach      sparkle eyes + tiny bow          — jelly
 *   mint   pastel mint       classic oval eyes + leaf         — bob
 *   sky    pastel blue       round eyes + glasses             — sway
 *   lav    pastel purple     wink + star                      — puff
 *   lemon  pastel yellow     wide oval eyes + tuft            — nod
 *
 * Status layers on top of the variant motion:
 *   online:   variant motion + soft tinted glow
 *   thinking: body rocks + eyes dart side to side
 *   offline:  desaturated, no motion
 *   idle:     variant motion, no glow
 *
 * Interaction: hovering the avatar makes it hop, widens the eyes, and the
 * eyes follow the cursor within a few px. All motion is transform/opacity
 * only and disabled under `prefers-reduced-motion`.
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

/** The 8 blob variants, in hash order. */
export const BOT_AVATAR_VARIANTS = [
  "ghost",
  "ink",
  "slate",
  "peach",
  "mint",
  "sky",
  "lav",
  "lemon",
] as const;

export type BotAvatarVariant = (typeof BOT_AVATAR_VARIANTS)[number];

/** True when the string names one of the 8 blob variants. */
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

const EYE = "var(--blob-eye)";
const BG = "var(--blob-bg)";

/** Four-point sparkle path centered on the origin (translate to place). */
const SPARKLE = "M0 -7 C1 -2 2 -1 7 0 C2 1 1 2 0 7 C-1 2 -2 1 -7 0 C-2 -1 -1 -2 0 -7 Z";

/**
 * Per-variant face: expressive eyes + one distinguishing accessory.
 * Eyes live in the dart/follow groups (they track the cursor and dart
 * while thinking); accessories sit in a static group on the head.
 */
function VariantFace({ variant }: { variant: BotAvatarVariant }) {
  switch (variant) {
    case "ghost":
      return (
        <>
          <g className="blob-accessory" aria-hidden="true">
            <path d="M32 8 Q32 4 32 2" stroke={EYE} strokeWidth="2.5" fill="none" strokeLinecap="round" />
            <ellipse cx="27.5" cy="3.5" rx="3.6" ry="2.1" fill={EYE} transform="rotate(-28 27.5 3.5)" />
            <ellipse cx="36.5" cy="3.5" rx="3.6" ry="2.1" fill={EYE} transform="rotate(28 36.5 3.5)" />
          </g>
          <g className="blob-eyes-follow">
            <g className="blob-eyes-dart">
              <circle className="blob-eye" cx="24" cy="28" r="7" />
              <circle className="blob-eye" cx="40" cy="28" r="7" />
            </g>
          </g>
        </>
      );
    case "ink":
      return (
        <>
          <g className="blob-accessory" aria-hidden="true">
            <line x1="43" y1="9" x2="49" y2="3" stroke={EYE} strokeWidth="2.5" strokeLinecap="round" />
            <circle cx="49" cy="3" r="2.6" fill={EYE} />
          </g>
          <g className="blob-eyes-follow">
            <g className="blob-eyes-dart">
              <ellipse className="blob-eye" cx="24" cy="28" rx="6" ry="8" />
              <ellipse className="blob-eye" cx="40" cy="28" rx="6" ry="8" />
              <line x1="17.5" y1="24.5" x2="30.5" y2="24.5" stroke={BG} strokeWidth="3.2" strokeLinecap="round" />
              <line x1="33.5" y1="24.5" x2="46.5" y2="24.5" stroke={BG} strokeWidth="3.2" strokeLinecap="round" />
            </g>
          </g>
        </>
      );
    case "slate":
      return (
        <>
          <g className="blob-accessory" aria-hidden="true">
            <ellipse cx="14" cy="35" rx="4.2" ry="2.6" fill={EYE} opacity="0.28" />
            <ellipse cx="50" cy="35" rx="4.2" ry="2.6" fill={EYE} opacity="0.28" />
          </g>
          <g className="blob-eyes-follow">
            <g className="blob-eyes-dart">
              <path className="blob-eye" d="M17 28 Q24 35.5 31 28" fill="none" stroke={EYE} strokeWidth="3.5" strokeLinecap="round" />
              <path className="blob-eye" d="M33 28 Q40 35.5 47 28" fill="none" stroke={EYE} strokeWidth="3.5" strokeLinecap="round" />
            </g>
          </g>
        </>
      );
    case "peach":
      return (
        <>
          <g className="blob-accessory" aria-hidden="true">
            <path d="M49 9 L43 5 L43 13 Z" fill={EYE} />
            <path d="M49 9 L55 5 L55 13 Z" fill={EYE} />
            <circle cx="49" cy="9" r="2.1" fill={EYE} />
          </g>
          <g className="blob-eyes-follow">
            <g className="blob-eyes-dart">
              <path className="blob-eye" d={SPARKLE} transform="translate(24 28)" fill={EYE} />
              <path className="blob-eye" d={SPARKLE} transform="translate(40 28)" fill={EYE} />
            </g>
          </g>
        </>
      );
    case "mint":
      return (
        <>
          <g className="blob-accessory" aria-hidden="true">
            <line x1="32" y1="7" x2="32" y2="2.5" stroke={EYE} strokeWidth="2.2" strokeLinecap="round" />
            <ellipse cx="35.5" cy="3.5" rx="3.4" ry="2" fill={EYE} transform="rotate(24 35.5 3.5)" />
          </g>
          <g className="blob-eyes-follow">
            <g className="blob-eyes-dart">
              <ellipse className="blob-eye blob-eye--left" cx="24" cy="27" rx="6.5" ry="9.5" />
              <ellipse className="blob-eye blob-eye--right" cx="41" cy="26" rx="6.5" ry="9.5" />
            </g>
          </g>
        </>
      );
    case "sky":
      // Glasses ride in the dart group so the eyes never slide out of
      // the frames while thinking; rims don't blink (no blob-eye class).
      return (
        <>
          <g className="blob-eyes-follow">
            <g className="blob-eyes-dart">
              <circle cx="22" cy="28" r="8.5" fill="none" stroke={EYE} strokeWidth="2.5" />
              <circle cx="42" cy="28" r="8.5" fill="none" stroke={EYE} strokeWidth="2.5" />
              <line x1="30.5" y1="27" x2="33.5" y2="27" stroke={EYE} strokeWidth="2.5" strokeLinecap="round" />
              <circle className="blob-eye" cx="22" cy="28" r="5.5" />
              <circle className="blob-eye" cx="42" cy="28" r="5.5" />
            </g>
          </g>
        </>
      );
    case "lav":
      return (
        <>
          <g className="blob-accessory" aria-hidden="true">
            <path d={SPARKLE} transform="translate(32 6) scale(0.62)" fill={EYE} />
          </g>
          <g className="blob-eyes-follow">
            <g className="blob-eyes-dart">
              <circle className="blob-eye" cx="24" cy="28" r="7" />
              <path className="blob-eye" d="M34 28 Q41 34.5 48 28" fill="none" stroke={EYE} strokeWidth="3.5" strokeLinecap="round" />
            </g>
          </g>
        </>
      );
    case "lemon":
      return (
        <>
          <g className="blob-accessory" aria-hidden="true">
            <line x1="32" y1="6.5" x2="28.5" y2="1.5" stroke={EYE} strokeWidth="2.4" strokeLinecap="round" />
            <line x1="32" y1="6.5" x2="32" y2="1" stroke={EYE} strokeWidth="2.4" strokeLinecap="round" />
            <line x1="32" y1="6.5" x2="35.5" y2="1.5" stroke={EYE} strokeWidth="2.4" strokeLinecap="round" />
          </g>
          <g className="blob-eyes-follow">
            <g className="blob-eyes-dart">
              <ellipse className="blob-eye blob-eye--left" cx="24" cy="27" rx="7" ry="10" />
              <ellipse className="blob-eye blob-eye--right" cx="40" cy="27" rx="7" ry="10" />
            </g>
          </g>
        </>
      );
  }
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
      style={{ width: size, height: size, ...(color ? { "--blob-bg": color } as React.CSSProperties : {}) }}
      role="img"
      aria-label={`${name} avatar`}
      onMouseMove={trackCursor}
      onMouseLeave={resetEyes}
    >
      <span className="blob-avatar-body" aria-hidden="true">
        <svg className="blob-avatar-face" viewBox="0 0 64 64" aria-hidden="true">
          <VariantFace variant={variant} />
        </svg>
      </span>
    </span>
  );
}
