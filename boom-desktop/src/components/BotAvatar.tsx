import { memo, useEffect, useId, useMemo, useRef, useState } from "react";
import "./BotAvatar.css";

/**
 * BotAvatar — the clay avatar system, cloned from the Grok Bot
 * avatar maker (grokbots.ai/studio) and the lifecycle described in
 * xAI's "Designing Grok Bot" post.
 *
 * Construction is identical for every bot: a soft clay blob — one
 * flat silhouette filled with a radial gradient (pale highlight
 * upper-left, deepening to the bot's colour at the lower-right), no
 * outline, no limbs, no mouth. The face is a pair of white eye
 * shapes only; identity comes from controlled variation:
 *
 *   8 shapes  circle · pebble · squircle · capsule · triangle ·
 *             hexagon · cloud · droplet
 *   16 faces  neutral · attentive · surprised · excited · happy ·
 *             laughing · angry · sad · scared · suspicious ·
 *             confused · curious · proud · shy · unimpressed ·
 *             sleepy        (eye pairs only — there is no mouth)
 *   12 colours (the maker's swatches, approximations sampled from
 *             the studio UI)
 *
 * Shape + face persist in the existing `avatar_variant` field as
 * "<shape>" or "<shape>.<face>"; colour in `avatar_color`.
 *
 * All 15 of the maker's animations are implemented: idle is the
 * continuous state (eyes track the cursor, gentle breathing, natural
 * blink); thinking collapses the body into three dots; the rest are
 * one-shots — some wired to status changes (waiting → notification,
 * blocked → alert, happy → burst), wink plays on hover, and the
 * full set can be previewed from the bot panel's Move grid via the
 * `playAnimation` prop.
 */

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

export const BOT_AVATAR_SHAPES = [
  "circle", "pebble", "squircle", "capsule",
  "triangle", "hexagon", "cloud", "droplet",
] as const;
export type BotAvatarShape = (typeof BOT_AVATAR_SHAPES)[number];

export const BOT_AVATAR_FACES = [
  "neutral", "attentive", "surprised", "excited", "happy", "laughing",
  "angry", "sad", "scared", "suspicious", "confused", "curious",
  "proud", "shy", "unimpressed", "sleepy",
] as const;
export type BotAvatarFace = (typeof BOT_AVATAR_FACES)[number];

/** Kept name for existing consumers: the pickable shape keys. */
export const BOT_AVATAR_VARIANTS = BOT_AVATAR_SHAPES;
export type BotAvatarVariant = BotAvatarShape;

/** The maker's 15 animations, in studio order. */
export const BOT_AVATAR_ANIMATIONS = [
  "idle", "thinking", "wink", "wide-eyes", "alert", "notification",
  "exclamation", "sleep", "egg", "hexagon", "play", "orbit",
  "swirl", "burst", "comet",
] as const;
export type BotAvatarAnimation = (typeof BOT_AVATAR_ANIMATIONS)[number];

/** The maker's 12 colour swatches (sampled approximations). */
export const BOT_AVATAR_COLORS = [
  "#111111", "#8a5a33", "#e5484d", "#f76b15", "#f5b301", "#22c55e",
  "#14b8a6", "#3b82f6", "#8b5cf6", "#ec4899", "#9ca3af", "#f2efe9",
];

/** The stock bot emojis. Bots still carrying either get the clay
 *  avatar; any other emoji is treated as a chosen icon avatar.
 *  (🦉 was the original stock; 🤖 is what the backend assigns when
 *  a bot is created without an emoji, and what the old create
 *  dialog pre-selected — both mean "no emoji chosen".) */
export const DEFAULT_BOT_EMOJI = "🦉";
const STOCK_EMOJIS = new Set(["🦉", "🤖"]);

/** Shape names from earlier avatar systems + the short-lived disc
 *  icon keys, mapped onto clay shapes so old bots keep a sensible
 *  silhouette. */
const LEGACY_SHAPE_MAP: Record<string, BotAvatarShape> = {
  blob: "pebble", amoeba: "pebble", wave: "pebble", puff: "cloud",
  oval: "capsule", drop: "droplet", gem: "hexagon", hat: "circle",
  flower: "circle", star: "circle",
  robot: "squircle", clapper: "squircle", camera: "circle",
  ghost: "droplet", flame: "droplet", bell: "circle", play: "triangle",
  scissors: "triangle", chart: "squircle", pen: "capsule",
  music: "circle",
  smile: "circle", grin: "circle", sleepy: "circle", happy: "circle",
};

/** Faces implied by a few legacy bare words. */
const LEGACY_FACE_MAP: Record<string, BotAvatarFace> = {
  smile: "happy", grin: "laughing", sleepy: "sleepy", happy: "happy",
};

export interface AvatarLook {
  shape: BotAvatarShape;
  face: BotAvatarFace;
}

const isShape = (v: unknown): v is BotAvatarShape =>
  typeof v === "string" && (BOT_AVATAR_SHAPES as readonly string[]).includes(v);
const isFace = (v: unknown): v is BotAvatarFace =>
  typeof v === "string" && (BOT_AVATAR_FACES as readonly string[]).includes(v);

/** Parse a stored variant ("<shape>" / "<shape>.<face>", legacy
 *  names included). Null when the string names nothing known. */
export function parseAvatarVariant(v: unknown): AvatarLook | null {
  if (typeof v !== "string" || !v) return null;
  const [head, tail] = v.split(".");
  const shape = isShape(head) ? head : LEGACY_SHAPE_MAP[head];
  if (!shape) return null;
  const face = isFace(tail) ? tail : LEGACY_FACE_MAP[head];
  return { shape, face: face ?? "neutral" };
}

/** True when the string is a valid stored variant. */
export function isAvatarVariant(v: unknown): boolean {
  return parseAvatarVariant(v) !== null;
}

/** The full look for a bot: explicit choice wins, else the id hash
 *  picks a stable shape + face. */
export function resolveAvatarLook(botId: string, override?: string | null): AvatarLook {
  const parsed = parseAvatarVariant(override);
  if (parsed) {
    // A bare shape with no face keeps the hash face for variety.
    if (typeof override === "string" && !override.includes(".")) {
      return { shape: parsed.shape, face: botFace(botId) };
    }
    return parsed;
  }
  return { shape: botShape(botId), face: botFace(botId) };
}

/** Compat: just the shape half of the resolved look. */
export function resolveAvatarVariant(botId: string, override?: string | null): BotAvatarVariant {
  return resolveAvatarLook(botId, override).shape;
}

/** djb2 hash of the bot id. Deterministic per bot. */
export function botHue(botId: string): number {
  let h = 5381;
  for (let i = 0; i < botId.length; i++) h = ((h << 5) + h + botId.charCodeAt(i)) | 0;
  return Math.abs(h);
}

export function botShape(botId: string): BotAvatarShape {
  return BOT_AVATAR_SHAPES[botHue(botId) % BOT_AVATAR_SHAPES.length];
}
export function botFace(botId: string): BotAvatarFace {
  return BOT_AVATAR_FACES[Math.floor(botHue(botId) / 8) % BOT_AVATAR_FACES.length];
}
/** Compat alias (older callers asked for a single variant). */
export const botVariant = botShape;

/** The bot's colour: stored colour wins, else the hash picks one
 *  of the 12 swatches. */
export function botColor(botId: string, override?: string | null): string {
  if (override && /^#[0-9a-fA-F]{6}$/.test(override)) return override;
  return BOT_AVATAR_COLORS[botHue(botId) % BOT_AVATAR_COLORS.length];
}

/* --- colour shading for the clay gradient ------------------------- */

function mix(hex: string, target: string, amt: number): string {
  const p = (s: string, i: number) => parseInt(s.slice(i, i + 2), 16);
  const [r, g, b] = [p(hex, 1), p(hex, 3), p(hex, 5)];
  const [tr, tg, tb] = [p(target, 1), p(target, 3), p(target, 5)];
  const c = (a: number, t: number) => Math.round(a + (t - a) * amt);
  return `rgb(${c(r, tr)}, ${c(g, tg)}, ${c(b, tb)})`;
}

/* --- shapes -------------------------------------------------------- */

function ShapeBody({ shape, fill }: { shape: BotAvatarShape; fill: string }) {
  switch (shape) {
    case "circle":
      return <circle cx="32" cy="32" r="26.5" fill={fill} />;
    case "pebble":
      return (
        <path
          fill={fill}
          d="M13.5 21.5 C20 11 43 8.5 50.5 16.5 C58 24.5 56.5 39 48.5 47.5 C40 56.5 21 56 14.5 46 C8.5 37 8 29 13.5 21.5 Z"
        />
      );
    case "squircle":
      return <rect x="8.5" y="11.5" width="47" height="41" rx="14" fill={fill} />;
    case "capsule":
      return <rect x="4" y="18" width="56" height="28" rx="14" fill={fill} />;
    case "triangle":
      return (
        <path
          fill={fill}
          d="M32 7.5 C34.6 7.5 36.3 9.4 37.9 12.7 L53.4 43.4 C55.7 48 52.9 52.2 47.8 52.2 L16.2 52.2 C11.1 52.2 8.3 48 10.6 43.4 L26.1 12.7 C27.7 9.4 29.4 7.5 32 7.5 Z"
        />
      );
    case "hexagon":
      return (
        <path
          fill={fill}
          d="M32 5.5 L50.5 16.2 Q54.8 18.7 54.8 23.6 L54.8 40.4 Q54.8 45.3 50.5 47.8 L32 58.5 L13.5 47.8 Q9.2 45.3 9.2 40.4 L9.2 23.6 Q9.2 18.7 13.5 16.2 Z"
        />
      );
    case "cloud":
      return (
        <path
          fill={fill}
          d="M17.5 49 C10.8 49 6.6 43.6 8.1 37.6 C4.4 30.8 8.2 22.2 15.8 21.8 C16.9 14.2 25.4 9.4 32.8 12.4 C37.4 6.3 48.2 7.9 51.3 15.4 C58.8 16.9 61.2 25.6 56.7 31.1 C59.6 37.8 55.4 45.2 47.9 45.6 C46.3 48.1 43.4 49 39.9 49 Z"
        />
      );
    case "droplet":
      return (
        <path
          fill={fill}
          d="M32 5 C35.5 13.5 46 25.5 46 37.5 C46 47.5 39.8 54.5 32 54.5 C24.2 54.5 18 47.5 18 37.5 C18 25.5 28.5 13.5 32 5 Z"
        />
      );
  }
}

/* --- faces (white eye pairs — never a mouth) ----------------------- */

function Pill({
  cx, cy, w, h, rot = 0, side,
}: { cx: number; cy: number; w: number; h: number; rot?: number; side: "l" | "r" }) {
  return (
    <rect
      className={`clay-eye clay-eye-${side}`}
      x={cx - w / 2}
      y={cy - h / 2}
      width={w}
      height={h}
      rx={Math.min(w, h) / 2}
      transform={rot ? `rotate(${rot} ${cx} ${cy})` : undefined}
      fill="#fff"
    />
  );
}
function Dot({ cx, cy, r, side }: { cx: number; cy: number; r: number; side: "l" | "r" }) {
  return <circle className={`clay-eye clay-eye-${side}`} cx={cx} cy={cy} r={r} fill="#fff" />;
}

/** Eye pair for a face. Base centre y = 29 (slightly above middle,
 *  as in the maker); per-face offsets baked into the specs. */
function FaceEyes({ face }: { face: BotAvatarFace | "wide" }) {
  switch (face) {
    case "neutral":
      return (<><Pill side="l" cx={25.8} cy={29} w={5.6} h={13} rot={-4} /><Pill side="r" cx={38.2} cy={29} w={5.6} h={13} rot={-4} /></>);
    case "attentive":
      return (<><Pill side="l" cx={26.5} cy={29} w={4.6} h={10} rot={-5} /><Pill side="r" cx={37.5} cy={29} w={4.6} h={10} rot={-5} /></>);
    case "surprised":
      return (<><Pill side="l" cx={24} cy={31} w={8} h={11} /><Pill side="r" cx={40} cy={31} w={8} h={11} /></>);
    case "excited":
      return (<><Pill side="l" cx={23} cy={29} w={8.5} h={4.6} /><Pill side="r" cx={41} cy={29} w={8.5} h={4.6} /></>);
    case "happy":
      return (<><Dot side="l" cx={26} cy={29} r={3.1} /><Dot side="r" cx={38} cy={29} r={3.1} /></>);
    case "laughing":
      return (<><Pill side="l" cx={25.5} cy={29} w={9.5} h={3.8} rot={-16} /><Pill side="r" cx={38.5} cy={29} w={9.5} h={3.8} rot={16} /></>);
    case "angry":
      return (<><Pill side="l" cx={25.5} cy={29} w={9.5} h={3.6} rot={22} /><Pill side="r" cx={38.5} cy={29} w={9.5} h={3.6} rot={-22} /></>);
    case "sad":
      return (<><Pill side="l" cx={25.5} cy={30.5} w={5} h={8.5} rot={-13} /><Pill side="r" cx={38.5} cy={30.5} w={5} h={8.5} rot={13} /></>);
    case "scared":
      return (<><Pill side="l" cx={27} cy={29} w={7} h={14.5} /><Pill side="r" cx={37} cy={29} w={7} h={14.5} /></>);
    case "suspicious":
      return (<><Pill side="l" cx={26} cy={29} w={5.6} h={12.5} /><Dot side="r" cx={38.5} cy={29} r={2.7} /></>);
    case "confused":
      return (<><Pill side="l" cx={26} cy={29} w={5.6} h={12.5} /><Pill side="r" cx={38} cy={29} w={7.5} h={4.2} /></>);
    case "curious":
      return (<><Pill side="l" cx={26} cy={29} w={5.6} h={12.5} /><Pill side="r" cx={38} cy={29.5} w={4.6} h={9.5} /></>);
    case "proud":
      return (<><Pill side="l" cx={23} cy={29} w={8.5} h={4.6} rot={-8} /><Pill side="r" cx={41} cy={29} w={8.5} h={4.6} rot={8} /></>);
    case "shy":
      return (<><Pill side="l" cx={26} cy={33} w={4.6} h={8} /><Pill side="r" cx={38} cy={33} w={4.6} h={8} /></>);
    case "unimpressed":
      return (<><Pill side="l" cx={25.5} cy={29} w={9} h={3} /><Pill side="r" cx={38.5} cy={29} w={9} h={3} /></>);
    case "sleepy":
      return (<><Dot side="l" cx={26} cy={33.5} r={2.3} /><Dot side="r" cx={38} cy={33.5} r={2.3} /></>);
    case "wide":
      return (<><Pill side="l" cx={25.8} cy={29} w={5.8} h={15.5} /><Pill side="r" cx={38.2} cy={29} w={5.8} h={15.5} /></>);
  }
}

/** Vertical eye offset per shape so the pair sits on the mass. */
const SHAPE_EYE_DY: Record<BotAvatarShape, number> = {
  circle: 0, pebble: 0, squircle: 0, capsule: 1,
  triangle: 5, hexagon: 0, cloud: 1, droplet: -1,
};

/* --- component ------------------------------------------------------ */

interface BotAvatarProps {
  /** Stable bot id — hashed into a deterministic look. */
  botId: string;
  /** Explicit look (`bot.avatar_variant`): "<shape>" or
   *  "<shape>.<face>". Null/unknown falls back to the id hash. */
  avatarVariant?: string | null;
  /** Bot display name — aria-label. */
  name: string;
  /** Bot emoji (bot.avatar_emoji). Rendered centered on the clay
   *  body when set to anything other than the default owl; the owl
   *  (or no emoji) falls through to the clay face. */
  emoji?: string;
  /** Pixel size of the avatar. Defaults to 36. */
  size?: number;
  /** Motion/state variant. Defaults to "idle". */
  status?: BotAvatarStatus;
  /** When false, render statically (no CSS animation). Defaults to true. */
  animated?: boolean;
  className?: string;
  /** Custom body colour — overrides the stored/hash colour. */
  color?: string;
  /** One-shot animation to play (Move-grid previews). Change
   *  `playNonce` to replay the same animation. */
  playAnimation?: BotAvatarAnimation | null;
  playNonce?: number;
}

export const BotAvatar = memo(function BotAvatar({
  botId,
  avatarVariant,
  name,
  emoji,
  size = 36,
  status = "idle",
  animated = true,
  className,
  color,
  playAnimation,
  playNonce,
}: BotAvatarProps) {
  const look = resolveAvatarLook(botId, avatarVariant);
  const base = botColor(botId, color);
  const gradId = useId().replace(/[^a-zA-Z0-9]/g, "");
  const wrapRef = useRef<HTMLSpanElement>(null);
  const [glance, setGlance] = useState({ x: 0, y: 0 });
  const [oneShot, setOneShot] = useState<{ name: BotAvatarAnimation; key: number } | null>(null);
  const prevStatus = useRef(status);

  const customEmoji = emoji && !STOCK_EMOJIS.has(emoji) ? emoji : null;
  const thinking = status === "thinking";
  const offline = status === "offline";

  /* One-shots wired to status changes: waiting → notification,
   * blocked → alert, happy → burst (the maker's celebration). */
  useEffect(() => {
    if (!animated || offline) return;
    if (status !== prevStatus.current) {
      prevStatus.current = status;
      if (status === "waiting") setOneShot({ name: "notification", key: Date.now() });
      else if (status === "blocked") setOneShot({ name: "alert", key: Date.now() });
      else if (status === "happy") setOneShot({ name: "burst", key: Date.now() });
    }
  }, [status, animated, offline]);

  /* External one-shot requests (Move grid). */
  useEffect(() => {
    if (!playAnimation || !animated) return;
    setOneShot({ name: playAnimation, key: playNonce ?? Date.now() });
  }, [playAnimation, playNonce, animated]);

  useEffect(() => {
    if (!oneShot) return;
    const t = setTimeout(() => setOneShot(null), 2100);
    return () => clearTimeout(t);
  }, [oneShot]);

  /* Idle life: eyes track the cursor (the maker's signature), with
   * an occasional idle glance when the cursor is still. */
  useEffect(() => {
    if (!animated || offline || thinking) return;
    let raf = 0;
    let lastMove = Date.now();
    const onMove = (e: MouseEvent) => {
      lastMove = Date.now();
      cancelAnimationFrame(raf);
      raf = requestAnimationFrame(() => {
        const el = wrapRef.current;
        if (!el) return;
        const r = el.getBoundingClientRect();
        const dx = e.clientX - (r.left + r.width / 2);
        const dy = e.clientY - (r.top + r.height / 2);
        const d = Math.hypot(dx, dy) || 1;
        const m = Math.min(2.4, d / 60);
        setGlance({ x: (dx / d) * m, y: (dy / d) * m * 0.7 });
      });
    };
    const glanceTimer = setInterval(() => {
      if (Date.now() - lastMove < 4000) return;
      setGlance((g) => (g.x === 0 ? { x: 1.8, y: 0.3 } : { x: 0, y: 0 }));
    }, 2800);
    window.addEventListener("mousemove", onMove);
    return () => {
      window.removeEventListener("mousemove", onMove);
      clearInterval(glanceTimer);
      cancelAnimationFrame(raf);
    };
  }, [animated, offline, thinking]);

  /* Face shown: status overrides the bot's own face where the
   * lifecycle calls for it (xAI: the avatar carries the state). */
  const faceForStatus: BotAvatarFace | "wide" =
    oneShot?.name === "notification"
      ? "surprised"
      : oneShot?.name === "burst" || status === "happy"
        ? "happy"
        : status === "working"
          ? "wide"
          : status === "waiting"
            ? "surprised"
            : status === "blocked"
              ? "sad"
              : offline
                ? "sleepy"
                : look.face;

  const showBadge = status === "waiting" || oneShot?.name === "notification";
  const morphShape: BotAvatarShape | null =
    oneShot?.name === "hexagon"
      ? "hexagon"
      : oneShot?.name === "play" || oneShot?.name === "orbit"
        ? "triangle"
        : null;

  const classes = useMemo(
    () =>
      [
        "clay-avatar",
        `clay--${look.shape}`,
        `clay--${status}`,
        animated ? "" : "clay--static",
        offline ? "clay--offline" : "",
        oneShot ? `clay--anim-${oneShot.name}` : "",
        className ?? "",
      ]
        .filter(Boolean)
        .join(" "),
    [look.shape, status, animated, offline, oneShot, className],
  );

  const light = mix(base, "#ffffff", 0.45);
  const dark = mix(base, "#000000", 0.1);

  return (
    <span
      ref={wrapRef}
      className={classes}
      style={{ width: size, height: size }}
      role="img"
      aria-label={name}
      title={name}
    >
      <svg className="clay-svg" viewBox="0 0 64 64" width={size} height={size} aria-hidden="true">
        <defs>
          <radialGradient id={gradId} cx="32%" cy="26%" r="88%">
            <stop offset="0%" stopColor={light} />
            <stop offset="55%" stopColor={base} />
            <stop offset="100%" stopColor={dark} />
          </radialGradient>
        </defs>

        {/* Thinking: the body collapses into three dots. */}
        {thinking && (
          <g className="clay-dots">
            <circle cx="20" cy="32" r="5.5" fill={dark} />
            <circle cx="32" cy="32" r="5.5" fill={base} />
            <circle cx="44" cy="32" r="5.5" fill={light} />
          </g>
        )}

        <g className="clay-body">
          <ShapeBody shape={look.shape} fill={`url(#${gradId})`} />
          {/* Morph targets (hexagon / play / orbit one-shots).
              Orbit's triangle points DOWN, as in the maker. */}
          {morphShape && (
            <g className="clay-morph">
              {oneShot?.name === "orbit" ? (
                <g transform="rotate(180 32 32)">
                  <ShapeBody shape={morphShape} fill={`url(#${gradId})`} />
                </g>
              ) : (
                <ShapeBody shape={morphShape} fill={`url(#${gradId})`} />
              )}
            </g>
          )}
          {/* Alert / exclamation: the body becomes a "!". */}
          {(oneShot?.name === "alert" || oneShot?.name === "exclamation") && (
            <g className="clay-bang">
              <rect x="28.6" y="12" width="6.8" height="27" rx="3.4" fill={`url(#${gradId})`} />
              <circle cx="32" cy="47.5" r="4.1" fill={`url(#${gradId})`} />
            </g>
          )}
          {/* Burst fragments. */}
          {oneShot?.name === "burst" && (
            <g className="clay-frags">
              <circle cx="32" cy="32" r="4.5" fill={base} />
              <circle cx="32" cy="32" r="3.4" fill={base} />
              <circle cx="32" cy="32" r="3" fill={base} />
              <circle cx="32" cy="32" r="2.6" fill={base} />
              <circle cx="32" cy="32" r="2.2" fill={base} />
            </g>
          )}
          {/* Orbit / swirl rings. */}
          {(oneShot?.name === "orbit" || oneShot?.name === "swirl") && (
            <g className="clay-rings">
              <ellipse cx="32" cy="32" rx="27" ry="10" fill="none" stroke="#22c55e" strokeWidth="1.7" transform="rotate(90 32 32)" />
              <ellipse cx="32" cy="32" rx="27" ry="10" fill="none" stroke="#f5b301" strokeWidth="1.7" />
              <ellipse cx="32" cy="32" rx="27" ry="10" fill="none" stroke="#ec4899" strokeWidth="1.7" transform="rotate(55 32 32)" />
            </g>
          )}
          {oneShot?.name === "play" && (
            <path
              className="clay-swoosh"
              d="M10 46 A 30 30 0 0 1 54 18"
              fill="none"
              stroke="#ec4899"
              strokeWidth="2"
              strokeLinecap="round"
            />
          )}
          {/* Comet trail. */}
          {oneShot?.name === "comet" && (
            <g className="clay-trail">
              <circle cx="20" cy="40" r="3" fill="#8b5cf6" />
              <circle cx="26" cy="36" r="2.4" fill="#22c55e" />
              <circle cx="31" cy="33" r="1.8" fill="#f76b15" />
            </g>
          )}

          {customEmoji ? (
            <text
              x="32"
              y="34"
              textAnchor="middle"
              dominantBaseline="central"
              fontSize={size * 0.44}
              className="clay-emoji"
            >
              {customEmoji}
            </text>
          ) : (
            !thinking && (
              <g
                className="clay-eyes-move"
                transform={`translate(${glance.x} ${glance.y + SHAPE_EYE_DY[look.shape]})`}
              >
                <g className="clay-eyes">
                  <FaceEyes face={oneShot?.name === "egg" ? "unimpressed" : faceForStatus} />
                </g>
              </g>
            )
          )}

          {/* Notification badge: bot-coloured dot with a white ring. */}
          {showBadge && (
            <circle className="clay-badge" cx="52" cy="12" r="5.5" fill={base} stroke="#fff" strokeWidth="2" />
          )}
        </g>
      </svg>
    </span>
  );
});
