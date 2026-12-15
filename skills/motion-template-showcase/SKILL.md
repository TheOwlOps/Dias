---
name: motion-template-showcase
description: "Product showcase template for HyperFrames videos."
version: 1.0.0
author: Dias Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  dias:
    tags: [motion, template, hyperframes, showcase]
    related_skills: [video-creator, motion-design]
---

# Motion Template — Product Showcase

Copy-exact HyperFrames composition (1280x720, 11 s, 3 scenes):
headline scene → 3 feature cards staggering in (CSS bars only,
no images) → closing brand + CTA scene on accent ground.
Craft rules: `motion-design`.

## Placeholders — replace EVERY token before writing

`{{KICKER}}` small top label · `{{HEADLINE}}` · `{{SUBHEAD}}` ·
`{{F1_TITLE}}`/`{{F1_TEXT}}`, `{{F2_TITLE}}`/`{{F2_TEXT}}`,
`{{F3_TITLE}}`/`{{F3_TEXT}}` the 3 features (bar widths 70/90/55%
are decorative — set from real data only if you have it) ·
`{{BRAND}}` closing name · `{{CTA}}` call-to-action text.
Fixed at 11 s total. Animation delays count from each
scene's own start (the renderer starts a clip's CSS clock
when the clip appears) — keep them relative. To retime, edit
`data-start`/`data-duration` and delays together.

## Payload — copy EXACTLY as `index.html`

```html
<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8">
<style>
*{margin:0;box-sizing:border-box}
body{font-family:Arial,Helvetica,sans-serif;background:#000;overflow:hidden}
#root{position:relative;width:1280px;height:720px;overflow:hidden;color:#f5f5f5}
.scene{position:absolute;inset:0;display:flex;flex-direction:column;align-items:center;justify-content:center;text-align:center;padding:80px}
.s1{background:#0e0e0e}
.s2{background:#131722}
.s3{background:#ffd166;color:#111}
.topbar{width:72px;height:6px;border-radius:3px;background:#ffd166;margin-bottom:36px}
.kick{font-size:22px;letter-spacing:.22em;color:#ffd166;text-transform:uppercase;animation:fadeup .6s cubic-bezier(.16,1,.3,1) .2s both}
h1{font-size:76px;font-weight:800;letter-spacing:-.02em;line-height:1.05;margin-top:22px;animation:fadeup .8s cubic-bezier(.16,1,.3,1) .45s both}
.sub{font-size:30px;color:#9a9a9a;margin-top:24px;animation:fadeup .7s cubic-bezier(.16,1,.3,1) .8s both}
@keyframes fadeup{from{opacity:0;transform:translateY(34px)}to{opacity:1;transform:translateY(0)}}
.row{display:flex;gap:28px}
.card{width:330px;background:#1d2436;border-radius:18px;padding:34px 28px;text-align:left;animation:fadeup .7s cubic-bezier(.16,1,.3,1) both}
.bar{height:12px;border-radius:6px;background:#ffd166;transform-origin:left;animation:grow 1s cubic-bezier(.16,1,.3,1) both}
@keyframes grow{from{transform:scaleX(0)}to{transform:scaleX(1)}}
.ct{font-size:30px;font-weight:700;margin:22px 0 10px}
.cx{font-size:22px;color:#aab3c5;line-height:1.4}
.brand{font-size:110px;font-weight:800;letter-spacing:-.02em;animation:settle .9s cubic-bezier(.16,1,.3,1) .4s both}
@keyframes settle{0%{opacity:0;transform:scale(1.4)}70%{opacity:1;transform:scale(.97)}100%{opacity:1;transform:scale(1)}}
.cta{margin-top:30px;font-size:30px;font-weight:700;background:#111;color:#ffd166;padding:16px 36px;border-radius:999px;animation:fadeup .7s cubic-bezier(.34,1.56,.64,1) 1s both}
</style></head><body>
<div id="root" data-composition-id="main" data-width="1280" data-height="720" data-duration="11">
<div id="s1" class="scene clip s1" data-start="0" data-duration="3" data-track-index="0">
<div class="topbar"></div><div class="kick">{{KICKER}}</div><h1>{{HEADLINE}}</h1><div class="sub">{{SUBHEAD}}</div></div>
<div id="s2" class="scene clip s2" data-start="3" data-duration="4.5" data-track-index="0"><div class="row">
<div class="card" style="animation-delay:.4s"><div class="bar" style="width:70%;animation-delay:.7s"></div><div class="ct">{{F1_TITLE}}</div><div class="cx">{{F1_TEXT}}</div></div>
<div class="card" style="animation-delay:.65s"><div class="bar" style="width:90%;animation-delay:.95s"></div><div class="ct">{{F2_TITLE}}</div><div class="cx">{{F2_TEXT}}</div></div>
<div class="card" style="animation-delay:.9s"><div class="bar" style="width:55%;animation-delay:1.2s"></div><div class="ct">{{F3_TITLE}}</div><div class="cx">{{F3_TEXT}}</div></div>
</div></div>
<div id="s3" class="scene clip s3" data-start="7.5" data-duration="3.5" data-track-index="0">
<div class="brand">{{BRAND}}</div><div class="cta">{{CTA}}</div></div>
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
