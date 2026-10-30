---
name: motion-template-kinetic
description: "Kinetic-type intro template for HyperFrames videos."
version: 1.0.0
author: Boom Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  boom:
    tags: [motion, template, hyperframes, kinetic-type]
    related_skills: [video-creator, motion-design]
---

# Motion Template — Kinetic Type Intro

Copy-exact HyperFrames composition (1280x720, 10 s, 3 scenes):
scene 1 hook line with per-word masked stagger reveal on dark;
scene 2 hero word scale-and-settle on deep blue; scene 3 tagline
+ CTA pill on deep green (one dark palette throughout — a light
scene reads as a flashbang). Craft rules: `motion-design`.

## Placeholders — replace EVERY token before writing

`{{WORD1}}`–`{{WORD4}}` hook-line words in order (WORD2 renders
in the accent colour) · `{{HERO}}` hero word/name · `{{HEROSUB}}`
line under the hero · `{{TAGLINE}}` closing line · `{{CTA}}`
call-to-action text. Fixed at 10 s total. Animation delays
count from each scene's own start (the renderer starts a
clip's CSS clock when the clip appears) — keep them relative.
To retime, edit `data-start`/`data-duration` and delays together.

## Payload — copy EXACTLY as `index.html`

```html
<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8">
<style>
*{margin:0;box-sizing:border-box}
body{font-family:Arial,Helvetica,sans-serif;background:#000;overflow:hidden}
#root{position:relative;width:1280px;height:720px;overflow:hidden;color:#f5f5f5}
.scene{position:absolute;inset:0;display:flex;flex-direction:column;align-items:center;justify-content:center;text-align:center;padding:80px}
.s1{background:#0b0b10}
.s2{background:#101d42}
.s3{background:#0d2818}
.topbar{width:72px;height:6px;border-radius:3px;background:#ffd166;margin-bottom:38px}
.glow{position:absolute;width:760px;height:760px;border-radius:50%;background:radial-gradient(circle,rgba(255,209,102,.28),rgba(255,209,102,0) 65%);animation:pulse 3.4s ease-in-out both}
@keyframes pulse{0%{opacity:.35;transform:scale(.85)}50%{opacity:.9;transform:scale(1.05)}100%{opacity:.5;transform:scale(.95)}}
.m{display:inline-block;overflow:hidden;vertical-align:bottom;padding-bottom:.12em;margin-bottom:-.12em}
.w{display:inline-block;font-size:64px;font-weight:700;letter-spacing:-.02em;animation:up .8s cubic-bezier(.16,1,.3,1) both}
@keyframes up{from{transform:translateY(115%)}to{transform:translateY(0)}}
.acc{color:#ffd166}
.hero{font-size:150px;font-weight:800;letter-spacing:-.02em;line-height:1;animation:settle .9s cubic-bezier(.16,1,.3,1) .3s both}
@keyframes settle{0%{opacity:0;transform:scale(1.5)}70%{opacity:1;transform:scale(.97)}100%{opacity:1;transform:scale(1)}}
.sub{font-size:30px;color:#b9c4de;margin-top:26px;animation:fadeup .7s cubic-bezier(.16,1,.3,1) .9s both}
.tag{font-size:46px;font-weight:700;animation:fadeup .7s cubic-bezier(.16,1,.3,1) .3s both}
.cta{margin-top:34px;font-size:28px;font-weight:700;background:#ffd166;color:#111;padding:16px 34px;border-radius:999px;animation:fadeup .7s cubic-bezier(.34,1.56,.64,1) .9s both}
@keyframes fadeup{from{opacity:0;transform:translateY(34px)}to{opacity:1;transform:translateY(0)}}
</style></head><body>
<div id="root" data-composition-id="main" data-width="1280" data-height="720" data-duration="10">
<div id="s1" class="scene clip s1" data-start="0" data-duration="3.4" data-track-index="0"><div class="topbar"></div><div>
<span class="m"><span class="w" style="animation-delay:.05s">{{WORD1}}</span></span>
<span class="m"><span class="w acc" style="animation-delay:.17s">{{WORD2}}</span></span>
<span class="m"><span class="w" style="animation-delay:.29s">{{WORD3}}</span></span>
<span class="m"><span class="w" style="animation-delay:.41s">{{WORD4}}</span></span>
</div></div>
<div id="s2" class="scene clip s2" data-start="3.4" data-duration="3.4" data-track-index="0"><div class="glow"></div>
<div class="hero">{{HERO}}</div><div class="sub">{{HEROSUB}}</div></div>
<div id="s3" class="scene clip s3" data-start="6.8" data-duration="3.2" data-track-index="0">
<div class="tag">{{TAGLINE}}</div><div class="cta">{{CTA}}</div></div>
</div>
<script>window.__timelines = window.__timelines || {}; window.__timelines["main"] = { seek(t){ document.getAnimations().forEach(a => { a.pause(); a.currentTime = t*1000; }); } };</script>
</body></html>
```

## Use (step economy — full procedure in `video-creator`)

1. ONE `shell_run`: probe (`which ffmpeg ffprobe; node --version`)
   AND scaffold (`npx -y hyperframes@0.8.220 init <slug>`,
   timeout 300, inside `video-projects/`).
2. `file_write` the payload as the project's `index.html`,
   tokens replaced. Never hand-write a composition instead.
3. ONE `shell_run`: `npx -y hyperframes@0.8.220 check` — fix
   errors before rendering.
4. ONE `shell_run`: `npx -y hyperframes@0.8.220 render`
   (timeout 1200; TMPDIR rule from `video-creator` if /tmp small).
5. Verify per `video-creator`: contact sheet + critique against
   the `motion-design` checklist, one fix pass, re-render.
