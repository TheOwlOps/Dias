// BotAvatar.tsx — bot avatars for Boom desktop, rendered by the
// avatar engine in src/components/bloub/ (vendored from Rogue's
// @theowlops/rogue-avatar-core — Jérémy Perret's bloub, MIT — see
// bloub/LICENSE-bloub.txt), mounted through BloubView. Flat body,
// eyes cut through the silhouette, every pose a measured function
// of time. Boom stores a bot's look as avatar_variant
// "<shape>[.<face>[.<accessory>]]" plus a hex colour; this file
// maps those onto the engine's silhouettes / expressions /
// accessories (the accessory segment arrived with the Rogue port,
// 2026-11-14; variants without it render bare, exactly as before):
//
//   shape   -> engine silhouette radii (BLOUB_SHAPE_FR)
//   face    -> engine expression on the idle state (BLOUB_FACE_FR),
//              the bot's resting personality
//   status  -> the live work phase, and (Rogue port, 2026-11-14)
//              its borrowed FACE from CHAT_PHASE_EXPRESSIONS:
//              thinking wears penseur, working determine,
//              streaming attentif, listening curieux, speaking and
//              happy heureux, blocked degoute — while presence
//              phases wear the bot's own resting face (see
//              effectiveAvatarExpression). Motion is FULLY AUTOMATIC
//              and RANDOMISED (Son, 2026-10-26): there is no
//              avatar picker and no fixed animation sequence —
//              each phase draws states at random from its own
//              pool, never repeating the previous draw, so the
//              avatar keeps moving the whole time the bot works
//              and no two turns move alike. thinking draws from
//              the reasoning pool (ponder / thinking / swirl /
//              wide / orbit), working from the motion pool
//              (float / drift / spin / orbit / comet / burst /
//              play / swirl), streaming rides its own pool
//              (wave / sparkle / play), a finished turn draws a
//              celebration (burst / fireworks / exclaim /
//              confetti / heart / dance), waiting pops the
//              notify dot, a blocked turn goes dizzy. Idle
//              heroes breathe, blink, and every so often perform
//              a random antic from the catalogue. bounce / hop
//              are banned from EVERY automatic pool (Son,
//              2026-10-25) — they exist in the catalogue only.
//
// (History: grokbot-web was the renderer from v0.1.5 to the bloub
// graft; Son ordered it removed 2026-10-26 — "xoá mấy avt của
// grokweb, để lại hết bloub". The manual AvatarPicker / Move
// grid were removed the same day: a bot's look is its stored
// identity, its motion is the engine's job. The CSS activity
// layer in BotAvatar.css still wraps the avatar: aura in the
// bot's colour, thought sparkles, ripples — motion on a
// wrapper, never a redrawn silhouette.)

import { memo, useEffect, useRef, useState } from "react";
import { BloubView } from "./bloub/BloubView";
import { STATE_BY_ID as BLOUB_STATE_BY_ID, type StateId as BloubStateId } from "./bloub/states";
import { SHAPE_BY_ID as BLOUB_SHAPE_BY_ID } from "./bloub/skins";
import {
  EXPRESSION_BY_ID as BLOUB_EXPRESSION_BY_ID,
  type BotExpression as BloubExpression,
} from "./bloub/expressions";
import {
  ACCESSORY_IDS as BLOUB_ACCESSORY_IDS,
  type AccessoryId as BloubAccessoryId,
} from "./bloub/accessories";
import {
  chatPhaseExpression,
  type ChatPhase,
} from "./bloub/chatPhases";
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

/** The stored shape keys (bot data layer). Each renders as the
 *  bloub silhouette in BLOUB_SHAPE_FR; names from earlier avatar
 *  systems map onto these (LEGACY_SHAPE_MAP). The first 9 are the
 *  original catalogue; the last 12 arrived with the bloub
 *  expansion pack v0.2 (bloub's etoile/carre/diamant/…). New keys
 *  were chosen to never collide with a legacy name, so a stored
 *  variant always renders the silhouette it was saved with. */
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

/** Kept name for existing consumers: the stored shape keys. */
export const BOT_AVATAR_VARIANTS = BOT_AVATAR_SHAPES;
export type BotAvatarVariant = BotAvatarShape;

/** The colour swatches: the original 12 (bloub's base palette,
 *  same order) plus the expansion pack's 24, appended so the
 *  hash-derived colour of an existing bot never shifts. */
export const BOT_AVATAR_COLORS = [
  "#0a0a0c", "#8b5e3c", "#e8483f", "#f08a24", "#f0b429", "#3ecf8e",
  "#2fbfa0", "#3b93f0", "#8b5cf6", "#e152b0", "#a3a3a3", "#f1efe9",
  "#ff6f61", "#fa8072", "#f2a65a", "#3ddc97", "#6ec6e8", "#b39ddb",
  "#c86dd7", "#d6339c", "#8e2434", "#7d8c46", "#a8a24a", "#d9b382",
  "#5c3a21", "#64748b", "#25407a", "#22c3e6", "#e0218a", "#b8cc18",
  "#6c3483", "#c3cbd2", "#c9a227", "#b87333", "#0fa36b", "#2456c8",
];

/** The stock bot emojis. Bots still carrying either get the avatar;
 *  any other emoji is treated as a chosen icon avatar. (🦉 was the
 *  original stock; 🤖 is what the backend assigns when a bot is
 *  created without an emoji — both mean "no emoji chosen".) */
export const DEFAULT_BOT_EMOJI = "🦉";
const STOCK_EMOJIS = new Set(["🦉", "🤖"]);

/** Shape names from earlier avatar systems (disc icons and the
 *  previous clay catalogue), mapped onto kept shapes so old bots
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

/** The accessory catalogue (bloub's accessories.ts ids, kept in
 *  upstream order). An accessory is part of a bot's look identity
 *  since the Rogue port (2026-11-14): stored as the third segment
 *  of avatar_variant, "<shape>.<face>.<accessory>". */
export const BOT_AVATAR_ACCESSORIES = BLOUB_ACCESSORY_IDS;
export type BotAvatarAccessory = BloubAccessoryId;

export interface AvatarLook {
  shape: BotAvatarShape;
  face: BotAvatarFace;
  /** What the bot wears. 'none' unless the stored variant carries
   *  an accessory segment — looks stored before accessories
   *  existed (and hash-derived looks) resolve to 'none', so an
   *  existing bot's rendering never changes. */
  accessory: BotAvatarAccessory;
}

const isShape = (v: unknown): v is BotAvatarShape =>
  typeof v === "string" && (BOT_AVATAR_SHAPES as readonly string[]).includes(v);
const isFace = (v: unknown): v is BotAvatarFace =>
  typeof v === "string" && (BOT_AVATAR_FACES as readonly string[]).includes(v);
const isAccessory = (v: unknown): v is BotAvatarAccessory =>
  typeof v === "string" &&
  (BOT_AVATAR_ACCESSORIES as readonly string[]).includes(v);

/** Parse a stored variant ("<shape>" / "<shape>.<face>" /
 *  "<shape>.<face>.<accessory>", legacy names included). Null
 *  when the SHAPE names nothing known; the face and accessory
 *  segments degrade leniently (unknown face -> neutral, unknown
 *  accessory -> 'none'), like the face segment always has — the
 *  strict gatekeeper for writes is the server's
 *  normalize_avatar_variant. */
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

/** True when the string is a valid stored variant. */
export function isAvatarVariant(v: unknown): boolean {
  return parseAvatarVariant(v) !== null;
}

/** The full look for a bot: explicit choice wins, else the id hash
 *  picks a stable shape + face. The accessory comes ONLY from the
 *  stored variant's third segment — it is never hash-derived at
 *  render time, so bots that predate accessories (stored variant
 *  without the segment, or no variant at all) render exactly as
 *  before. New bots get theirs pinned at creation (see
 *  botAccessory + CreateBotDialog). */
export function resolveAvatarLook(botId: string, override?: string | null): AvatarLook {
  const parsed = parseAvatarVariant(override);
  if (parsed) {
    // A bare shape with no face keeps the hash face for variety.
    if (typeof override === "string" && !override.includes(".")) {
      return { shape: parsed.shape, face: botFace(botId), accessory: "none" };
    }
    return parsed;
  }
  return { shape: botShape(botId), face: botFace(botId), accessory: "none" };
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

/** Hash-derivation pool sizes, frozen at the pre-expansion
 *  catalogue (9 shapes / 18 faces). Bots without a stored variant
 *  derive their look from the id hash; growing the picker
 *  catalogue must never reshuffle an existing bot's shape or
 *  face, so the hash keeps drawing from the original pools (the
 *  first entries of each list, in their original order). */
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
 *  from the same hash stream as its shape/face (the next stream
 *  position after the face draw, over the full catalogue including
 *  'none'). Used only by the create flow, which pins the result
 *  into the stored variant — never at render time (see
 *  resolveAvatarLook). */
export function botAccessory(seed: string): BotAvatarAccessory {
  return BOT_AVATAR_ACCESSORIES[
    Math.floor(botHue(seed) / (HASH_SHAPE_POOL * HASH_FACE_POOL)) %
      BOT_AVATAR_ACCESSORIES.length
  ];
}
/** Compat alias (older callers asked for a single variant). */
export const botVariant = botShape;

/** The bot's colour: stored colour wins, else the hash picks one
 *  of the ORIGINAL 12 swatches (the modulo stays 12 on purpose —
 *  see HASH_SHAPE_POOL: the expansion colours are picker-only, so
 *  an existing bot's derived colour never shifts). */
export function botColor(botId: string, override?: string | null): string {
  if (override && /^#[0-9a-fA-F]{6}$/.test(override)) return override;
  return BOT_AVATAR_COLORS[botHue(botId) % 12];
}

/* --- Boom <-> bloub mappings -------------------------------------- */

/** Boom shapes -> bloub silhouettes (French ids in bloub's skins).
 *  Bloub's set is kept whole, per Son's call: dome lands on
 *  bloub's own droplet. */
const BLOUB_SHAPE_FR: Record<BotAvatarShape, string> = {
  blob: "cercle", pebble: "galet", squircle: "squircle", tablet: "squircle",
  capsule: "capsule", cylinder: "capsule", hex: "hexagone", dome: "goutte",
  arch: "cercle",
  // Expansion pack v0.2 silhouettes.
  nova: "etoile", square: "carre", diamond: "diamant", pentagon: "pentagone",
  octagon: "octogone", heart: "coeur", sun: "soleil", bloom: "fleur",
  ellipse: "ovale", pill: "pilule", pear: "poire", goo: "blob",
};

/** Boom faces -> bloub expressions. */
const BLOUB_FACE_FR: Record<BotAvatarFace, string> = {
  neutral: "neutre", attentive: "attentif", surprised: "surpris",
  excited: "excite", happy: "heureux", laughing: "hilare",
  angry: "colere", sad: "triste", scared: "effraye",
  suspicious: "mefiant", confused: "confus", curious: "curieux",
  proud: "fier", shy: "timide", unimpressed: "blase", sleepy: "somnolent",
  playful: "excite", celebrate: "hilare",
  // Expansion pack v0.2 expressions.
  inlove: "amoureux", amazed: "bahi", furious: "furieux",
  disgusted: "degoute", sly: "sournois", dreamy: "reveur",
  sick: "malade", panicked: "panique", zen: "zen", dazzled: "ebloui",
  mocking: "moqueur", determined: "determine",
};

function bloubRadii(shape: BotAvatarShape): number[] | null {
  return BLOUB_SHAPE_BY_ID.get(BLOUB_SHAPE_FR[shape])?.radii ?? null;
}

function bloubExpression(face: BotAvatarFace): BloubExpression | null {
  return BLOUB_EXPRESSION_BY_ID.get(BLOUB_FACE_FR[face]) ?? null;
}

/** Boom status -> Rogue chat phase, for the phase-face layer
 *  (CHAT_PHASE_EXPRESSIONS, ported from Rogue affdee0): while a
 *  work phase holds, the bot BORROWS the phase's face; presence
 *  phases (idle / online / waiting / offline) borrow nothing and
 *  keep the bot's own resting face. Boom has no separate
 *  "celebrating" or "sleeping" status — its happy status takes
 *  the happy row, its offline keeps the bot's own face (the
 *  sleep STATE still plays; only the face is unborrowed). */
const STATUS_PHASE: Record<BotAvatarStatus, ChatPhase> = {
  idle: "idle",
  online: "idle",
  waiting: "idle",
  offline: "offline",
  thinking: "thinking",
  working: "working",
  streaming: "typing",
  listening: "listening",
  speaking: "speaking",
  happy: "happy",
  blocked: "error",
};

/** The expression a bot wears right now: the phase's borrowed
 *  face while a work phase holds, otherwise ITS OWN resting face
 *  from its stored look — never a global default, never another
 *  bot's. Borrow-and-return is just this function re-evaluating
 *  when the status changes. */
export function effectiveAvatarExpression(
  look: AvatarLook,
  status: BotAvatarStatus,
): BloubExpression | null {
  return chatPhaseExpression(STATUS_PHASE[status]) ?? bloubExpression(look.face);
}


/** Live work phases that map onto a single engine state.
 *  Working, thinking, streaming/speaking and happy are NOT here —
 *  they draw at random from their phase pools (below). Listening
 *  rests on idle (the gaze + the CSS layer carry that phase).
 *  A blocked/failed turn goes dizzy. */
const STATUS_BLOUB: Partial<Record<BotAvatarStatus, BloubStateId>> = {
  waiting: "notify",
  blocked: "dizzy",
  offline: "sleep",
};

/** Phase pools for the RANDOM automatic player (Son, 2026-10-26:
 *  no fixed sequences — while a phase holds, the avatar draws a
 *  fresh state from the phase's pool after every measured
 *  duration, never repeating the previous draw, so the chat
 *  avatar keeps moving and no two turns move alike).
 *  bounce / hop are banned from EVERY pool (Son, 2026-10-25). */
const THINK_POOL: BloubStateId[] = ["ponder", "thinking", "swirl", "wide", "orbit"];
const WORK_POOL: BloubStateId[] = [
  "float", "drift", "spin", "orbit", "comet", "burst", "play", "swirl",
];
const STREAM_POOL: BloubStateId[] = ["wave", "sparkle", "play"];
const CELEBRATE_POOL: BloubStateId[] = [
  "burst", "fireworks", "exclaim", "confetti", "heart", "dance",
];

/** The random phase player: while `active` holds, draw states
 *  from `pool` at random — each held for its measured duration,
 *  never the same state twice in a row. Null when inactive. */
function useRandomPhase(active: boolean, pool: BloubStateId[]): BloubStateId | null {
  const [current, setCurrent] = useState<BloubStateId | null>(null);
  useEffect(() => {
    if (!active) {
      setCurrent(null);
      return;
    }
    let alive = true;
    let timer = 0;
    let last: BloubStateId | null = null;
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
      timer = window.setTimeout(
        pick,
        (BLOUB_STATE_BY_ID.get(next)?.duration ?? 2) * 1000,
      );
    };
    pick();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [active, pool]);
  return active ? current : null;
}

/** Boom's activity FX layer (BotAvatar.css): while a bot works,
 *  the wrapper adds an aura in the bot's own colour, rising
 *  thought dots, orbiting sparks, squash-stretch with twin
 *  ripples, a burst when a turn lands. Resting statuses get no
 *  FX, except a gentle breath on heroes. */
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

/** Extra wrapper FX while a one-shot state is on the hero. */
const SHOT_FX: Partial<Record<BloubStateId, string>> = {
  comet: "gw-fx-comet",
  orbit: "gw-fx-swirl",
  burst: "gw-fx-happy",
  exclaim: "gw-fx-pop",
  wide: "gw-fx-pop",
  sleep: "gw-fx-sleep",
  fireworks: "gw-fx-happy",
  confetti: "gw-fx-happy",
  galaxy: "gw-fx-swirl",
  spin: "gw-fx-swirl",
  rocket: "gw-fx-comet",
  meteor: "gw-fx-comet",
  heart: "gw-fx-pop",
  love: "gw-fx-pop",
  laugh: "gw-fx-laugh",
  dance: "gw-fx-play",
  halo: "gw-fx-spark",
  sparkle: "gw-fx-spark",
  dizzy: "gw-fx-blocked",
};

/** Poking a live avatar plays a random engine trick; idle heroes
 *  entertain themselves with a random antic from the catalogue
 *  every so often. No bounce/hop in either pool (Son, 2026-10-25)
 *  — and no phase states (no sleep, no alert, no dizzy): antics
 *  are the fun, neutral slice of the catalogue. */
const POKE_POOL: BloubStateId[] = [
  "wink", "exclaim", "egg", "burst", "comet", "dance", "heart", "ghost",
  "sparkle", "rocket",
];
const ANTIC_POOL: BloubStateId[] = [
  "wink", "egg", "hexagon", "play", "comet", "peek", "sparkle", "float",
  "dance", "heart", "ghost", "wave", "vinyl", "halo", "bubbles", "star",
  "rainbow", "spin",
];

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
  /** When false, render one frozen frame (dense list tiles).
   *  Defaults to true. */
  animated?: boolean;
  className?: string;
  /** Custom body colour — overrides the stored/hash colour. */
  color?: string;
  /** Track the pointer with bloub's gaze. Defaults to on for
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
  followGaze,
}: BotAvatarProps) {
  const look = resolveAvatarLook(botId, avatarVariant);
  const ink = botColor(botId, color);
  const customEmoji = emoji && !STOCK_EMOJIS.has(emoji) ? emoji : null;
  const offline = status === "offline";

  /* One-shots: a temporary bloub state that clears itself after
   * the state's own measured duration. */
  const [shot, setShot] = useState<BloubStateId | null>(null);
  const shotTimer = useRef<number | null>(null);
  const playShot = (state: BloubStateId) => {
    setShot(state);
    if (shotTimer.current !== null) window.clearTimeout(shotTimer.current);
    const ms = (BLOUB_STATE_BY_ID.get(state)?.duration ?? 2) * 1000;
    shotTimer.current = window.setTimeout(() => setShot(null), ms);
  };
  useEffect(
    () => () => {
      if (shotTimer.current !== null) window.clearTimeout(shotTimer.current);
    },
    [],
  );
  const shotRef = useRef<BloubStateId | null>(null);
  shotRef.current = shot;

  /* Timed wrapper-FX flashes, independent of shots. */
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

  /* Working: while tools run, the avatar draws motion states at
   * random from WORK_POOL so it never sits still mid-work — and
   * never repeats a fixed sequence. */
  const working = animated && status === "working";
  const workState = useRandomPhase(working, WORK_POOL);

  /* Streaming: while the answer flows (the message row's
   * "streaming", the header's "speaking"), random draws from
   * STREAM_POOL — never a frozen resting face mid-stream. */
  const streaming =
    animated && (status === "streaming" || status === "speaking");
  const streamState = useRandomPhase(streaming, STREAM_POOL);

  /* Celebration: while the caller holds "happy" after a finished
   * turn, random draws from CELEBRATE_POOL, then the status
   * falls back to idle on its own. */
  const celebrating = animated && status === "happy";
  const happyState = useRandomPhase(celebrating, CELEBRATE_POOL);

  /* Poke: a click/tap on a live avatar plays a random engine
   *  trick. Emoji avatars are excluded; an active shot is never
   *  cut. */
  const pokeable = animated && !customEmoji && size >= 32;
  const poke = () => {
    if (!pokeable || shotRef.current) return;
    if (Math.random() < 0.18) {
      playShot("orbit");
      return;
    }
    playShot(POKE_POOL[Math.floor(Math.random() * POKE_POOL.length)]);
  };

  /* Idle antics: big heroes entertain themselves every so often
   *  while nothing is happening, then settle again. Never during
   *  a turn, never when the tab is hidden or the user prefers
   *  reduced motion. */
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

  /* Thinking escalation (FX v5): the longer the model reasons,
   * the richer the wrapper show — stage 2 (4s+) deepens the aura,
   * stage 3 (11s+) beats it like a heartbeat and pops an idea
   * spark (or a quick swirl) every few seconds. The dots
   * themselves are bloub's now (gw-bloub-thinking stands the CSS
   * dot stream down). Resets the moment the phase changes. */
  const thinking = animated && status === "thinking";
  /* Reasoning draws at random from THINK_POOL — never pinned to
   * the dot-morph alone, never a fixed rotation. */
  const thinkState = useRandomPhase(thinking, THINK_POOL);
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

  /* The engine state on screen: a live one-shot (poke / antic)
   * wins, then the phase draws — working, thinking, streaming,
   * celebrating — then the single-state status map, then the
   * resting face (idle + the bot's expression). */
  const bloubState: BloubStateId =
    shot ??
    workState ??
    thinkState ??
    streamState ??
    happyState ??
    STATUS_BLOUB[status] ??
    "idle";
  /* Non-animated tiles freeze mid-idle (a calm, readable pose). */
  const frozenAt = !animated ? 0.9 : undefined;

  /* Cursor gaze (heroes, dialog preview, chat header): bloub's
   * own look system, fed by BloubView's pointer tracking. */
  const follow = animated && (size >= 56 || followGaze === true);

  const fxClass = animated
    ? (flash ??
      (shot ? SHOT_FX[shot] : undefined) ??
      STATUS_FX[status] ??
      (size >= 56 ? (offline ? "gw-fx-sleep" : "gw-fx-breath") : undefined))
    : undefined;

  return (
    <span
      className={[
        "gw-avatar",
        offline ? "gw--offline" : "",
        fxClass ?? "",
        thinkStageClass,
        bloubState === "thinking" ? "gw-bloub-thinking" : "",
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
        <BloubView
          ink={ink}
          size={size}
          state={bloubState}
          shapeRadii={bloubRadii(look.shape)}
          expression={effectiveAvatarExpression(look, status)}
          accessory={look.accessory}
          frozenAt={frozenAt}
          followGaze={follow}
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
