#!/usr/bin/env bash
# Build Dias-Setup.exe — the Dias installer shell (Tauri) with the real
# NSIS payload embedded — by cross-compiling on Linux.
#
# The shell is a façade: the NSIS installer produced by the normal
# desktop build stays the install engine and the updater path is
# untouched. This script only wraps that payload in the graphical
# shell a first-time user downloads.
#
# Payload source: $DIAS_PAYLOAD_EXE when set, otherwise the newest
# Dias_*_x64-setup.exe under the desktop NSIS bundle output. When no
# payload exists the script stops with instructions — it never starts
# a desktop build itself.
#
# Output: dias-installer/target/installer-shell/Dias-Setup.exe
#         (+ SHA256SUMS-installer-shell.txt covering shell + payload)
set -euo pipefail

REPO_DIR="$(cd "$(dirname "$0")/.." && pwd)"
CRATE_DIR="$REPO_DIR/dias-installer"
LLVM_BIN="$HOME/llvm-dl/LLVM-19.1.7-Linux-X64/bin"
SEVENZIP="$HOME/workspace/tools7z/7zz"

export PATH="$LLVM_BIN:$HOME/.cargo/bin:/opt/hatch/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
command -v cargo-xwin >/dev/null 2>&1 || {
  # shellcheck disable=SC1091
  source "$HOME/.cargo/env"
}
cargo xwin --version

echo "==> [1/4] Locating NSIS payload..."
PAYLOAD="${DIAS_PAYLOAD_EXE:-}"
if [ -z "$PAYLOAD" ]; then
  for dir in \
    "$REPO_DIR/dias-desktop/target/x86_64-pc-windows-msvc/release/bundle/nsis" \
    "$REPO_DIR/target/x86_64-pc-windows-msvc/release/bundle/nsis"; do
    if [ -d "$dir" ]; then
      candidate="$(ls -t "$dir"/Dias_*_x64-setup.exe 2>/dev/null | head -1 || true)"
      if [ -n "$candidate" ]; then
        PAYLOAD="$candidate"
        break
      fi
    fi
  done
fi
if [ -z "$PAYLOAD" ] || [ ! -f "$PAYLOAD" ]; then
  echo "ERROR: no NSIS payload found." >&2
  echo "Build the desktop installer first, then re-run this script:" >&2
  echo "  scripts/build-windows-cross.sh" >&2
  echo "Or point DIAS_PAYLOAD_EXE at an existing Dias_*_x64-setup.exe." >&2
  exit 1
fi
echo "    payload: $PAYLOAD ($(stat -c %s "$PAYLOAD") bytes)"

VERSION="$(basename "$PAYLOAD" | sed -E 's/^Dias_(.+)_x64-setup\.exe$/\1/')"
if [ "$VERSION" = "$(basename "$PAYLOAD")" ]; then
  echo "ERROR: cannot parse a version from payload name $(basename "$PAYLOAD")" >&2
  exit 1
fi
echo "    payload version: $VERSION"

echo "==> [2/4] Generating payload manifest from the 7z listing..."
# expectedBytes/expectedFiles describe what a finished install leaves in
# %LOCALAPPDATA%\Dias, so NSIS internals ($PLUGINSDIR, [NSIS]) and the
# NSIS-generated uninstall.exe (not a payload file) are excluded.
read -r EXPECTED_BYTES EXPECTED_FILES <<EOF
$("$SEVENZIP" l -slt "$PAYLOAD" | awk '
  /^Path = / { path = substr($0, 8) }
  /^Size = / {
    if (path != "" && path !~ /^\$PLUGINSDIR\// && path !~ /^\[NSIS\]/ && path != "uninstall.exe") {
      total += $3; count += 1
    }
    path = ""
  }
  END { printf "%d %d", total, count }
')
EOF
if [ -z "${EXPECTED_BYTES:-}" ] || [ "$EXPECTED_BYTES" = "0" ]; then
  echo "ERROR: 7z listing of $PAYLOAD produced no payload files." >&2
  exit 1
fi
MANIFEST_TMP="$(mktemp "${TMPDIR:-/tmp}/dias-installer-manifest.XXXXXX.json")"
trap 'rm -f "$MANIFEST_TMP"' EXIT
printf '{"payloadVersion":"%s","expectedBytes":%s,"expectedFiles":%s}\n' \
  "$VERSION" "$EXPECTED_BYTES" "$EXPECTED_FILES" > "$MANIFEST_TMP"
echo "    manifest: $(cat "$MANIFEST_TMP")"

echo "==> [3/4] Building dias-installer for Windows (cargo-xwin)..."
DIAS_PAYLOAD_PATH="$PAYLOAD" DIAS_PAYLOAD_MANIFEST="$MANIFEST_TMP" \
  cargo xwin build --release --target x86_64-pc-windows-msvc \
  --manifest-path "$CRATE_DIR/Cargo.toml"

echo "==> [4/4] Staging Dias-Setup.exe + checksums..."
OUT_DIR="$CRATE_DIR/target/installer-shell"
mkdir -p "$OUT_DIR"
cp "$CRATE_DIR/target/x86_64-pc-windows-msvc/release/dias-installer.exe" \
  "$OUT_DIR/Dias-Setup.exe"
{
  echo "$(sha256sum "$OUT_DIR/Dias-Setup.exe" | cut -d' ' -f1)  $(stat -c %s "$OUT_DIR/Dias-Setup.exe")  Dias-Setup.exe"
  echo "$(sha256sum "$PAYLOAD" | cut -d' ' -f1)  $(stat -c %s "$PAYLOAD")  $(basename "$PAYLOAD")"
} > "$OUT_DIR/SHA256SUMS-installer-shell.txt"
cat "$OUT_DIR/SHA256SUMS-installer-shell.txt"
echo ""
echo "DONE: $OUT_DIR/Dias-Setup.exe"
