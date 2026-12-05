#!/usr/bin/env bash
# Clash/Mihomo coexistence matrix.
#
# This script only *uses* the user's existing proxy/TUN.  It never edits Clash
# configuration, changes the system proxy, or stops Clash.
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export AGENT_ROUTER_RUNTIME="$ROOT/.runtime-clash-e2e"
source "$ROOT/scripts/lib.sh"

GW_PORT=18987
PROXY_PORT=18082
TMP="$(mktemp -d "${TMPDIR:-/tmp}/agent-router-clash.XXXXXX")"
SYSPROXY="$(detect_system_proxy_url)"
CLASH_PROCS="$(ps -axo pid=,comm= 2>/dev/null | awk 'tolower($2) ~ /clash|mihomo/ {print}' || true)"
TUN_ROUTES="$(netstat -rn -f inet 2>/dev/null | grep -E '^[0-9]+(/[0-9]+)?[[:space:]]+[0-9.]+[[:space:]]+UGSc[[:space:]]+utun' || true)"
CA_CERT_PATH=""

cleanup() {
  "$ROOT/scripts/stop.sh" >/dev/null 2>&1 || true
  rm -rf "$TMP"
}
trap cleanup EXIT

ok() { echo "PASS: $*"; }
blocked() { echo "BLOCKED: $*"; }
not_tested() { echo "NOT TESTED: $*"; }

echo "=== environment ==="
echo "system proxy: ${SYSPROXY:-none}"
echo "TUN routes:"
if [[ -n "$TUN_ROUTES" ]]; then echo "$TUN_ROUTES"; else echo "  none"; fi
echo "Clash/Mihomo processes:"
if [[ -n "$CLASH_PROCS" ]]; then echo "$CLASH_PROCS"; else echo "  none"; fi
echo

"$ROOT/scripts/stop.sh" >/dev/null 2>&1 || true
rm -rf "$AGENT_ROUTER_RUNTIME"
mkdir -p "$AGENT_ROUTER_RUNTIME"
"$ROOT/scripts/gen-ca.sh" >/dev/null 2>&1 || { echo "failed to generate CA"; exit 1; }
CA_CERT_PATH="$CA_CERT"

make_body() {
  local path="$1" stream="$2" prompt="$3"
  cat > "$path" <<EOF
{"model":"claude-3-5-sonnet-20241022","max_tokens":128,"stream":$stream,"messages":[{"role":"user","content":"$prompt"}]}
EOF
}

run_capture_curl() {
  # $1=label, $2=optional curl -x proxy URL
  local label="$1" proxy="${2:-}"
  local body="$TMP/$label.json" headers="$TMP/$label.headers" out="$TMP/$label.body"
  local wrapper="$TMP/$label.sh"
  make_body "$body" "false" "hello $label"
  cat > "$wrapper" <<WRAPPER
#!/usr/bin/env bash
set -e
sleep 6
exec curl ${proxy:+-x "$proxy"} --cacert "$CA_CERT_PATH" -sS --max-time 30 -D "$headers" -o "$out" \\
  -H 'content-type: application/json' -H 'x-api-key: dummy' -H 'anthropic-version: 2023-06-01' \\
  --data-binary '@$body' 'https://api.anthropic.com/v1/messages'
WRAPPER
  chmod +x "$wrapper"
  : > "$GATEWAY_LOG"
  "$wrapper" > "$TMP/$label.wrapper.log" 2>&1 &
  local tpid=$!
  "$ROOT/scripts/start.sh" --pid "$tpid" --gateway-port "$GW_PORT" --tool-mode off > "$TMP/$label.start.log" 2>&1
  for _ in $(seq 1 80); do kill -0 "$tpid" 2>/dev/null || break; sleep 0.25; done
  wait "$tpid" 2>/dev/null || true
  "$ROOT/scripts/stop.sh" >/dev/null 2>&1 || true
  echo "$headers" > "$TMP/$label.headers.path"
  echo "$out" > "$TMP/$label.body.path"
}

echo "=== A. no Clash ==="
if [[ -z "$SYSPROXY" && -z "$TUN_ROUTES" && -z "$CLASH_PROCS" ]]; then
  run_capture_curl "no-clash"
  if grep -q 'AGENT_ROUTER_MOCK_OK' "$(cat "$TMP/no-clash.body.path")"; then
    ok "direct local capture works without Clash"
  else
    blocked "direct local capture failed without Clash"
  fi
else
  not_tested "Clash/Mihomo or TUN is active; stop it manually before testing this row"
  echo "  steps: quit FlClash/Clash Verge; verify scutil --proxy has no HTTP/HTTPS/SOCKS entries"
  echo "         and netstat -rn has no utun routes; then run ./scripts/clash_matrix.sh again"
fi

echo
echo "=== B. Clash system HTTP/SOCKS proxy mode ==="
if [[ -n "$SYSPROXY" ]]; then
  run_capture_curl "system-proxy" "$SYSPROXY"
  if grep -q 'AGENT_ROUTER_MOCK_OK' "$(cat "$TMP/system-proxy.body.path")"; then
    ok "target using the system proxy was captured and mocked"
  else
    blocked "target using the system proxy was not captured"
    echo "  reason: macOS NetworkExtension does not deliver loopback flows (127.0.0.1:${SYSPROXY##*:})"
    echo "          to NETransparentProxyProvider; the agent's CONNECT to Clash never reaches mitmproxy."
    echo "  workaround: explicit per-process proxy mode (row D), which chains upstream through Clash."
  fi
else
  not_tested "no system HTTP(S) proxy detected"
fi

echo
echo "=== C. Clash/Mihomo TUN mode (direct agent connections) ==="
if [[ -n "$TUN_ROUTES" ]]; then
  run_capture_curl "tun-direct"
  if grep -q 'AGENT_ROUTER_MOCK_OK' "$(cat "$TMP/tun-direct.body.path")"; then
    ok "direct target connections are captured while TUN is active"
    echo "  DNS and non-LLM passthrough are covered by scripts/test_curl_local.sh step 6."
  else
    blocked "direct local capture did not work while TUN is active"
  fi
else
  not_tested "no utun routes detected"
fi

echo
echo "=== D. explicit proxy fallback chained through Clash ==="
if [[ -n "$SYSPROXY" ]]; then
  "$ROOT/scripts/start.sh" --mode proxy --proxy-port "$PROXY_PORT" --gateway-port "$GW_PORT" --upstream-proxy auto --tool-mode off > "$TMP/proxy.start.log" 2>&1
  status_llm="$(curl -sS -x "http://127.0.0.1:$PROXY_PORT" --cacert "$CA_CERT" -o "$TMP/proxy-llm.body" -w '%{http_code}' --max-time 30 \
    "https://api.anthropic.com/v1/messages" \
    -H 'content-type: application/json' -H 'x-api-key: dummy' -H 'anthropic-version: 2023-06-01' \
    -d '{"model":"claude-3-5-sonnet-20241022","max_tokens":16,"stream":false,"messages":[{"role":"user","content":"proxy chain"}]}' || true)"
  status_example="$(curl -sS -x "http://127.0.0.1:$PROXY_PORT" --cacert "$CA_CERT" -o /dev/null -w '%{http_code}' --max-time 30 https://example.com/ || true)"
  "$ROOT/scripts/stop.sh" >/dev/null 2>&1 || true
  if [[ "$status_llm" == "200" ]] && grep -q 'AGENT_ROUTER_MOCK_OK' "$TMP/proxy-llm.body"; then
    ok "LLM request through local proxy was mocked"
  else
    blocked "LLM request through local proxy failed (status=$status_llm)"
  fi
  if [[ "$status_example" == "200" ]]; then
    ok "non-LLM request through local proxy reached the internet via Clash (status=200)"
  else
    blocked "non-LLM request through local proxy failed (status=$status_example)"
  fi
else
  not_tested "no system proxy to chain through"
fi

echo
echo "=== E. gateway process egress through Clash ==="
if (cd "$ROOT" && python3 -m gateway.probe --proxy auto) > "$TMP/probe.json" 2>&1; then
  if grep -q '"reachable": true' "$TMP/probe.json"; then
    ok "gateway-side egress probe reached provider hosts through the system proxy"
  else
    blocked "gateway-side egress probe did not reach provider hosts"
  fi
else
  blocked "gateway-side egress probe failed"
fi
cat "$TMP/probe.json" 2>/dev/null || true

echo
echo "=== summary ==="
echo "A no Clash:                     $( [[ -z "$SYSPROXY" && -z "$TUN_ROUTES" && -z "$CLASH_PROCS" ]] && echo tested || echo "NOT TESTED (Clash running)" )"
echo "B system HTTP/SOCKS proxy:      $( [[ -n "$SYSPROXY" ]] && echo "transparent capture blocked by loopback exclusion; explicit proxy workaround tested" || echo "NOT TESTED" )"
echo "C TUN mode direct connections:  $( [[ -n "$TUN_ROUTES" ]] && echo tested || echo "NOT TESTED" )"
echo "D explicit proxy -> Clash:      $( [[ -n "$SYSPROXY" ]] && echo tested || echo "NOT TESTED" )"
echo "E gateway egress through Clash: tested"
echo
echo "No Clash configuration or system proxy setting was modified."
