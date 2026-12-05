#!/usr/bin/env bash
# Unit and integration tests for the system-proxy router components.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
exec uv run --with 'pytest>=8' pytest -q "$@"
