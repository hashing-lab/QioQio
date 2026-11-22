#!/usr/bin/env bash
# Shared paths and small helpers for the MVP scripts.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
RUNTIME="${AGENT_ROUTER_RUNTIME:-$ROOT/.runtime}"
LOGS="$RUNTIME/logs"
CONF="$RUNTIME/mitmproxy"
STATE="$RUNTIME/state.json"
CA_CERT="$CONF/mitmproxy-ca-cert.pem"
CA_BUNDLE="$CONF/mitmproxy-ca.pem"
ADDON="$ROOT/addons/llm_interceptor.py"
GATEWAY_LOG="$LOGS/gateway.jsonl"
ADDON_LOG="$LOGS/addon.jsonl"
MITM_LOG="$LOGS/mitmproxy.log"
GATEWAY_OUT="$LOGS/gateway.out"

mkdir -p "$RUNTIME" "$LOGS" "$CONF"

die() {
  echo "ERROR: $*" >&2
  exit 1
}

warn() {
  echo "WARN: $*" >&2
}

require_cmd() {
  command -v "$1" >/dev/null 2>&1 || die "required command not found: $1"
}

pid_alive() {
  [[ -n "${1:-}" ]] && kill -0 "$1" 2>/dev/null
}

state_field() {
  [[ -f "$STATE" ]] || return 0
  python3 - "$STATE" "$1" <<'PY' 2>/dev/null || true
import json, sys
try:
    data = json.load(open(sys.argv[1], encoding="utf-8"))
    value = data.get(sys.argv[2], "")
    if value is not None:
        print(value)
except Exception:
    pass
PY
}

write_state() {
  # write_state key=value key=value ... ; values are strings.
  python3 - "$STATE" "$@" <<'PY'
import json, os, sys, tempfile, time
path = sys.argv[1]
data = {"started_at": time.time()}
for item in sys.argv[2:]:
    key, _, value = item.partition("=")
    data[key] = value
os.makedirs(os.path.dirname(path), exist_ok=True)
fd, tmp = tempfile.mkstemp(dir=os.path.dirname(path), prefix=".state-")
with os.fdopen(fd, "w", encoding="utf-8") as handle:
    json.dump(data, handle, ensure_ascii=False, indent=2)
    handle.write("\n")
os.replace(tmp, path)
PY
}

gateway_health() {
  local port="${1:-8787}"
  curl -fsS --max-time 2 "http://127.0.0.1:${port}/health" 2>/dev/null
}

port_listening() {
  local port="$1"
  python3 - "$port" <<'PY'
import socket, sys
s = socket.socket()
s.settimeout(1)
try:
    s.connect(("127.0.0.1", int(sys.argv[1])))
except OSError:
    raise SystemExit(1)
finally:
    s.close()
PY
}

system_extension_state() {
  systemextensionsctl list 2>/dev/null | grep 'org.mitmproxy.macos-redirector.network-extension' || true
}

detect_system_proxy_url() {
  cd "$ROOT" 2>/dev/null || true
  python3 -c 'from gateway.upstream import detect_system_proxy; print(detect_system_proxy() or "")' 2>/dev/null || true
}

print_ca_trust_hint() {
  cat <<EOF

TLS trust for this MVP uses a project-local CA (not a silent global install):
  $CA_CERT

For curl / test clients: pass --cacert "$CA_CERT".
For Node-based agents: export NODE_EXTRA_CA_CERTS="$CA_CERT".
For Rust/OpenSSL-based agents: export SSL_CERT_FILE="$CA_CERT".
To opt in to login-keychain trust for GUI agents, run:
  ./scripts/trust-ca.sh --yes

EOF
}
