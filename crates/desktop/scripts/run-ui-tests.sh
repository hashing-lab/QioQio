#!/usr/bin/env bash
set -euo pipefail

# Headless GPUI Desktop UI Automation Runner (Linux & macOS, zero display required)
# Usage:
#   ./crates/desktop/scripts/run-ui-tests.sh          # Fast headless UI suite + font audit (~1-2s)
#   ./crates/desktop/scripts/run-ui-tests.sh --all    # Full desktop clippy + unit + integration + UI tests

ROOT_DIR="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$ROOT_DIR"

echo "==> [1/2] Headless GPUI UI interaction & layout tests"
cargo test -p qioqio-desktop --test ui_interactions

echo "==> [2/2] Unified typography audit (zero hardcoded font sizes)"
if rg -n "\.text_(2?xs|sm|base|lg|xl|2xl|3xl)\(\)|\.text_size\(px\(" crates/desktop/src/ui/; then
    echo "ERROR: Found hardcoded font sizes in crates/desktop/src/ui/ — use palette.fonts.* or palette.fs(...)" >&2
    exit 1
fi
echo "OK: 0 hardcoded font sizes"

if [[ "${1:-}" == "--all" ]]; then
    echo "==> [Extra] Clippy (-D warnings) + full qioqio-desktop test suite"
    cargo clippy --no-deps -p qioqio-desktop --all-targets -- -D warnings
    cargo test -p qioqio-desktop
fi

echo "PASS: QioQio Desktop UI automation checks succeeded."
