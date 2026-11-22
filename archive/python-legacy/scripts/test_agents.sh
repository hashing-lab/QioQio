#!/usr/bin/env bash
# Run the real-agent tests that are safe and reproducible in this repository.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
RC=0

if command -v claude >/dev/null 2>&1; then
  echo "########## Claude Code ##########"
  "$ROOT/scripts/test_claude.sh" || RC=1
else
  echo "SKIP: claude not installed"
fi

echo
if command -v codex >/dev/null 2>&1; then
  echo "########## Codex ##########"
  "$ROOT/scripts/test_codex.sh" || RC=1
  echo
  if systemextensionsctl list 2>/dev/null | grep -q 'org.mitmproxy.macos-redirector.network-extension.*activated enabled'; then
    echo "########## Codex transparent WebSocket ##########"
    "$ROOT/scripts/test_codex_ws_local.sh" || RC=1
  else
    echo "SKIP: Codex transparent WebSocket (mitmproxy System Extension not enabled)"
  fi
else
  echo "SKIP: codex not installed"
fi

echo
if [[ "$RC" -eq 0 ]]; then
  echo "All available agent tests passed."
else
  echo "One or more agent tests failed; inspect the logs above and .runtime-agent-*." >&2
fi
exit "$RC"
