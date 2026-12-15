# Dias core server — self-host image.
#
# Builds ONLY the headless server (`dias-core-server`): the unit a
# 24/7 self-host actually runs (channels, routines, API). The Tauri
# desktop app is a separate, local install and is not in this image.
#
# Layout inside the image (paths the server resolves at runtime):
#   /opt/dias/dias-core-server          the binary
#   /opt/dias/skills/                   bundled skills (default_skills_dir:
#                                       cwd `skills/` or next to the exe)
#   /opt/dias/tools/browser-sidecar/    the browser sidecar, resolved
#                                       next to the executable
#   /data                               DIAS_HOME (volume: all state,
#                                       credentials, bot profiles)
#
# The server binds 127.0.0.1 BY DESIGN (loopback-only posture). The
# entrypoint therefore adds an explicit relay (socat) on :18081
# inside the container; publishing that port is the owner's visible,
# deliberate exposure decision — see README.md.

FROM rust:1-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN cargo build --release -p dias-core --bin dias-core-server -j 2

FROM node:20-bookworm-slim AS sidecar
WORKDIR /sidecar
COPY tools/browser-sidecar/package.json tools/browser-sidecar/package-lock.json ./
RUN npm ci --omit=dev
COPY tools/browser-sidecar/server.mjs ./

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates nodejs chromium socat tini fonts-liberation \
    && rm -rf /var/lib/apt/lists/*
RUN useradd --create-home --shell /usr/sbin/nologin dias
WORKDIR /opt/dias
COPY --from=build /src/target/release/dias-core-server ./dias-core-server
COPY skills ./skills
COPY --from=sidecar /sidecar ./tools/browser-sidecar
COPY deploy/entrypoint.sh ./entrypoint.sh
RUN chmod +x ./entrypoint.sh && mkdir -p /data && chown -R dias:dias /data /opt/dias

ENV DIAS_HOME=/data \
    DIAS_API_PORT=18080 \
    DIAS_CHROMIUM_PATH=/usr/bin/chromium
VOLUME /data
EXPOSE 18081
USER dias
ENTRYPOINT ["/usr/bin/tini", "--", "/opt/dias/entrypoint.sh"]
