#!/bin/sh
# Dias Docker entrypoint.
#
# Why the relay exists: dias-core-server binds 127.0.0.1 ONLY, by design
# (braining/dias-core/src/server/mod.rs — "Serve the API on 127.0.0.1
# (localhost-only)"). A published container port delivers traffic to the
# container's network interface, never to its loopback, so the core would
# be unreachable from the host. This relay listens on all container
# interfaces at 18082 and forwards to the core's loopback listener at
# 18080. It is a dumb L4 forwarder: the core's per-install API token
# ($DIAS_HOME/.api_token) is still enforced on every request, exactly as
# in native mode.
#
# The core keeps its own port (18080) so every URL it generates about
# itself (OAuth redirect URIs etc.) stays consistent.
set -e

socat TCP-LISTEN:18082,fork,reuseaddr TCP:127.0.0.1:18080 &

# exec: the server becomes PID 1 and receives SIGTERM from
# `docker/podman stop` directly. When it exits, its stdin closes and the
# browser sidecar flushes every bot's browser state to $DIAS_HOME before
# exiting (sidecar shutdown deadline: DIAS_BROWSER_SHUTDOWN_TIMEOUT_MS,
# default 5s — compose grants a 30s stop grace period around all this).
exec /app/dias-core-server "$@"
