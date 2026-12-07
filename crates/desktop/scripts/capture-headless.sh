#!/usr/bin/env bash
# Capture pure-Rust GPUI offscreen GPU screenshots of `qioqio-desktop` with zero visible window.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
OUT_DIR="${1:-$ROOT_DIR/target/headless-screenshots}"

mkdir -p "$OUT_DIR"

echo "==> Capturing offscreen GPU screenshots into: $OUT_DIR"
QIOQIO_LANG="${QIOQIO_LANG:-zh-CN}" \
QIOQIO_HEADLESS_SHOT_DIR="$OUT_DIR" \
  cargo test --offline -p qioqio-desktop --test headless_screenshots -- --ignored --nocapture

echo "==> Generated screenshots:"
ls -lh "$OUT_DIR"
