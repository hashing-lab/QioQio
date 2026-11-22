#!/usr/bin/env bash
# Real Claude Code test: transparent local capture, text + tool call/multi-turn.
# Uses an isolated CLAUDE_CONFIG_DIR and a dummy API key; never touches ~/.claude.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export AGENT_ROUTER_RUNTIME="$ROOT/.runtime-agent-claude"
source "$ROOT/scripts/lib.sh"

GW_PORT=18887
PASS=0
FAIL=0
cleanup() {
  "$ROOT/scripts/stop.sh" >/dev/null 2>&1 || true
}
trap cleanup EXIT

require_cmd claude
[[ "$(uname -s)" == "Darwin" ]] || { echo "This test requires macOS."; exit 2; }
ext="$(system_extension_state)"
if [[ "$ext" != *"activated enabled"* ]]; then
  echo "System Extension is not approved; run ./scripts/start.sh once and approve it." >&2
  exit 3
fi

ok() { echo "PASS: $*"; PASS=$((PASS + 1)); }
bad() { echo "FAIL: $*" >&2; FAIL=$((FAIL + 1)); }

"$ROOT/scripts/stop.sh" >/dev/null 2>&1 || true
rm -rf "$AGENT_ROUTER_RUNTIME"
mkdir -p "$AGENT_ROUTER_RUNTIME"

echo "=== Claude Code: transparent local capture, text/SSE ==="
"$ROOT/scripts/start.sh" --name claude --gateway-port "$GW_PORT" --tool-mode off > "$AGENT_ROUTER_RUNTIME/start-text.log" 2>&1
if python3 "$ROOT/tests/agents/run_claude.py" --root "$ROOT" --ca "$CA_CERT" --mode local --prompt text > "$AGENT_ROUTER_RUNTIME/claude-text.out" 2>&1; then
  if grep -q 'AGENT_ROUTER_MOCK_OK' "$AGENT_ROUTER_RUNTIME/claude-text.out"; then
    ok "Claude Code received the mock response (local capture, no endpoint change)"
  else
    bad "Claude Code ran but did not receive the mock response"
  fi
else
  bad "Claude Code exited non-zero"
fi
"$ROOT/scripts/stop.sh" >/dev/null 2>&1 || true
tail -n 8 "$AGENT_ROUTER_RUNTIME/claude-text.out" || true

echo
echo "=== Claude Code: tool call + multi-turn (local capture) ==="
: > "$GATEWAY_LOG"
: > "$ADDON_LOG"
"$ROOT/scripts/start.sh" --name claude --gateway-port "$GW_PORT" --tool-mode force > "$AGENT_ROUTER_RUNTIME/start-tool.log" 2>&1
if python3 "$ROOT/tests/agents/run_claude.py" --root "$ROOT" --ca "$CA_CERT" --mode local --prompt tool > "$AGENT_ROUTER_RUNTIME/claude-tool.out" 2>&1; then
  if grep -q 'AGENT_ROUTER_MOCK_OK' "$AGENT_ROUTER_RUNTIME/claude-tool.out"; then
    ok "Claude Code received the final mock response after executing the tool"
  else
    bad "Claude Code tool test did not receive the mock response"
  fi
else
  bad "Claude Code tool test exited non-zero"
fi
"$ROOT/scripts/stop.sh" >/dev/null 2>&1 || true

python3 - "$GATEWAY_LOG" <<'PY' && ok "two LLM turns observed (tool_use then text)" || bad "expected two LLM turns"
import json, sys
records = [json.loads(line) for line in open(sys.argv[1], encoding="utf-8") if line.strip()]
assert len(records) >= 2, records
assert records[0]["tool_name"] == "Bash", records[0]
assert records[1]["tool_name"] == "", records[1]
PY

echo
echo "=== summary: PASS=$PASS FAIL=$FAIL ==="
[[ "$FAIL" -eq 0 ]]
