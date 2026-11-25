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
//
// Display driver: React renders the SVG skeleton only when the
// frame's STRUCTURE changes (eye/dot/arc counts, dots front/back);
// every other frame is written straight onto the mounted SVG nodes
// (applyFrame), so a live avatar costs no React render per frame.
// All live views share one rAF beat (ticker.ts) and sample at the
// rate the engine itself asks for (BotEngine.activity): full rate
// while anything moves fast — morphs, blinks, animated poses — and
// ~12 fps while the pose is truly at rest, so small roster avatars
// get the same smooth blinks and morphs as heroes without paying
// full rate for a roster standing still.

import { memo, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { BotEngine, type BotFrame } from "./engine";
import { STATE_BY_ID, type StateId } from "./states";
import type { BotExpression } from "./expressions";
import { accessoryMarkup, type AccessoryId } from "./accessories";
import { DEMI_VIEWBOX, RAYON } from "./repere";
import { NOTIF_BLUE } from "./decor";
import { clamp, easings } from "./math";
import { subscribeTick } from "./ticker";

/* --- frame rendering (SVG, eyes as holes through the body) ------ */

/**
 * The mounted SVG nodes a live frame is written onto. FrameSvg fills
 * this registry through callback refs whenever React (re)renders the
 * skeleton; applyFrame then mutates attributes in place.
 */
interface FrameNodes {
  ink: string;
  maskBody: SVGPathElement | null;
  eyes: Array<SVGPathElement | null>;
  notch: SVGCircleElement | null;
  bodyGroup: SVGGElement | null;
  body: SVGPathElement | null;
  dots: Array<SVGElement | null>;
  arcBacks: Array<SVGPathElement | null>;
  arcFronts: Array<SVGPathElement | null>;
  arcGrads: Array<SVGLinearGradientElement | null>;
  arcStops: Array<Array<SVGStopElement | null>>;
  notif: SVGCircleElement | null;
  accG: SVGGElement | null;
  /** Accessory markup currently inside accG (write cache). */
  accSvg: string;
}

function emptyNodes(): FrameNodes {
  return {
    ink: "",
    maskBody: null,
    eyes: [],
    notch: null,
    bodyGroup: null,
    body: null,
    dots: [],
    arcBacks: [],
    arcFronts: [],
    arcGrads: [],
    arcStops: [],
    notif: null,
    accG: null,
    accSvg: "",
  };
}

/**
 * What makes two frames need different DOM: counts and kinds of the
 * variable parts. Everything else about a frame (paths, matrices,
 * opacities, gradient geometry) is attribute-level and is written by
 * applyFrame without involving React.
 */
function frameSignature(frame: BotFrame): string {
  let sig = `${frame.eyes.length}${frame.dotsBehind ? "b" : "f"}`;
  for (const d of frame.dots) sig += d.d ? "p" : "c";
  sig += "#";
  for (const a of frame.arcs) sig += `${a.id}:${a.grad.stops.length};`;
  return sig;
}

/** Write one sampled frame onto the mounted nodes, attribute by attribute. */
function applyFrame(nodes: FrameNodes, frame: BotFrame, accessorySvg: string) {
  const set = (el: Element | null, name: string, value: string) => {
    if (el && el.getAttribute(name) !== value) el.setAttribute(name, value);
  };
  set(nodes.maskBody, "d", frame.bodyPath);
  set(nodes.body, "d", frame.bodyPath);
  set(nodes.bodyGroup, "opacity", String(frame.bodyAlpha));
  for (let i = 0; i < frame.eyes.length; i++) {
    const eye = frame.eyes[i]!;
    const el = nodes.eyes[i];
    set(el, "d", eye.d);
    set(el, "transform", eye.matrix);
    set(el, "opacity", String(eye.alpha));
  }
  if (nodes.notch) {
    nodes.notch.style.display = frame.notch ? "" : "none";
    if (frame.notch) {
      set(nodes.notch, "cx", String(frame.notch.x));
      set(nodes.notch, "cy", String(frame.notch.y));
      set(nodes.notch, "r", String(frame.notch.r));
    }
  }
  for (let i = 0; i < frame.dots.length; i++) {
    const d = frame.dots[i]!;
    const el = nodes.dots[i];
    if (!el) continue;
    set(el, "fill", d.color ?? nodes.ink);
    set(el, "opacity", String(d.depth === undefined ? d.opacity : d.opacity * (1 - d.depth * 0.8)));
    if (d.d) {
      set(el, "d", d.d);
      set(el, "transform", `translate(${d.x} ${d.y}) rotate(${d.rot ?? 0}) scale(${RAYON})`);
    } else {
      set(el, "cx", String(d.x));
      set(el, "cy", String(d.y));
      set(el, "r", String(d.r));
    }
  }
  for (let i = 0; i < frame.arcs.length; i++) {
    const arc = frame.arcs[i]!;
    set(nodes.arcBacks[i], "d", arc.back);
    set(nodes.arcBacks[i], "opacity", String(arc.opacity));
    set(nodes.arcFronts[i], "d", arc.front);
    set(nodes.arcFronts[i], "opacity", String(arc.opacity));
    const grad = nodes.arcGrads[i];
    if (grad) {
      set(grad, "x1", String(arc.grad.x1));
      set(grad, "y1", String(arc.grad.y1));
      set(grad, "x2", String(arc.grad.x2));
      set(grad, "y2", String(arc.grad.y2));
      const stops = nodes.arcStops[i] ?? [];
      for (let j = 0; j < arc.grad.stops.length; j++) {
        set(stops[j], "stop-color", arc.grad.stops[j]!);
      }
    }
  }
  if (nodes.notif) {
    nodes.notif.style.display = frame.notif ? "" : "none";
    if (frame.notif) {
      set(nodes.notif, "cx", String(frame.notif.x));
      set(nodes.notif, "cy", String(frame.notif.y));
      set(nodes.notif, "r", String(frame.notif.r));
    }
  }
  if (nodes.accG && nodes.accSvg !== accessorySvg) {
    nodes.accG.innerHTML = accessorySvg;
    nodes.accSvg = accessorySvg;
  }
}

function FrameSvg({
  frame,
  ink,
  uid,
  size,
  accessorySvg,
  nodes,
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
  /** Live views pass their node registry; frozen views omit it and
   *  are painted by this render alone. */
  nodes?: FrameNodes;
}) {
  const maskId = `bloub-mask-${uid}`;
  if (nodes) {
    nodes.ink = ink;
    nodes.accSvg = accessorySvg ?? "";
  }
  const dot = (d: BotFrame["dots"][number], key: string, index: number) => {
    const fill = d.color ?? ink;
    const opacity = d.depth === undefined ? d.opacity : d.opacity * (1 - d.depth * 0.8);
    return d.d ? (
      <path
        key={key}
        ref={
          nodes
            ? (el) => {
                nodes.dots[index] = el;
              }
            : undefined
        }
        d={d.d}
        fill={fill}
        opacity={opacity}
        transform={`translate(${d.x} ${d.y}) rotate(${d.rot ?? 0}) scale(${RAYON})`}
      />
    ) : (
      <circle
        key={key}
        ref={
          nodes
            ? (el) => {
                nodes.dots[index] = el;
              }
            : undefined
        }
        cx={d.x}
        cy={d.y}
        r={d.r}
        fill={fill}
        opacity={opacity}
      />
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
          <path
            ref={
              nodes
                ? (el) => {
                    nodes.maskBody = el;
                  }
                : undefined
            }
            d={frame.bodyPath}
            fill="#fff"
          />
          {frame.eyes.map((eye, i) => (
            <path
              key={i}
              ref={
                nodes
                  ? (el) => {
                      nodes.eyes[i] = el;
                    }
                  : undefined
              }
              d={eye.d}
              transform={eye.matrix}
              opacity={eye.alpha}
              fill="#000"
            />
          ))}
          <circle
            ref={
              nodes
                ? (el) => {
                    nodes.notch = el;
                  }
                : undefined
            }
            cx={frame.notch?.x ?? 0}
            cy={frame.notch?.y ?? 0}
            r={frame.notch?.r ?? 0}
            fill="#000"
            style={{ display: frame.notch ? undefined : "none" }}
          />
        </mask>
        {frame.arcs.map((arc, ai) => (
          <linearGradient
            key={arc.id}
            ref={
              nodes
                ? (el) => {
                    nodes.arcGrads[ai] = el;
                  }
                : undefined
            }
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
                ref={
                  nodes
                    ? (el) => {
                        (nodes.arcStops[ai] ??= [])[i] = el;
                      }
                    : undefined
                }
                offset={arc.grad.stops.length > 1 ? i / (arc.grad.stops.length - 1) : 0}
                stopColor={c}
              />
            ))}
          </linearGradient>
        ))}
      </defs>

      {/* Back halves of the orbit rings (occluded by the body). */}
      <g fill="none" strokeLinecap="round">
        {frame.arcs.map((arc, ai) => (
          <path
            key={`b${arc.id}`}
            ref={
              nodes
                ? (el) => {
                    nodes.arcBacks[ai] = el;
                  }
                : undefined
            }
            d={arc.back}
            stroke={`url(#${uid}-${arc.id})`}
            strokeWidth={arc.width}
            opacity={arc.opacity}
          />
        ))}
      </g>

      {frame.dotsBehind && <g>{frame.dots.map((d, i) => dot(d, `pb${i}`, i))}</g>}

      <g
        ref={
          nodes
            ? (el) => {
                nodes.bodyGroup = el;
              }
            : undefined
        }
        opacity={frame.bodyAlpha}
      >
        {/* Paper underlay: the eyes are holes, so whatever sits
            behind the body must not leak through them. */}
        <path
          ref={
            nodes
              ? (el) => {
                  nodes.body = el;
                }
              : undefined
          }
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

      {!frame.dotsBehind && <g>{frame.dots.map((d, i) => dot(d, `pf${i}`, i))}</g>}

      <circle
        ref={
          nodes
            ? (el) => {
                nodes.notif = el;
              }
            : undefined
        }
        cx={frame.notif?.x ?? 0}
        cy={frame.notif?.y ?? 0}
        r={frame.notif?.r ?? 0}
        fill={NOTIF_BLUE}
        style={{ display: frame.notif ? undefined : "none" }}
      />

      <g fill="none" strokeLinecap="round">
        {frame.arcs.map((arc, ai) => (
          <path
            key={`f${arc.id}`}
            ref={
              nodes
                ? (el) => {
                    nodes.arcFronts[ai] = el;
                  }
                : undefined
            }
            d={arc.front}
            stroke={`url(#${uid}-${arc.id})`}
            strokeWidth={arc.width}
            opacity={arc.opacity}
          />
        ))}
      </g>

      <g
        ref={
          nodes
            ? (el) => {
                nodes.accG = el;
              }
            : undefined
        }
        dangerouslySetInnerHTML={{ __html: accessorySvg ?? "" }}
      />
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

/** Resting-pose sampling cadence: fast enough that the idle wander
 *  and breath (periods of several seconds) stay smooth, slow enough
 *  that a standing roster costs a fraction of full rate. Anything
 *  quicker — a blink, a morph — re-arms full rate through
 *  BotEngine.activity, with its wakeIn as the exact deadline. */
const SLOW_SAMPLE_S = 1 / 12;

/** Fixed cadence under prefers-reduced-motion: the avatar still
 *  reflects state changes, but nothing sweeps or pulses. */
const REDUCED_SAMPLE_S = 0.25;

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
  const accessoryRef = useRef(accessory);
  accessoryRef.current = accessory;
  const frozen = frozenAt !== undefined;

  const engineRef = useRef<BotEngine | null>(null);
  const makeEngine = () => {
    const e = new BotEngine(RAYON, stateRef.current, shapeRadii ?? null, expression ?? null);
    engineRef.current = e;
    return e;
  };
  if (engineRef.current === null) makeEngine();

  /* Live display driver state: the skeleton React last rendered,
   * the newest sampled frame (written imperatively), and the
   * mounted-node registry the writes land on. */
  const nodesRef = useRef<FrameNodes | null>(null);
  if (nodesRef.current === null) nodesRef.current = emptyNodes();
  const latestRef = useRef<{ frame: BotFrame; accessorySvg: string } | null>(null);
  const sigRef = useRef<string | null>(null);
  const [skeleton, setSkeleton] = useState<BotFrame>(() =>
    engineRef.current!.sample(frozen ? frozenAt : 0),
  );
  if (sigRef.current === null) sigRef.current = frameSignature(skeleton);

  const accessoryFor = (f: BotFrame): string =>
    accessoryRef.current
      ? accessoryMarkup(f, accessoryRef.current, {
          eyesVisible: STATE_BY_ID.get(stateRef.current)?.baseFace ?? false,
        })
      : "";

  /* Frozen rendering: resample once whenever the inputs change. */
  useEffect(() => {
    if (!frozen) return;
    const e = makeEngine();
    setSkeleton(e.sample(frozenAt));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [frozen, frozenAt, state, shapeRadii, expression, ink]);

  /* After any React render of a live view (a fresh skeleton, or new
   * props like ink/size), re-apply the newest sampled frame onto the
   * mounted nodes before paint — reconciliation restates attributes
   * from the skeleton frame, which may be older than the last write. */
  useLayoutEffect(() => {
    if (frozen || !latestRef.current) return;
    applyFrame(nodesRef.current!, latestRef.current.frame, latestRef.current.accessorySvg);
  });

  /* Off-screen views stop sampling (and their clock stops with
   * them: the engine is a pure function of it, so a view that comes
   * back resumes exactly where it left off instead of jumping). */
  const visibleRef = useRef(true);
  useEffect(() => {
    const el = wrapRef.current;
    if (!el || typeof IntersectionObserver === "undefined") return;
    const io = new IntersectionObserver(
      (entries) => {
        visibleRef.current = entries[0]?.isIntersecting ?? true;
      },
      { rootMargin: "64px" },
    );
    io.observe(el);
    return () => io.disconnect();
  }, []);

  /* Pointer gaze is steered from the live loop below (one aim per
   * shared beat, not a separate 50 ms interval): the engine restarts
   * each catch-up from the current value, so aiming every frame is
   * what makes the follow glide instead of stepping. */
  const aimRef = useRef<((clock: number) => void) | null>(null);

  /* Live loop on the shared ticker, at the engine's own rate. */
  useEffect(() => {
    if (frozen) return;
    const engine = engineRef.current!;
    const nodes = nodesRef.current!;
    const reduced =
      typeof window !== "undefined" &&
      typeof window.matchMedia === "function" &&
      window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    let last = 0;
    let nextSampleAt = 0;
    const tick = (ms: number) => {
      const dt = last ? Math.min((ms - last) / 1000, 0.064) : 0;
      last = ms;
      if (!visibleRef.current) return;
      clockRef.current += dt;
      const clock = clockRef.current;
      aimRef.current?.(clock);
      if (clock < nextSampleAt) return;
      const frame = engine.sample(clock);
      const accSvg = accessoryFor(frame);
      latestRef.current = { frame, accessorySvg: accSvg };
      const sig = frameSignature(frame);
      if (sig !== sigRef.current) {
        sigRef.current = sig;
        // New structure: React renders the skeleton, the layout
        // effect above writes this frame onto the fresh nodes.
        setSkeleton(frame);
      } else {
        applyFrame(nodes, frame, accSvg);
      }
      if (reduced) {
        nextSampleAt = clock + REDUCED_SAMPLE_S;
      } else {
        const act = engine.activity(clock);
        nextSampleAt = act.full
          ? 0
          : clock + Math.min(Math.max(act.wakeIn, 0), SLOW_SAMPLE_S);
      }
    };
    return subscribeTick(tick);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [frozen]);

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
    if (frozen || !followGaze) {
      aimRef.current = null;
      return;
    }
    const engine = engineRef.current!;
    let pointer: { x: number; y: number } | null = null;
    let aiming = false;
    let turnSince = 0;
    let rect: DOMRect | null = null;
    let rectAt = -1;
    const onMove = (e: PointerEvent) => {
      if (e.pointerType === "touch") return;
      pointer = { x: e.clientX, y: e.clientY };
    };
    const onLeave = () => {
      pointer = null;
    };
    window.addEventListener("pointermove", onMove);
    document.addEventListener("pointerleave", onLeave);
    aimRef.current = (clock: number) => {
      if (!STATE_BY_ID.get(engine.state)?.baseFace) {
        if (aiming) {
          engine.setLook(null, clock);
          aiming = false;
        }
        return;
      }
      if (!aiming) turnSince = clock;
      aiming = true;
      // The rect is re-read a few times a second, not per frame:
      // layouts shift slowly next to a gaze, and a forced layout on
      // every beat would tax the very frames the gaze should glide on.
      if (!rect || clock - rectAt > 0.15) {
        const r = wrapRef.current?.getBoundingClientRect();
        if (!r || r.width === 0) return;
        rect = r;
        rectAt = clock;
      }
      const nx = pointer
        ? clamp((pointer.x - (rect.left + rect.width / 2)) / Math.max(1, window.innerWidth / 2), -1, 1)
        : 0;
      const ny = pointer
        ? clamp((pointer.y - (rect.top + rect.height / 2)) / Math.max(1, window.innerHeight / 2), -1, 1)
        : 0;
      const tour = easings.easeOutQuint(clamp((clock - turnSince) / 1.1));
      engine.setLook(
        { yaw: nx * 16, pitch: 10 - ny * 13, mix: tour, spin: 0, wander: pointer ? 0 : 1 },
        clock,
      );
    };
    return () => {
      window.removeEventListener("pointermove", onMove);
      document.removeEventListener("pointerleave", onLeave);
      aimRef.current = null;
      engine.setLook(null, clockRef.current);
    };
  }, [frozen, followGaze]);

  const skeletonAccessory = accessoryFor(skeleton);
  if (!frozen && latestRef.current === null) {
    latestRef.current = { frame: skeleton, accessorySvg: skeletonAccessory };
  }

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
        frame={skeleton}
        ink={ink}
        uid={uid}
        size={size}
        accessorySvg={skeletonAccessory}
        nodes={frozen ? undefined : nodesRef.current!}
      />
    </span>
  );
});
