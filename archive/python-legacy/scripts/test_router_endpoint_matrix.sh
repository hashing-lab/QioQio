#!/usr/bin/env bash
# Endpoint-first routing / bypass / passthrough matrix through the local
# frontend.  Does NOT touch the macOS System Proxy.
#
# Requires a working upstream HTTP proxy for real passthrough checks.
# Default: Clash at 127.0.0.1:7890.  Override with UPSTREAM=...
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export AGENT_ROUTER_RUNTIME="${AGENT_ROUTER_RUNTIME:-/tmp/agent-router-matrix-$$}"
UPSTREAM="${UPSTREAM:-http://127.0.0.1:7890}"
PROXY_PORT=19800
MITM_PORT=19801
GW_PORT=19802
CTL_PORT=19803
PASS=0
FAIL=0
ok() { echo "PASS: $*"; PASS=$((PASS + 1)); }
bad() { echo "FAIL: $*" >&2; FAIL=$((FAIL + 1)); }
cleanup() {
  if [[ -f "$AGENT_ROUTER_RUNTIME/policy.orig.json" ]]; then
    cp "$AGENT_ROUTER_RUNTIME/policy.orig.json" "$ROOT/config/policy.json" 2>/dev/null || true
  fi
  if [[ -f "$AGENT_ROUTER_RUNTIME/endpoints.orig.json" ]]; then
    cp "$AGENT_ROUTER_RUNTIME/endpoints.orig.json" "$ROOT/config/endpoints.json" 2>/dev/null || true
  fi
  curl -sS -X POST -d '{}' "http://127.0.0.1:$CTL_PORT/api/shutdown" >/dev/null 2>&1 || true
  sleep 1
  pkill -f "router.frontend.*--listen-port $PROXY_PORT" 2>/dev/null || true
  pkill -f "router.control.*--control-port $CTL_PORT" 2>/dev/null || true
  pkill -f "gateway.mock_gateway.*--port $GW_PORT" 2>/dev/null || true
  pkill -f "mitmdump.*--listen-port $MITM_PORT" 2>/dev/null || true
}
trap cleanup EXIT

mkdir -p "$AGENT_ROUTER_RUNTIME"
cp "$ROOT/config/policy.json" "$AGENT_ROUTER_RUNTIME/policy.orig.json"
cp "$ROOT/config/endpoints.json" "$AGENT_ROUTER_RUNTIME/endpoints.orig.json"
python3 -m router.control \
  --control-port "$CTL_PORT" --proxy-port "$PROXY_PORT" --mitm-port "$MITM_PORT" \
  --gateway-port "$GW_PORT" --upstream "$UPSTREAM" --no-takeover --no-startup-probe \
  > "$AGENT_ROUTER_RUNTIME/control.log" 2>&1 &
for _ in $(seq 1 40); do
  curl -fsS "http://127.0.0.1:$CTL_PORT/api/health" >/dev/null 2>&1 && break
  sleep 0.25
done
curl -fsS "http://127.0.0.1:$CTL_PORT/api/health" >/dev/null || { echo "control failed"; exit 1; }
CA="$AGENT_ROUTER_RUNTIME/router/mitmproxy/mitmproxy-ca-cert.pem"
PROXY="http://127.0.0.1:$PROXY_PORT"

llm() { # path host payload
  curl -sS -x "$PROXY" --cacert "$CA" --max-time 25 \
    -H 'Authorization: Bearer dummy' -H 'x-api-key: dummy' \
    -H 'anthropic-version: 2023-06-01' -H 'Content-Type: application/json' \
    -d "$3" "https://$2$1" -w '\n%{http_code}' 2>/dev/null || true
}

echo "=== unknown application -> known endpoints ==="
OUT="$(llm /v1/chat/completions api.openai.com '{"model":"gpt-4o-mini","stream":false,"messages":[{"role":"user","content":"matrix"}]}')"
echo "$OUT" | grep -q AGENT_ROUTER_MOCK_OK && ok "curl (unknown app) -> OpenAI Chat gateway" || bad "OpenAI Chat not mocked"
OUT="$(llm /v1/messages api.anthropic.com '{"model":"claude-3-5-sonnet-20241022","max_tokens":32,"messages":[{"role":"user","content":"matrix"}]}')"
echo "$OUT" | grep -q AGENT_ROUTER_MOCK_OK && ok "curl (unknown app) -> Anthropic gateway" || bad "Anthropic not mocked"

echo
echo "=== known endpoint, unsupported path/method ==="
OUT="$(llm /v1/models api.openai.com '{}')"
echo "$OUT" | grep -q AGENT_ROUTER_MOCK_OK && bad "unsupported path was mocked" || ok "unsupported path passed through"
OUT="$(llm /v1/responses api.openai.com 'not-json')"
echo "$OUT" | grep -q AGENT_ROUTER_MOCK_OK && bad "invalid body was mocked" || ok "invalid JSON body passed through"

echo
echo "=== ordinary HTTPS passthrough ==="
CODE="$(curl -sS -x "$PROXY" --max-time 25 -o /dev/null -w '%{http_code}' https://github.com/ 2>/dev/null || true)"
[[ "$CODE" == "200" ]] && ok "GitHub through frontend (global bypass)" || bad "GitHub passthrough status=$CODE"

echo
echo "=== application bypass ==="
llm /v1/chat/completions api.openai.com '{"model":"gpt-4o-mini","stream":false,"messages":[{"role":"user","content":"discover"}]}' >/dev/null
APP_ID="$(curl -sS "http://127.0.0.1:$CTL_PORT/api/discovery" | python3 -c 'import json,sys;d=json.load(sys.stdin);print(next((a["applicationId"] for a in d["applications"] if a["name"]=="curl"),""))' 2>/dev/null || true)"
if [[ -n "$APP_ID" ]]; then
  curl -sS -X PATCH -H 'Content-Type: application/json' -d '{"policy":"bypass_llm"}' "http://127.0.0.1:$CTL_PORT/api/applications/$APP_ID" >/dev/null
  sleep 0.3
  OUT="$(llm /v1/chat/completions api.openai.com '{"model":"gpt-4o-mini","stream":false,"messages":[{"role":"user","content":"bypass"}]}')"
  echo "$OUT" | grep -q AGENT_ROUTER_MOCK_OK && bad "application bypass_llm was still mocked" || ok "application bypass_llm passed through"
  curl -sS -X PATCH -H 'Content-Type: application/json' -d '{"policy":"inherit"}' "http://127.0.0.1:$CTL_PORT/api/applications/$APP_ID" >/dev/null
else
  bad "could not discover curl application"
fi

echo
echo "=== endpoint path bypass ==="
cp "$ROOT/config/policy.json" "$AGENT_ROUTER_RUNTIME/policy.orig.json"
python3 - "$ROOT/config/policy.json" <<'PY'
import json,sys
p=sys.argv[1]; d=json.load(open(p))
d.setdefault('bypass_endpoints',[]).append({'host':'api.openai.com','paths':['/v1/chat/completions']})
open(p,'w').write(json.dumps(d,indent=2)+'\n')
PY
sleep 0.4
OUT="$(llm /v1/chat/completions api.openai.com '{"model":"gpt-4o-mini","stream":false,"messages":[{"role":"user","content":"endpoint bypass"}]}')"
echo "$OUT" | grep -q AGENT_ROUTER_MOCK_OK && bad "endpoint bypass was still mocked" || ok "endpoint path bypass passed through"
cp "$AGENT_ROUTER_RUNTIME/policy.orig.json" "$ROOT/config/policy.json"

echo
echo "=== custom OpenAI-compatible endpoint ==="
python3 - "$CTL_PORT" "$ROOT/config/endpoints.json" <<'PY'
import json,sys,urllib.request
ctl,path=sys.argv[1],sys.argv[2]; d=json.load(open(path))
d['endpoints'].append({'id':'custom-matrix','provider':'custom','hosts':['localtest.me'],'ports':[8080],'protocols':['http'],'adapter':'openai_chat','routes':[{'path':'/v1/chat/completions','methods':['POST']}]})
req=urllib.request.Request(f'http://127.0.0.1:{ctl}/api/endpoints',data=json.dumps(d).encode(),method='PUT',headers={'Content-Type':'application/json'})
urllib.request.urlopen(req,timeout=5).read()
PY
OUT="$(curl -sS -x "$PROXY" --max-time 25 -H 'Content-Type: application/json' -d '{"model":"gpt-4o-mini","stream":false,"messages":[{"role":"user","content":"custom"}]}' http://localtest.me:8080/v1/chat/completions -w '\n%{http_code}' 2>/dev/null || true)"
echo "$OUT" | grep -q AGENT_ROUTER_MOCK_OK && ok "custom endpoint -> gateway" || bad "custom endpoint not mocked"
python3 - "$CTL_PORT" "$ROOT/config/endpoints.json" <<'PY'
import json,sys,urllib.request
ctl,path=sys.argv[1],sys.argv[2]; d=json.load(open(path))
d['endpoints']=[e for e in d['endpoints'] if e.get('id')!='custom-matrix']
req=urllib.request.Request(f'http://127.0.0.1:{ctl}/api/endpoints',data=json.dumps(d).encode(),method='PUT',headers={'Content-Type':'application/json'})
urllib.request.urlopen(req,timeout=5).read()
PY

echo
echo "=== summary: PASS=$PASS FAIL=$FAIL ==="
[[ "$FAIL" -eq 0 ]]
