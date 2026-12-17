# 🐳 Dias in Docker (Optional Mode)

Dias's default install is the native desktop app — nothing about that changes. This guide covers the **optional Docker mode**: the `Dockerfile` + `docker-compose.yml` at the repo root package `dias-core-server` and the browser sidecar as **one container** that keeps running with the UI closed, on a home machine or a 24/7 Linux/VPS host.

<img alt="Area: guides" src="https://img.shields.io/badge/area-guides-2ea44f" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

---

## What this mode is — and is not

- **Is:** a service-style lifecycle for the same core the desktop runs. Bots, channels, cron jobs and browser profiles live in one named volume and survive container restarts, image rebuilds and host reboots (with the engine set to start on boot). Closing your laptop's Dias window no longer stops the bots, because the desktop isn't what's running them.
- **Is not:** a way to survive the host itself sleeping or powering off. Docker/Podman on a home machine runs inside that machine (on Windows, inside a WSL2 VM) — host asleep means bots asleep. For true 24/7, run the same compose file on a VPS.
- **Is not:** extra isolation between bots. All bots share one core and one browser-sidecar pool inside the container, exactly as in native mode; each bot still gets its own isolated browser context and on-disk profile.

> [!NOTE]
> **UI reality, honestly:** the packaged desktop app always runs its own embedded core — it cannot attach to this container. The web UI build *can* point elsewhere (`VITE_API_BASE` in `apps/desktop/src/lib/api.ts`, a build-time setting), and everything is always available over the HTTP API directly (scripts, channel bots, cron). Treat Docker mode today as **API/channels-headless**: channel bots and scheduled jobs work fully; a point-and-click UI attached to the container does not ship yet. Provider OAuth sign-ins whose callback is a loopback listener inside the container likewise belong to the desktop flow for now; settings can be seeded by copying an existing native `$DIAS_HOME` into the volume (see [Backup](#backup--copy-the-volume)).

---

## Networking: outbound is open, inbound is loopback

Two different directions — don't conflate them:

- **Outbound (bots browsing):** the service uses the engine's default bridge network — ordinary NAT egress with DNS. **Bots browse the public internet from inside the container**, on a home Windows machine and on a VPS alike. Nothing in the compose file restricts egress (no `internal: true` network, no `network_mode: none`). One boundary stays exactly as in native mode: the browser's SSRF guard still refuses navigation to private/loopback/LAN addresses. Outbound internet ≠ a path into your home LAN — the guard keeps that door shut in both modes.
- **Inbound (the API):** the compose file publishes the API on the host's loopback only (`127.0.0.1:18080`). Only processes on the host itself can reach it. Every request still needs the API token (see below). If you *deliberately* want LAN/VPS exposure, edit the port mapping as commented in `docker-compose.yml` — that is an inbound change only; it does not affect the bots' outbound browsing either way.

Why the odd port numbers: the core binds `127.0.0.1` inside the container by design (localhost-only, like native), and a published port can't reach a loopback listener — so the image's entrypoint (`docker-entrypoint.sh`) runs a tiny relay: host `127.0.0.1:18080` → container `18082` → core `127.0.0.1:18080`. The token check happens in the core, after the relay; the relay itself grants nothing.

---

## Windows home machine: Docker Desktop or Podman?

You need a container engine; Dias does not install one for you.

- **Podman (recommended):** free for everyone, rootless, and its `podman machine` VM on WSL2 runs this compose unchanged (`podman compose up -d`).
- **Docker Desktop:** works fine with this compose, but it is not unconditionally free — it carries subscription terms for larger organisations, and its first launch presents terms you must accept yourself. If it's already installed and running on your machine, use it; nothing here requires it.

On Linux (including any VPS) either engine works natively; Podman rootless is again the lighter default.

---

## Linux / VPS: run it 24/7

```sh
git clone <this repo> && cd Dias            # or copy the three files:
                                            # Dockerfile, docker-compose.yml,
                                            # docker-entrypoint.sh + the sources
podman compose up -d --build                # or: docker compose up -d --build
podman compose ps                           # wait for (healthy)
curl http://127.0.0.1:18080/api/health      # {"status":"ok",...}
```

- `restart: unless-stopped` brings the stack back after crashes and host reboots (start the engine on boot: `systemctl enable podman` / Docker's service does this by default).
- **Update flow:** `git pull` → `podman compose up -d --build`. The new image replaces the container; the `dias-home` volume — bots, settings, browser profiles — is untouched, so bots resume with their logins intact.
- **Stop/start:** `podman compose stop` grants a 30s grace period (`stop_grace_period: 30s` in compose): the sidecar flushes every bot's browser state to the volume before exit (its own shutdown deadline is 5s; the margin covers the core and Chromium teardown).

---

## The API token (needed for any UI/API access)

On first start the core generates a per-install token at **`/data/.api_token`** inside the volume (file mode `0600`) and enforces it on every `/api/*` route (`Authorization: Bearer <token>` or the `X-Dias-Token` header; `/api/health` and `/api/version` are exempt — see [API.md](API.md) for the full exemption list). Read it with:

```sh
podman compose exec dias cat /data/.api_token
# rootless podman volume path alternative:
#   podman volume inspect dias-home
```

> [!WARNING]
> Anyone holding this token controls the bots — treat it like a password, and keep the loopback-only publishing unless you mean otherwise.

---

## Resources

- The image as built from this Dockerfile measures **1.11 GB** (Node 24 slim + distro Chromium + the Dias binaries and skills).
- RAM is the real budget: each *live* bot browser costs a few hundred MB. The sidecar already caps and cools idle browsers on its own (defaults scale with total RAM; override with `DIAS_BROWSER_HOT_CAP` / `DIAS_BROWSER_WARM_CAP` in `.env`). On an 8–16GB home machine, expect a handful of simultaneously-live bot browsers, not dozens.
- The compose file sets `shm_size: 1gb`: Chromium crashes with the default 64MB `/dev/shm`. The healthcheck is declared in compose as well as in the image because Podman may ignore an image's `HEALTHCHECK` — with it declared in compose, `compose ps` shows a truthful `(healthy)` on both engines. (Verified during development: `podman build` in OCI image format drops the image `HEALTHCHECK` outright — build with `--format docker` under Podman if you want the image-level one kept; the compose declaration works either way.)

---

## Backup = copy the volume

Everything that matters is in the one named volume `dias-home` (mounted at `/data`): settings and provider keys, bot definitions, channel state, cron jobs, and **each bot's browser profile — the bot's "computer"**, logins included (at the storage-state level: cookies + localStorage; IndexedDB/service-worker state is not captured, the same honest limit as native mode today).

```sh
podman compose stop
podman run --rm -v dias-home:/data:ro -v "$PWD":/backup alpine \
  tar czf /backup/dias-home-backup.tgz -C /data .
podman compose start
```

Restoring is the reverse into an empty volume — or into a native install's `$DIAS_HOME`, which is the same directory layout.

---

<p align="center"><sub>📚 <a href="README.md">Documentation index</a> · <a href="../README.md">Dias README</a></sub></p>
