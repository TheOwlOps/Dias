# 🐳 Dias self-host (Docker / Podman)

<img alt="Area: guides" src="https://img.shields.io/badge/area-guides-2ea44f" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

Run the Dias core server 24/7 on your own machine or VPS, so bots
stay reachable and routines keep firing while your desktop is off.
This is a packaging of the existing headless server
(`dias-core-server`) — no separate hosted product, no account with
anyone, your data never leaves your volume.

## Quick start

```sh
sh deploy/install.sh
# or, by hand:
docker compose -f deploy/docker-compose.yml up -d --build
```

Then check `curl http://127.0.0.1:18081/api/health`.

## What runs where

- The image contains the server binary, the bundled skills, and the
  browser sidecar (with Node + Chromium) — channels, routines,
  subagents, browser tools and MCP all work as in a local install.
  The MCP catalog is embedded in the binary; the portable Node
  runtime Dias provisions for `npx` MCP servers lands in the volume.
- The Tauri **desktop app is not in the image**. Point the desktop
  (or any API client) at `http://127.0.0.1:18081`, or drive the API
  directly. The owner API token is at `/data/.api_token` inside the
  volume after first start — owner routes require it, as everywhere.

## State & backup

Everything lives in the `dias-data` volume (`DIAS_HOME=/data`):
bots and their browser profiles, channel credentials (in the secret
store), routines, meeting notes, learned skills. Back up the volume
and you have backed up Dias; restore it into a fresh container and
everything resumes.

## Exposure — read before widening

> [!WARNING]
> Widening the published binding exposes the API beyond your machine.
> Read this section in full before changing the compose port mapping.

The core server binds `127.0.0.1` **by design**; the container adds
an explicit `socat` relay on `:18081` so the published port has
something to reach. The compose file publishes that relay on the
**host's loopback only** (`127.0.0.1:18081:18081`), so by default
nothing on your LAN or the internet can reach it.

If you widen the binding (e.g. `18081:18081`), you are exposing an
API whose protection is the per-install token gate plus each
channel's own webhook auth. Do it deliberately: prefer a reverse
proxy with TLS (and ideally its own auth) in front, and treat the
API token like a password.

## Updating

```sh
git pull
docker compose -f deploy/docker-compose.yml up -d --build
```

The volume is untouched by image rebuilds.

## Known limits

- First start downloads the portable Node runtime in the
  background (for `npx`-based MCP servers); browser tools use the
  image's Node/Chromium and work immediately.
- Voice/video surfaces that need a desktop shell are not part of
  the headless server; channels and routines are.
- The container runs as an unprivileged `dias` user; the browser
  runs headless (no X server), which matches how bot browsers run
  under the desktop app too.

---

<p align="center"><sub>📚 <a href="../docs/README.md">Documentation index</a> · <a href="../README.md">Dias README</a></sub></p>
