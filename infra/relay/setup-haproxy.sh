#!/usr/bin/env bash
# Idempotently configures HAProxy HTTPS/WSS reverse proxy + Certbot renewal deploy hook
# for QioQio Remote (`qioqio-remote.hashing.cn` -> `127.0.0.1:9443`).
set -euo pipefail

DOMAIN="${1:-qioqio-remote.hashing.cn}"
RELAY_PORT="${2:-9443}"
PEM="/etc/haproxy/certs/${DOMAIN}.pem"
LE_DIR="/etc/letsencrypt/live/${DOMAIN}"

# 1. Build combined HAProxy PEM
cat "${LE_DIR}/fullchain.pem" "${LE_DIR}/privkey.pem" > "${PEM}"
chmod 600 "${PEM}"

# 2. Install certbot auto-renewal deploy hook (syncs BOTH HAProxy & coturn container)
cat > /etc/letsencrypt/renewal-hooks/deploy/qioqio-remote.sh <<HOOK
#!/bin/bash
set -euo pipefail
DOMAIN="${DOMAIN}"
LE_DIR="/etc/letsencrypt/live/\${DOMAIN}"
cat "\${LE_DIR}/fullchain.pem" "\${LE_DIR}/privkey.pem" > "/etc/haproxy/certs/\${DOMAIN}.pem"
chmod 600 "/etc/haproxy/certs/\${DOMAIN}.pem"
systemctl reload haproxy
if [ -d /opt/qioqio-remote/certs ]; then
  cp -L "\${LE_DIR}/fullchain.pem" /opt/qioqio-remote/certs/fullchain.pem
  cp -L "\${LE_DIR}/privkey.pem" /opt/qioqio-remote/certs/privkey.pem
  chmod 644 /opt/qioqio-remote/certs/fullchain.pem
  chmod 600 /opt/qioqio-remote/certs/privkey.pem
  docker restart qioqio-coturn >/dev/null 2>&1 || true
fi
HOOK
chmod 755 /etc/letsencrypt/renewal-hooks/deploy/qioqio-remote.sh

# 3. Backup & idempotently update /etc/haproxy/haproxy.cfg
cp -n /etc/haproxy/haproxy.cfg /etc/haproxy/haproxy.cfg.bak-qioqio || true
DOMAIN="${DOMAIN}" RELAY_PORT="${RELAY_PORT}" python3 - <<'PY'
import os, pathlib

domain = os.environ["DOMAIN"]
port = os.environ["RELAY_PORT"]
cfg_path = pathlib.Path("/etc/haproxy/haproxy.cfg")
text = cfg_path.read_text()
pem = f"/etc/haproxy/certs/{domain}.pem"

lines = text.splitlines(keepends=True)
out = []
in_https = False
for line in lines:
    if line.strip().startswith("frontend www-https") and "8443" not in line:
        in_https = True
    elif line.strip().startswith(("frontend ", "backend ")):
        in_https = False
    if in_https and "bind *:443 ssl " in line and pem not in line:
        if " alpn " in line:
            line = line.replace(" alpn ", f" crt {pem} alpn ", 1)
        else:
            line = line.rstrip("\n") + f" crt {pem}\n"
    out.append(line)
text = "".join(out)

if "# QIOQIO-REMOTE-ROUTING-BEGIN" not in text:
    routing_block = (
        "    # QIOQIO-REMOTE-ROUTING-BEGIN\n"
        f"    acl qioqio_remote_host hdr(host) -i {domain}\n"
        "    use_backend qioqio_remote_backend if qioqio_remote_host\n"
        "    # QIOQIO-REMOTE-ROUTING-END\n"
    )
    text = text.replace(
        "    default_backend cotaya_backend\n",
        routing_block + "    default_backend cotaya_backend\n",
        1,
    )

if "# QIOQIO-REMOTE-BACKEND-BEGIN" not in text:
    backend_block = (
        "\n# QIOQIO-REMOTE-BACKEND-BEGIN\n"
        "backend qioqio_remote_backend\n"
        "    option http-keep-alive\n"
        "    timeout server 300s\n"
        "    timeout tunnel 1h\n"
        f"    server qioqio_relay 127.0.0.1:{port} check\n"
        "# QIOQIO-REMOTE-BACKEND-END\n"
    )
    text = text.rstrip() + "\n" + backend_block

cfg_path.write_text(text)
PY

if ! haproxy -c -f /etc/haproxy/haproxy.cfg; then
  cp /etc/haproxy/haproxy.cfg.bak-qioqio /etc/haproxy/haproxy.cfg
  echo "HAProxy validation failed; restored backup!" >&2
  exit 1
fi
systemctl reload haproxy
echo "HAProxy validated and reloaded cleanly for ${DOMAIN} -> 127.0.0.1:${RELAY_PORT}!"
