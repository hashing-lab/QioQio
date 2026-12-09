#!/usr/bin/env bash
# Capture the QA visual screenshot matrix (theme x language x window x font-size).
# Usage: qa/run-screenshots.sh [scene-filter,comma-separated]
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT_DIR"

OUT_DIR="${QIOQIO_QA_SHOT_DIR:-$ROOT_DIR/qa-output/screenshots}"
export QIOQIO_QA_SHOT_DIR="$OUT_DIR"
export QIOQIO_QA_COMMIT="${QIOQIO_QA_COMMIT:-$(git -C "$ROOT_DIR" rev-parse HEAD 2>/dev/null || echo unknown)}"
if [[ -n "${1:-}" ]]; then
    export QIOQIO_QA_SHOTS="$1"
fi

mkdir -p "$OUT_DIR"
cargo test --locked -p qioqio-desktop --test qa_screenshot_matrix -- --ignored --nocapture

echo "==> Manifest: $OUT_DIR/screenshot-manifest.jsonl"
find "$OUT_DIR" -name '*.png' | wc -l | xargs echo "==> PNG count:"
