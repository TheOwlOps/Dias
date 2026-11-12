#!/usr/bin/env bash
# Build Boom Desktop for Windows (x64) by cross-compiling on Linux.
# Used when GitHub Actions minutes are exhausted.
#
# One-time setup (already done, kept under $HOME so it persists):
#   - cargo-xwin + MSVC SDK  (~/.cache/cargo-xwin, ~2.3GB)
#   - LLVM 19.1.7 toolchain  (~/llvm-dl/LLVM-19.1.7-Linux-X64, clang-cl/llvm-lib/llvm-rc)
#   - NSIS 3.09 .debs        (~/setup-cache/nsis/)
#
# What this script does every run:
#   1. Recreates the /tmp wrappers (wiped on VM restart).
#   2. Reinstalls makensis from cached .debs if /usr lost it.
#   3. Runs `tauri build --bundles nsis` (incremental: ~3-8 min warm).
#
# Output: boom-desktop/target/x86_64-pc-windows-msvc/release/bundle/nsis/
#         Boom_<version>_x64-setup.exe  (+ SHA256SUMS.txt)
#
# NOTE: no TAURI_SIGNING_PRIVATE_KEY here -> the NSIS installer is NOT signed
# for the updater. Do NOT touch latest.json / desktop-latest with this build.
set -euo pipefail

REPO_DIR="$(cd "$(dirname "$0")/.." && pwd)"
WRAP_DIR="/tmp/xwin-wrap"
LLVM_BIN="$HOME/llvm-dl/LLVM-19.1.7-Linux-X64/bin"
NSIS_DEBS="$HOME/setup-cache/nsis"

echo "==> [1/4] Recreating /tmp wrappers..."
mkdir -p "$WRAP_DIR"
cat > "$WRAP_DIR/cargo" <<'EOF'
#!/bin/sh
REAL="$HOME/.cargo/bin/cargo"
case "$1" in
  build|rustc|check|test|clippy|run|install|doc|bench)
    exec "$REAL" xwin "$@"
    ;;
  *)
    exec "$REAL" "$@"
    ;;
esac
EOF
chmod +x "$WRAP_DIR/cargo"

echo "==> [2/4] Ensuring makensis..."
if ! command -v makensis >/dev/null 2>&1; then
  echo "    makensis missing (VM restart wiped /usr) - reinstalling from cached .debs"
  sudo dpkg -i "$NSIS_DEBS"/nsis-common_3.09-4ubuntu1_all.deb "$NSIS_DEBS"/nsis_3.09-4ubuntu1_amd64.deb
fi
ln -sf "$(command -v makensis)" "$WRAP_DIR/makensis"
ln -sf "$(command -v makensis)" "$WRAP_DIR/makensis.exe"
makensis -VERSION

echo "==> [3/4] Checking LLVM toolchain..."
for tool in clang-cl llvm-lib llvm-rc; do
  if [ ! -x "$LLVM_BIN/$tool" ]; then
    echo "ERROR: $LLVM_BIN/$tool missing. Re-extract from ~/llvm-dl/llvm.tar.xz:"
    echo "  cd ~/llvm-dl && tar -xf llvm.tar.xz --wildcards '*/bin/clang*' '*/bin/llvm-lib' '*/bin/llvm-rc' '*/lib/libclang-cpp.so*' '*/lib/clang/19/*'"
    exit 1
  fi
done
command -v cargo-xwin >/dev/null 2>&1 || {
  # shellcheck disable=SC1091
  source "$HOME/.cargo/env"
}
cargo xwin --version

# Build one channel bridge (Node SEA) for Windows and stage it into
# src-tauri/binaries/ under the target-triple name Tauri externalBin
# expects. The channel's scripts/build-sea.mjs injects the bundle into
# the *host* Node binary, so on this Linux host its raw output is an
# ELF wearing an .exe name — detect that (PE magic check) and re-inject
# the same SEA blob into the official Windows Node binary cached under
# ~/workspace/zalo-sea-build/ (the route used for the hand-built
# zalo-node-bridge-v1 assets). BOOM_WIN_NODE_EXE overrides its location.
build_bridge_sea() {
  local channel_dir="$1" name="$2"
  local asset="${name}-windows-x86_64.exe"
  local staged="$REPO_DIR/boom-desktop/src-tauri/binaries/${name}-x86_64-pc-windows-msvc.exe"
  echo "    -- $name: building SEA in $channel_dir"
  if [ ! -f "$REPO_DIR/$channel_dir/scripts/build-sea.mjs" ]; then
    echo "ERROR: $channel_dir/scripts/build-sea.mjs missing - cannot bundle $name." >&2
    echo "       (The Facebook bridge SEA script lands with the facebook-personal channel work; re-run once it exists.)" >&2
    exit 1
  fi
  local out="$REPO_DIR/$channel_dir/dist/$asset"
  # Remove any previous run's asset so the existence check below can
  # only pass for an artifact THIS run produced (same stale-output
  # class as the installer check in [4/4]).
  rm -f "$out"
  (
    cd "$REPO_DIR/$channel_dir"
    if [ ! -d node_modules ]; then
      npm ci --no-audit --no-fund || npm install --no-audit --no-fund
    fi
    # TypeScript channels compile first (soft check: only when the
    # channel's package.json defines a "build" script).
    if node -e "process.exit((require('./package.json').scripts || {}).build ? 0 : 1)"; then
      npm run build
    fi
    ASSET_NAME="$asset" node scripts/build-sea.mjs
  )
  if [ ! -f "$out" ]; then
    echo "ERROR: SEA build did not produce $out" >&2
    exit 1
  fi
  if [ "$(head -c 2 "$out" | od -An -tx1 | tr -d ' \n')" != "4d5a" ]; then
    echo "    -- $name: SEA output is not a Windows PE (host-Node base); re-injecting blob into Windows Node..."
    local win_node="${BOOM_WIN_NODE_EXE:-}"
    if [ -z "$win_node" ]; then
      win_node="$(ls "$HOME"/workspace/zalo-sea-build/node-v*-win-x64/node.exe 2>/dev/null | sort -V | tail -1 || true)"
    fi
    if [ -z "$win_node" ] || [ ! -f "$win_node" ]; then
      echo "ERROR: no Windows node.exe found for SEA re-injection." >&2
      echo "       Download a Node 22 win-x64 zip from https://nodejs.org/dist/, extract it" >&2
      echo "       under ~/workspace/zalo-sea-build/ or set BOOM_WIN_NODE_EXE to its node.exe." >&2
      exit 1
    fi
    local blob
    blob="$(node -e "
      const path = require('path');
      const cfg = require('$REPO_DIR/$channel_dir/dist/sea-config.json');
      console.log(path.isAbsolute(cfg.output) ? cfg.output : path.join('$REPO_DIR/$channel_dir', cfg.output));
    ")"
    cp "$win_node" "$out"
    (cd "$REPO_DIR/$channel_dir" && node --input-type=module -e "
      import { inject } from 'postject';
      import fs from 'node:fs';
      await inject(process.argv[1], 'NODE_SEA_BLOB', fs.readFileSync(process.argv[2]), {
        sentinelFuse: 'NODE_SEA_FUSE_fce680ab2cc467b6e072b8b5df1996b2',
      });
      console.log('[sea] re-injected blob into Windows node.exe');
    " "$out" "$blob")
    if [ "$(head -c 2 "$out" | od -An -tx1 | tr -d ' \n')" != "4d5a" ]; then
      echo "ERROR: re-injected $name binary is still not a Windows PE." >&2
      exit 1
    fi
  fi
  mkdir -p "$(dirname "$staged")"
  cp "$out" "$staged"
  echo "    -- $name: staged $staged ($(du -h "$staged" | cut -f1))"
}

echo "==> [3.5/4] Building boom-mcp sidecar (MCP server for connectors)..."
# The desktop bundles boom-mcp.exe next to the app exe (tauri
# externalBin). It must exist BEFORE tauri build, with the
# target-triple suffix Tauri expects.
cd "$REPO_DIR"
source "$HOME/.cargo/env"
cargo xwin build -p boom-core --bin boom-mcp --target x86_64-pc-windows-msvc --release 2>&1 | tail -2
mkdir -p "$REPO_DIR/boom-desktop/src-tauri/binaries"
cp "$REPO_DIR/target/x86_64-pc-windows-msvc/release/boom-mcp.exe" \
   "$REPO_DIR/boom-desktop/src-tauri/binaries/boom-mcp-x86_64-pc-windows-msvc.exe"

echo "==> [3.6/4] Building channel bridge sidecars (Zalo + Facebook, Node SEA)..."
# Both bridges ship inside the installer (tauri externalBin, next to
# the app exe) so end users never hit the private-repo download 404.
# They must exist BEFORE tauri build, like boom-mcp above.
build_bridge_sea "channels/zalo-node" "zalo-node-bridge"
build_bridge_sea "channels/facebook-personal" "facebook-personal-bridge"

echo "==> [4/4] Building (tauri build --bundles nsis)..."
# shellcheck disable=SC1091
source "$HOME/.cargo/env"
cd "$REPO_DIR/boom-desktop"
export PATH="$WRAP_DIR:$LLVM_BIN:/opt/hatch/bin:/opt/hatch-image/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"

OUT="$REPO_DIR/target/x86_64-pc-windows-msvc/release/bundle/nsis"

# The installer this run must produce: exact name derived from the
# project's version source (tauri.conf.json) — never a glob and never
# "newest file wins", since an unchanged version makes a stale
# installer indistinguishable by name from a fresh one.
VERSION="$(node -e "const fs=require('fs');const cfg=JSON.parse(fs.readFileSync(process.argv[1],'utf8'));if(!cfg.version){console.error('ERROR: no version field in tauri.conf.json');process.exit(1)}console.log(cfg.version)" "$REPO_DIR/boom-desktop/src-tauri/tauri.conf.json")"
EXPECTED_EXE="$OUT/Boom_${VERSION}_x64-setup.exe"

# Clean the bundle output dir so nothing from a previous run can be
# mistaken for this run's product (a stale installer sitting here is
# exactly how a failed build could previously be certified as DONE).
rm -rf "$OUT"
RUN_START_EPOCH="$(date +%s)"

# The updater signing key is intentionally absent, so tauri exits
# non-zero at the trailing signing step AFTER the NSIS bundle is
# complete. That is the ONLY tolerated failure, and it is tolerated
# only when this run demonstrably produced the expected installer
# (pre-cleaned dir + fresh mtime) AND the build log shows the
# signing-key error. Every other non-zero exit aborts the script:
# no DONE line, no SHA256SUMS regeneration.
BUILD_LOG="$(mktemp "${TMPDIR:-/tmp}/tauri-build.XXXXXX")"
set +e
npx tauri build --target x86_64-pc-windows-msvc --bundles nsis 2>&1 | tee "$BUILD_LOG" | tail -15
BUILD_RC=${PIPESTATUS[0]}
set -e

installer_fresh() {
  [ -f "$EXPECTED_EXE" ] || return 1
  [ "$(stat -c %Y "$EXPECTED_EXE")" -ge "$RUN_START_EPOCH" ]
}

if [ "$BUILD_RC" -ne 0 ]; then
  if installer_fresh && grep -q "TAURI_SIGNING_PRIVATE_KEY" "$BUILD_LOG"; then
    echo "    NOTE: tauri exited $BUILD_RC at the updater-signing step only (no private key set); the bundle is complete. Full log: $BUILD_LOG"
  else
    echo "ERROR: tauri build failed (exit $BUILD_RC); refusing to certify any installer. Full log: $BUILD_LOG" >&2
    exit 1
  fi
fi
if ! installer_fresh; then
  echo "ERROR: expected installer $EXPECTED_EXE was not produced by this run. Full log: $BUILD_LOG" >&2
  exit 1
fi
EXE="$EXPECTED_EXE"
(cd "$OUT" && sha256sum "$(basename "$EXE")" > SHA256SUMS.txt)
if [ "$BUILD_RC" -eq 0 ]; then
  rm -f "$BUILD_LOG"
fi
echo ""
echo "DONE: $EXE ($(du -h "$EXE" | cut -f1))"
echo "SHA256: $(cut -d' ' -f1 "$OUT/SHA256SUMS.txt")"
