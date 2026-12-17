// BotAvatar.tsx — bot avatars for Dias desktop: the Rogue
// character cast (src/components/rogue/characters.ts, vendored
// from TheOwlOps/Rogue). Thirty hand-drawn characters — 24 daruma
// plus Thạch Sao, Bé Cụt, Thạch Jelly, Nấm Lùn, Bánh Bao —
// sharing 15 smooth motions.
//
// Identity: a bot's character is stable. New bots pin the
// character id itself into avatar_variant ("daruma-do"); bots
// stored with a legacy "<shape>.<face>[.<accessory>]" variant (or
// none) derive their character deterministically from that
// variant / their id hash, so every existing bot keeps one fixed
// face and no two surfaces disagree.
//
// Motion is fully automatic and randomised, as before: each work
// status draws motions at random from its own pool, never
// repeating the previous draw — thinking thinks/sways/peeks,
// working marches/bobs/dances, streaming bobs/waves, a finished
// turn celebrates, waiting peeks, a blocked turn goes dizzy,
// offline sleeps. Idle heroes breathe, blink, and every so often
// perform a random antic. Poking a live avatar plays a trick.
//
// (There is no manual avatar picker: a bot's character is its
// stored identity, its motion is the engine's job. The CSS
// activity layer in BotAvatar.css still wraps the avatar: aura
// in the bot's colour, thought sparkles, ripples.)

import { memo, useEffect, useRef, useState } from "react";
import { RogueView } from "./rogue/RogueView";
import {
  CHARACTERS,
  CHARACTER_BY_ID,
  type CharacterDef,
  type MotionId,
} from "./rogue/characters";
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

/* --- legacy identity catalogue -------------------------------------
 * The stored shape/face/accessory keys from the previous avatar
 * system. They no longer render anything themselves — a legacy
 * variant only seeds which Rogue character the bot wears (see
 * botCharacter) — but the catalogue stays so stored variants keep
 * parsing and the create flow keeps pinning stable identities. */

export const BOT_AVATAR_SHAPES = [
  "blob", "pebble", "squircle", "tablet", "capsule",
  "cylinder", "hex", "dome", "arch",
  "nova", "square", "diamond", "pentagon", "octagon", "heart",
  "sun", "bloom", "ellipse", "pill", "pear", "goo",
] as const;
export type BotAvatarShape = (typeof BOT_AVATAR_SHAPES)[number];

export const BOT_AVATAR_FACES = [
  "neutral", "attentive", "surprised", "excited", "happy", "laughing",
  "angry", "sad", "scared", "suspicious", "confused", "curious",
  "proud", "shy", "unimpressed", "sleepy", "playful", "celebrate",
  "inlove", "amazed", "furious", "disgusted", "sly", "dreamy",
  "sick", "panicked", "zen", "dazzled", "mocking", "determined",
] as const;
export type BotAvatarFace = (typeof BOT_AVATAR_FACES)[number];

export const BOT_AVATAR_ACCESSORIES = [
  "none", "cap", "crown", "party", "bow",
  "headphones", "halo", "antenna", "glasses", "shades",
] as const;
export type BotAvatarAccessory = (typeof BOT_AVATAR_ACCESSORIES)[number];

/* The colour swatches, the id hash and the per-bot colour live in
 * lib/botPalette (pure data + math, importable without this
 * renderer); re-exported here for this module's existing consumers. */
export { botColor, botHue } from "../lib/botPalette";
import { botColor, botHue } from "../lib/botPalette";

/** The stock bot emojis. Bots still carrying either get the avatar;
 *  any other emoji is treated as a chosen icon avatar. (🦉 was the
 *  original stock; 🤖 is what the backend assigns when a bot is
 *  created without an emoji — both mean "no emoji chosen".) */
const STOCK_EMOJIS = new Set(["🦉", "🤖"]);

/** Shape names from earlier avatar systems, mapped onto kept
 *  shapes so old stored variants keep parsing. */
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
  accessory: BotAvatarAccessory;
}

const isShape = (v: unknown): v is BotAvatarShape =>
  typeof v === "string" && (BOT_AVATAR_SHAPES as readonly string[]).includes(v);
const isFace = (v: unknown): v is BotAvatarFace =>
  typeof v === "string" && (BOT_AVATAR_FACES as readonly string[]).includes(v);
const isAccessory = (v: unknown): v is BotAvatarAccessory =>
  typeof v === "string" &&
  (BOT_AVATAR_ACCESSORIES as readonly string[]).includes(v);

/** Parse a stored legacy variant ("<shape>" / "<shape>.<face>" /
 *  "<shape>.<face>.<accessory>", legacy names included). Null
 *  when the SHAPE names nothing known — including Rogue character
 *  ids, which are not legacy looks (see botCharacter). */
export function parseAvatarVariant(v: unknown): AvatarLook | null {
  if (typeof v !== "string" || !v) return null;
  const [head, tail, acc] = v.split(".");
  const shape = isShape(head) ? head : LEGACY_SHAPE_MAP[head];
  if (!shape) return null;
  const face = isFace(tail) ? tail : LEGACY_FACE_MAP[head];
  return {
    shape,
    face: face ?? "neutral",
    accessory: isAccessory(acc) ? acc : "none",
  };
}

/** True when the string is a valid stored variant: a Rogue
 *  character id, or a legacy look. */
export function isAvatarVariant(v: unknown): boolean {
  return (
    (typeof v === "string" && CHARACTER_BY_ID.has(v)) ||
    parseAvatarVariant(v) !== null
  );
}

/** The full legacy look for a bot: explicit choice wins, else the
 *  id hash picks a stable shape + face. Kept for the create flow's
 *  identity pinning; rendering goes through botCharacter. */
export function resolveAvatarLook(botId: string, override?: string | null): AvatarLook {
  const parsed = parseAvatarVariant(override);
  if (parsed) {
    if (typeof override === "string" && !override.includes(".")) {
      return { shape: parsed.shape, face: botFace(botId), accessory: "none" };
    }
    return parsed;
  }
  return { shape: botShape(botId), face: botFace(botId), accessory: "none" };
}

/** Hash-derivation pool sizes, frozen at the pre-expansion
 *  catalogue (9 shapes / 18 faces) so a bot's derived legacy look
 *  never reshuffles. */
const HASH_SHAPE_POOL = 9;
const HASH_FACE_POOL = 18;

export function botShape(botId: string): BotAvatarShape {
  return BOT_AVATAR_SHAPES[botHue(botId) % HASH_SHAPE_POOL];
}
export function botFace(botId: string): BotAvatarFace {
  return BOT_AVATAR_FACES[
    Math.floor(botHue(botId) / HASH_SHAPE_POOL) % HASH_FACE_POOL
  ];
}
/** The accessory a NEW bot is assigned, drawn deterministically
 *  from the same hash stream as its shape/face. */
export function botAccessory(seed: string): BotAvatarAccessory {
  return BOT_AVATAR_ACCESSORIES[
    Math.floor(botHue(seed) / (HASH_SHAPE_POOL * HASH_FACE_POOL)) %
      BOT_AVATAR_ACCESSORIES.length
  ];
}

/* --- the Rogue character a bot wears ------------------------------ */

export { CHARACTERS as BOT_CHARACTERS };
export type { CharacterDef as BotCharacter };

/** The Rogue character for a bot, stable across surfaces:
 *  - a stored character id ("daruma-do") is worn verbatim;
 *  - a legacy stored variant seeds the draw, so template bots and
 *    pre-Rogue bots keep one fixed character everywhere;
 *  - no variant: the bot id hash draws. */
export function botCharacter(
  botId: string,
  avatarVariant?: string | null,
): CharacterDef {
  if (avatarVariant && CHARACTER_BY_ID.has(avatarVariant)) {
    return CHARACTER_BY_ID.get(avatarVariant)!;
  }
  const seed = avatarVariant ? `variant:${avatarVariant}` : botId;
  return CHARACTERS[botHue(seed) % CHARACTERS.length];
}

/* --- status -> motion ---------------------------------------------- */

/** Phase pools for the RANDOM automatic player: while a status
 *  holds, the avatar draws a fresh motion from its pool every few
 *  seconds, never repeating the previous draw. */
const STATUS_POOLS: Partial<Record<BotAvatarStatus, MotionId[]>> = {
  thinking: ["think", "sway", "peek", "think"],
  working: ["march", "bob", "dance", "march"],
  streaming: ["bob", "wave", "bob"],
  speaking: ["bob", "wave", "sway"],
  happy: ["celebrate", "jump", "love", "celebrate"],
  listening: ["sway", "peek", "idle"],
};

/** Statuses that hold one motion instead of drawing. */
const STATUS_MOTION: Partial<Record<BotAvatarStatus, MotionId>> = {
  waiting: "peek",
  blocked: "dizzy",
  offline: "sleep",
  idle: "idle",
  online: "idle",
};

/** The motion a status plays before any random draw lands —
 *  exported for tests. */
export function statusMotion(status: BotAvatarStatus): MotionId {
  return STATUS_POOLS[status]?.[0] ?? STATUS_MOTION[status] ?? "idle";
}

const POOL_HOLD_MS: Partial<Record<BotAvatarStatus, number>> = {
  thinking: 3400,
  working: 2600,
  streaming: 2200,
  speaking: 2400,
  happy: 2000,
  listening: 3600,
};

/** The random phase player: while `active` holds, draw motions
 *  from `pool` at random — each held a few seconds, never the
 *  same motion twice in a row. Null when inactive. */
function useRandomPhase(
  active: boolean,
  pool: MotionId[] | undefined,
  holdMs: number,
): MotionId | null {
  const [current, setCurrent] = useState<MotionId | null>(null);
  useEffect(() => {
    if (!active || !pool) {
      setCurrent(null);
      return;
    }
    let alive = true;
    let timer = 0;
    let last: MotionId | null = null;
    const pick = () => {
      if (!alive) return;
      let next = pool[Math.floor(Math.random() * pool.length)];
      if (pool.length > 1) {
        while (next === last) {
          next = pool[Math.floor(Math.random() * pool.length)];
        }
      }
      last = next;
      setCurrent(next);
      timer = window.setTimeout(pick, holdMs + Math.random() * 900);
    };
    pick();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [active, pool, holdMs]);
  return active ? current : null;
}

/** Dias's activity FX layer (BotAvatar.css): while a bot works,
 *  the wrapper adds an aura in the bot's own colour, rising
 *  thought dots, orbiting sparks, squash-stretch with twin
 *  ripples, a burst when a turn lands. */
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

/** Poking a live avatar plays a random trick; idle heroes
 *  entertain themselves with a random antic every so often. */
const POKE_POOL: MotionId[] = ["celebrate", "jump", "spin", "love", "wave", "dance"];
const ANTIC_POOL: MotionId[] = [
  "wave", "peek", "sway", "squash", "love", "spin", "dance", "jump",
];
const SHOT_MS = 2200;

/* --- component ------------------------------------------------------- */

interface BotAvatarProps {
  /** Stable bot id — hashed into a deterministic character. */
  botId: string;
  /** Explicit look (`bot.avatar_variant`): a Rogue character id
   *  ("daruma-do") or a legacy "<shape>.<face>" variant. */
  avatarVariant?: string | null;
  /** Bot display name — aria-label. */
  name: string;
  /** Bot emoji (bot.avatar_emoji). The stock owl/robot fall through
   *  to the avatar; any other emoji renders as an icon avatar. */
  emoji?: string;
  /** Pixel size of the avatar. Defaults to 36. */
  size?: number;
  /** Motion/status variant. Defaults to "idle". */
  status?: BotAvatarStatus;
  /** When false, render one frozen frame (dense list tiles).
   *  Defaults to true. */
  animated?: boolean;
  className?: string;
  /** Custom aura colour — overrides the stored/hash colour. */
  color?: string;
  /** Kept for call-site compatibility; characters face forward. */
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
}: BotAvatarProps) {
  const character = botCharacter(botId, avatarVariant);
  const ink = botColor(botId, color);
  const customEmoji = emoji && !STOCK_EMOJIS.has(emoji) ? emoji : null;
  const offline = status === "offline";
  const offset = (botHue(botId) % 100) / 23;

  /* One-shots: a temporary motion (poke / antic) that clears
   * itself. */
  const [shot, setShot] = useState<MotionId | null>(null);
  const shotTimer = useRef<number | null>(null);
  const shotRef = useRef<MotionId | null>(null);
  shotRef.current = shot;
  const playShot = (motion: MotionId) => {
    setShot(motion);
    if (shotTimer.current !== null) window.clearTimeout(shotTimer.current);
    shotTimer.current = window.setTimeout(() => setShot(null), SHOT_MS);
  };
  useEffect(
    () => () => {
      if (shotTimer.current !== null) window.clearTimeout(shotTimer.current);
    },
    [],
  );

  /* Random phase draws while a work status holds. */
  const pool = STATUS_POOLS[status];
  const drawn = useRandomPhase(
    animated && !!pool,
    pool,
    POOL_HOLD_MS[status] ?? 2800,
  );

  /* Poke: a click/tap on a live avatar plays a random trick. */
  const pokeable = animated && !customEmoji && size >= 32;
  const poke = () => {
    if (!pokeable || shotRef.current) return;
    playShot(POKE_POOL[Math.floor(Math.random() * POKE_POOL.length)]);
  };

  /* Idle antics: big heroes entertain themselves every so often
   * while nothing is happening. */
  const anticsOk =
    animated && size >= 56 && (status === "idle" || status === "online");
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
      if (!document.hidden && !reduced && !shotRef.current && Math.random() < 0.7) {
        playShot(ANTIC_POOL[Math.floor(Math.random() * ANTIC_POOL.length)]);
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

  /* Thinking escalation: the longer the model reasons, the
   * richer the wrapper show (aura deepens, then heartbeats). */
  const thinking = animated && status === "thinking";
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
  const thinkStageClass =
    thinking && !shot && thinkStage > 0 ? `gw-think-${thinkStage + 1}` : "";

  const motion: MotionId = shot ?? drawn ?? statusMotion(status);

  const fxClass = animated
    ? (STATUS_FX[status] ??
      (size >= 56 ? (offline ? "gw-fx-sleep" : "gw-fx-breath") : undefined))
    : undefined;

  return (
    <span
      className={[
        "gw-avatar",
        offline ? "gw--offline" : "",
        fxClass ?? "",
        thinkStageClass,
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
        <RogueView
          character={character.id}
          motion={motion}
          size={size}
          offset={offset}
          frozen={!animated}
          name={name}
        />
      </span>
      {customEmoji && (
        <span className="gw-emoji" style={{ fontSize: Math.round(size * 0.52) }}>
          {customEmoji}
        </span>
      )}
    </span>
  );
});
