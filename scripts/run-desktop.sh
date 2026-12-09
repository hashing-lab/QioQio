#!/usr/bin/env bash
# Build `qioqio-harness` (CLI), `qioqiod` (Daemon), and `qioqio-desktop` together
# in lockstep and launch `qioqio-desktop` so all three binaries share identical
# source fingerprints and build profiles.
#
# Usage:
#   ./scripts/run-desktop.sh [--release] [-- ...desktop args]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PROFILE_DIR="debug"
CARGO_FLAGS=()
DESKTOP_ARGS=()

while [[ $# -gt 0 ]]; do
  case "$1" in
    --release)
      PROFILE_DIR="release"
      CARGO_FLAGS+=(--release)
      shift
      ;;
    --)
      shift
      DESKTOP_ARGS=("$@")
      break
      ;;
    *)
      DESKTOP_ARGS+=("$1")
      shift
      ;;
  esac
done

TARGET_DIR="${CARGO_TARGET_DIR:-}"
if [[ -z "$TARGET_DIR" && -f "$ROOT/.cargo/config.toml" ]]; then
  TARGET_DIR="$(sed -nE 's/^[[:space:]]*target-dir[[:space:]]*=[[:space:]]*"([^"]+)".*/\1/p' "$ROOT/.cargo/config.toml" | head -n1)"
fi
TARGET_DIR="${TARGET_DIR:-$ROOT/target}"

echo "== Building qioqio-cli, qioqiod, qioqio-desktop ($PROFILE_DIR) =="
(cd "$ROOT" && cargo build "${CARGO_FLAGS[@]}" -p qioqio-cli -p qioqiod -p qioqio-desktop)

BIN_DIR="$TARGET_DIR/$PROFILE_DIR"
export QIOQIO_HARNESS_BIN="$BIN_DIR/qioqio-harness"
export QIOQIO_DAEMON_BIN="$BIN_DIR/qioqiod"
echo "== Launching $BIN_DIR/qioqio-desktop =="
exec "$BIN_DIR/qioqio-desktop" "${DESKTOP_ARGS[@]}"
