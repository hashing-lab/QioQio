#!/usr/bin/env bash
# Show capture/gateway status without changing any state.
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib.sh"

if [[ ! -f "$STATE" ]]; then
  echo "agent-router: not running (no state file)"
  ext="$(system_extension_state)"
  [[ -n "$ext" ]] && echo "system extension: $ext"
  exit 1
fi

MODE="$(state_field mode)"
MITM_PID="$(state_field mitm_pid)"
GW_PID="$(state_field gateway_pid)"
GW_URL="$(state_field gateway_url)"
TARGET_PID="$(state_field target_pid)"
TARGET_PATHS="$(state_field target_paths)"
PROXY_PORT="$(state_field proxy_port)"

running=0
echo "agent-router status"
echo "  mode:        ${MODE:-unknown}"
echo "  mitmproxy:   pid=${MITM_PID:-?} $(pid_alive "$MITM_PID" && echo running || echo stopped)"
echo "  gateway:     pid=${GW_PID:-?} $(pid_alive "$GW_PID" && echo running || echo stopped)"
if [[ -n "$TARGET_PID" ]]; then echo "  target PID:  $TARGET_PID"; fi
if [[ -n "$TARGET_PATHS" ]]; then echo "  target path: $TARGET_PATHS"; fi
if [[ "$MODE" == "proxy" ]]; then echo "  proxy port:  $PROXY_PORT"; fi
echo "  gateway URL: ${GW_URL:-unknown}"

if pid_alive "$MITM_PID" && pid_alive "$GW_PID"; then
  running=1
fi

GW_PORT="$(python3 -c 'import sys; from urllib.parse import urlsplit; p=urlsplit(sys.argv[1]); print(p.port or 80)' "${GW_URL:-http://127.0.0.1:8787}" 2>/dev/null || echo 8787)"
if health="$(gateway_health "$GW_PORT" 2>/dev/null)"; then
  echo "  gateway health: $health"
  if stats="$(curl -fsS --max-time 2 "http://127.0.0.1:${GW_PORT}/stats" 2>/dev/null)"; then
    echo "  gateway stats:"
    python3 -c 'import json,sys; d=json.loads(sys.argv[1]); print("    requests=%s streams=%s disconnects=%s errors=%s routes=%s" % (d.get("requests"), d.get("streams"), d.get("client_disconnects"), d.get("errors"), d.get("by_route")))' "$stats" 2>/dev/null || true
  fi
else
  echo "  gateway health: unavailable"
fi

ext="$(system_extension_state)"
echo "  system extension: ${ext:-not installed}"
echo "  CA cert:     $(state_field ca_cert)"
echo "  mitm log:    $(state_field mitm_log)"
echo "  gateway log: $(state_field gateway_log)"
echo "  addon log:   $(state_field addon_log)"

if [[ -s "$ADDON_LOG" ]]; then
  echo "  recent addon metadata:"
  tail -n 3 "$ADDON_LOG" | sed 's/^/    /'
fi
if [[ -s "$GATEWAY_LOG" ]]; then
  echo "  recent gateway metadata:"
  tail -n 3 "$GATEWAY_LOG" | sed 's/^/    /'
fi

if [[ "$running" -eq 1 ]]; then
  exit 0
fi
echo "agent-router: state is stale or one process has exited"
exit 1
