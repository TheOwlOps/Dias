// BotAvatar.tsx — bot avatars for Boom desktop, rendered by the
// grokbot engine (src/components/grokbot/): a Canvas 2D port of
// nasawz/GrokBot by Coiggahou2002 (BSD-3-Clause — see
// grokbot/LICENSE-grokbot.txt), used the way the library intends:
// the engine is created once per mount (GrokBotView), the avatar
// is driven purely by STATE, and no expression is ever pinned —
// autoExpression stays on so each state's expression pool cycles
// on the engine's own rhythm, morphing on its damped spring
// (default springFrequency 7). Boom stores a bot's look as
// avatar_variant "<shape>[.<face>]" plus a hex colour; this file
// maps those onto the engine's shapes / states:
//
//   face    -> the bot's home state (FACE_STATE), its resting
//              personality while nothing is happening
//   status  -> the live work phase, overriding the home state
//              (listening / thinking / working / dictating /
//              excited when a turn lands, … — STATUS_STATE)
//   Move    -> one-shot states (ANIM_STATE) for the panel's Move
//              grid; "spin" is imperative and reserved for
//              special, user-triggered moments only
//
// A second engine lives alongside: bloub (src/components/bloub/,
// Jérémy Perret, MIT), mounted through BloubView for the moves
// that are uniquely bloub's measured body-morphs — the thinking
// dot-morph (the ball BECOMES the middle dot) takes over the
// thinking phase, and bloub's wink / wide / alert / notify /
// exclaim / egg / hexagon / play / orbit / burst / comet play as
// one-shots (Move grid "Bloub" section, pokes). The grokbot face
// stays the resting face; bloub is grafted on top, not swapped in.

import { memo, useEffect, useRef, useState } from "react";
import { GrokBotView, type GrokBotHandle } from "./grokbot/react";
import type { GrokBotShape, GrokBotState } from "./grokbot/types";
import { BloubView } from "./bloub/BloubView";
import { STATE_BY_ID as BLOUB_STATE_BY_ID, type StateId as BloubStateId } from "./bloub/states";
import { SHAPE_BY_ID as BLOUB_SHAPE_BY_ID } from "./bloub/skins";
import {
  EXPRESSION_BY_ID as BLOUB_EXPRESSION_BY_ID,
  type BotExpression as BloubExpression,
} from "./bloub/expressions";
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
  | "listening"
  | "streaming";

/** The pickable silhouettes — only grokbot-web's clean, symmetric
 *  shapes. The leaning/squashed ones (bean, egg, gem, crystal,
 *  wedge, shield, cloud, teardrop, leaf) read as deformed at chat
 *  sizes and are excluded everywhere; stored bots that carry one
 *  map onto a kept shape (LEGACY_SHAPE_MAP). */
export const BOT_AVATAR_SHAPES = [
  "blob", "pebble", "squircle", "tablet", "capsule",
  "cylinder", "hex", "dome", "arch",
] as const;
export type BotAvatarShape = (typeof BOT_AVATAR_SHAPES)[number];

export const BOT_AVATAR_FACES = [
  "neutral", "attentive", "surprised", "excited", "happy", "laughing",
  "angry", "sad", "scared", "suspicious", "confused", "curious",
  "proud", "shy", "unimpressed", "sleepy", "playful", "celebrate",
] as const;
export type BotAvatarFace = (typeof BOT_AVATAR_FACES)[number];

/** Kept name for existing consumers: the pickable shape keys. */
export const BOT_AVATAR_VARIANTS = BOT_AVATAR_SHAPES;
export type BotAvatarVariant = BotAvatarShape;

/** The 14 grokbot Move-grid one-shots. */
export const BOT_AVATAR_ANIMATIONS = [
  "thinking", "searching", "working", "excited", "surprised",
  "laughing", "celebrate", "playful", "spin", "sleep",
  "notifying", "angry", "scared", "humming",
] as const;
export type GrokAnimation = (typeof BOT_AVATAR_ANIMATIONS)[number];

/** Bloub's signature moves, grafted as one-shots (Move grid
 *  "Bloub" section). Each name maps to a measured bloub state in
 *  BLOUB_ANIM_STATE below and renders through BloubView. */
export const BOT_AVATAR_BLOUB_ANIMATIONS = [
  "bloub-wink", "bloub-wide", "bloub-alert", "bloub-notify",
  "bloub-exclaim", "bloub-egg", "bloub-hexagon", "bloub-play",
  "bloub-orbit", "bloub-burst", "bloub-comet",
] as const;
export type BloubAnimation = (typeof BOT_AVATAR_BLOUB_ANIMATIONS)[number];

export type BotAvatarAnimation = GrokAnimation | BloubAnimation;

/** Every Move-grid tile, grokbot first, then bloub. */
export const BOT_AVATAR_MOVE_LIST: BotAvatarAnimation[] = [
  ...BOT_AVATAR_ANIMATIONS,
  ...BOT_AVATAR_BLOUB_ANIMATIONS,
];

/** The 12 colour swatches. */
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

/** Shape names from earlier avatar systems (disc icons and the
 *  previous clay catalogue), mapped onto grokbot shapes so old bots
 *  keep a sensible silhouette. */
const LEGACY_SHAPE_MAP: Record<string, BotAvatarShape> = {
  circle: "blob", triangle: "hex", hexagon: "hex", droplet: "dome",
  amoeba: "pebble", wave: "pebble", puff: "blob", oval: "capsule",
  drop: "dome", hat: "blob", flower: "blob", star: "blob",
  robot: "squircle", clapper: "squircle", camera: "blob",
  ghost: "dome", flame: "dome", bell: "blob", play: "hex",
  scissors: "hex", chart: "squircle", pen: "capsule", music: "blob",
  smile: "blob", grin: "blob", sleepy: "blob", happy: "blob",
  bean: "blob", egg: "dome", gem: "squircle", crystal: "tablet",
  wedge: "hex", shield: "blob", cloud: "blob", teardrop: "dome",
  leaf: "dome",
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
  return BOT_AVATAR_FACES[
    Math.floor(botHue(botId) / BOT_AVATAR_SHAPES.length) % BOT_AVATAR_FACES.length
  ];
}
/** Compat alias (older callers asked for a single variant). */
export const botVariant = botShape;

/** The bot's colour: stored colour wins, else the hash picks one
 *  of the 12 swatches. */
export function botColor(botId: string, override?: string | null): string {
  if (override && /^#[0-9a-fA-F]{6}$/.test(override)) return override;
  return BOT_AVATAR_COLORS[botHue(botId) % 12];
}

/* --- Boom <-> grokbot mappings -------------------------------------- */

/** Each face rests in the engine state of the same name/feeling. */
const FACE_STATE: Record<BotAvatarFace, GrokBotState> = {
  neutral: "idle", attentive: "listening", surprised: "surprised",
  excited: "excited", happy: "happy", laughing: "laughing",
  angry: "angry", sad: "sad", scared: "scared",
  suspicious: "suspicious", confused: "confused", curious: "curious",
  proud: "proud", shy: "shy", unimpressed: "bored", sleepy: "drowsy",
  playful: "playful", celebrate: "celebrate",
};

/** Live work phases that take over from the home state:
 *  listening while the user types, thinking while the model
 *  reasons, working while tools run, dictating while the reply
 *  streams, excited the moment a turn lands. */
const STATUS_STATE: Partial<Record<BotAvatarStatus, GrokBotState>> = {
  listening: "listening", thinking: "thinking", working: "working",
  waiting: "notifying", blocked: "alerting", speaking: "dictating",
  streaming: "dictating", happy: "excited", offline: "sleeping",
};

/** Move-grid one-shots. `spin` is imperative (engine spin()), not a
 *  state — hence null. */
const ANIM_STATE: Record<GrokAnimation, GrokBotState | null> = {
  thinking: "thinking", searching: "searching", working: "working",
  excited: "excited", surprised: "surprised", laughing: "laughing",
  celebrate: "celebrate", playful: "playful",
  spin: null, sleep: "sleeping", notifying: "notifying",
  angry: "angry", scared: "scared", humming: "humming",
};

/** How long a one-shot holds before the avatar falls back. */
const SHOT_MS: Record<GrokAnimation, number> = {
  thinking: 2600, searching: 2600, working: 2600, excited: 2600,
  surprised: 2600, laughing: 2800, celebrate: 2800, playful: 2600,
  spin: 1300, sleep: 3200, notifying: 2600,
  angry: 2600, scared: 2600, humming: 3000,
};

/* --- Boom <-> bloub mappings -------------------------------------- */

/** Bloub move name -> bloub's measured state id. */
const BLOUB_ANIM_STATE: Record<BloubAnimation, BloubStateId> = {
  "bloub-wink": "wink", "bloub-wide": "wide", "bloub-alert": "alert",
  "bloub-notify": "notify", "bloub-exclaim": "exclaim", "bloub-egg": "egg",
  "bloub-hexagon": "hexagon", "bloub-play": "play", "bloub-orbit": "orbit",
  "bloub-burst": "burst", "bloub-comet": "comet",
};

/** Characteristic mid-pose time (s) for frozen bloub Move tiles. */
const BLOUB_FROZEN_AT: Record<BloubStateId, number> = {
  idle: 0.6, thinking: 1.1, wink: 0.5, wide: 0.7, alert: 1.2,
  notify: 0.9, exclaim: 1.1, sleep: 1.4, egg: 0.9, hexagon: 0.8,
  play: 1.1, orbit: 1.7, swirl: 0.7, burst: 0.8, comet: 1.15,
};

/** Boom shapes -> bloub silhouettes (French ids in bloub's skins). */
const BLOUB_SHAPE_FR: Record<BotAvatarShape, string> = {
  blob: "cercle", pebble: "galet", squircle: "squircle", tablet: "squircle",
  capsule: "capsule", cylinder: "capsule", hex: "hexagone", dome: "goutte",
  arch: "cercle",
};

/** Boom faces -> bloub expressions. Faces bloub has no expression
 *  for (playful, celebrate) fall back to its default face. */
const BLOUB_FACE_FR: Partial<Record<BotAvatarFace, string>> = {
  neutral: "neutre", attentive: "attentif", surprised: "surpris",
  excited: "excite", happy: "heureux", laughing: "hilare",
  angry: "colere", sad: "triste", scared: "effraye",
  suspicious: "mefiant", confused: "confus", curious: "curieux",
  proud: "fier", shy: "timide", unimpressed: "blase", sleepy: "somnolent",
};

function bloubRadii(shape: BotAvatarShape): number[] | null {
  return BLOUB_SHAPE_BY_ID.get(BLOUB_SHAPE_FR[shape])?.radii ?? null;
}

function bloubExpression(face: BotAvatarFace): BloubExpression | null {
  const id = BLOUB_FACE_FR[face];
  return id ? BLOUB_EXPRESSION_BY_ID.get(id) ?? null : null;
}

const isBloubAnimation = (a: BotAvatarAnimation): a is BloubAnimation =>
  (BOT_AVATAR_BLOUB_ANIMATIONS as readonly string[]).includes(a);

/** Bloub moves a poke can land on — a wink, a burst, a comet. */
const BLOUB_POKE_POOL: BloubStateId[] = ["wink", "burst", "comet"];

/** Boom's activity FX layer (BotAvatar.css): while a bot works, the
 *  avatar gets bloub-style body language ON TOP of the engine's own
 *  state — an aura in the bot's own colour, rising thought dots,
 *  orbiting sparks, multi-beat squash-stretch with twin sound
 *  ripples, a confetti burst when a turn lands. The engine's
 *  silhouette is never redrawn; the motion lives on a wrapper +
 *  pseudo-elements fed by the --gw-ink colour variable below.
 *  Resting statuses get no FX, except a gentle breath on heroes. */
const STATUS_FX: Partial<Record<BotAvatarStatus, string>> = {
  thinking: "gw-fx-thinking",
  working: "gw-fx-working",
  speaking: "gw-fx-speaking",
  streaming: "gw-fx-speaking",
  listening: "gw-fx-listening",
  happy: "gw-fx-happy",
  waiting: "gw-fx-waiting",
  blocked: "gw-fx-blocked",
};

/** Extra wrapper FX for Move-grid one-shots, while the shot state
 *  is on the hero: laughing gets a joyful jiggle, playful a
 *  rocking tilt; celebrate gets the comet
 *  burst, excited the happy burst, humming the listening sway,
 *  sleeping the Zzz drift, surprised a startle pop, orbit a swirl. */
const SHOT_FX: Partial<Record<GrokBotState, string>> = {
  laughing: "gw-fx-laugh",
  playful: "gw-fx-play",
  celebrate: "gw-fx-comet",
  excited: "gw-fx-happy",
  humming: "gw-fx-listening",
  sleeping: "gw-fx-sleep",
  surprised: "gw-fx-pop",
  orbit: "gw-fx-swirl",
};

/** Bloub-style playfulness: poking a live avatar (click/tap) plays
 *  a random trick, and idle heroes entertain themselves with a
 *  random antic every so often. */
const POKE_POOL: { state: GrokBotState; ms: number }[] = [
  { state: "laughing", ms: 2800 },
  { state: "celebrate", ms: 2800 },
  { state: "surprised", ms: 2000 },
  { state: "orbit", ms: 2600 },
  { state: "playful", ms: 2600 },
];
const ANTIC_POOL: { state: GrokBotState; ms: number }[] = [
  { state: "humming", ms: 3000 },
  { state: "playful", ms: 2600 },
  { state: "surprised", ms: 2000 },
  { state: "orbit", ms: 2600 },
  { state: "waking", ms: 2200 },
];

const ZERO_GAZE = { x: 0, y: 0 };

/** Eye colour that stays readable on the body colour: dark eyes on
 *  near-white bodies, warm white everywhere else. */
function eyeColorFor(ink: string): string {
  const r = parseInt(ink.slice(1, 3), 16);
  const g = parseInt(ink.slice(3, 5), 16);
  const b = parseInt(ink.slice(5, 7), 16);
  const luminance = (0.299 * r + 0.587 * g + 0.114 * b) / 255;
  return luminance > 0.72 ? "#26282c" : "#fffdf7";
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
  /** When false, no automatic motion (picker tiles). Defaults to true. */
  animated?: boolean;
  className?: string;
  /** Custom body colour — overrides the stored/hash colour. */
  color?: string;
  /** One-shot animation to play (Move grid). Change `playNonce` to
   *  replay the same animation. */
  playAnimation?: BotAvatarAnimation | null;
  playNonce?: number;
  /** Static previews (Move tiles): show this animation's state
   *  instead of the status state. */
  previewState?: BotAvatarAnimation;
  /** Track the pointer with gaze + head turn. Defaults to on for
   *  heroes (>= 56px); the chat header passes it explicitly so the
   *  bot watches the user work in the chat window. */
  followGaze?: boolean;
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
  followGaze,
}: BotAvatarProps) {
  const look = resolveAvatarLook(botId, avatarVariant);
  const ink = botColor(botId, color);
  const eyeColor = eyeColorFor(ink);
  const customEmoji = emoji && !STOCK_EMOJIS.has(emoji) ? emoji : null;
  const offline = status === "offline";

  const faceState = FACE_STATE[look.face];
  const statusState = STATUS_STATE[status];
  const engineShape: GrokBotShape = look.shape;

  const botRef = useRef<GrokBotHandle | null>(null);
  const wrapRef = useRef<HTMLSpanElement>(null);

  /* One-shots: a temporary state that clears itself after SHOT_MS. */
  const [shot, setShot] = useState<GrokBotState | null>(null);
  const shotTimer = useRef<number | null>(null);
  const playShot = (state: GrokBotState, ms: number) => {
    setShot(state);
    if (shotTimer.current !== null) window.clearTimeout(shotTimer.current);
    shotTimer.current = window.setTimeout(() => setShot(null), ms);
  };
  useEffect(
    () => () => {
      if (shotTimer.current !== null) window.clearTimeout(shotTimer.current);
    },
    [],
  );

  /* Timed wrapper-FX flashes (spin swirl, …) independent of shots. */
  const [flash, setFlash] = useState<string | null>(null);
  const flashTimer = useRef<number | null>(null);
  const flashFx = (cls: string, ms: number) => {
    setFlash(cls);
    if (flashTimer.current !== null) window.clearTimeout(flashTimer.current);
    flashTimer.current = window.setTimeout(() => setFlash(null), ms);
  };
  useEffect(
    () => () => {
      if (flashTimer.current !== null) window.clearTimeout(flashTimer.current);
    },
    [],
  );

  /* Bloub one-shots: while one is active the bloub renderer takes
   *  over the body for the state's measured duration, then the
   *  grokbot face returns. */
  const [bloubShot, setBloubShot] = useState<BloubStateId | null>(null);
  const bloubTimer = useRef<number | null>(null);
  const playBloubShot = (state: BloubStateId) => {
    setBloubShot(state);
    if (bloubTimer.current !== null) window.clearTimeout(bloubTimer.current);
    const ms = (BLOUB_STATE_BY_ID.get(state)?.duration ?? 2) * 1000;
    bloubTimer.current = window.setTimeout(() => setBloubShot(null), ms);
  };
  useEffect(
    () => () => {
      if (bloubTimer.current !== null) window.clearTimeout(bloubTimer.current);
    },
    [],
  );
  const bloubShotRef = useRef<BloubStateId | null>(null);
  bloubShotRef.current = bloubShot;

  /* Move-grid one-shots (hero). */
  useEffect(() => {
    if (!animated || !playAnimation) return;
    if (isBloubAnimation(playAnimation)) {
      playBloubShot(BLOUB_ANIM_STATE[playAnimation]);
      return;
    }
    if (playAnimation === "spin") {
      botRef.current?.spin({ turns: 1, durationMs: 1200 });
      flashFx("gw-fx-swirl", 1300);
      return;
    }
    playShot(ANIM_STATE[playAnimation]!, SHOT_MS[playAnimation]);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [playAnimation, playNonce]);

  /* Poke: a click/tap on a live avatar plays a random trick —
   *  the bloub "chọc là nó phản ứng" delight. Picker previews and
   *  emoji avatars are excluded; an active shot is never cut. */
  const shotRef = useRef<GrokBotState | null>(null);
  shotRef.current = shot;
  const pokeable = animated && !previewState && !customEmoji && size >= 32;
  const poke = () => {
    if (!pokeable || shotRef.current || bloubShotRef.current) return;
    if (Math.random() < 0.16) {
      botRef.current?.spin({ turns: 1, durationMs: 1200 });
      flashFx("gw-fx-swirl", 1300);
      return;
    }
    if (Math.random() < 0.3) {
      const pick = BLOUB_POKE_POOL[Math.floor(Math.random() * BLOUB_POKE_POOL.length)];
      playBloubShot(pick);
      return;
    }
    const pick = POKE_POOL[Math.floor(Math.random() * POKE_POOL.length)];
    playShot(pick.state, pick.ms);
  };

  /* Idle antics: big heroes entertain themselves every so often
   *  while nothing is happening — a hum, a wiggle, a startle, an
   *  orbit — then settle again. Never during a turn, never when
   *  the tab is hidden or the user prefers reduced motion. */
  const anticsOk =
    animated && !previewState && size >= 56 && (status === "idle" || status === "online");
  useEffect(() => {
    if (!anticsOk) return;
    let alive = true;
    let timer = 0;
    const schedule = () => {
      timer = window.setTimeout(fire, 7000 + Math.random() * 8000);
    };
    const fire = () => {
      if (!alive) return;
      const reduced = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
      if (!document.hidden && !reduced && !shotRef.current && !bloubShotRef.current && Math.random() < 0.7) {
        const pick = ANTIC_POOL[Math.floor(Math.random() * ANTIC_POOL.length)];
        playShot(pick.state, pick.ms);
      }
      schedule();
    };
    schedule();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [anticsOk]);

  /* Thinking escalation (FX v5): the longer the model reasons, the
   * richer the show — stage 2 (4s+) fattens the thought-bubble
   * stream and deepens the rock; stage 3 (11s+) runs the stream hot,
   * beats the aura like a heartbeat, and pops an idea spark (or a
   * quick swirl) over the head every few seconds. Resets the moment
   * the phase changes. */
  const thinking = animated && !previewState && status === "thinking";
  const [thinkStage, setThinkStage] = useState(0);
  useEffect(() => {
    if (!thinking) {
      setThinkStage(0);
      return;
    }
    setThinkStage(0);
    const t1 = window.setTimeout(() => setThinkStage(1), 4000);
    const t2 = window.setTimeout(() => setThinkStage(2), 11000);
    return () => {
      window.clearTimeout(t1);
      window.clearTimeout(t2);
    };
  }, [thinking]);
  useEffect(() => {
    if (!thinking || thinkStage < 1) return;
    let flip = false;
    const iv = window.setInterval(() => {
      if (document.hidden || shotRef.current) return;
      flip = !flip;
      if (flip) flashFx("gw-fx-spark", 1100);
      else flashFx("gw-fx-swirl", 1200);
    }, 4600);
    return () => window.clearInterval(iv);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [thinking, thinkStage]);
  const thinkStageClass =
    thinking && !flash && !shot && thinkStage > 0
      ? `gw-think-${thinkStage + 1}`
      : "";

  const effectiveState: GrokBotState = previewState
    ? (ANIM_STATE[previewState as GrokAnimation] ?? faceState)
    : (shot ?? statusState ?? faceState);

  /* Bloub rendering decision: a frozen bloub tile (preview), a
   * live bloub one-shot, or — the graft's centrepiece — bloub's
   * own thinking animation for the whole reasoning phase at chat
   * sizes (28px+), where bloub's dot-morph reads best. Below that
   * the grokbot thinking state stays. */
  const bloubPreviewState: BloubStateId | null =
    previewState && isBloubAnimation(previewState)
      ? BLOUB_ANIM_STATE[previewState]
      : null;
  const bloubThinking = thinking && size >= 28;
  const bloubState: BloubStateId | null =
    bloubPreviewState ?? bloubShot ?? (bloubThinking ? "thinking" : null);
  const bloubActive = bloubState !== null && !customEmoji;

  /* Cursor gaze (heroes, dialog preview, chat header): feed the
   * engine the pointer position normalised on the half-window. */
  const follow = animated && (size >= 56 || followGaze === true) && !previewState;
  const pointerRef = useRef<{ x: number; y: number } | null>(null);
  const lastGazeRef = useRef({ x: 0, y: 0 });
  const [gaze, setGaze] = useState(ZERO_GAZE);
  useEffect(() => {
    if (!follow) return;
    const onMove = (e: PointerEvent) => {
      if (e.pointerType === "touch") return;
      pointerRef.current = { x: e.clientX, y: e.clientY };
    };
    window.addEventListener("pointermove", onMove);
    const iv = window.setInterval(() => {
      const el = wrapRef.current;
      const p = pointerRef.current;
      if (!el || !p) return;
      const r = el.getBoundingClientRect();
      if (r.width === 0) return;
      const clamp11 = (v: number) => Math.max(-1, Math.min(1, v));
      const nx = clamp11(
        (p.x - (r.left + r.width / 2)) / Math.max(1, window.innerWidth / 2),
      );
      const ny = clamp11(
        (p.y - (r.top + r.height / 2)) / Math.max(1, window.innerHeight / 2),
      );
      const last = lastGazeRef.current;
      if (Math.abs(nx - last.x) > 0.03 || Math.abs(ny - last.y) > 0.03) {
        lastGazeRef.current = { x: nx, y: ny };
        setGaze({ x: nx, y: ny });
      }
    }, 60);
    return () => {
      window.removeEventListener("pointermove", onMove);
      window.clearInterval(iv);
    };
  }, [follow]);

  const fxClass =
    animated && !previewState
      ? (flash ??
        (shot ? SHOT_FX[shot] : undefined) ??
        STATUS_FX[status] ??
        (size >= 56 ? (offline ? "gw-fx-sleep" : "gw-fx-breath") : undefined))
      : undefined;

  return (
    <span
      ref={wrapRef}
      className={[
        "gw-avatar",
        offline ? "gw--offline" : "",
        fxClass ?? "",
        thinkStageClass,
        bloubActive && bloubState === "thinking" && !bloubPreviewState
          ? "gw-bloub-thinking"
          : "",
        pokeable ? "gw-pokeable" : "",
        className ?? "",
      ]
        .filter(Boolean)
        .join(" ")}
      onPointerDown={
        pokeable
          ? (e) => {
              if (e.button === 0) poke();
            }
          : undefined
      }
      style={{ width: size, height: size, "--gw-ink": ink } as React.CSSProperties}
      role="img"
      aria-label={name}
      title={name}
    >
      <span className="gw-fx-body">
        {bloubActive ? (
          <BloubView
            ink={ink}
            size={size}
            state={bloubState}
            shapeRadii={bloubRadii(look.shape)}
            expression={bloubExpression(look.face)}
            frozenAt={bloubPreviewState ? BLOUB_FROZEN_AT[bloubPreviewState] : undefined}
            followGaze={follow && !bloubPreviewState}
            name={name}
          />
        ) : (
          <GrokBotView
            ref={botRef}
            state={effectiveState}
            shape={engineShape}
            expression={null}
            gaze={follow ? gaze : ZERO_GAZE}
            turn={follow ? gaze.x * 0.3 : 0}
            autoBlink={animated}
            autoExpression={animated}
            theme={{ bodyColor: ink, eyeColor }}
            size={size}
            label={name}
            style={{ width: size, height: size, display: "block" }}
          />
        )}
      </span>
      {customEmoji && (
        <span className="gw-emoji" style={{ fontSize: Math.round(size * 0.52) }}>
          {customEmoji}
        </span>
      )}
    </span>
  );
});
