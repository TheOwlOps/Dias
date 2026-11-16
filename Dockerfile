# Boom — optional Docker mode (Option A): boom-core-server + the browser
# sidecar in ONE deployable unit. Native desktop remains the default;
# this image is for "bots keep running with the UI closed" on a home
# machine and for 24/7 Linux/VPS deploys. See docs/docker-deploy.md.
#
# Layout contract (discovered from the code — do not "improve" it):
#   * The core spawns the browser sidecar itself and resolves its script
#     next to the current executable, at
#     <exe-dir>/tools/browser-sidecar/server.mjs
#     (braining/boom-core/src/tools/browser.rs::resolve_sidecar_script).
#     Hence: server binary in /app, sidecar in /app/tools/browser-sidecar.
#   * `boom-mcp` (the bundled MCP bridge binary) is located next to the
#     core executable too (braining/boom-core/src/server/routes/mcp.rs),
#     so it is copied into /app beside the server.
#   * Skills resolve from <cwd>/skills, then walking up from the exe
#     dir, then $BOOM_HOME/skills (server/state.rs::default_skills_dir).
#     Hence: repo skills/ copied to /app/skills, WORKDIR /app.
#   * Node is resolved from $BOOM_HOME/bin/node, then PATH — the runtime
#     base image provides Node 24 on PATH, so nothing is bundled.
#   * The sidecar finds Chromium via $BOOM_CHROMIUM_PATH, then the
#     Playwright cache, then system paths incl. /usr/bin/chromium
#     (tools/browser-sidecar/server.mjs::findChromium). The distro
#     `chromium` package lands exactly on that system path; the env var
#     is set anyway so resolution never depends on search order.
#   * All state (bots, browser profiles, the API token) lives under
#     $BOOM_HOME — here /data, a named volume in compose.

# ---------------------------------------------------------------- stage 1
# Rust build. Pin matches the toolchain this workspace is developed
# against; CARGO_BUILD_JOBS stays modest so a home machine / small VPS
# does not OOM on the big crates (override: --build-arg CARGO_BUILD_JOBS=4).
FROM rust:1.99-slim-bookworm AS rust-build
ARG CARGO_BUILD_JOBS=2
ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}
# rusqlite's bundled SQLite is C: it needs a C compiler even though the
# Rust dependency graph itself is pure Rust (rustls, no system OpenSSL).
RUN apt-get update \
 && apt-get install -y --no-install-recommends build-essential pkg-config \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
# Builds BOTH binaries of the boom-core package: boom-core-server (the
# API server) and boom-mcp (auto-discovered from src/bin/boom-mcp.rs).
RUN cargo build -p boom-core --bins --release --locked \
 && mkdir -p /out \
 && cp target/release/boom-core-server target/release/boom-mcp /out/

# ---------------------------------------------------------------- stage 2
# Sidecar production dependencies (playwright-core only — it ships no
# browser; Chromium comes from the distro package in the runtime stage).
FROM node:24-bookworm-slim AS sidecar-deps
WORKDIR /sidecar
COPY tools/browser-sidecar/package.json tools/browser-sidecar/package-lock.json ./
RUN npm ci --omit=dev

# ---------------------------------------------------------------- stage 3
FROM node:24-bookworm-slim AS runtime
# chromium: the browser the sidecar drives (lands at /usr/bin/chromium,
# one of the sidecar's built-in system candidates).
# socat: the loopback relay in docker-entrypoint.sh (the core binds
# 127.0.0.1 only — see the entrypoint for the full story).
# git: several core tools shell out to it; harmless to have, missed if absent.
# fonts-liberation: without any font, Chromium renders pages as tofu boxes.
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      chromium socat ca-certificates fonts-liberation git \
 && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY --from=rust-build /out/boom-core-server /out/boom-mcp /app/
COPY skills/ /app/skills/
COPY tools/browser-sidecar/server.mjs tools/browser-sidecar/package.json /app/tools/browser-sidecar/
COPY --from=sidecar-deps /sidecar/node_modules /app/tools/browser-sidecar/node_modules
COPY docker-entrypoint.sh /app/docker-entrypoint.sh
RUN chmod 755 /app/docker-entrypoint.sh /app/boom-core-server /app/boom-mcp \
 && chmod -R a+rX /app/skills /app/tools \
 && mkdir -p /data && chown node:node /data

# BOOM_BROWSER_NO_SANDBOX=1: running as the non-root `node` user is fine
# for everything else, but Chromium's setuid/user-namespace sandbox is
# not available inside a default container, and the sidecar only drops
# the sandbox when it runs as root or when this opt-in is set
# (server.mjs::launchShard). This is the sidecar's own documented switch.
ENV BOOM_HOME=/data \
    BOOM_API_PORT=18080 \
    BOOM_CHROMIUM_PATH=/usr/bin/chromium \
    BOOM_BROWSER_NO_SANDBOX=1

USER node
VOLUME /data
# 18080 = the core's own loopback port (healthchecks, in-container use).
# 18082 = the relay port compose actually publishes.
EXPOSE 18080 18082

# /api/health is auth-exempt by design (server/auth.rs) and reports
# {"status":"ok",...}; node is guaranteed present, curl/wget are not.
HEALTHCHECK --interval=15s --timeout=5s --retries=4 --start-period=40s \
  CMD node -e "fetch('http://127.0.0.1:18080/api/health').then(r=>r.json()).then(j=>process.exit(j.status==='ok'?0:1)).catch(()=>process.exit(1))"

ENTRYPOINT ["/app/docker-entrypoint.sh"]
