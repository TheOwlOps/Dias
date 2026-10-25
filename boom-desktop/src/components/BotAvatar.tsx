// BotAvatar.tsx — bot avatars for Boom desktop, rendered by the
// bloub engine (src/components/bloub/): a faithful, measurement-based
// recreation of the x.ai Grok Bot avatar by Jérémy Perret (MIT —
// see bloub/LICENSE-bloub.txt). One flat-filled silhouette morphs
// between states; the eyes are real holes punched through the body
// (SVG mask), leaning \\ at ~26°, and they track the cursor on large
// avatars. Boom stores a bot's look as avatar_variant
// "<shape>[.<face>]" plus a hex colour; this file maps those onto
// the engine's shapes / expressions / states:
//
//   status idle      -> state idle        one-shots (Move grid):
//   status thinking  -> state thinking    wink, wide-eyes -> wide,
//   status working   -> state wide        notification -> notify,
//   status waiting   -> state notify      exclamation -> exclaim,
//   status blocked   -> state alert       sleep, egg, hexagon, play,
//   status happy     -> burst, then idle  orbit, swirl, burst, comet
//   status offline   -> state sleep (+ grayscale)

import { memo, useEffect, useId, useRef, useState } from "react";
import { BotEngine, type BotFrame } from "./bloub/engine";
import { SHAPE_BY_ID } from "./bloub/skins";
import { EXPRESSION_BY_ID, type BotExpression } from "./bloub/expressions";
import { STATE_BY_ID, type StateId } from "./bloub/states";
import { DEMI_VIEWBOX, RAYON } from "./bloub/repere";
import { NOTIF_BLUE } from "./bloub/decor";
import { clamp, easings } from "./bloub/math";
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

/** The maker's 12 colour swatches (bloub's measured palette). */
export const BOT_AVATAR_COLORS = [
  "#0a0a0c", "#8b5e3c", "#e8483f", "#f08a24", "#f0b429", "#3ecf8e",
  "#2fbfa0", "#3b93f0", "#8b5cf6", "#e152b0", "#a3a3a3", "#f1efe9",
];

/** The stock bot emojis. Bots still carrying either get the avatar;
 *  any other emoji is treated as a chosen icon avatar. (🦉 was the
 *  original stock; 🤖 is what the backend assigns when a bot is
 *  created without an emoji — both mean "no emoji chosen".) */
export const DEFAULT_BOT_EMOJI = "🦉";
const STOCK_EMOJIS = new Set(["🦉", "🤖"]);

/** Shape names from earlier avatar systems + the short-lived disc
 *  icon keys, mapped onto current shapes so old bots keep a sensible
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

/* --- Boom <-> bloub mappings --------------------------------------- */

const SHAPE_FR: Record<BotAvatarShape, string> = {
  circle: "cercle", pebble: "galet", squircle: "squircle", capsule: "capsule",
  triangle: "triangle", hexagon: "hexagone", cloud: "nuage", droplet: "goutte",
};

const FACE_FR: Record<BotAvatarFace, string> = {
  neutral: "neutre", attentive: "attentif", surprised: "surpris",
  excited: "excite", happy: "heureux", laughing: "hilare", angry: "colere",
  sad: "triste", scared: "effraye", suspicious: "mefiant",
  confused: "confus", curious: "curieux", proud: "fier", shy: "timide",
  unimpressed: "blase", sleepy: "somnolent",
};

const ANIM_STATE: Record<BotAvatarAnimation, StateId> = {
  idle: "idle", thinking: "thinking", wink: "wink", "wide-eyes": "wide",
  alert: "alert", notification: "notify", exclamation: "exclaim",
  sleep: "sleep", egg: "egg", hexagon: "hexagon", play: "play",
  orbit: "orbit", swirl: "swirl", burst: "burst", comet: "comet",
};

const STATUS_STATE: Record<BotAvatarStatus, StateId> = {
  online: "idle", offline: "sleep", thinking: "thinking", idle: "idle",
  speaking: "idle", working: "wide", waiting: "notify", blocked: "alert",
  happy: "idle", streaming: "idle",
};

/** Characteristic mid-pose time (s) for frozen Move-grid previews. */
const FROZEN_AT: Record<BotAvatarAnimation, number> = {
  idle: 0.6, thinking: 1.1, wink: 0.5, "wide-eyes": 0.7, alert: 1.2,
  notification: 0.9, exclamation: 1.1, sleep: 1.4, egg: 0.9,
  hexagon: 0.8, play: 1.1, orbit: 1.7, swirl: 0.7, burst: 0.8, comet: 1.1,
};

function shapeRadii(shape: BotAvatarShape): number[] | null {
  return SHAPE_BY_ID.get(SHAPE_FR[shape])?.radii ?? null;
}

function expressionFor(face: BotAvatarFace): BotExpression | null {
  return EXPRESSION_BY_ID.get(FACE_FR[face]) ?? null;
}

/* --- frame rendering ------------------------------------------------- */

function FrameSvg({
  frame,
  ink,
  uid,
  size,
  emoji,
}: {
  frame: BotFrame;
  ink: string;
  uid: string;
  size: number;
  emoji: string | null;
}) {
  const maskId = `bloub-mask-${uid}`;
  const dot = (d: BotFrame["dots"][number], key: string) => {
    const fill = d.color ?? ink;
    const opacity = d.depth === undefined ? d.opacity : d.opacity * (1 - d.depth * 0.8);
    return d.d ? (
      <path
        key={key}
        d={d.d}
        fill={fill}
        opacity={opacity}
        transform={`translate(${d.x} ${d.y}) rotate(${d.rot ?? 0}) scale(${RAYON})`}
      />
    ) : (
      <circle key={key} cx={d.x} cy={d.y} r={d.r} fill={fill} opacity={opacity} />
    );
  };
  return (
    <svg
      className="bloub-svg"
      viewBox={`${-DEMI_VIEWBOX} ${-DEMI_VIEWBOX} ${DEMI_VIEWBOX * 2} ${DEMI_VIEWBOX * 2}`}
      width={size}
      height={size}
      aria-hidden="true"
    >
      <defs>
        <mask
          id={maskId}
          maskUnits="userSpaceOnUse"
          x={-DEMI_VIEWBOX}
          y={-DEMI_VIEWBOX}
          width={DEMI_VIEWBOX * 2}
          height={DEMI_VIEWBOX * 2}
        >
          <path d={frame.bodyPath} fill="#fff" />
          {frame.eyes.map((eye, i) => (
            <path key={i} d={eye.d} transform={eye.matrix} opacity={eye.alpha} fill="#000" />
          ))}
          {frame.notch && (
            <circle cx={frame.notch.x} cy={frame.notch.y} r={frame.notch.r} fill="#000" />
          )}
        </mask>
        {frame.arcs.map((arc) => (
          <linearGradient
            key={arc.id}
            id={`${uid}-${arc.id}`}
            gradientUnits="userSpaceOnUse"
            x1={arc.grad.x1}
            y1={arc.grad.y1}
            x2={arc.grad.x2}
            y2={arc.grad.y2}
          >
            {arc.grad.stops.map((c, i) => (
              <stop
                key={i}
                offset={arc.grad.stops.length > 1 ? i / (arc.grad.stops.length - 1) : 0}
                stopColor={c}
              />
            ))}
          </linearGradient>
        ))}
      </defs>

      {/* Back halves of the orbit rings (occluded by the body). */}
      <g fill="none" strokeLinecap="round">
        {frame.arcs.map((arc) => (
          <path
            key={`b${arc.id}`}
            d={arc.back}
            stroke={`url(#${uid}-${arc.id})`}
            strokeWidth={arc.width}
            opacity={arc.opacity}
          />
        ))}
      </g>

      {frame.dotsBehind && (
        <g>{frame.dots.map((d, i) => dot(d, `pb${i}`))}</g>
      )}

      <g opacity={frame.bodyAlpha}>
        {/* Paper underlay: the eyes are holes, so whatever sits
            behind the body must not leak through them (orbit rings
            and burst particles pass behind). Filled with the page
            background token so the holes read as the surface. */}
        <path
          d={frame.bodyPath}
          style={{ fill: "var(--bg)" }}
          stroke="rgba(135,135,135,0.28)"
          strokeWidth={1.6}
        />
        <g mask={`url(#${maskId})`}>
          <rect
            x={-DEMI_VIEWBOX}
            y={-DEMI_VIEWBOX}
            width={DEMI_VIEWBOX * 2}
            height={DEMI_VIEWBOX * 2}
            fill={ink}
          />
        </g>
      </g>

      {!frame.dotsBehind && <g>{frame.dots.map((d, i) => dot(d, `pf${i}`))}</g>}

      {frame.notif && (
        <circle cx={frame.notif.x} cy={frame.notif.y} r={frame.notif.r} fill={NOTIF_BLUE} />
      )}

      <g fill="none" strokeLinecap="round">
        {frame.arcs.map((arc) => (
          <path
            key={`f${arc.id}`}
            d={arc.front}
            stroke={`url(#${uid}-${arc.id})`}
            strokeWidth={arc.width}
            opacity={arc.opacity}
          />
        ))}
      </g>

      {emoji && (
        <text
          x="0"
          y="0"
          textAnchor="middle"
          dominantBaseline="central"
          fontSize={128}
        >
          {emoji}
        </text>
      )}
    </svg>
  );
}

/* --- component ------------------------------------------------------- */

interface BotAvatarProps {
  /** Stable bot id — hashed into a deterministic look. */
  botId: string;
  /** Explicit look (`bot.avatar_variant`): "<shape>" or
   *  "<shape>.<face>". Null/unknown falls back to the id hash. */
  avatarVariant?: string | null;
  /** Bot display name — aria-label. */
  name: string;
  /** Bot emoji (bot.avatar_emoji). The stock owl/robot fall through
   *  to the avatar; any other emoji renders as an icon avatar. */
  emoji?: string;
  /** Pixel size of the avatar. Defaults to 36. */
  size?: number;
  /** Motion/state variant. Defaults to "idle". */
  status?: BotAvatarStatus;
  /** When false, render one frozen frame (no loop). Defaults to true. */
  animated?: boolean;
  className?: string;
  /** Custom body colour — overrides the stored/hash colour. */
  color?: string;
  /** One-shot animation to play (Move-grid previews). Change
   *  `playNonce` to replay the same animation. */
  playAnimation?: BotAvatarAnimation | null;
  playNonce?: number;
  /** Frozen previews (picker tiles): render this state instead of
   *  the status state, at `frozenAt` seconds into it. */
  previewState?: BotAvatarAnimation;
  frozenAt?: number;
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
  previewState,
  frozenAt,
}: BotAvatarProps) {
  const look = resolveAvatarLook(botId, avatarVariant);
  const ink = botColor(botId, color);
  const uid = useId().replace(/[^a-zA-Z0-9]/g, "");
  const customEmoji = emoji && !STOCK_EMOJIS.has(emoji) ? emoji : null;
  const offline = status === "offline";
  const frozen = !animated || frozenAt !== undefined;

  const baseState: StateId = previewState
    ? ANIM_STATE[previewState]
    : STATUS_STATE[status];

  const engineRef = useRef<BotEngine | null>(null);
  const wrapRef = useRef<HTMLSpanElement>(null);
  const clockRef = useRef(0);
  const baseRef = useRef(baseState);
  baseRef.current = baseState;
  const returnTimer = useRef<number | null>(null);

  const makeEngine = () => {
    const e = new BotEngine(
      RAYON,
      baseRef.current,
      shapeRadii(look.shape),
      expressionFor(look.face),
    );
    engineRef.current = e;
    return e;
  };
  if (engineRef.current === null) makeEngine();

  const frozenTime = frozenAt ?? (previewState ? FROZEN_AT[previewState] : FROZEN_AT.idle);
  const [frame, setFrame] = useState<BotFrame>(() =>
    engineRef.current!.sample(frozen ? frozenTime : 0),
  );

  /* Frozen rendering: resample once whenever the inputs change. */
  useEffect(() => {
    if (!frozen) return;
    const e = makeEngine();
    setFrame(e.sample(frozenTime));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [frozen, frozenTime, previewState, look.shape, look.face, ink]);

  /* Live loop. */
  const follow = !frozen && size >= 56;
  useEffect(() => {
    if (frozen) return;
    const engine = engineRef.current!;
    let raf = 0;
    let last = 0;
    let acc = 0;
    const small = size < 56;
    const tick = (ms: number) => {
      raf = requestAnimationFrame(tick);
      const dt = last ? Math.min((ms - last) / 1000, 0.064) : 0;
      last = ms;
      clockRef.current += dt;
      acc += dt;
      // Small avatars (rosters) sample at ~20 fps; heroes at full rate.
      if (small && acc < 0.05) return;
      acc = 0;
      setFrame(engine.sample(clockRef.current));
    };
    raf = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(raf);
  }, [frozen, size]);

  /* Status drives the base state; entering "happy" celebrates with
   * a burst first. */
  const firstStatus = useRef(true);
  useEffect(() => {
    if (frozen) return;
    const engine = engineRef.current!;
    if (firstStatus.current) {
      firstStatus.current = false;
      return;
    }
    if (returnTimer.current !== null) window.clearTimeout(returnTimer.current);
    if (status === "happy") {
      engine.setState("burst", clockRef.current);
      returnTimer.current = window.setTimeout(() => {
        engine.setState(baseRef.current, clockRef.current);
      }, (STATE_BY_ID.get("burst")?.duration ?? 2.6) * 1000);
      return;
    }
    engine.setState(baseState, clockRef.current);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [status, frozen]);

  /* Look (shape/face) morphs. */
  const firstLook = useRef(true);
  useEffect(() => {
    if (frozen) return;
    const engine = engineRef.current!;
    if (firstLook.current) {
      firstLook.current = false;
      return;
    }
    engine.setShape(shapeRadii(look.shape), clockRef.current);
    engine.setExpression(expressionFor(look.face), clockRef.current);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [look.shape, look.face, frozen]);

  /* Move-grid one-shots. */
  useEffect(() => {
    if (frozen || !playAnimation) return;
    const engine = engineRef.current!;
    const state = ANIM_STATE[playAnimation];
    if (returnTimer.current !== null) window.clearTimeout(returnTimer.current);
    engine.setState(state, clockRef.current);
    returnTimer.current = window.setTimeout(() => {
      engine.setState(baseRef.current, clockRef.current);
    }, (STATE_BY_ID.get(state)?.duration ?? 2) * 1000);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [playAnimation, playNonce, frozen]);

  /* Cursor gaze on large avatars (heroes, dialog preview): the eyes
   * live on a sphere in the engine; here we only feed it the pointer
   * target, normalised on the half-window like the original. */
  useEffect(() => {
    if (!follow) return;
    const engine = engineRef.current!;
    let pointer: { x: number; y: number } | null = null;
    let aiming = false;
    let turnSince = 0;
    const onMove = (e: PointerEvent) => {
      if (e.pointerType === "touch") return;
      pointer = { x: e.clientX, y: e.clientY };
    };
    const onLeave = () => {
      pointer = null;
    };
    window.addEventListener("pointermove", onMove);
    document.addEventListener("pointerleave", onLeave);
    const iv = window.setInterval(() => {
      const clock = clockRef.current;
      if (!STATE_BY_ID.get(engine.state)?.baseFace) {
        if (aiming) {
          engine.setLook(null, clock);
          aiming = false;
        }
        return;
      }
      if (!aiming) turnSince = clock;
      aiming = true;
      const el = wrapRef.current;
      const r = el?.getBoundingClientRect();
      if (!r || r.width === 0) return;
      const nx = pointer
        ? clamp((pointer.x - (r.left + r.width / 2)) / Math.max(1, window.innerWidth / 2), -1, 1)
        : 0;
      const ny = pointer
        ? clamp((pointer.y - (r.top + r.height / 2)) / Math.max(1, window.innerHeight / 2), -1, 1)
        : 0;
      const tour = easings.easeOutQuint(clamp((clock - turnSince) / 1.1));
      engine.setLook(
        {
          yaw: nx * 16,
          pitch: 10 - ny * 13,
          mix: tour,
          spin: 0,
          wander: pointer ? 0 : 1,
        },
        clock,
      );
    }, 50);
    return () => {
      window.removeEventListener("pointermove", onMove);
      document.removeEventListener("pointerleave", onLeave);
      window.clearInterval(iv);
      engine.setLook(null, clockRef.current);
    };
  }, [follow]);

  return (
    <span
      ref={wrapRef}
      className={[
        "bloub-avatar",
        offline ? "bloub--offline" : "",
        className ?? "",
      ]
        .filter(Boolean)
        .join(" ")}
      style={{ width: size, height: size }}
      role="img"
      aria-label={name}
      title={name}
    >
      <FrameSvg frame={frame} ink={ink} uid={uid} size={size} emoji={customEmoji} />
    </span>
  );
});
