#!/usr/bin/env bash
# Real macOS System Proxy takeover test.
# Requires explicit --yes because it changes the system proxy.
#
# Flow: snapshot -> journal -> frontend/gateway -> set HTTP/HTTPS proxy ->
# verify -> system-proxy LLM/passthrough -> restore snapshot -> verify.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export AGENT_ROUTER_RUNTIME="${AGENT_ROUTER_RUNTIME:-/tmp/agent-router-sysproxy-$$}"
if [[ "${1:-}" != "--yes" ]]; then
  echo "Refusing to change the system proxy without --yes." >&2
  echo "Run: ./scripts/test_router_system_proxy.sh --yes" >&2
  exit 2
fi
mkdir -p "$AGENT_ROUTER_RUNTIME"
SNAPSHOT="$AGENT_ROUTER_RUNTIME/original-snapshot.json"
python3 - "$SNAPSHOT" <<'PY'
import json,sys
from router.system_proxy import SystemProxyManager
snapshot=SystemProxyManager().snapshot().to_dict()
json.dump(snapshot,open(sys.argv[1],'w'),indent=2)
print('snapshot HTTP',snapshot['active'].get('HTTPProxy'),snapshot['active'].get('HTTPPort'))
PY
cleanup() {
  python3 -m router.cli restore >/dev/null 2>&1 || true
  python3 - "$SNAPSHOT" <<'PY' || true
import json,sys
from router.system_proxy import SystemProxyManager, Snapshot
raw=json.load(open(sys.argv[1]))
snapshot=Snapshot(raw.get('capturedAt',''),raw.get('active',{}),raw.get('services',[]))
m=SystemProxyManager()
if not m.matches_snapshot(snapshot):
    m.restore(snapshot)
print('original restored:',m.matches_snapshot(snapshot))
PY
}
trap cleanup EXIT
PASS=0
FAIL=0
ok() { echo "PASS: $*"; PASS=$((PASS + 1)); }
bad() { echo "FAIL: $*" >&2; FAIL=$((FAIL + 1)); }

python3 -m router.cli takeover --upstream auto --tool-mode off > "$AGENT_ROUTER_RUNTIME/takeover.json" 2>&1 \
  && ok "takeover started" || { bad "takeover failed"; cat "$AGENT_ROUTER_RUNTIME/takeover.json"; exit 1; }
ACTIVE_PORT="$(scutil --proxy | awk '/HTTPPort/{print $3}')"
[[ "$ACTIVE_PORT" == "18080" ]] && ok "System Proxy points at the frontend (18080)" || bad "unexpected HTTPPort $ACTIVE_PORT"

SSL_CERT_FILE="$AGENT_ROUTER_RUNTIME/router/mitmproxy/mitmproxy-ca-cert.pem" python3 - <<'PY' && ok "LLM through macOS system proxy was mocked" || bad "LLM system-proxy request failed"
import json,urllib.request
proxies=urllib.request.getproxies()
assert proxies.get('http','').endswith(':18080'), proxies
body=json.dumps({"model":"gpt-4o-mini","stream":False,"messages":[{"role":"user","content":"system proxy"}]}).encode()
req=urllib.request.Request('https://api.openai.com/v1/chat/completions',data=body,headers={'Content-Type':'application/json','Authorization':'Bearer dummy'})
with urllib.request.urlopen(req,timeout=25) as response:
    data=response.read()
assert b'AGENT_ROUTER_MOCK_OK' in data, data[:200]
PY
python3 - <<'PY' && ok "ordinary HTTPS through system proxy works" || bad "ordinary HTTPS failed"
import urllib.request
with urllib.request.urlopen('https://github.com/',timeout=20) as response:
    assert response.status == 200
PY

python3 -m router.cli restore > "$AGENT_ROUTER_RUNTIME/restore.json" 2>&1 \
  && ok "restore completed" || bad "restore command failed"
python3 - "$SNAPSHOT" <<'PY' && ok "original proxy snapshot verified" || bad "original snapshot mismatch"
import json,sys
from router.system_proxy import SystemProxyManager, Snapshot
raw=json.load(open(sys.argv[1])); s=Snapshot(raw.get('capturedAt',''),raw.get('active',{}),raw.get('services',[]))
assert SystemProxyManager().matches_snapshot(s)
PY
echo
echo "=== summary: PASS=$PASS FAIL=$FAIL ==="
[[ "$FAIL" -eq 0 ]]
