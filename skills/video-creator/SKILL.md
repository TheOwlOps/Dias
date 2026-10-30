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
    related_skills: []
---

# Video Creator

Make short, real MP4 videos (intros, title cards, text slideshows) by
driving the local `ffmpeg` binary. You do the whole setup yourself:
probe, scaffold, render, verify. Never claim a video exists until
`ffprobe` proves it.

## When to use

The user asks to create, render, or generate a video file (MP4) —
an intro, title card, text slideshow, or a designed/animated clip.
Not for editing footage the user shot (trim/convert is plain shell
work) and not for summarizing existing videos.

## Rules

- Work in one project folder, e.g. `video-projects/<slug>/`, with an
  `out/` subfolder. Keep every asset and intermediate file inside it.
- Put ALL on-screen text in `.txt` files and use `textfile=` — never
  inline text in drawtext (escaping will break the command).
- Always finish with the verify step. A zero-byte or unprobed file is
  not a video.
- If a step fails, read the ffmpeg error, fix the cause, re-run. Do not
  retry the identical failing command.

## 1. Probe the environment

Run: `which ffmpeg ffprobe` and `fc-list | grep -iE "dejavu|liberation" | head -3`

- Both binaries must exist. If ffmpeg is missing, STOP and tell the
  user exactly how to install it (macOS `brew install ffmpeg`,
  Ubuntu/Debian `sudo apt install ffmpeg`, Windows
  `winget install Gyan.FFmpeg`) — do not fake or substitute output.
- Note one bold font's full path (e.g.
  `/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf`); call it FONT.

## 2. Scaffold

```
mkdir -p video-projects/<slug>/out
printf '%s' "<TITLE>"    > video-projects/<slug>/title.txt
printf '%s' "<SUBTITLE>" > video-projects/<slug>/sub.txt
```

Default canvas: 1280x720, 25 fps, background `0x0e0e0e`, white title,
grey subtitle `0x9a9a9a`. Adapt colors/sizes to the request.

## 3. Render — one scene with slow zoom + fades (~10s)

Step A — render a still (1280x720 PNG):

```
ffmpeg -y -f lavfi -i color=c=0x0e0e0e:s=1280x720 -vf "\
drawtext=fontfile=FONT:textfile=title.txt:fontsize=64:fontcolor=white:x=(w-text_w)/2:y=(h/2)-80,\
drawtext=fontfile=FONT:textfile=sub.txt:fontsize=34:fontcolor=0x9a9a9a:x=(w-text_w)/2:y=(h/2)+10" \
-frames:v 1 still.png
```

Step B — animate the still (replace DUR with total seconds; frames =
DUR*25). Feed the still as a SINGLE image input — never add `-loop`:
with a looped input, zoompan's `d=` applies per input frame and the
render never ends.

```
ffmpeg -y -i still.png -f lavfi -i anullsrc=r=44100:cl=stereo -vf "\
zoompan=z='min(1+0.0009*on,1.15)':d=FRAMES:x='iw/2-(iw/zoom/2)':y='ih/2-(ih/zoom/2)':s=1280x720:fps=25,\
fade=t=in:st=0:d=1,fade=t=out:st=DUR-1:d=1,format=yuv420p" \
-c:v libx264 -c:a aac -t DUR -movflags +faststart out/<slug>.mp4
```

Give the shell call an explicit `timeout` of 300 for renders.

Multi-scene variant: render one still + one clip per scene, then join
with the `xfade` filter (fade, 0.5s) and `acrossfade` if scenes carry
audio. Keep scenes ≥3s each.

## Designed motion — HyperFrames (HTML/CSS animation)

When the user wants designed, animated video (kinetic type, captions,
charts, transitions) beyond title slides, use HyperFrames
(Apache-2.0, renders locally, no API key). Do NOT reach for Remotion —
its licence charges companies of 4+ people per render for automated
use. NOTE: this route is heavy — scaffold, vendor docs and the lint
contract can consume a whole turn's step budget before the render
starts. Work briskly, skip re-reading docs you already read, and if
you run out of steps mid-way, report exactly what remains so the
user can say "continue".

1. Check `node --version` is 22+. Scaffold INSIDE `video-projects/`:
   `npx -y hyperframes@0.8.220 init <slug>` (pin this version —
   HyperFrames is pre-1.0 and changes fast). The scaffold contains its
   own AGENTS.md — read it before editing `index.html`. Give the
   `init` shell call `timeout` 300 — first-run package downloads
   exceed the 30s default.
2. REPLACE `index.html` wholesale with your own composition (plain
   HTML/CSS/JS, `data-start` / `data-duration` attributes). The
   scaffold template loads GSAP from a CDN, which headless boxes
   often cannot fetch — `check`/`render` then block on a timeline
   load failure. Your file must be fully self-contained: no external
   `<script src="http...">` tags; animate with CSS keyframes/WAAPI.
   `check` also demands a seekable timeline object — register one
   inline, no library needed:
   `window.__timelines = { main: { seek(t){ document.getAnimations().forEach(a => { a.pause(); a.currentTime = t*1000; }); } } };`
3. Lint: `npx -y hyperframes check`. Fix errors before rendering.
4. Render: `npx -y hyperframes render` with shell `timeout` 1200.
   Output lands in `renders/`. Renders write LARGE temp files through
   the system temp dir — if free space there is under ~3 GB (small
   tmpfs), first run `mkdir -p ../hf-tmp` and prefix the command with
   `TMPDIR=<abs path to ../hf-tmp>`.
5. Verify and report exactly as in steps 4–5 (ffprobe + check frame).

## 4. Verify (mandatory)

```
ffprobe -v error -show_entries format=duration,size \
  -show_entries stream=codec_type,codec_name,width,height \
  -of default=noprint_wrappers=1 out/<slug>.mp4
ffmpeg -y -v error -ss <DUR/2> -i out/<slug>.mp4 -frames:v 1 out/check.png
```

Success = an h264 video stream at the canvas you chose (default
1280x720), duration within ~1s of DUR, size > 20 KB, and
`out/check.png` exists (open it if you can view images, to confirm
the text rendered).

## 5. Report

Tell the user: the mp4's path, duration, resolution, and size, plus
one line on what it shows. Offer variants (other text, colors,
duration, more scenes) — re-rendering is cheap.
