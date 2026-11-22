#!/usr/bin/env bash
# Remove only the project-local CA (matched by SHA-1), never another mitmproxy CA.
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib.sh"

ASSUME_YES=0
[[ "${1:-}" == "--yes" ]] && ASSUME_YES=1

[[ -s "$CA_CERT" ]] || die "CA certificate not found: $CA_CERT"
SHA1="$(openssl x509 -in "$CA_CERT" -noout -fingerprint -sha1 | sed 's/^.*=//; s/://g' | tr 'A-F' 'a-f')"
[[ -n "$SHA1" ]] || die "could not compute CA SHA-1"

echo "Project-local CA SHA-1: $SHA1"
cat <<EOF

Explicit command:
  security delete-certificate -Z "$SHA1" "$HOME/Library/Keychains/login.keychain-db"

EOF

if [[ "$ASSUME_YES" -ne 1 ]]; then
  echo "Refusing to modify the keychain without --yes."
  exit 0
fi

if security delete-certificate -Z "$SHA1" "$HOME/Library/Keychains/login.keychain-db"; then
  echo "Removed project-local CA from the login keychain."
else
  echo "Certificate was not present in the login keychain (nothing to remove)."
fi
