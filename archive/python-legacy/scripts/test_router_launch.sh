#!/usr/bin/env bash
# Launch-session association test using an unknown Python agent.
# Does NOT touch the macOS System Proxy.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export AGENT_ROUTER_RUNTIME="${AGENT_ROUTER_RUNTIME:-/tmp/agent-router-launch-$$}"
CTL=19903
PROXY=19900
MITM=19901
GW=19902
PASS=0
FAIL=0
ok() { echo "PASS: $*"; PASS=$((PASS + 1)); }
bad() { echo "FAIL: $*" >&2; FAIL=$((FAIL + 1)); }
cleanup() {
  curl -sS -X POST -d '{}' "http://127.0.0.1:$CTL/api/shutdown" >/dev/null 2>&1 || true
  sleep 1
}
trap cleanup EXIT

mkdir -p "$AGENT_ROUTER_RUNTIME"
python3 -m router.control --control-port "$CTL" --proxy-port "$PROXY" \
  --mitm-port "$MITM" --gateway-port "$GW" --upstream http://127.0.0.1:7890 \
  --no-takeover --no-startup-probe > "$AGENT_ROUTER_RUNTIME/control.log" 2>&1 &
for _ in $(seq 1 40); do
  curl -fsS "http://127.0.0.1:$CTL/api/health" >/dev/null 2>&1 && break
  sleep 0.25
done
curl -fsS "http://127.0.0.1:$CTL/api/health" >/dev/null || { echo "control failed"; exit 1; }

python3 -m router.cli --control-port "$CTL" launch --name unknown-agent --cwd "$ROOT" -- \
  python3 "$ROOT/tests/fixtures/unknown_agent.py" --marker AGENT_ROUTER_MOCK_OK > "$AGENT_ROUTER_RUNTIME/launch.json"
SID="$(python3 -c "import json;print(json.load(open('$AGENT_ROUTER_RUNTIME/launch.json'))['launchSessionId'])")"
echo "launchSessionId=$SID"
for _ in $(seq 1 40); do
  grep -q AGENT_ROUTER_MOCK_OK "$AGENT_ROUTER_RUNTIME/router/launch/$SID/stdout.log" 2>/dev/null && break
  sleep 0.25
done
grep -q AGENT_ROUTER_MOCK_OK "$AGENT_ROUTER_RUNTIME/router/launch/$SID/stdout.log" \
  && ok "unknown agent reached the gateway through its launch proxy" \
  || bad "unknown agent did not receive the mock response"

curl -sS "http://127.0.0.1:$CTL/api/discovery" > "$AGENT_ROUTER_RUNTIME/discovery.json"
python3 - "$SID" "$AGENT_ROUTER_RUNTIME/discovery.json" <<'PY' && ok "launch session associated with discovered application" || bad "launch session not associated"
import json,sys
sid,path=sys.argv[1],sys.argv[2]
d=json.load(open(path))
apps=[a for a in d['applications'] if a.get('launchSessionId')==sid]
assert apps, d
assert apps[0]['source']=='console_launch', apps[0]
assert apps[0]['confidence']=='authoritative', apps[0]
assert apps[0]['pid'], apps[0]
PY

python3 - "$SID" "$AGENT_ROUTER_RUNTIME/router/logs/gateway.jsonl" <<'PY' && ok "gateway log carries launchSessionId" || bad "gateway log missing launchSessionId"
import json,sys
sid,path=sys.argv[1],sys.argv[2]
records=[json.loads(l) for l in open(path) if l.strip()]
assert any(r.get('launch_session_id')==sid for r in records), records[-3:]
PY

echo
echo "=== summary: PASS=$PASS FAIL=$FAIL ==="
[[ "$FAIL" -eq 0 ]]
