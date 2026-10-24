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

echo "==> [4/4] Building (tauri build --bundles nsis)..."
# shellcheck disable=SC1091
source "$HOME/.cargo/env"
cd "$REPO_DIR/boom-desktop"
export PATH="$WRAP_DIR:$LLVM_BIN:/opt/hatch/bin:/opt/hatch-image/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"

# The updater signing key is intentionally absent: skip the signing step's
# hard error by telling tauri there is no updater artifact to sign is not
# possible via CLI, so we let the build finish the NSIS bundle and tolerate
# the trailing signing error (exit code ignored, bundle is complete).
set +e
npx tauri build --target x86_64-pc-windows-msvc --bundles nsis 2>&1 | tail -15
set -e

OUT="$REPO_DIR/target/x86_64-pc-windows-msvc/release/bundle/nsis"
EXE="$(ls -t "$OUT"/Boom_*_x64-setup.exe 2>/dev/null | head -1 || true)"
if [ -z "$EXE" ]; then
  echo "ERROR: no installer produced in $OUT"
  exit 1
fi
(cd "$OUT" && sha256sum "$(basename "$EXE")" > SHA256SUMS.txt)
echo ""
echo "DONE: $EXE ($(du -h "$EXE" | cut -f1))"
echo "SHA256: $(cut -d' ' -f1 "$OUT/SHA256SUMS.txt")"
