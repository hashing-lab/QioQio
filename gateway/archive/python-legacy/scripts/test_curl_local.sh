#!/usr/bin/env bash
# Automated acceptance checks for process-scoped local capture.
# Requires the mitmproxy macOS System Extension to be installed and approved.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export AGENT_ROUTER_RUNTIME="$ROOT/.runtime-e2e"
source "$ROOT/scripts/lib.sh"

GW_PORT=18787
TMP="$(mktemp -d "${TMPDIR:-/tmp}/agent-router-e2e.XXXXXX")"
PASS=0
FAIL=0

cleanup() {
  "$ROOT/scripts/stop.sh" >/dev/null 2>&1 || true
  rm -rf "$TMP"
}
trap cleanup EXIT

step() { echo; echo "=== $* ==="; }
ok() { echo "PASS: $*"; PASS=$((PASS + 1)); }
bad() { echo "FAIL: $*" >&2; FAIL=$((FAIL + 1)); }

assert_contains() {
  local file="$1" needle="$2" label="$3"
  if grep -q -- "$needle" "$file"; then ok "$label"; else bad "$label (missing: $needle)"; fi
}
assert_not_contains() {
  local file="$1" needle="$2" label="$3"
  if grep -q -- "$needle" "$file"; then bad "$label (unexpected: $needle)"; else ok "$label"; fi
}
assert_text_contains() {
  local text="$1" needle="$2" label="$3"
  if grep -q -- "$needle" <<<"$text"; then ok "$label"; else bad "$label (missing: $needle)"; fi
}
assert_text_not_contains() {
  local text="$1" needle="$2" label="$3"
  if grep -q -- "$needle" <<<"$text"; then bad "$label (unexpected: $needle)"; else ok "$label"; fi
}
assert_status() {
  local file="$1" expected="$2" label="$3"
  local actual
  actual="$(tr -d '\r\n' < "$file" 2>/dev/null || true)"
  if [[ "$actual" == "$expected" ]]; then ok "$label"; else bad "$label (status=$actual expected=$expected)"; fi
}

make_body() {
  local path="$1" stream="$2" prompt="$3" model="${4:-claude-3-5-sonnet-20241022}"
  cat > "$path" <<EOF
{"model":"$model","max_tokens":128,"stream":$stream,"messages":[{"role":"user","content":"$prompt"}]}
EOF
}

run_local_curl() {
  # $1=label $2=stream(true/false) $3=prompt $4=extra curl args (optional)
  local label="$1" stream="$2" prompt="$3" extra="${4:-}"
  local body="$TMP/${label}.json" headers="$TMP/${label}.headers" out="$TMP/${label}.body"
  local wrapper_log="$TMP/${label}.wrapper.log" start_log="$TMP/${label}.start.log"
  make_body "$body" "$stream" "$prompt"
  local wrapper="$TMP/${label}.wrapper.sh"
  cat > "$wrapper" <<WRAPPER
#!/usr/bin/env bash
set -e
sleep 6
exec curl --cacert "$CA_CERT" -sS --max-time 30 -D "$headers" -o "$out" $extra \
  -H 'content-type: application/json' \
  -H 'x-api-key: dummy' \
  -H 'anthropic-version: 2023-06-01' \
  --data-binary '@$body' \
  'https://api.anthropic.com/v1/messages'
WRAPPER
  chmod +x "$wrapper"
  "$wrapper" > "$wrapper_log" 2>&1 &
  local tpid=$!
  "$ROOT/scripts/start.sh" --pid "$tpid" --gateway-port "$GW_PORT" --tool-mode off > "$start_log" 2>&1
  wait "$tpid" || true
  "$ROOT/scripts/stop.sh" >/dev/null 2>&1 || true
  echo "$TMP/${label}.headers" > "$TMP/last.headers"
  echo "$TMP/${label}.body" > "$TMP/last.body"
}

require_cmd curl
require_cmd python3
[[ "$(uname -s)" == "Darwin" ]] || { echo "This test requires macOS."; exit 2; }
ext="$(system_extension_state)"
if [[ "$ext" != *"activated enabled"* ]]; then
  cat >&2 <<EOF
The mitmproxy Network System Extension is not approved.
Run ./scripts/start.sh once, approve it in System Settings, then rerun this test.
Current state: ${ext:-not installed}
EOF
  exit 3
fi

"$ROOT/scripts/stop.sh" >/dev/null 2>&1 || true
rm -rf "$AGENT_ROUTER_RUNTIME"
mkdir -p "$AGENT_ROUTER_RUNTIME"

step "1. curl HTTPS transparent capture, non-streaming (PID scope, endpoint unchanged)"
run_local_curl "json" "false" "hello transparent capture"
HDR_FILE="$(cat "$TMP/last.headers")"
BODY_FILE="$(cat "$TMP/last.body")"
assert_text_contains "$(cat "$HDR_FILE")" "x-mock-route: mock-fast" "non-stream response carries mock route"
assert_text_contains "$(cat "$BODY_FILE")" "AGENT_ROUTER_MOCK_OK" "client received mock response body"
assert_text_contains "$(cat "$HDR_FILE")" "x-mock-original-model: claude-3-5-sonnet-20241022" "original model preserved in metadata"

step "2. curl HTTPS transparent capture, SSE streaming"
run_local_curl "sse" "true" "Debug this complex race condition step by step and prove the fix"
HDR_FILE="$(cat "$TMP/last.headers")"
BODY_FILE="$(cat "$TMP/last.body")"
assert_text_contains "$(cat "$HDR_FILE")" "content-type: text/event-stream" "SSE content type"
assert_text_contains "$(cat "$HDR_FILE")" "x-mock-route: mock-strong" "complex request routed to mock-strong"
assert_text_contains "$(cat "$BODY_FILE")" "event: message_start" "SSE message_start"
assert_text_contains "$(cat "$BODY_FILE")" "event: content_block_delta" "SSE content_block_delta"
assert_text_contains "$(cat "$BODY_FILE")" "event: message_stop" "SSE message_stop"
assert_text_contains "$(cat "$BODY_FILE")" "AGENT_ROUTER_M" "SSE marker fragment"
assert_text_contains "$(cat "$BODY_FILE")" "OCK_OK" "SSE marker completion"

step "3. non-target process is not captured"
sleep 30 & SPID=$!
"$ROOT/scripts/start.sh" --pid "$SPID" --gateway-port "$GW_PORT" --tool-mode off > "$TMP/control.start.log" 2>&1
status="$(curl -sS -o "$TMP/control.body" -w '%{http_code}' --max-time 20 \
  "https://api.anthropic.com/v1/messages" \
  -H 'content-type: application/json' -H 'x-api-key: dummy' -H 'anthropic-version: 2023-06-01' \
  -d '{"model":"claude-3-5-sonnet-20241022","max_tokens":16,"messages":[{"role":"user","content":"control"}]}' || true)"
echo "$status" > "$TMP/control.status"
assert_status "$TMP/control.status" "401" "non-target curl reached real API (401 with dummy key)"
assert_not_contains "$TMP/control.body" "AGENT_ROUTER_MOCK_OK" "non-target curl was not mocked"
"$ROOT/scripts/stop.sh" >/dev/null 2>&1 || true
kill "$SPID" 2>/dev/null || true
wait "$SPID" 2>/dev/null || true

step "4. repeated start is idempotent"
sleep 30 & SPID=$!
"$ROOT/scripts/start.sh" --pid "$SPID" --gateway-port "$GW_PORT" --tool-mode off > "$TMP/idempotent.first.log" 2>&1
"$ROOT/scripts/start.sh" --pid "$SPID" --gateway-port "$GW_PORT" --tool-mode off > "$TMP/idempotent.second.log" 2>&1 || true
assert_contains "$TMP/idempotent.second.log" "already running" "second start did not spawn a duplicate"
"$ROOT/scripts/stop.sh" >/dev/null 2>&1 || true
kill "$SPID" 2>/dev/null || true
wait "$SPID" 2>/dev/null || true

step "5. stop restores real connectivity"
status="$(curl -sS -o "$TMP/restore.body" -w '%{http_code}' --max-time 20 \
  "https://api.anthropic.com/v1/messages" \
  -H 'content-type: application/json' -H 'x-api-key: dummy' -H 'anthropic-version: 2023-06-01' \
  -d '{"model":"claude-3-5-sonnet-20241022","max_tokens":16,"messages":[{"role":"user","content":"restore"}]}' || true)"
echo "$status" > "$TMP/restore.status"
assert_status "$TMP/restore.status" "401" "after stop, real API is reachable again"
assert_not_contains "$TMP/restore.body" "AGENT_ROUTER_MOCK_OK" "after stop, no mock interception"

step "6. target process: DNS + non-LLM passthrough + LLM replacement"
rm -f "$TMP/go"
python3 "$ROOT/tests/fixtures/scope_target.py" "$CA_CERT" "$TMP/go" > "$TMP/scope.out" 2>&1 &
TPID=$!
"$ROOT/scripts/start.sh" --pid "$TPID" --gateway-port "$GW_PORT" --tool-mode off > "$TMP/scope.start.log" 2>&1
sleep 1
touch "$TMP/go"
for _ in $(seq 1 80); do kill -0 "$TPID" 2>/dev/null || break; sleep 0.25; done
wait "$TPID" 2>/dev/null || true
"$ROOT/scripts/stop.sh" >/dev/null 2>&1 || true
assert_contains "$TMP/scope.out" "EXAMPLE_STATUS 200" "non-LLM HTTPS still works"
assert_contains "$TMP/scope.out" "ANTHROPIC_STATUS 200" "LLM request captured"
assert_contains "$TMP/scope.out" "AGENT_ROUTER_MOCK_OK" "LLM response replaced"
assert_contains "$TMP/scope.out" "DNS " "DNS resolution still works"

echo
echo "=== summary: PASS=$PASS FAIL=$FAIL ==="
[[ "$FAIL" -eq 0 ]]
