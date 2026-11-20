#!/usr/bin/env bash
# Real Codex 0.171.0 tests through the explicit-proxy fallback.
#
# 1. Native Responses WebSocket (no 426, no HTTP fallback) - text
# 2. Native WebSocket tool call + multi-turn
# 3. WebSocket disabled -> Codex HTTP SSE fallback (regression control)
#
# Uses an isolated CODEX_HOME and a dummy API key; never touches
# ~/.codex/auth.json, the user's config, or a real OAuth token.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export AGENT_ROUTER_RUNTIME="$ROOT/.runtime-agent-codex"
source "$ROOT/scripts/lib.sh"

GW_PORT=18888
PROXY_PORT=18081
PASS=0
FAIL=0
cleanup() {
  "$ROOT/scripts/stop.sh" >/dev/null 2>&1 || true
}
trap cleanup EXIT

require_cmd codex
[[ "$(uname -s)" == "Darwin" ]] || { echo "This test requires macOS."; exit 2; }

ok() { echo "PASS: $*"; PASS=$((PASS + 1)); }
bad() { echo "FAIL: $*" >&2; FAIL=$((FAIL + 1)); }

"$ROOT/scripts/stop.sh" >/dev/null 2>&1 || true
rm -rf "$AGENT_ROUTER_RUNTIME"
mkdir -p "$AGENT_ROUTER_RUNTIME"
mkdir -p "$(dirname "$ADDON_LOG")" "$(dirname "$GATEWAY_LOG")"

echo "=== Codex: native Responses WebSocket, text (explicit proxy) ==="
: > "$ADDON_LOG"
: > "$GATEWAY_LOG"
if "$ROOT/scripts/start.sh" --mode proxy --proxy-port "$PROXY_PORT" --gateway-port "$GW_PORT" --upstream-proxy auto --tool-mode off > "$AGENT_ROUTER_RUNTIME/start-ws-text.log" 2>&1; then
  ok "capture started"
else
  bad "capture failed to start"
fi
if python3 "$ROOT/tests/agents/run_codex.py" --root "$ROOT" --ca "$CA_CERT" --mode proxy --proxy-url "http://127.0.0.1:$PROXY_PORT" --prompt text > "$AGENT_ROUTER_RUNTIME/codex-ws-text.out" 2>&1; then
  if grep -q 'AGENT_ROUTER_WS_MOCK_OK' "$AGENT_ROUTER_RUNTIME/codex-ws-text.out"; then
    ok "Codex received the mock response over native WebSocket"
  else
    bad "Codex ran but did not receive the WebSocket mock response"
  fi
  if grep -q 'falling back to HTTP' "$AGENT_ROUTER_RUNTIME/codex-ws-text.out"; then
    bad "Codex logged an HTTP fallback"
  else
    ok "no HTTP fallback logged"
  fi
else
  bad "Codex exited non-zero"
fi
"$ROOT/scripts/stop.sh" >/dev/null 2>&1 || true
tail -n 12 "$AGENT_ROUTER_RUNTIME/codex-ws-text.out" || true

if python3 - "$ADDON_LOG" "$GATEWAY_LOG" <<'PY'
import json, sys
addon = [json.loads(line) for line in open(sys.argv[1], encoding="utf-8") if line.strip()]
gw = [json.loads(line) for line in open(sys.argv[2], encoding="utf-8") if line.strip()]
assert any(r.get("event") == "websocket_upgrade" for r in addon), addon
assert any(r.get("event") == "websocket_handshake" and r.get("status") == 101 for r in addon), addon
assert any(r.get("event") == "websocket_connected" for r in gw), gw
assert any(r.get("event") == "websocket_request" and r.get("generate") is False for r in gw), gw
assert any(r.get("event") == "websocket_response" and r.get("event_type") == "response.completed" for r in gw), gw
assert not any(r.get("method") == "POST" for r in gw), "unexpected HTTP POST"
PY
then
  ok "addon saw the upgrade; gateway received a real WebSocket message"
else
  bad "WebSocket upgrade/gateway message evidence missing"
fi
cp "$ADDON_LOG" "$AGENT_ROUTER_RUNTIME/addon-ws-text.jsonl" 2>/dev/null || true
cp "$GATEWAY_LOG" "$AGENT_ROUTER_RUNTIME/gateway-ws-text.jsonl" 2>/dev/null || true

echo
echo "=== Codex: native WebSocket tool call + multi-turn ==="
: > "$ADDON_LOG"
: > "$GATEWAY_LOG"
if "$ROOT/scripts/start.sh" --mode proxy --proxy-port "$PROXY_PORT" --gateway-port "$GW_PORT" --upstream-proxy auto --tool-mode force > "$AGENT_ROUTER_RUNTIME/start-ws-tool.log" 2>&1; then
  ok "capture started"
else
  bad "capture failed to start"
fi
if python3 "$ROOT/tests/agents/run_codex.py" --root "$ROOT" --ca "$CA_CERT" --mode proxy --proxy-url "http://127.0.0.1:$PROXY_PORT" --prompt tool > "$AGENT_ROUTER_RUNTIME/codex-ws-tool.out" 2>&1; then
  if grep -q 'AGENT_ROUTER_WS_MOCK_OK' "$AGENT_ROUTER_RUNTIME/codex-ws-tool.out"; then
    ok "Codex received the final mock response after the tool round-trip"
  else
    bad "Codex tool test did not receive the mock response"
  fi
  if grep -q 'AGENT_ROUTER_WS_TOOL_OK' "$AGENT_ROUTER_RUNTIME/codex-ws-tool.out"; then
    ok "Codex really executed the mock exec_command"
  else
    bad "Codex did not execute the mock exec_command"
  fi
  if grep -q 'falling back to HTTP' "$AGENT_ROUTER_RUNTIME/codex-ws-tool.out"; then
    bad "Codex logged an HTTP fallback during the tool test"
  else
    ok "no HTTP fallback logged"
  fi
else
  bad "Codex tool test exited non-zero"
fi
"$ROOT/scripts/stop.sh" >/dev/null 2>&1 || true

if python3 - "$GATEWAY_LOG" <<'PY'
import json, sys
records = [json.loads(line) for line in open(sys.argv[1], encoding="utf-8") if line.strip()]
requests = [r for r in records if r.get("event") == "websocket_request"]
assert len(requests) >= 3, requests
assert requests[0]["generate"] is False, requests[0]
assert requests[1]["tool_name"] == "exec_command", requests[1]
assert any(r.get("tool_name") == "" for r in requests[2:]), requests
assert any(r.get("event") == "websocket_connected" for r in records), records
assert any(
    r.get("event") == "websocket_response" and r.get("event_type") == "response.completed"
    for r in records
), records
PY
then
  ok "warmup + tool call + final turn observed on one WebSocket"
else
  bad "expected warmup, function_call, and final turn"
fi
cp "$ADDON_LOG" "$AGENT_ROUTER_RUNTIME/addon-ws-tool.jsonl" 2>/dev/null || true
cp "$GATEWAY_LOG" "$AGENT_ROUTER_RUNTIME/gateway-ws-tool.jsonl" 2>/dev/null || true

echo
echo "=== Codex: WebSocket disabled -> HTTP SSE fallback (control) ==="
: > "$ADDON_LOG"
: > "$GATEWAY_LOG"
if "$ROOT/scripts/start.sh" --mode proxy --proxy-port "$PROXY_PORT" --gateway-port "$GW_PORT" --upstream-proxy auto --tool-mode off --no-websocket > "$AGENT_ROUTER_RUNTIME/start-http.log" 2>&1; then
  ok "capture started"
else
  bad "capture failed to start"
fi
if python3 "$ROOT/tests/agents/run_codex.py" --root "$ROOT" --ca "$CA_CERT" --mode proxy --proxy-url "http://127.0.0.1:$PROXY_PORT" --prompt text > "$AGENT_ROUTER_RUNTIME/codex-http.out" 2>&1; then
  if grep -q 'AGENT_ROUTER_MOCK_OK' "$AGENT_ROUTER_RUNTIME/codex-http.out"; then
    ok "HTTP SSE fallback still works (marker present)"
  else
    bad "HTTP fallback did not receive the HTTP mock response"
  fi
else
  bad "HTTP fallback test exited non-zero"
fi
"$ROOT/scripts/stop.sh" >/dev/null 2>&1 || true

echo
echo "=== summary: PASS=$PASS FAIL=$FAIL ==="
[[ "$FAIL" -eq 0 ]]
