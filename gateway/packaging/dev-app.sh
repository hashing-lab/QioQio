#!/usr/bin/env bash
# QioQio 原生 GPUI 桌面开发启动脚本（直连运行中的 qioqiod，无 Tauri/Vite）。
#
# 用法：
#   ./packaging/dev-app.sh start [--bg]
#   ./packaging/dev-app.sh stop
#   ./packaging/dev-app.sh status
set -euo pipefail

GATEWAY_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORKSPACE_ROOT="$(cd "$GATEWAY_ROOT/.." && pwd)"
PID_FILE="$WORKSPACE_ROOT/.dev-app.pid"
LOG_FILE="$WORKSPACE_ROOT/.dev-app.log"
DAEMON_HEALTH_URL="http://127.0.0.1:${QIOQIO_DEV_CONTROL_PORT:-18082}/api/health"

ACTION="start"
BG=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    start|stop|status) ACTION="$1"; shift ;;
    --bg) BG=1; shift ;;
    -h|--help) sed -n '2,8p' "$0"; exit 0 ;;
    *) echo "unknown arg: $1 (start [--bg] | stop | status)" >&2; exit 2 ;;
  esac
done

stop_existing_app() {
  pkill -x qioqio-desktop >/dev/null 2>&1 || true
  if [[ -f "$PID_FILE" ]]; then
    local old_pid
    old_pid="$(cat "$PID_FILE" 2>/dev/null || true)"
    if [[ -n "$old_pid" ]] && kill -0 "$old_pid" 2>/dev/null; then
      kill "$old_pid" >/dev/null 2>&1 || true
    fi
    rm -f "$PID_FILE"
  fi
}

cmd_status() {
  echo "== QioQio GPUI Desktop 状态 =="
  if curl -fsS --max-time 2 "$DAEMON_HEALTH_URL" >/dev/null 2>&1; then
    echo "   Daemon  : HEALTHY ($DAEMON_HEALTH_URL)"
  else
    echo "   Daemon  : NOT RUNNING"
  fi
  ps aux | grep -iE "qioqiod|qioqio-daemon|qioqio-desktop" | grep -v grep | sed 's/^/   /' || true
}

cmd_start() {
  stop_existing_app
  if [[ "$BG" -eq 1 ]]; then
    echo "== 后台启动 QioQio GPUI Desktop =="
    (cd "$WORKSPACE_ROOT" && nohup cargo run -p qioqio-desktop > "$LOG_FILE" 2>&1 < /dev/null &)
    echo "   日志: $LOG_FILE"
  else
    echo "== 前台启动 QioQio GPUI Desktop =="
    cd "$WORKSPACE_ROOT"
    exec cargo run -p qioqio-desktop
  fi
}

case "$ACTION" in
  start) cmd_start ;;
  stop) stop_existing_app ;;
  status) cmd_status ;;
esac
