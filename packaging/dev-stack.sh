#!/usr/bin/env bash
# UI 开发栈辅助（Stage 9）。tauri.conf.json 的 beforeDevCommand 恒为 `pnpm dev`
# （只启动 Vite，绝不自动 cargo run -p qioqio-daemon）；需要 daemon 的 UI 开发
# 用本脚本单独拉起，规则：
#
#   **先检测 daemon health：已运行就绝不 build/run。**
#
#   - health 探测：GET http://127.0.0.1:<control>/api/health（匿名端点）；
#   - 已有 daemon（launchd 生产实例或上一轮 dev 实例）健康 → 只报告，退出 0，
#     不构建、不启动、不停别人的进程；
#   - 未运行才：按需 cargo build → 在**隔离** QIOQIO_HOME（<repo>/.runtime-dev，
#     内存 Keychain）启动 dev daemon。恒 services-only（不传 --takeover），
#     绑 127.0.0.1 契约默认端口；绝不触碰系统代理、真实 Keychain、真实 CA。
#
# 用法：
#   ./packaging/dev-stack.sh start    # health 门 → 按需 build+start（默认）
#   ./packaging/dev-stack.sh stop     # 优雅停止本脚本启动的 dev daemon
#   ./packaging/dev-stack.sh status   # 只打印 health 现状
#
# dev daemon 就绪后，另开终端运行 UI：
#   export QIOQIO_APP_SUPPORT="$PWD/.runtime-dev"
#   pnpm -C app tauri dev
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEV_HOME="$REPO_ROOT/.runtime-dev"
CONTROL_PORT="${QIOQIO_DEV_CONTROL_PORT:-18082}"
HEALTH_URL="http://127.0.0.1:${CONTROL_PORT}/api/health"
PID_FILE="$DEV_HOME/dev-daemon.pid"

die() { echo "ERROR: $*" >&2; exit 1; }

# 只读探测；curl 失败/超时一律视为「无 daemon」。
health_ok() {
  curl -fsS --max-time 3 "$HEALTH_URL" 2>/dev/null >/dev/null
}

health_payload() {
  curl -fsS --max-time 3 "$HEALTH_URL" 2>/dev/null || echo "(no daemon on control port $CONTROL_PORT)"
}

daemon_bin() {
  for candidate in "$REPO_ROOT/target/release/qioqio-daemon" \
                   "$REPO_ROOT/target/debug/qioqio-daemon"; do
    [[ -x "$candidate" ]] && { echo "$candidate"; return 0; }
  done
  return 1
}

cmd_status() {
  echo "== daemon health gate =="
  echo "   probe: GET $HEALTH_URL"
  if health_ok; then
    echo "   result: HEALTHY（已有 daemon 在跑）"
    health_payload | sed 's/^/   /'
    return 0
  fi
  echo "   result: no healthy daemon on 127.0.0.1:$CONTROL_PORT"
  return 1
}

cmd_start() {
  echo "== daemon health gate（已运行就不 build/run）=="
  echo "   probe: GET $HEALTH_URL"
  if health_ok; then
    echo "   daemon already healthy — 不构建、不启动、不动现有进程。"
    health_payload | sed 's/^/   /'
    echo
    echo "   UI 开发：export QIOQIO_APP_SUPPORT=\"<该 daemon 的 QioQio home>\" && pnpm -C app tauri dev"
    exit 0
  fi

  BIN="$(daemon_bin)" || {
    echo "== building daemon (cargo build --release -p qioqio-daemon) =="
    (cd "$REPO_ROOT" && cargo build --release -p qioqio-daemon)
    BIN="$(daemon_bin)" || die "daemon binary still missing after build"
  }
  echo "   binary: $BIN"

  mkdir -p "$DEV_HOME"
  chmod 700 "$DEV_HOME"
  # 隔离启动：QIOQIO_HOME 指向仓库内 dev 目录 + 内存 Keychain + 默认契约端口
  # （services-only，不传 --takeover）。stdout/stderr 只含元数据日志。
  echo "== starting dev daemon (isolated home: $DEV_HOME) =="
  nohup env QIOQIO_HOME="$DEV_HOME" "$BIN" serve --insecure-test-keychain \
    >> "$DEV_HOME/dev-daemon.log" 2>&1 &
  PID=$!
  echo "$PID" > "$PID_FILE"

  # 就绪等待（最多 15s；就绪判据 = health 探测通过）
  for _ in $(seq 1 30); do
    if health_ok; then
      echo "   dev daemon ready (pid $PID)"
      echo
      echo "== dev stack up =="
      echo "   health : curl -s $HEALTH_URL"
      echo "   token  : $DEV_HOME/runtime/router/state/control-api-token (0600，勿打印)"
      echo "   stop   : ./packaging/dev-stack.sh stop"
      echo
      echo "   UI 开发（另开终端）："
      echo "     export QIOQIO_APP_SUPPORT=\"$DEV_HOME\""
      echo "     pnpm -C app tauri dev"
      echo
      echo "   注意：tauri.conf.json beforeDevCommand 恒为 pnpm dev（只起 Vite）；"
      echo "   dev daemon 恒 services-only，绝不自动接管系统代理。"
      exit 0
    fi
    if ! kill -0 "$PID" 2>/dev/null; then
      die "dev daemon exited during startup; log: $DEV_HOME/dev-daemon.log（tail 见下）
$(tail -n 20 "$DEV_HOME/dev-daemon.log" 2>/dev/null || true)"
    fi
    sleep 0.5
  done
  die "dev daemon not healthy after 15s; log: $DEV_HOME/dev-daemon.log"
}

cmd_stop() {
  echo "== stopping dev daemon =="
  if [[ -f "$PID_FILE" ]]; then
    PID="$(cat "$PID_FILE")"
    if kill -0 "$PID" 2>/dev/null; then
      # 优先优雅路径：Control API shutdown（token 只读不打印）。
      TOKEN_FILE="$DEV_HOME/runtime/router/state/control-api-token"
      if [[ -f "$TOKEN_FILE" ]]; then
        TOKEN="$(head -c 256 "$TOKEN_FILE" 2>/dev/null || true)"
        curl -fsS --max-time 10 -X POST \
          -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
          -d '{}' "http://127.0.0.1:${CONTROL_PORT}/api/shutdown" >/dev/null 2>&1 || true
      fi
      sleep 1
      kill "$PID" 2>/dev/null || true
      echo "   stopped pid $PID"
    else
      echo "   pid $PID not running"
    fi
    rm -f "$PID_FILE"
  else
    echo "   no pid file（本脚本没启动过 dev daemon；不会去停别的 daemon）"
  fi
}

case "${1:-start}" in
  start) cmd_start ;;
  stop) cmd_stop ;;
  status) cmd_status ;;
  -h|--help) sed -n '2,27p' "$0" ;;
  *) echo "unknown arg: $1（start|stop|status）" >&2; exit 2 ;;
esac
