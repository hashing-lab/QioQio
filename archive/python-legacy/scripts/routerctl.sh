#!/usr/bin/env bash
# Thin wrapper around the Python control CLI.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
exec python3 -m router.cli "$@"
