#!/usr/bin/env bash
# Deploy QioQio E2EE Relay + coturn NAT Traversal stack to a Linux host behind HAProxy.
# Usage: ./infra/relay/deploy.sh ubuntu@124.221.46.142 qioqio-remote.hashing.cn 124.221.46.142
set -euo pipefail

REMOTE="${1:?usage: deploy.sh <user@host> <domain> <external_ip>}"
DOMAIN="${2:?usage: deploy.sh <user@host> <domain> <external_ip>}"
EXTERNAL_IP="${3:?usage: deploy.sh <user@host> <domain> <external_ip>}"
REMOTE_DIR="${REMOTE_DIR:-/opt/qioqio-remote}"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
BIN_PATH="${QIOQIO_RELAY_BIN:-${REPO_ROOT}/target/release/qioqio-relay}"
WEB_DIST="${QIOQIO_WEB_DIST:-${REPO_ROOT}/clients/apps/web/dist}"

if [ ! -x "${BIN_PATH}" ]; then
  echo "Missing release binary: ${BIN_PATH}" >&2
  echo "Build with: cargo build --release -p qioqio-daemon --bin qioqio-relay" >&2
  exit 1
fi
if [ ! -f "${WEB_DIST}/index.html" ]; then
  echo "Missing built Web dist: ${WEB_DIST}/index.html" >&2
  exit 1
fi

echo "[deploy] Preparing ${REMOTE}:${REMOTE_DIR} ..."
ssh "${REMOTE}" "sudo mkdir -p ${REMOTE_DIR}/bin ${REMOTE_DIR}/web-dist ${REMOTE_DIR}/coturn ${REMOTE_DIR}/certs && sudo chown -R \$(whoami):\$(whoami) ${REMOTE_DIR}"

echo "[deploy] Syncing compose, Dockerfiles, coturn config, binary, and web-dist ..."
scp "${SCRIPT_DIR}/docker-compose.yml" "${SCRIPT_DIR}/Dockerfile.prebuilt" "${SCRIPT_DIR}/Dockerfile.coturn" "${REMOTE}:${REMOTE_DIR}/"
scp "${SCRIPT_DIR}/coturn/turnserver.conf.tmpl" "${SCRIPT_DIR}/coturn/entrypoint.sh" "${REMOTE}:${REMOTE_DIR}/coturn/"
scp "${BIN_PATH}" "${REMOTE}:${REMOTE_DIR}/bin/qioqio-relay"
tar -C "${WEB_DIST}" -czf - . | ssh "${REMOTE}" "mkdir -p ${REMOTE_DIR}/web-dist && find ${REMOTE_DIR}/web-dist -mindepth 1 -delete && tar -C ${REMOTE_DIR}/web-dist -xzf -"

echo "[deploy] Syncing Let's Encrypt certs, generating .env if missing, and starting containers ..."
ssh "${REMOTE}" "set -euo pipefail
cd ${REMOTE_DIR}
if [ ! -f .env ]; then
  SECRET=\$(openssl rand -hex 32)
  cat > .env <<EOF
DOMAIN=${DOMAIN}
EXTERNAL_IP=${EXTERNAL_IP}
RELAY_PORT=9443
STUN_PORT=3479
TURNS_PORT=5349
MIN_PORT=49250
MAX_PORT=49350
TURN_TTL_SECS=600
COTURN_AUTH_SECRET=\${SECRET}
EOF
  chmod 600 .env
fi
sudo cp -L /etc/letsencrypt/live/${DOMAIN}/fullchain.pem ${REMOTE_DIR}/certs/fullchain.pem
sudo cp -L /etc/letsencrypt/live/${DOMAIN}/privkey.pem ${REMOTE_DIR}/certs/privkey.pem
sudo chmod 644 ${REMOTE_DIR}/certs/fullchain.pem
sudo chmod 600 ${REMOTE_DIR}/certs/privkey.pem
sudo docker compose up -d --build --force-recreate
sudo docker compose ps
"
