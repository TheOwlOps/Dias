// BotAvatar.tsx — bot avatars for Boom desktop, rendered by the
// bloub engine (src/components/bloub/): Jérémy Perret's
// measurement-based recreation of the Grok Bot avatar (MIT — see
// bloub/LICENSE-bloub.txt), mounted through BloubView. Flat body,
// eyes cut through the silhouette, every pose a measured function
// of time. Boom stores a bot's look as avatar_variant
// "<shape>[.<face>]" plus a hex colour; this file maps those onto
// bloub's silhouettes / expressions:
//
//   shape   -> bloub silhouette radii (BLOUB_SHAPE_FR)
//   face    -> bloub expression on the idle state (BLOUB_FACE_FR),
//              the bot's resting personality
//   status  -> the live work phase: thinking rotates several
//              of bloub's own animations (the dot-morph — the
//              ball BECOMES the middle dot — taking turns with
//              swirl / wide / orbit), working runs a continuous
//              cycle of bloub's motion states (play / orbit /
//              swirl / comet / burst) so the chat avatar visibly
//              MOVES the whole time the bot works, waiting pops
//              the notify dot, blocked raises the alert "!".
//   Move    -> one-shot bloub states for the panel's Move grid
//              and for pokes / idle antics.
//
// (History: grokbot-web was the renderer from v0.1.5 to the bloub
// graft; Son ordered it removed 2026-10-26 — "xoá mấy avt của
// grokweb, để lại hết bloub" — so bloub is the only engine now.
// The CSS activity layer in BotAvatar.css still wraps the avatar:
// aura in the bot's colour, thought sparkles, ripples — motion on
// a wrapper, never a redrawn silhouette.)

import { memo, useEffect, useRef, useState } from "react";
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

/** The stored shape keys (bot data layer). Each renders as the
 *  bloub silhouette in BLOUB_SHAPE_FR; names from earlier avatar
 *  systems map onto these (LEGACY_SHAPE_MAP). */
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

/** The Move-grid one-shots: bloub's states, by their own ids.
 *  (idle is the resting state, not a move.) */
export const BOT_AVATAR_ANIMATIONS = [
  "thinking", "wink", "wide", "alert", "notify", "exclaim",
  "sleep", "egg", "hexagon", "play", "orbit", "swirl",
  "burst", "comet",
] as const;
export type BotAvatarAnimation = (typeof BOT_AVATAR_ANIMATIONS)[number];

/** Every Move-grid tile. */
export const BOT_AVATAR_MOVE_LIST: BotAvatarAnimation[] = [
  ...BOT_AVATAR_ANIMATIONS,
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

/* --- Boom <-> bloub mappings -------------------------------------- */

/** Boom shapes -> bloub silhouettes (French ids in bloub's skins).
 *  Bloub's set is kept whole, per Son's call: dome lands on
 *  bloub's own droplet. */
const BLOUB_SHAPE_FR: Record<BotAvatarShape, string> = {
  blob: "cercle", pebble: "galet", squircle: "squircle", tablet: "squircle",
  capsule: "capsule", cylinder: "capsule", hex: "hexagone", dome: "goutte",
  arch: "cercle",
};

/** Boom faces -> bloub expressions. */
const BLOUB_FACE_FR: Record<BotAvatarFace, string> = {
  neutral: "neutre", attentive: "attentif", surprised: "surpris",
  excited: "excite", happy: "heureux", laughing: "hilare",
  angry: "colere", sad: "triste", scared: "effraye",
  suspicious: "mefiant", confused: "confus", curious: "curieux",
  proud: "fier", shy: "timide", unimpressed: "blase", sleepy: "somnolent",
  playful: "excite", celebrate: "hilare",
};

function bloubRadii(shape: BotAvatarShape): number[] | null {
  return BLOUB_SHAPE_BY_ID.get(BLOUB_SHAPE_FR[shape])?.radii ?? null;
}

function bloubExpression(face: BotAvatarFace): BloubExpression | null {
  return BLOUB_EXPRESSION_BY_ID.get(BLOUB_FACE_FR[face]) ?? null;
}

/** Characteristic mid-pose time (s) for frozen preview tiles. */
const BLOUB_FROZEN_AT: Record<BloubStateId, number> = {
  idle: 0.6, thinking: 1.1, wink: 0.5, wide: 0.7, alert: 1.2,
  notify: 0.9, exclaim: 1.1, sleep: 1.4, egg: 0.9, hexagon: 0.8,
  play: 1.1, orbit: 1.7, swirl: 0.7, burst: 0.8, comet: 1.15,
};

/** Live work phases that map onto a single bloub state. Working
 *  and thinking are NOT here — they run the WORK_CYCLE /
 *  THINK_CYCLE rotations. Speaking/listening rest on idle (the
 *  gaze + the CSS layer carry those phases). */
const STATUS_BLOUB: Partial<Record<BotAvatarStatus, BloubStateId>> = {
  waiting: "notify",
  blocked: "alert",
  offline: "sleep",
  happy: "exclaim",
};

/** The working-phase motion cycle (Son, 2026-10-26: while the bot
 *  works, the chat avatar must keep MOVING — bloub's motion
 *  states rotate back to back, each for its measured duration:
 *  the swoosh triangle, the orbit spin, the swirl rings, the
 *  comet ribbon, the burst pop. */
const WORK_CYCLE: BloubStateId[] = ["play", "orbit", "swirl", "comet", "burst"];

/** The thinking-phase rotation (Son, 2026-10-26: don't pin the
 *  reasoning phase to ONE bloub animation either) — the
 *  dot-morph stays the anchor, taking turns with the swirl
 *  rings, the wide-eyed look and an orbit while the model
 *  reasons. */
const THINK_CYCLE: BloubStateId[] = ["thinking", "swirl", "thinking", "wide", "orbit"];

/** Rotate bloub states back to back, each for its measured
 *  duration, while `active` holds; null when inactive. */
function useBloubCycle(active: boolean, states: BloubStateId[]): BloubStateId | null {
  const [idx, setIdx] = useState(0);
  useEffect(() => {
    if (!active) {
      setIdx(0);
      return;
    }
    const st = states[idx % states.length];
    const t = window.setTimeout(
      () => setIdx((i) => i + 1),
      (BLOUB_STATE_BY_ID.get(st)?.duration ?? 2) * 1000,
    );
    return () => window.clearTimeout(t);
  }, [active, idx, states]);
  return active ? states[idx % states.length] : null;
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
};

/** Poking a live avatar plays a random bloub trick; idle heroes
 *  entertain themselves with a random antic every so often. */
const POKE_POOL: BloubStateId[] = ["wink", "exclaim", "egg", "burst", "comet"];
const ANTIC_POOL: BloubStateId[] = ["wink", "egg", "hexagon", "play", "comet"];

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
  playAnimation,
  playNonce,
  previewState,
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

  /* Move-grid one-shots (hero). Move names ARE bloub state ids. */
  useEffect(() => {
    if (!animated || !playAnimation) return;
    playShot(playAnimation);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [playAnimation, playNonce]);

  /* Working cycle: while tools run, rotate bloub's motion states
   * back to back so the avatar never sits still mid-work. */
  const working = animated && !previewState && status === "working";
  const workState = useBloubCycle(working, WORK_CYCLE);

  /* Poke: a click/tap on a live avatar plays a random bloub
   *  trick. Picker previews and emoji avatars are excluded; an
   *  active shot is never cut. */
  const pokeable = animated && !previewState && !customEmoji && size >= 32;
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
  const thinking = animated && !previewState && status === "thinking";
  /* Several of bloub's own animations take turns reasoning —
   * never pinned to the dot-morph alone. */
  const thinkState = useBloubCycle(thinking, THINK_CYCLE);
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

  /* The bloub state on screen: a frozen Move tile wins, then a
   * live one-shot, then the working cycle, then the thinking
   * rotation, then the status state, then the resting face
   * (idle + the bot's expression). */
  const bloubState: BloubStateId =
    previewState ?? shot ?? workState ?? thinkState ?? STATUS_BLOUB[status] ?? "idle";
  const frozenAt =
    !animated || previewState
      ? BLOUB_FROZEN_AT[previewState ?? "idle"]
      : undefined;

  /* Cursor gaze (heroes, dialog preview, chat header): bloub's
   * own look system, fed by BloubView's pointer tracking. */
  const follow = animated && (size >= 56 || followGaze === true) && !previewState;

  const fxClass =
    animated && !previewState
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
        bloubState === "thinking" && !previewState ? "gw-bloub-thinking" : "",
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
          expression={bloubExpression(look.face)}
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
