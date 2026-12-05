#!/usr/bin/env bash
# QioQio 高频开发热更新启动脚本（Tauri Dev + Vite HMR，直连运行中的 Daemon）
#
# 用法：
#   ./packaging/dev-app.sh start [--bg]   # 关闭独立 QioQio.app 后启动 Tauri Dev 热更新窗口
#   ./packaging/dev-app.sh stop           # 停止通过本脚本启动的 Tauri Dev 与 Vite 进程
#   ./packaging/dev-app.sh status         # 查看热更新进程、Vite (:5173) 与 Daemon 状态
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
RUNTIME_DIR="${HOME}/Library/Application Support/QioQio/runtime/router/state"
PID_FILE="$REPO_ROOT/.dev-app.pid"
LOG_FILE="$REPO_ROOT/.dev-app.log"
VITE_URL="http://localhost:5173"
DAEMON_HEALTH_URL="http://127.0.0.1:${QIOQIO_DEV_CONTROL_PORT:-18082}/api/health"

ACTION="start"
BG=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    start|stop|status) ACTION="$1"; shift ;;
    --bg) BG=1; shift ;;
    -h|--help) sed -n '2,9p' "$0"; exit 0 ;;
    *) echo "unknown arg: $1 (start [--bg] | stop | status)" >&2; exit 2 ;;
  esac
done

ensure_daemon_or_warn() {
  if ! curl -fsS --max-time 2 "$DAEMON_HEALTH_URL" >/dev/null 2>&1; then
    echo "WARN: 未检测到运行中的 qioqio-daemon ($DAEMON_HEALTH_URL)；将先提示或建议运行 ./packaging/install-daemon.sh 或 ./packaging/dev-stack.sh start"
  fi
}

stop_existing_app() {
  osascript -e 'tell application id "com.qioqio.desktop" to quit' >/dev/null 2>&1 || true
  pkill -x qioqio-app >/dev/null 2>&1 || true
  if [[ -f "$PID_FILE" ]]; then
    local old_pid
    old_pid="$(cat "$PID_FILE" 2>/dev/null || true)"
    if [[ -n "$old_pid" ]] && kill -0 "$old_pid" 2>/dev/null; then
      kill "$old_pid" >/dev/null 2>&1 || true
      sleep 1
    fi
    rm -f "$PID_FILE"
  fi
  # 清理占住 5173 的残留 Vite 进程（仅限本仓库目录）
  local p5173
  p5173="$(lsof -tiTCP:5173 -sTCP:LISTEN 2>/dev/null || true)"
  if [[ -n "$p5173" ]]; then
    for pid in $p5173; do
      if ps -p "$pid" -o command= 2>/dev/null | grep -q "$REPO_ROOT/app"; then
        kill "$pid" >/dev/null 2>&1 || true
      fi
    done
  fi
  sleep 0.5
}

cmd_status() {
  echo "== QioQio 开发热更新状态 =="
  if curl -fsS --max-time 2 "$VITE_URL" >/dev/null 2>&1; then
    echo "   Vite HMR : RUNNING ($VITE_URL)"
  else
    echo "   Vite HMR : STOPPED"
  fi
  if curl -fsS --max-time 2 "$DAEMON_HEALTH_URL" >/dev/null 2>&1; then
    echo "   Daemon   : HEALTHY ($DAEMON_HEALTH_URL)"
  else
    echo "   Daemon   : NOT RUNNING"
  fi
  echo "   Processes:"
  ps aux | grep -iE "qioqio-(daemon|app)|vite" | grep -v grep | sed 's/^/     /' || true
}

cmd_stop() {
  echo "== 停止 QioQio 开发热更新 =="
  stop_existing_app
  echo "   已停止"
}

cmd_start() {
  ensure_daemon_or_warn
  stop_existing_app

  export CARGO_HOME="${CARGO_HOME:-/Volumes/data/cargo_home}"
  export CARGO_INCREMENTAL="${CARGO_INCREMENTAL:-0}"
  export RUSTC_WRAPPER=""
  export CARGO_NET_OFFLINE="${CARGO_NET_OFFLINE:-true}"
  export QIOQIO_APP_SUPPORT="${QIOQIO_APP_SUPPORT:-${HOME}/Library/Application Support/QioQio}"

  if [[ "$BG" -eq 1 ]]; then
    echo "== 后台启动 QioQio Tauri Dev (Vite HMR: $VITE_URL) =="
    nohup pnpm --dir "$REPO_ROOT/app" tauri dev > "$LOG_FILE" 2>&1 < /dev/null &
    local pid=$!
    echo "$pid" > "$PID_FILE"
    for _ in $(seq 1 180); do
      if curl -fsS --max-time 1 "$VITE_URL" >/dev/null 2>&1 && pgrep -x qioqio-app >/dev/null 2>&1; then
        echo "   热更新已就绪: Vite $VITE_URL · qioqio-app PID $(pgrep -x qioqio-app | tr '\n' ' ')"
        echo "   日志: $LOG_FILE"
        exit 0
      fi
      if ! kill -0 "$pid" 2>/dev/null; then
        echo "ERROR: dev-app 启动提前退出，末尾日志：" >&2
        tail -n 30 "$LOG_FILE" >&2 || true
        exit 1
      fi
      sleep 1
    done
    echo "ERROR: 等待热更新超时，请查看 $LOG_FILE" >&2
    tail -n 30 "$LOG_FILE" >&2 || true
    exit 1
  else
    echo "== 前台启动 QioQio Tauri Dev (Vite HMR: $VITE_URL) =="
    exec pnpm --dir "$REPO_ROOT/app" tauri dev
  fi
}

case "$ACTION" in
  start) cmd_start ;;
  stop) cmd_stop ;;
  status) cmd_status ;;
esac
