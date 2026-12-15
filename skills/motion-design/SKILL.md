---
name: motion-design
description: "Design motion: easing, timing, kinetic type, pacing."
version: 1.0.0
author: Dias Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  dias:
    tags: [motion, easing, typography, video]
    related_skills: [video-creator, motion-template-kinetic, motion-template-showcase, motion-template-card]
---

# Motion Design

Craft rules for designed video. Procedure/render commands: see
`video-creator`. Pick ONE personality per piece: its signature
easing carries ~80% of moves; max 2–3 eases total.

## Easing — directional law

Enter = ease-out, exit = ease-in, move = ease-in-out, ambient =
sine in-out. Linear ONLY for continuous motion (spin, drift,
progress) — never for a spatial start/stop.

| Curve | cubic-bezier | Use |
|---|---|---|
| Expo-out | 0.16,1,0.3,1 | Default entrance, hero reveal |
| Cubic-out | 0.33,1,0.68,1 | Safe entrance, cards |
| Standard | 0.2,0,0,1 | Default on-screen move |
| Premium | 0.4,0,0.2,1 | Premium signature, float |
| Exit | 0.6,0,0.9,0.35 | Leaves fast, never lingers |
| Expo-in | 0.7,0,0.84,0 | Dramatic vanish |
| In-out | 0.65,0,0.35,1 | Morphs, camera, flips |
| Back-out | 0.34,1.56,0.64,1 | Playful pop (overshoot) |
| Overshoot-land | 0.55,0,0.2,1.12 | Value landing (counter) |

Springs suit physical objects; beziers suit type/camera.
Overshoot: premium 0%, corporate 0–3%, playful 10–20%.

## Timing

- Durations: micro 80–180 ms; card enter 200–350 ms; hero
  headline 500–800 ms; camera 800–2000 ms; film entrance 0.7–1.25 s.
- Exit ≈ ½ entrance in film, 65–75% in UI.
- Stagger: words 55–90 ms; cards/list 50–250 ms; total <500 ms
  per group. Follow-through: children trail parent 50–150 ms.
  Double the travel distance → +30–50% duration.
- Holds: ≥1 s per short phrase +0.25 s per word past 3; ≥0.3 s
  stillness after each beat; final CTA ≥2 s. Text never moves
  while read. Nothing dead-still >1 s outside a hold.

## Kinetic typography

- Reveal per word, never typewriter (typing lives only inside a
  depicted UI input): masked rise — word slides from
  translateY(110%) inside an overflow:hidden mask, slight tilt,
  stagger 55–90 ms, ~0.8 s per word.
- One sentence split across scenes: 3–5 fragments, one per beat,
  each landing with ONE short move; no two beats share a layout.
  One accent word per line carries the point; rest is ink/muted.
- Scale: display ≈7–13% of canvas width (≈138 px at 1080),
  tracking −0.02em, line-height 1.0. Floors: headline ≥60 px
  (≥90 px social), body ≥20 px. Max 3 families: display + sans +
  mono (mono = uppercase labels/numbers, 0.2em spacing, muted).

## Composition and transitions

- One focal point per frame, on a thirds power point (33%/67%);
  hierarchy = size > contrast > colour > position. Dim non-hero
  to 40–60%. Safe area ≥5% (≈60 px at 1080) per edge.
- Three layers always: hero / support / ambient (bg drift).
- Camera: ONE move per beat, ease-in-out, zoom in log space;
  current state fills the frame — empty frames are a bug.
- Transitions, in preference order: morph / match cut >
  persistent-object handoff > zoom-into-element > whip (6–10 f) >
  hard cut on the beat (default) > dissolve (rare). Banned:
  fade-in chains, generic wipes. Scenes overlap: next starts
  100–400 ms before previous leaves.

## Colour and hierarchy

- Palette: 1 primary + 1 accent + 2–3 neutrals, defined once as
  tokens; no new hex mid-build. The ONE accent means ONE thing
  (change / answer / CTA). Neutrals tint toward the primary.
- Contrast: body ≥4.5:1, display ≥3:1 (WCAG AA); a failed
  contrast check is a fail, not a warning.
- Hierarchy jumps decisive: display : body ≈ 3–6×.

## Pacing — 8–15 s intros

Hook 0–2 s (big words on clean ground; frame 0 is a real poster,
never black) → product/proof, cuts shortening → ONE hero moment
in the back half → resolve: logo + CTA, longest hold ≥2 s.
Something happens every beat (~0.5 s at 120 BPM); something NEW
every 2–4 s. Density contrast (fast → stop → explode) beats
uniform speed. Muted-first: type carries it sound-off. Real
facts only — never invent a metric or testimonial.

## HyperFrames seek contract

- Root: `data-composition-id`, `data-width`, `data-height`,
  `data-duration` (static). Clips carry `data-start`,
  `data-duration`, `data-track-index`.
- Exactly ONE timeline, built fully, then registered:
  `window.__timelines["<id>"] = tl`. Never call play().
- Deterministic, never wall-clock: ban Date.now(),
  performance.now(), Math.random(), CSS transitions/timers,
  repeat:-1, fetches, input state. Randomness = seeded PRNG;
  layers = pure render(t) from t alone. CSS/WAAPI shim: pause
  every animation, set `a.currentTime = t*1000`.
- Self-contained: inline `<style>` only, system/bundled fonts,
  zero network refs. Never tween visibility on a clip.

## Critique checklist (score the contact sheet; fail = fix)

1. Frame 0 is a composed poster, not black/empty.
2. One focal point per frame; nothing competes at equal weight.
3. Focal text fully on-canvas, unclipped at its hold frame.
4. Key message readable at 360 px wide.
5. Nothing readable inside the safe area unless deliberate bleed;
   no unintended overlap, incl. transition frames.
6. Every readable state holds (see Timing); text still while read.
7. Exits faster than entrances (ease-in); entrances ease-out; no
   linear spatial moves; durations not all identical.
8. No dead frames between scenes; drift alive except final hold.
9. Contrast AA; only palette tokens; accent marks the point only.
10. Stagger reads as a cascade; ≤1/3 of elements moving at once.
11. Transitions motivated; one hero moment, not in first third.
12. Every number/label traceable to the brief.
13. Final-MP4 frames match snapshots at the same timestamps.

Attribution: see NOTICE in this skill folder (motion-design/NOTICE).
