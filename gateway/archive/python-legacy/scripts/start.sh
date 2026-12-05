#!/usr/bin/env bash
# Start the local mock gateway and the mitmproxy capture process.
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib.sh"

usage() {
  cat <<'EOF'
Usage:
  ./scripts/start.sh --pid <PID> [options]         # local capture of an existing process
  ./scripts/start.sh --name <substring> [options]  # local capture by executable path substring
  ./scripts/start.sh --mode proxy [options]        # explicit HTTPS_PROXY fallback (not transparent)

Options:
  --mode local|proxy          Capture mode (default: local)
  --pid PID                   Target PID for local capture
  --name NAME                 Target executable path substring for local capture
  --target-path PATTERN       Addon defense-in-depth path match (default: *NAME*)
  --gateway-port PORT         Mock gateway port (default: 8787)
  --gateway-delay SECONDS     Delay between SSE events (default: 0.02)
  --proxy-port PORT           Explicit proxy port in proxy mode (default: 8080)
  --tool-mode off|auto|force  Mock tool-call behavior (default: off)
  --ws-upstream-url URL       Optional loopback HTTP SSE provider for WS->SSE tests
  --no-websocket              Pass Responses WebSocket upgrades through (HTTP fallback test)
  --allow-unscoped            Local mode: allow handling all LLM flows (dangerous)
  --upstream-proxy SPEC       Stored for probe scripts: auto | none | URL
  -h, --help                  Show this help

The script never changes the system proxy, Clash/Mihomo configuration, VPN
configuration, or the user's certificate store.  It only starts two child
processes and writes state under .runtime/.
EOF
}

MODE="local"
TARGET_PID=""
TARGET_NAME=""
TARGET_PATH=""
TARGET_PIDS=""
TARGET_PATHS=""
SCOPE_SPEC=""
GATEWAY_PORT=8787
GATEWAY_DELAY=0.02
PROXY_PORT=8080
TOOL_MODE="off"
ALLOW_UNSCOPED="false"
UPSTREAM_PROXY="auto"
WS_UPSTREAM_URL=""
WS_ENABLED="true"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --mode) MODE="${2:-}"; shift 2 ;;
    --pid) TARGET_PID="${2:-}"; shift 2 ;;
    --name) TARGET_NAME="${2:-}"; shift 2 ;;
    --target-path) TARGET_PATH="${2:-}"; shift 2 ;;
    --gateway-port) GATEWAY_PORT="${2:-}"; shift 2 ;;
    --gateway-delay) GATEWAY_DELAY="${2:-}"; shift 2 ;;
    --proxy-port) PROXY_PORT="${2:-}"; shift 2 ;;
    --tool-mode) TOOL_MODE="${2:-}"; shift 2 ;;
    --ws-upstream-url) WS_UPSTREAM_URL="${2:-}"; shift 2 ;;
    --no-websocket) WS_ENABLED="false"; shift ;;
    --allow-unscoped) ALLOW_UNSCOPED="true"; shift ;;
    --upstream-proxy) UPSTREAM_PROXY="${2:-}"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown argument: $1 (use --help)" ;;
  esac
done

[[ "$MODE" == "local" || "$MODE" == "proxy" ]] || die "--mode must be local or proxy"
[[ "$TOOL_MODE" == "off" || "$TOOL_MODE" == "auto" || "$TOOL_MODE" == "force" ]] || \
  die "--tool-mode must be off, auto, or force"
if [[ -n "$WS_UPSTREAM_URL" ]]; then
  [[ "$WS_UPSTREAM_URL" == http://127.0.0.1:* || "$WS_UPSTREAM_URL" == http://localhost:* ]] || \
    die "--ws-upstream-url must be a loopback http:// URL"
fi

require_cmd mitmdump
require_cmd python3
require_cmd curl

cd "$ROOT"

if [[ "$MODE" == "proxy" ]]; then
  if [[ "$UPSTREAM_PROXY" == "auto" ]]; then
    UPSTREAM_PROXY="$(detect_system_proxy_url)"
    [[ -n "$UPSTREAM_PROXY" ]] || UPSTREAM_PROXY="none"
  fi
  [[ "$UPSTREAM_PROXY" == "none" || "$UPSTREAM_PROXY" == http://* || "$UPSTREAM_PROXY" == https://* ]] || \
    die "--upstream-proxy must be auto, none, or an http(s):// URL"
fi

if [[ "$MODE" == "local" ]]; then
  [[ -n "$TARGET_PID" || -n "$TARGET_NAME" ]] || die "local mode requires --pid or --name"
  [[ -z "$TARGET_PID" || -z "$TARGET_NAME" ]] || die "use either --pid or --name, not both"
  if [[ -n "$TARGET_PID" ]]; then
    pid_alive "$TARGET_PID" || die "target PID $TARGET_PID is not running"
    SCOPE_SPEC="$TARGET_PID"
    TARGET_PIDS="$TARGET_PID"
  else
    SCOPE_SPEC="$TARGET_NAME"
    TARGET_PATHS="${TARGET_PATH:-*${TARGET_NAME}*}"
  fi
  ext_state="$(system_extension_state)"
  if [[ "$ext_state" == *"activated disabled"* ]]; then
    cat >&2 <<EOF
ERROR: the mitmproxy Network System Extension is registered but disabled.

Open:
  System Settings > General > Login Items & Extensions > Network Extensions

Enable "Mitmproxy Redirector" (it may appear as "network-extension"), then rerun
this command.  This toggle is a macOS security boundary and cannot be enabled
from a script without user interaction.

Current state:
  $ext_state
EOF
    exit 3
  fi
  if [[ "$ext_state" == *"waiting for user"* ]]; then
    cat >&2 <<EOF
ERROR: the mitmproxy Network System Extension is registered but waiting for user approval.

Open:
  System Settings > General > Login Items & Extensions > Network Extensions

Enable "Mitmproxy Redirector" (it may appear as "network-extension"), then rerun
this command.  This is a macOS security boundary; it cannot be bypassed by code.

Current state:
  $ext_state
EOF
    exit 3
  fi
fi

# Idempotence: never create a second capture instance.
if [[ -f "$STATE" ]]; then
  OLD_MITM="$(state_field mitm_pid)"
  OLD_GW="$(state_field gateway_pid)"
  if pid_alive "$OLD_MITM" && pid_alive "$OLD_GW"; then
    echo "agent-router is already running; showing status instead of starting a duplicate."
    exec "$ROOT/scripts/status.sh"
  fi
  warn "removing stale state file (processes are not running)"
  rm -f "$STATE"
fi

if ! mkdir "$RUNTIME/lock" 2>/dev/null; then
  die "another start/stop operation holds $RUNTIME/lock"
fi

MITM_PID=""
GW_PID=""
GW_STARTED=0
STARTED_OK=0
LOCKED=1

cleanup() {
  local status=$?
  if [[ "$STARTED_OK" -ne 1 ]]; then
    if [[ -n "$MITM_PID" ]] && pid_alive "$MITM_PID"; then
      kill "$MITM_PID" 2>/dev/null || true
    fi
    if [[ -n "$MITM_PID" ]]; then
      helper_pids="$(pgrep -f "Mitmproxy Redirector.*mitmproxy-${MITM_PID}" 2>/dev/null || true)"
      [[ -n "$helper_pids" ]] && kill $helper_pids 2>/dev/null || true
      rm -f "/tmp/mitmproxy-${MITM_PID}" 2>/dev/null || true
    fi
    if [[ "$GW_STARTED" -eq 1 && -n "$GW_PID" ]] && pid_alive "$GW_PID"; then
      kill "$GW_PID" 2>/dev/null || true
    fi
    rm -f "$STATE"
  fi
  if [[ "$LOCKED" -eq 1 ]]; then
    rmdir "$RUNTIME/lock" 2>/dev/null || true
  fi
  return "$status"
}
trap cleanup EXIT

"$ROOT/scripts/gen-ca.sh" > "$LOGS/gen-ca.out" 2>&1 || {
  cat "$LOGS/gen-ca.out" >&2 || true
  die "failed to generate project-local CA"
}

GATEWAY_URL="http://127.0.0.1:${GATEWAY_PORT}"
GW_HEALTH="$(gateway_health "$GATEWAY_PORT" || true)"
if [[ -n "$GW_HEALTH" ]] && [[ "$GW_HEALTH" == *'"service":"agent-router-mock-gateway"'* ]]; then
  GW_PID="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1]).get("pid",""))' "$GW_HEALTH" 2>/dev/null || true)"
  GW_STARTED=0
  echo "Reusing existing mock gateway on port $GATEWAY_PORT (pid ${GW_PID:-unknown})."
else
  if port_listening "$GATEWAY_PORT"; then
    die "port $GATEWAY_PORT is already in use by another process"
  fi
  GW_ARGS=(
    -m gateway.mock_gateway
    --host 127.0.0.1
    --port "$GATEWAY_PORT"
    --log "$GATEWAY_LOG"
    --tool-mode "$TOOL_MODE"
    --delay "$GATEWAY_DELAY"
  )
  if [[ -n "$WS_UPSTREAM_URL" ]]; then
    GW_ARGS+=(--ws-upstream-url "$WS_UPSTREAM_URL")
  fi
  nohup python3 "${GW_ARGS[@]}" > "$GATEWAY_OUT" 2>&1 &
  GW_PID=$!
  GW_STARTED=1
  echo "mock gateway pid=$GW_PID port=$GATEWAY_PORT"
  ready=0
  for _ in $(seq 1 40); do
    if gateway_health "$GATEWAY_PORT" >/dev/null 2>&1; then ready=1; break; fi
    pid_alive "$GW_PID" || break
    sleep 0.25
  done
  if [[ "$ready" -ne 1 ]]; then
    tail -n 40 "$GATEWAY_OUT" >&2 || true
    die "mock gateway did not become ready"
  fi
fi

ALLOW_HOSTS='api\.anthropic\.com:443|api\.openai\.com:443|chatgpt\.com:443'
MITM_ARGS=(
  --set "confdir=$CONF"
  --set "connection_strategy=lazy"
  --set "flow_detail=0"
  --set "termlog_verbosity=info"
  --set "llm_gateway=$GATEWAY_URL"
  --set "llm_capture_mode=$MODE"
  --set "llm_log_file=$ADDON_LOG"
  --set "llm_log_metadata=true"
  --set "llm_max_body=33554432"
  --set "llm_websocket_enabled=$WS_ENABLED"
)

if [[ "$MODE" == "local" ]]; then
  # Only LLM hosts are TLS-intercepted; everything else is raw TCP passthrough.
  MITM_ARGS+=(
    --mode "local:$SCOPE_SPEC"
    --set "allow_hosts=$ALLOW_HOSTS"
    --set "llm_require_process_scope=true"
  )
  if [[ "$ALLOW_UNSCOPED" == "true" ]]; then MITM_ARGS+=(--set "llm_allow_unscoped=true"); fi
  if [[ -n "$TARGET_PIDS" ]]; then MITM_ARGS+=(--set "llm_target_pids=$TARGET_PIDS"); fi
  if [[ -n "$TARGET_PATHS" ]]; then MITM_ARGS+=(--set "llm_target_paths=$TARGET_PATHS"); fi
else
  # Explicit proxy fallback.  With an upstream proxy, non-LLM traffic is
  # chained through Clash/Mihomo instead of bypassing the user's egress.
  MITM_ARGS+=(--set "llm_require_process_scope=false")
  if [[ "$UPSTREAM_PROXY" == http://* || "$UPSTREAM_PROXY" == https://* ]]; then
    MITM_ARGS+=(
      --mode "upstream:$UPSTREAM_PROXY"
      --listen-host 127.0.0.1
      --listen-port "$PROXY_PORT"
    )
  else
    MITM_ARGS+=(--mode "regular@127.0.0.1:$PROXY_PORT")
  fi
  if [[ -n "$TARGET_PIDS" ]]; then MITM_ARGS+=(--set "llm_target_pids=$TARGET_PIDS"); fi
  if [[ -n "$TARGET_PATHS" ]]; then MITM_ARGS+=(--set "llm_target_paths=$TARGET_PATHS"); fi
fi

: > "$MITM_LOG"
nohup mitmdump "${MITM_ARGS[@]}" -s "$ADDON" > "$MITM_LOG" 2>&1 &
MITM_PID=$!
echo "mitmproxy pid=$MITM_PID mode=$MODE"

ready=0
for _ in $(seq 1 120); do
  if ! pid_alive "$MITM_PID"; then
    break
  fi
  if [[ "$MODE" == "local" ]]; then
    # The Unix socket is created before the redirector connects, so wait for
    # the accepted control channel as well.  lsof shows two entries for the
    # listening socket plus its accepted peer once the extension is connected.
    if [[ -S "/tmp/mitmproxy-$MITM_PID" ]]; then
      conns="$(lsof -nP -p "$MITM_PID" -a -U 2>/dev/null | grep -c "/tmp/mitmproxy-$MITM_PID" 2>/dev/null || true)"
      if [[ "${conns:-0}" -ge 2 ]]; then
        ready=1
        sleep 0.3
        break
      fi
    fi
  else
    if port_listening "$PROXY_PORT"; then
      ready=1
      break
    fi
  fi
  sleep 0.25
done

if [[ "$ready" -ne 1 ]]; then
  echo "--- mitmproxy log ---" >&2
  tail -n 80 "$MITM_LOG" >&2 || true
  if grep -q "Waiting for control channel" "$MITM_LOG" 2>/dev/null; then
    cat >&2 <<EOF

The macOS System Extension did not connect.  If this is the first run, macOS
requires user approval:
  System Settings > General > Login Items & Extensions > Network Extensions
Enable "Mitmproxy Redirector" (may appear as "network-extension") and rerun.
EOF
  fi
  die "mitmproxy did not become ready"
fi

write_state \
  "mode=$MODE" \
  "mitm_pid=$MITM_PID" \
  "gateway_pid=$GW_PID" \
  "gateway_owned=$GW_STARTED" \
  "gateway_url=$GATEWAY_URL" \
  "target_pid=$TARGET_PID" \
  "target_name=$TARGET_NAME" \
  "target_paths=$TARGET_PATHS" \
  "proxy_port=$PROXY_PORT" \
  "ca_cert=$CA_CERT" \
  "mitm_log=$MITM_LOG" \
  "gateway_log=$GATEWAY_LOG" \
  "addon_log=$ADDON_LOG" \
  "upstream_proxy=$UPSTREAM_PROXY" \
  "tool_mode=$TOOL_MODE" \
  "gateway_delay=$GATEWAY_DELAY" \
  "ws_upstream_url=$WS_UPSTREAM_URL"

STARTED_OK=1

echo
echo "agent-router started"
echo "  mode:        $MODE"
if [[ "$MODE" == "local" ]]; then
  echo "  scope:       $( [[ -n "$TARGET_PID" ]] && echo "PID $TARGET_PID" || echo "path $TARGET_PATHS" )"
else
  echo "  proxy:       http://127.0.0.1:$PROXY_PORT"
  echo "  upstream:    $UPSTREAM_PROXY"
fi
echo "  gateway:     $GATEWAY_URL"
echo "  mitm log:    $MITM_LOG"
echo "  gateway log: $GATEWAY_LOG"
echo "  addon log:   $ADDON_LOG"

if [[ "$MODE" == "proxy" ]]; then
  cat <<EOF

For the target process only (do not persist this in agent config), use:
  export HTTPS_PROXY=http://127.0.0.1:$PROXY_PORT
  export HTTP_PROXY=http://127.0.0.1:$PROXY_PORT
  export NO_PROXY=localhost,127.0.0.1
  export NODE_EXTRA_CA_CERTS="$CA_CERT"
  export SSL_CERT_FILE="$CA_CERT"
EOF
fi

print_ca_trust_hint
