#!/bin/sh
# Dias self-host — one-command setup.
#
#   sh deploy/install.sh
#
# Checks for a container engine (Docker or Podman), builds the
# image, starts the service, and prints where the API lives and
# where the owner API token sits. Safe to re-run: compose reuses
# the existing volume, so state survives.
set -e
cd "$(dirname "$0")/.."

ENGINE=""
if command -v docker >/dev/null 2>&1 && docker compose version >/dev/null 2>&1; then
  ENGINE="docker compose"
elif command -v podman >/dev/null 2>&1 && podman compose version >/dev/null 2>&1; then
  ENGINE="podman compose"
elif command -v docker-compose >/dev/null 2>&1; then
  ENGINE="docker-compose"
else
  echo "No container engine found. Install Docker (with the compose plugin) or Podman first." >&2
  exit 1
fi

echo "Using: $ENGINE"
$ENGINE -f deploy/docker-compose.yml up -d --build

echo ""
echo "Dias is starting. Check health with:"
echo "  curl http://127.0.0.1:18081/api/health"
echo ""
echo "The owner API token (needed by API clients) is written inside"
echo "the data volume at .api_token on first start:"
echo "  $ENGINE -f deploy/docker-compose.yml exec dias cat /data/.api_token"
echo ""
echo "Next steps (same as a local install): connect the desktop app"
echo "to http://127.0.0.1:18081, or drive the API directly; configure"
echo "a model provider and connect channels from there."
