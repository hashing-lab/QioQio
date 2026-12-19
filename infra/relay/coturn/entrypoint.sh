#!/bin/sh
set -eu

: "${DOMAIN:?DOMAIN is required}"
: "${EXTERNAL_IP:?EXTERNAL_IP is required}"
: "${COTURN_AUTH_SECRET:?COTURN_AUTH_SECRET is required}"
STUN_PORT="${STUN_PORT:-3479}"
TURNS_PORT="${TURNS_PORT:-5349}"
MIN_PORT="${MIN_PORT:-49250}"
MAX_PORT="${MAX_PORT:-49350}"

mkdir -p /run/coturn-certs
if [ ! -f /certs/fullchain.pem ] || [ ! -f /certs/privkey.pem ]; then
  echo "[qioqio-coturn] ERROR: missing /certs/fullchain.pem or /certs/privkey.pem" >&2
  exit 1
fi
cp /certs/fullchain.pem /run/coturn-certs/fullchain.pem
cp /certs/privkey.pem /run/coturn-certs/privkey.pem
chmod 644 /run/coturn-certs/fullchain.pem
chmod 600 /run/coturn-certs/privkey.pem

sed \
  -e "s|__DOMAIN__|${DOMAIN}|g" \
  -e "s|__EXTERNAL_IP__|${EXTERNAL_IP}|g" \
  -e "s|__COTURN_AUTH_SECRET__|${COTURN_AUTH_SECRET}|g" \
  -e "s|__STUN_PORT__|${STUN_PORT}|g" \
  -e "s|__TURNS_PORT__|${TURNS_PORT}|g" \
  -e "s|__MIN_PORT__|${MIN_PORT}|g" \
  -e "s|__MAX_PORT__|${MAX_PORT}|g" \
  /etc/qioqio-coturn/turnserver.conf.tmpl > /tmp/turnserver.conf

echo "[qioqio-coturn] Starting coturn for ${DOMAIN} (STUN/TURN :${STUN_PORT}, TURNS :${TURNS_PORT}, UDP ${MIN_PORT}-${MAX_PORT})"
exec turnserver -c /tmp/turnserver.conf
