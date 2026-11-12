#!/bin/sh
# Boom self-host entrypoint.
#
# The core server binds 127.0.0.1 only (its deliberate loopback
# posture). To make the API reachable through the container's
# published port, a socat relay listens on 0.0.0.0:18081 inside the
# container and forwards to the loopback server. The compose file
# publishes that relay on the HOST's loopback by default, so a fresh
# install is reachable from the host only — widening it is an
# explicit edit by the owner (see README.md, "Exposure").
set -e

socat TCP-LISTEN:18081,fork,reuseaddr TCP:127.0.0.1:18080 &
exec /opt/boom/boom-core-server
