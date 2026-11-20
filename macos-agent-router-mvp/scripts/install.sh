#!/usr/bin/env bash
# Dependency and environment check.  Does not install a root certificate or
# change proxy/VPN settings.
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib.sh"

DEV=0
for arg in "$@"; do
  case "$arg" in
    --dev) DEV=1 ;;
    -h|--help)
      cat <<'EOF'
Usage: ./scripts/install.sh [--dev]

Checks macOS, mitmdump, python3, curl and openssl; creates .runtime/.
With --dev, also creates .venv and installs pytest (using uv if available).
EOF
      exit 0 ;;
    *) die "unknown argument: $arg" ;;
  esac
done

[[ "$(uname -s)" == "Darwin" ]] || die "this MVP's local capture requires macOS"
require_cmd python3
require_cmd curl
require_cmd openssl
require_cmd systemextensionsctl
require_cmd mitmdump
require_cmd networksetup
require_cmd lsof

echo "macOS:      $(sw_vers -productVersion) ($(sw_vers -buildVersion))"
echo "mitmdump:   $(command -v mitmdump)"
mitmdump --version | head -4
echo "python3:    $(python3 --version 2>&1)"
echo "openssl:    $(openssl version)"
echo "runtime:    $RUNTIME"
echo "CA:         $CA_CERT (generated on first start)"
echo

if command -v swiftc >/dev/null 2>&1; then
  "$ROOT/scripts/build-scproxy.sh" >/dev/null
  echo "scproxy:    $RUNTIME/router/bin/scproxy"
else
  warn "swiftc not found; System Proxy snapshot helper will be built at first takeover"
fi

if [[ "$DEV" -eq 1 ]]; then
  if command -v uv >/dev/null 2>&1; then
    uv venv "$ROOT/.venv"
    uv pip install --python "$ROOT/.venv/bin/python" 'pytest>=8'
    echo "dev venv:   $ROOT/.venv (run: .venv/bin/pytest -q)"
  else
    python3 -m venv "$ROOT/.venv"
    "$ROOT/.venv/bin/pip" install --upgrade pip >/dev/null
    "$ROOT/.venv/bin/pip" install 'pytest>=8'
    echo "dev venv:   $ROOT/.venv (run: .venv/bin/pytest -q)"
  fi
fi

ext="$(system_extension_state)"
if [[ "$ext" == *"activated enabled"* ]]; then
  echo "System Extension: already approved"
  echo "  $ext"
elif [[ "$ext" == *"waiting for user"* ]]; then
  cat <<EOF
System Extension: waiting for user approval
  $ext

Open System Settings > General > Login Items & Extensions > Network Extensions
and enable "Mitmproxy Redirector" (may appear as "network-extension").
EOF
else
  cat <<EOF
System Extension: not installed yet

The first local-capture start uses the official mitmproxy Redirector:
  /Applications/Mitmproxy Redirector.app
  org.mitmproxy.macos-redirector.network-extension

macOS will ask you to approve it in:
  System Settings > General > Login Items & Extensions > Network Extensions

The official app is signed by the mitmproxy project (Team ID S8XHQB96PW),
notarized by Apple, and is installed by mitmproxy_rs.  This MVP does not
re-sign it or bypass the approval.
EOF
fi

cat <<EOF

Next:
  1. ./scripts/start.sh --pid <target-pid>      # transparent local capture
     or ./scripts/start.sh --name claude
  2. For curl: pass --cacert "$CA_CERT"
     For Node agents: export NODE_EXTRA_CA_CERTS="$CA_CERT"
     For Rust agents: export SSL_CERT_FILE="$CA_CERT"
     Optional user-scope keychain trust: ./scripts/trust-ca.sh --yes
  3. ./scripts/status.sh
  4. ./scripts/stop.sh

No system proxy, Clash config, VPN or certificate is modified by this script.
EOF
