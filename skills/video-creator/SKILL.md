---
name: video-creator
description: "Create MP4 videos locally with ffmpeg and HyperFrames."
version: 1.0.0
author: Boom Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  boom:
    tags: [video, ffmpeg, mp4, media, render]
    related_skills: [motion-design, motion-template-kinetic, motion-template-showcase, motion-template-card]
---

# Video Creator

Make short, real MP4 videos (intros, title cards, designed clips)
by driving local `ffmpeg` / HyperFrames. You do the whole setup:
probe, scaffold, render, verify. Never claim a video
exists until `ffprobe` proves it.

## When to use

The user asks to create/render/generate a video file (MP4). Not
for editing footage the user shot, not for summarizing videos.

## Rules

- One project folder `video-projects/<slug>/` with `out/` inside;
  keep every asset and intermediate inside it.
- On-screen text for ffmpeg goes in `.txt` files via `textfile=`
  — never inline in drawtext (escaping breaks the command).
- If a step fails, read the error, fix the cause, re-run. Never
  retry the identical failing command.

## Simple path — ffmpeg title card

Probe: `which ffmpeg ffprobe` and
`fc-list | grep -iE "dejavu|liberation" | head -3`. Both binaries
must exist; if ffmpeg is missing, STOP and give the install
command (macOS `brew install ffmpeg`, Ubuntu/Debian
`sudo apt install ffmpeg`, Windows `winget install Gyan.FFmpeg`).
Note one bold font path = FONT. Default canvas 1280x720, 25 fps,
bg `0x0e0e0e`, white title, grey subtitle `0x9a9a9a`.

```
mkdir -p video-projects/<slug>/out
printf '%s' "<TITLE>"    > video-projects/<slug>/title.txt
printf '%s' "<SUBTITLE>" > video-projects/<slug>/sub.txt
ffmpeg -y -f lavfi -i color=c=0x0e0e0e:s=1280x720 -vf "\
drawtext=fontfile=FONT:textfile=title.txt:fontsize=64:fontcolor=white:x=(w-text_w)/2:y=(h/2)-80,\
drawtext=fontfile=FONT:textfile=sub.txt:fontsize=34:fontcolor=0x9a9a9a:x=(w-text_w)/2:y=(h/2)+10" \
-frames:v 1 video-projects/<slug>/still.png
ffmpeg -y -i video-projects/<slug>/still.png -f lavfi -i anullsrc=r=44100:cl=stereo -vf "\
zoompan=z='min(1+0.0009*on,1.15)':d=FRAMES:x='iw/2-(iw/zoom/2)':y='ih/2-(ih/zoom/2)':s=1280x720:fps=25,\
fade=t=in:st=0:d=1,fade=t=out:st=DUR-1:d=1,format=yuv420p" \
-c:v libx264 -c:a aac -t DUR -movflags +faststart video-projects/<slug>/out/<slug>.mp4
```

Feed the still as a SINGLE image input (never `-loop`: zoompan's
`d=` then applies per input frame and never ends). FRAMES =
DUR*25. Shell `timeout` 300. Multi-scene: one still+clip per
scene, join with `xfade` (0.5 s), scenes ≥3 s each.

## Designed motion — HyperFrames

For designed/animated video (kinetic type, showcases, cards),
use HyperFrames (Apache-2.0, local, no API key) — NOT Remotion
(paid licence at company scale). All craft
(easing, timing, typography, pacing) and the full seek contract
live in the `motion-design` skill — read it; do not improvise
design. Start from a template skill (`motion-template-kinetic`,
`motion-template-showcase`, `motion-template-card`) whenever one
fits.

Operational rules (non-negotiable):

- `node --version` must be 22+. Scaffold INSIDE `video-projects/`:
  `npx -y hyperframes@0.8.220 init <slug>` (pinned; timeout 300 —
  first-run downloads exceed the 30 s default).
- REPLACE `index.html` wholesale with the template payload
  (tokens replaced). Fully self-contained: ZERO network refs —
  the scaffold's CDN script blocks headless renders. CSS
  keyframes/WAAPI only, plus the seek shim, inline:
  `window.__timelines = window.__timelines || {}; window.__timelines["main"] = { seek(t){ document.getAnimations().forEach(a => { a.pause(); a.currentTime = t*1000; }); } };`
- `npx -y hyperframes@0.8.220 check` must pass before render.
- Render: `npx -y hyperframes@0.8.220 render`, timeout 1200,
  output in `renders/`. Renders write LARGE temp files: if free
  space on the system temp dir is under ~3 GB, first
  `mkdir -p ../hf-tmp` and prefix `TMPDIR=<abs path to ../hf-tmp>`.

## Step economy + iteration loop (designed motion)

High effort = 16 steps. This procedure targets ≤13. Batch
ruthlessly; never spend a step re-reading a doc you already have.

| Steps | Action |
|---|---|
| 1 | ONE `update_plan` for the whole job |
| 1 | ONE shell call: probe + scaffold together |
| 1 | `view_skill` the fitting `motion-template-*` |
| 1 | `file_write` its payload, tokens replaced |
| 1 | shell: `check` |
| 1 | shell: `render` (timeout 1200, TMPDIR rule) |
| 1 | shell: extract scene-boundary frames AND tile them into ONE contact-sheet PNG (single ffmpeg call) |
| 1 | ONE `analyze_image` of the sheet, scored against the `motion-design` critique checklist |
| 1 | ONE consolidated fix pass: rewrite the payload once with ALL fixes |
| 1 | shell: re-render |
| 1 | shell: verify (ffprobe + extract 1 frame) |
| 1 | `analyze_image` the frame (only if the sheet flagged risk) + report |

Total ≤13 of 16. If you run out mid-way, report exactly what
remains so the user can say "continue" — never fake a finished
video. Live-proof traps:

- Do NOT read scaffold files (`AGENTS.md`, `package.json`,
  `hyperframes.json`, `meta.json`, scaffold `index.html`) — the
  template payload replaces `index.html` wholesale.
- `analyze_image` resolves paths outside your workspace: pass
  the sheet's ABSOLUTE path, or it fails not-found.
- Mark each plan step done as you finish it. On a "continue"
  turn, run the pending step (usually the re-render) FIRST —
  no re-orientation or re-critique.

## Verify (mandatory, both paths)

```
ffprobe -v error -show_entries format=duration,size \
  -show_entries stream=codec_type,codec_name,width,height \
  -of default=noprint_wrappers=1 <file>.mp4
ffmpeg -y -v error -ss <DUR/2> -i <file>.mp4 -frames:v 1 out/check.png
```

Success = h264 stream at the chosen canvas (default 1280x720),
duration within ~1 s of target, size >20 KB, check frame exists
and shows the design.

## Report

Mp4 path, duration, resolution, size, one line on what it shows,
plus what the critique pass found and fixed. Offer variants.
