---
name: motion-template-card
description: "Animated stat and quote card template for videos."
version: 1.0.0
author: Boom Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  boom:
    tags: [motion, template, hyperframes, stat-card]
    related_skills: [video-creator, motion-design]
---

# Motion Template — Stat / Quote Card

Copy-exact HyperFrames composition (1280x720, 9 s, one scene):
a card rises in; one big number counts up (the seek function
sets its text from t — a pure, deterministic function of t, no
timers) with a progress bar; supporting line + source follow.
Craft rules: `motion-design`.

## Placeholders — replace EVERY token before writing

`{{LABEL}}` small top label · `{{TARGET}}` final number, bare
digits only, no commas (the script formats it) · `{{SUFFIX}}`
unit after the number, e.g. `%`, `+`, `k` (may be empty) ·
`{{SUPPORT}}` supporting line · `{{SOURCE}}` source/attribution
line. Animation delays count from the card's start. The
count runs t=1 s→4 s; the card holds to 9 s. Quote variant:
replace the whole `.num` div with the quote in 54 px italic and
drop `id="num"` — the seek script then skips the count safely;
keep LABEL as the speaker and SOURCE as the citation.

## Payload — copy EXACTLY as `index.html`

```html
<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8">
<style>
*{margin:0;box-sizing:border-box}
body{font-family:Arial,Helvetica,sans-serif;background:#000;overflow:hidden}
#root{position:relative;width:1280px;height:720px;overflow:hidden;background:#0e0e0e;color:#f5f5f5;display:flex;align-items:center;justify-content:center}
.card{width:880px;background:#1a1a1a;border:1px solid rgba(255,255,255,.09);border-radius:24px;padding:64px 70px;text-align:center;animation:rise .8s cubic-bezier(.16,1,.3,1) .15s both}
@keyframes rise{from{opacity:0;transform:translateY(46px) scale(.97)}to{opacity:1;transform:translateY(0) scale(1)}}
.label{font-size:22px;letter-spacing:.22em;text-transform:uppercase;color:#9a9a9a;animation:fadeup .6s cubic-bezier(.16,1,.3,1) .5s both}
.num{font-size:170px;font-weight:800;letter-spacing:-.02em;line-height:1.05;color:#ffd166;margin:18px 0 8px}
.track{height:10px;border-radius:5px;background:#2a2a2a;margin:26px auto 6px;overflow:hidden}
.fill{height:100%;width:100%;border-radius:5px;background:#ffd166;transform-origin:left;animation:grow 3s cubic-bezier(.16,1,.3,1) 1s both}
@keyframes grow{from{transform:scaleX(0)}to{transform:scaleX(1)}}
.support{font-size:34px;line-height:1.35;animation:fadeup .7s cubic-bezier(.16,1,.3,1) 1.3s both}
.source{font-size:20px;color:#9a9a9a;margin-top:26px;animation:fadeup .7s cubic-bezier(.16,1,.3,1) 1.7s both}
@keyframes fadeup{from{opacity:0;transform:translateY(26px)}to{opacity:1;transform:translateY(0)}}
</style></head><body>
<div id="root" data-composition-id="main" data-width="1280" data-height="720" data-duration="9">
<div id="card" class="card clip" data-hold data-start="0" data-duration="9" data-track-index="0">
<div class="label">{{LABEL}}</div>
<div class="num"><span id="num">0</span>{{SUFFIX}}</div>
<div class="track"><div class="fill"></div></div>
<div class="support">{{SUPPORT}}</div>
<div class="source">{{SOURCE}}</div>
</div></div>
<script>window.__timelines = window.__timelines || {}; window.__timelines["main"] = { seek(t){ document.getAnimations().forEach(a => { a.pause(); a.currentTime = t*1000; }); var el=document.getElementById('num'); if(el){ var p=Math.min(1,Math.max(0,(t-1)/3)); var e=1-Math.pow(1-p,3); el.textContent=Math.round({{TARGET}}*e).toLocaleString('en-US'); } } };</script>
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
