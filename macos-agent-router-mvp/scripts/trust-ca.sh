#!/usr/bin/env bash
# Explicitly trust the project-local CA in the *login* keychain (user scope).
# This is opt-in; it never installs a system-wide root certificate silently.
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib.sh"

ASSUME_YES=0
[[ "${1:-}" == "--yes" ]] && ASSUME_YES=1

[[ -s "$CA_CERT" ]] || "$ROOT/scripts/gen-ca.sh" >/dev/null
[[ -s "$CA_CERT" ]] || die "CA certificate not found: $CA_CERT"

echo "Project-local CA:"
openssl x509 -in "$CA_CERT" -noout -subject -fingerprint -sha256

cat <<EOF

This CA is used only by the local mitmproxy capture process.  Trusting it in
the login keychain allows GUI/agent processes that use the macOS trust store to
accept the intercepted TLS connection.  It is not a system-wide install and
does not affect other users.

The explicit command is:
  security add-trusted-cert -r trustRoot \\
    -k "$HOME/Library/Keychains/login.keychain-db" "$CA_CERT"

EOF

if [[ "$ASSUME_YES" -ne 1 ]]; then
  echo "Refusing to modify the keychain without --yes."
  echo "Re-run: ./scripts/trust-ca.sh --yes"
  exit 0
fi

if security find-certificate -c "Agent Router MVP CA" "$HOME/Library/Keychains/login.keychain-db" >/dev/null 2>&1; then
  echo "A certificate with CN 'Agent Router MVP CA' is already present in the login keychain."
  echo "Use ./scripts/untrust-ca.sh first if you want to replace it."
  exit 0
fi

security add-trusted-cert -r trustRoot \
  -k "$HOME/Library/Keychains/login.keychain-db" "$CA_CERT"
echo "Trusted in login keychain.  Remove with: ./scripts/untrust-ca.sh --yes"
