#!/usr/bin/env bash
# Generate a project-local mitmproxy CA with a distinct CN.
# Using a project-local CA avoids touching an existing ~/.mitmproxy CA.
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib.sh"

OPENSSL_BIN="${OPENSSL:-openssl}"
require_cmd "$OPENSSL_BIN"

if [[ -s "$CA_BUNDLE" && -s "$CA_CERT" ]]; then
  echo "CA already exists:"
  echo "  bundle: $CA_BUNDLE"
  echo "  cert:   $CA_CERT"
  "$OPENSSL_BIN" x509 -in "$CA_CERT" -noout -subject -fingerprint -sha256
  exit 0
fi

mkdir -p "$CONF"
chmod 700 "$CONF" || true

CONFIG="$(mktemp "$CONF/.openssl-ca.XXXXXX")"
KEY="$(mktemp "$CONF/.ca-key.XXXXXX")"
CRT="$(mktemp "$CONF/.ca-cert.XXXXXX")"
trap 'rm -f "$CONFIG" "$KEY" "$CRT"' EXIT

cat > "$CONFIG" <<'EOF'
[req]
prompt = no
distinguished_name = dn
x509_extensions = v3_ca

[dn]
O = Agent Router MVP
CN = Agent Router MVP CA

[v3_ca]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign,cRLSign
subjectKeyIdentifier = hash
EOF

"$OPENSSL_BIN" req -x509 -newkey rsa:2048 -sha256 -days 365 -nodes \
  -keyout "$KEY" -out "$CRT" -config "$CONFIG" >/dev/null 2>&1

cat "$KEY" "$CRT" > "$CA_BUNDLE"
cp "$CRT" "$CA_CERT"
cp "$CRT" "$CONF/mitmproxy-ca-cert.cer"
chmod 600 "$CA_BUNDLE" "$KEY"
chmod 644 "$CA_CERT" "$CONF/mitmproxy-ca-cert.cer"

echo "Generated project-local CA:"
echo "  bundle: $CA_BUNDLE"
echo "  cert:   $CA_CERT"
"$OPENSSL_BIN" x509 -in "$CA_CERT" -noout -subject -fingerprint -sha256
