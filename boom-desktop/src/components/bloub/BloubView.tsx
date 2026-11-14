// BloubView.tsx — the bloub engine (Jérémy Perret, MIT — see
// LICENSE-bloub.txt in this folder) as a standalone renderer.
//
// Boom's avatar is bloub (BotAvatar.tsx); this file is its
// renderer, mounted by BotAvatar for every phase: the thinking
// dot-morph (the ball BECOMES the middle dot), the "!" alert/exclaim
// body swaps, the orbit
// triangle with its racing eyes and rings, burst collapse with
// particles behind, the comet ribbons, the notify dot pop. All
// motion comes from bloub's own measured pose functions
// (states.ts) sampled through BotEngine — nothing here is a CSS
// imitation.

import { memo, useEffect, useId, useRef, useState } from "react";
import { BotEngine, type BotFrame } from "./engine";
import { STATE_BY_ID, type StateId } from "./states";
import type { BotExpression } from "./expressions";
import { accessoryMarkup, type AccessoryId } from "./accessories";
import { DEMI_VIEWBOX, RAYON } from "./repere";
import { NOTIF_BLUE } from "./decor";
import { clamp, easings } from "./math";

export type { StateId as BloubStateId };

/* --- frame rendering (SVG, eyes as holes through the body) ------ */

function FrameSvg({
  frame,
  ink,
  uid,
  size,
  accessorySvg,
}: {
  frame: BotFrame;
  ink: string;
  uid: string;
  size: number;
  /** Accessory markup for this frame (accessories.ts), drawn over
   *  the finished frame exactly like upstream's renderFrame. Empty
   *  string when the bot wears nothing (or the accessory's anchors
   *  are gated off for this state). */
  accessorySvg?: string;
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

      {frame.dotsBehind && <g>{frame.dots.map((d, i) => dot(d, `pb${i}`))}</g>}

      <g opacity={frame.bodyAlpha}>
        {/* Paper underlay: the eyes are holes, so whatever sits
            behind the body must not leak through them. */}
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

      {accessorySvg ? (
        <g dangerouslySetInnerHTML={{ __html: accessorySvg }} />
      ) : null}
    </svg>
  );
}

/* --- component ---------------------------------------------------- */

export interface BloubViewProps {
  /** Body colour (the bot's own colour). */
  ink: string;
  size: number;
  /** The bloub state to hold. Looping states (thinking, idle)
   *  loop; one-shot states are unmounted by the parent after
   *  their measured duration. */
  state: StateId;
  /** Base silhouette radii (the bot's shape in bloub's system);
   *  null keeps bloub's default ball. */
  shapeRadii?: number[] | null;
  /** Resting expression for baseFace states; null = bloub default. */
  expression?: BotExpression | null;
  /** Accessory the bot wears (accessories.ts catalogue); null /
   *  'none' = bare. Hat-class pieces anchor to the body silhouette
   *  and follow every morph; glasses/shades anchor to the eye
   *  centres and render only while a baseFace state shows. */
  accessory?: AccessoryId | null;
  /** Render one frozen frame at this many seconds into the state
   *  (Move-grid tiles) — no loop runs. */
  frozenAt?: number;
  /** Pointer gaze for heroes (the engine only applies it to
   *  baseFace states, exactly like the original). */
  followGaze?: boolean;
  name?: string;
}

export const BloubView = memo(function BloubView({
  ink,
  size,
  state,
  shapeRadii,
  expression,
  accessory,
  frozenAt,
  followGaze,
  name,
}: BloubViewProps) {
  const uid = useId().replace(/[^a-zA-Z0-9]/g, "");
  const wrapRef = useRef<HTMLSpanElement>(null);
  const clockRef = useRef(0);
  const stateRef = useRef(state);
  stateRef.current = state;
  const frozen = frozenAt !== undefined;

  const engineRef = useRef<BotEngine | null>(null);
  const makeEngine = () => {
    const e = new BotEngine(RAYON, stateRef.current, shapeRadii ?? null, expression ?? null);
    engineRef.current = e;
    return e;
  };
  if (engineRef.current === null) makeEngine();

  const [frame, setFrame] = useState<BotFrame>(() =>
    engineRef.current!.sample(frozen ? frozenAt : 0),
  );

  /* Frozen rendering: resample once whenever the inputs change. */
  useEffect(() => {
    if (!frozen) return;
    const e = makeEngine();
    setFrame(e.sample(frozenAt));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [frozen, frozenAt, state, shapeRadii, expression, ink]);

  /* Live loop. Small avatars sample at ~20 fps; heroes full rate. */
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
      if (small && acc < 0.05) return;
      acc = 0;
      setFrame(engine.sample(clockRef.current));
    };
    raf = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(raf);
  }, [frozen, size]);

  /* State changes drive the engine (morphs handled inside). */
  const firstState = useRef(true);
  useEffect(() => {
    if (frozen) return;
    if (firstState.current) {
      firstState.current = false;
      return;
    }
    engineRef.current!.setState(state, clockRef.current);
  }, [state, frozen]);

  /* Expression changes drive the engine the same way: a chat
     phase borrows a face and hands it back (BotAvatar resolves
     phase-face ?? the bot's own resting face), so the prop is a
     live input, not a birth property. The engine morphs from the
     current clock; on baseFace states the new face shows, on
     animation states it waits — upstream semantics. */
  const firstExpression = useRef(true);
  useEffect(() => {
    if (frozen) return;
    if (firstExpression.current) {
      firstExpression.current = false;
      return;
    }
    engineRef.current!.setExpression(expression ?? null, clockRef.current);
  }, [expression, frozen]);

  /* Pointer gaze (heroes only; engine ignores it off baseFace). */
  useEffect(() => {
    if (frozen || !followGaze) return;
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
        { yaw: nx * 16, pitch: 10 - ny * 13, mix: tour, spin: 0, wander: pointer ? 0 : 1 },
        clock,
      );
    }, 50);
    return () => {
      window.removeEventListener("pointermove", onMove);
      document.removeEventListener("pointerleave", onLeave);
      window.clearInterval(iv);
      engine.setLook(null, clockRef.current);
    };
  }, [frozen, followGaze]);

  return (
    <span
      ref={wrapRef}
      className="bloub-view gw-bloub-in"
      style={{ width: size, height: size, display: "block" }}
      role="img"
      aria-label={name}
      title={name}
    >
      <FrameSvg
        frame={frame}
        ink={ink}
        uid={uid}
        size={size}
        accessorySvg={
          accessory
            ? accessoryMarkup(frame, accessory, {
                eyesVisible: STATE_BY_ID.get(state)?.baseFace ?? false,
              })
            : ""
        }
      />
    </span>
  );
});
