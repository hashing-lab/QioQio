#!/usr/bin/env bash
# Stop the capture and gateway processes started by start.sh.
# Does NOT modify system proxy, Clash/Mihomo, VPN, certificates, or
# /Applications/Mitmproxy Redirector.app.
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib.sh"

if [[ ! -f "$STATE" ]]; then
  echo "agent-router: no managed state; nothing to stop."
  # Clean up a possible orphan mitmdump that is clearly running our addon.
  orphans="$(pgrep -f "$ADDON" 2>/dev/null || true)"
  if [[ -n "$orphans" ]]; then
    echo "WARN: found orphan mitmdump process(es) using this project's addon: $orphans"
    echo "      kill them manually only if you started them: kill $orphans"
  fi
  rmdir "$RUNTIME/lock" 2>/dev/null || true
  exit 0
fi

MODE="$(state_field mode)"
MITM_PID="$(state_field mitm_pid)"
GW_PID="$(state_field gateway_pid)"
GW_OWNED="$(state_field gateway_owned)"

stop_pid() {
  local pid="$1" label="$2"
  [[ -n "$pid" ]] || return 0
  if ! pid_alive "$pid"; then
    echo "$label: already stopped"
    return 0
  fi
  kill "$pid" 2>/dev/null || true
  for _ in $(seq 1 40); do
    pid_alive "$pid" || break
    sleep 0.25
  done
  if pid_alive "$pid"; then
    echo "$label: did not exit after SIGTERM; sending SIGKILL"
    kill -9 "$pid" 2>/dev/null || true
  fi
  echo "$label: stopped (pid $pid)"
}

# Stop mitmproxy first.  This closes the redirector's control channel and
# causes the system extension to stop intercepting new flows.
stop_pid "$MITM_PID" "mitmproxy"

# The helper app normally exits when the control channel closes.  Clean up the
# exact helper instance for this mitmproxy PID if it did not.
if [[ -n "$MITM_PID" ]]; then
  helper_pids="$(pgrep -f "Mitmproxy Redirector.*mitmproxy-${MITM_PID}" 2>/dev/null || true)"
  if [[ -n "$helper_pids" ]]; then
    echo "Redirector helper still running; stopping: $helper_pids"
    kill $helper_pids 2>/dev/null || true
  fi
fi

if [[ "$GW_OWNED" == "1" ]]; then
  stop_pid "$GW_PID" "mock gateway"
else
  echo "mock gateway was reused, not owned by this instance; leaving it running (pid ${GW_PID:-unknown})"
fi

rm -f "$STATE"
rmdir "$RUNTIME/lock" 2>/dev/null || true

echo
echo "agent-router stopped.  No system proxy, Clash, VPN, or certificate changes were made."
ext="$(system_extension_state)"
if [[ -n "$ext" ]]; then
  echo "System extension remains installed (approved by macOS):"
  echo "  $ext"
  echo "To remove it explicitly, run: ./scripts/uninstall.sh --remove-redirector --yes"
fi
