#!/usr/bin/env bash
set -euo pipefail

# Headless GPUI Desktop UI Automation Runner (Linux & macOS, zero display required)
# Usage:
#   ./crates/desktop/scripts/run-ui-tests.sh          # Fast offline headless UI suite + font audit (~1.5s)
#   ./crates/desktop/scripts/run-ui-tests.sh --live   # Offline UI suite + REAL OpenRouter (`openrouter/free`) UI E2E
#   ./crates/desktop/scripts/run-ui-tests.sh --all    # Full desktop clippy + unit + integration + offline UI tests

ROOT_DIR="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$ROOT_DIR"

echo "==> [1/2] Headless GPUI UI interaction & layout tests"
cargo test -p qioqio-desktop --test ui_interactions --test ui_blackboard --test ui_assets --test ui_multi_agent_room

echo "==> [2/2] Unified typography audit (zero hardcoded font sizes)"
if rg -n "\.text_(2?xs|sm|base|lg|xl|2xl|3xl)\(\)|\.text_size\(px\(" crates/desktop/src/ui/; then
    echo "ERROR: Found hardcoded font sizes in crates/desktop/src/ui/ — use palette.fonts.* or palette.fs(...)" >&2
    exit 1
fi
echo "OK: 0 hardcoded font sizes"

if [[ "${1:-}" == "--live" || "${2:-}" == "--live" ]]; then
    echo "==> [Live] Building qioqio-harness + running REAL OpenRouter (openrouter/free) UI E2E"
    cargo build -p qioqio-cli --bin qioqio-harness
    cargo test -p qioqio-desktop --test ui_live_openrouter -- --nocapture
fi

if [[ "${1:-}" == "--all" || "${2:-}" == "--all" ]]; then
    echo "==> [Extra] Clippy (-D warnings) + full qioqio-desktop test suite"
    cargo clippy --no-deps -p qioqio-desktop --all-targets -- -D warnings
    cargo build --locked -p qioqio-cli --bin qioqio-harness
    RESOLVED_TARGET_DIR="${CARGO_TARGET_DIR:-$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')}"
    QIOQIO_REQUIRE_REAL_HARNESS_E2E=1 QIOQIO_HARNESS_BIN="${RESOLVED_TARGET_DIR}/debug/qioqio-harness" \
        cargo test --locked -p qioqio-desktop --lib --test live_workspace_e2e --test qioqiod_wiring --test ui_interactions --test ui_blackboard --test ui_assets --test ui_multi_agent_room --test persistence_regressions
fi

echo "PASS: QioQio Desktop UI automation checks succeeded."
