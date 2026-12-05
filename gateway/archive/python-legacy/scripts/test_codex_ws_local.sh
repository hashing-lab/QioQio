#!/usr/bin/env bash
# Real Codex 0.171.0 native-WebSocket test through macOS Local Capture.
#
# No HTTPS_PROXY/HTTP_PROXY is set for the agent.  The only interception path is
# the macOS Network System Extension -> mitmproxy local mode -> addon -> gateway.
# Requires the mitmproxy extension to be enabled by the user in System Settings.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export AGENT_ROUTER_RUNTIME="$ROOT/.runtime-agent-codex-local"
source "$ROOT/scripts/lib.sh"

GW_PORT=18889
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

echo "=== Codex: transparent native WebSocket, text (no HTTPS_PROXY) ==="
: > "$ADDON_LOG"
: > "$GATEWAY_LOG"
if "$ROOT/scripts/start.sh" --mode local --name codex --gateway-port "$GW_PORT" --tool-mode off > "$AGENT_ROUTER_RUNTIME/start-text.log" 2>&1; then
  ok "local capture started"
else
  cat "$AGENT_ROUTER_RUNTIME/start-text.log" >&2 || true
  bad "local capture failed to start (extension approval?)"
  echo "=== summary: PASS=$PASS FAIL=$FAIL ==="
  exit 1
fi

if python3 "$ROOT/tests/agents/run_codex.py" --root "$ROOT" --ca "$CA_CERT" --mode local --prompt text > "$AGENT_ROUTER_RUNTIME/codex-ws-text.out" 2>&1; then
  if grep -q 'AGENT_ROUTER_WS_MOCK_OK' "$AGENT_ROUTER_RUNTIME/codex-ws-text.out"; then
    ok "Codex received the mock response over transparent WebSocket"
  else
    bad "Codex did not receive the transparent WebSocket mock response"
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
upgrades = [r for r in addon if r.get("event") == "websocket_upgrade"]
assert upgrades, addon
assert all(r.get("capture_mode") == "local" for r in upgrades), upgrades
assert any(r.get("pid") for r in upgrades), upgrades
assert any(
    r.get("event") == "websocket_handshake" and r.get("status") == 101 for r in addon
), addon
connections = [r for r in gw if r.get("event") == "websocket_connected"]
assert connections, gw
assert all(r.get("interception") == "transparent" for r in connections), connections
assert any(r.get("event") == "websocket_request" and r.get("generate") is False for r in gw), gw
assert any(
    r.get("event") == "websocket_response" and r.get("event_type") == "response.completed"
    for r in gw
), gw
assert not any(r.get("method") == "POST" for r in gw), "unexpected HTTP POST"
PY
then
  ok "extension identified the Codex PID; gateway saw the real WebSocket message"
else
  bad "transparent WebSocket evidence missing"
fi
cp "$ADDON_LOG" "$AGENT_ROUTER_RUNTIME/addon-ws-text.jsonl" 2>/dev/null || true
cp "$GATEWAY_LOG" "$AGENT_ROUTER_RUNTIME/gateway-ws-text.jsonl" 2>/dev/null || true

echo
echo "=== Codex: transparent native WebSocket tool call + multi-turn ==="
: > "$ADDON_LOG"
: > "$GATEWAY_LOG"
if "$ROOT/scripts/start.sh" --mode local --name codex --gateway-port "$GW_PORT" --tool-mode force > "$AGENT_ROUTER_RUNTIME/start-tool.log" 2>&1; then
  ok "local capture started"
else
  bad "local capture failed to start"
fi
if python3 "$ROOT/tests/agents/run_codex.py" --root "$ROOT" --ca "$CA_CERT" --mode local --prompt tool > "$AGENT_ROUTER_RUNTIME/codex-ws-tool.out" 2>&1; then
  if grep -q 'AGENT_ROUTER_WS_MOCK_OK' "$AGENT_ROUTER_RUNTIME/codex-ws-tool.out"; then
    ok "Codex received the final mock response after the transparent tool round-trip"
  else
    bad "Codex did not receive the final transparent mock response"
  fi
  if grep -q 'AGENT_ROUTER_WS_TOOL_OK' "$AGENT_ROUTER_RUNTIME/codex-ws-tool.out"; then
    ok "Codex really executed the transparent mock exec_command"
  else
    bad "Codex did not execute the transparent mock exec_command"
  fi
  if grep -q 'falling back to HTTP' "$AGENT_ROUTER_RUNTIME/codex-ws-tool.out"; then
    bad "Codex logged an HTTP fallback"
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
responses = [r for r in records if r.get("event") == "websocket_response"]
assert len(requests) >= 3, requests
warmup, tool_turn, final_turn = requests[0], requests[1], requests[2]
assert warmup["generate"] is False, warmup
assert tool_turn["tool_name"] == "exec_command", tool_turn
assert final_turn["tool_name"] == "", final_turn
assert all(r.get("capture_mode") == "local" for r in requests), requests
# Response IDs must chain: warmup -> tool turn -> final turn.
assert requests[1]["previous_response_id"] == responses[0]["response_id"], (requests, responses)
assert requests[2]["previous_response_id"] == responses[1]["response_id"], (requests, responses)
PY
then
  ok "transparent warmup + function_call + final turn observed on one WebSocket"
else
  bad "expected transparent warmup, function_call, and final turn"
fi
cp "$ADDON_LOG" "$AGENT_ROUTER_RUNTIME/addon-ws-tool.jsonl" 2>/dev/null || true
cp "$GATEWAY_LOG" "$AGENT_ROUTER_RUNTIME/gateway-ws-tool.jsonl" 2>/dev/null || true

echo
echo "=== summary: PASS=$PASS FAIL=$FAIL ==="
[[ "$FAIL" -eq 0 ]]
