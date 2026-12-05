#!/usr/bin/env bash
# Build the read-only SystemConfiguration snapshot helper.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export AGENT_ROUTER_RUNTIME="${AGENT_ROUTER_RUNTIME:-$ROOT/.runtime}"
source "$ROOT/scripts/lib.sh"

require_cmd swiftc
mkdir -p "$RUNTIME/router/bin"
swiftc -O "$ROOT/tools/scproxy.swift" -o "$RUNTIME/router/bin/scproxy" \
  -framework SystemConfiguration -framework Foundation
echo "$RUNTIME/router/bin/scproxy"
