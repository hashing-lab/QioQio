#!/usr/bin/env bash
# 安装/升级 QioQio Daemon（Rust 原生 binary；Stage 9 Rust 迁移版）。
#
# 默认 dry-run：只打印安装计划，不写任何文件。
# 真实操作必须显式传 --apply（--yes 作为旧名兼容别名）。
#
# 安装内容（只新增/替换属于 QioQio 的文件）：
#   1) Rust binary  → ~/.local/share/qioqio/bin/qioqio-daemon   （0700 目录、0755 binary；
#      该目录与 install-cli-shim.sh 的 QioQio 专属 bin 约定一致，全仓统一引用）
#   2) LaunchAgent plist → ~/Library/LaunchAgents/com.qioqio.daemon.plist
#      （渲染自 packaging/launchd/com.qioqio.daemon.plist.template；
#       ProgramArguments 恒 services-only：不含 --takeover；
#       KeepAlive={SuccessfulExit:false} 保留）
#
# 升级安全：绝不改写 ~/Library/Application Support/QioQio/ 下任何既有文件
# （config.json / settings.json / providers.json / config/ 策略 / runtime/ CA 与
#  journal 原样保留；config schema 迁移由 daemon 启动时自动完成——
#  crates/qioqio-daemon/src/config.rs load_migrating，损坏文件隔离不删除）。
# plist 被外部修改 → CONFLICT 拒绝；我们装过但与本模板渲染不一致 → 需 --upgrade。
#
# 用法：
#   ./packaging/install-daemon.sh                 # 打印计划（dry-run）
#   ./packaging/install-daemon.sh --apply         # 安装 binary + plist 并启动
#   ./packaging/install-daemon.sh --apply --build --upgrade # 从当前源码重新 release 构建并升级 LaunchAgent
#   ./packaging/install-daemon.sh --apply --no-start        # 安装但不 launchctl
#   ./packaging/install-daemon.sh --apply --upgrade         # 允许替换我们装过但漂移的 plist
#   ./packaging/install-daemon.sh --binary /path/to/qioqio-daemon
#   ./packaging/install-daemon.sh --daemon-dir DIR          # 覆盖安装目录（测试隔离用）
#
# 退出码：0 成功；1 冲突/环境错误；2 用法错误。
set -euo pipefail

LABEL="com.qioqio.daemon"
LAUNCH_AGENTS="$HOME/Library/LaunchAgents"
PLIST_OUT="$LAUNCH_AGENTS/$LABEL.plist"
MANAGED_MARKER="installed-by=packaging/install-daemon.sh"

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# v0.8 合并布局：gateway/ 不再是独立工作区，cargo 向上解析到仓库根工作区；
# daemon 可执行文件统一为 qioqiod（crates/daemon 仅是 lib）
WORKSPACE_ROOT="$(cd "$REPO_ROOT/.." && pwd)"
TEMPLATE="$REPO_ROOT/packaging/launchd/com.qioqio.daemon.plist.template"
SCPROXY_SRC="$REPO_ROOT/crates/qioqio-platform/resources/scproxy.swift"
APP_DIR="${QIOQIO_HOME:-$HOME/Library/Application Support/QioQio}"
LOG_DIR="$APP_DIR/runtime/router/logs"
# 稳定安装位置（全仓唯一约定；改动需同步 build-release.sh / uninstall-daemon.sh / 文档）
DAEMON_DIR="${QIOQIO_DAEMON_DIR_OVERRIDE:-$HOME/.local/share/qioqio/bin}"
DAEMON_BIN="$DAEMON_DIR/qioqio-daemon"

APPLY=0; NO_START=0; UPGRADE=0; BUILD=0
BINARY_SRC="${QIOQIO_DAEMON_BIN:-}"
while [[ $# -gt 0 ]]; do
  case "$1" in
    --apply|--yes) APPLY=1; shift ;;
    --no-start) NO_START=1; shift ;;
    --upgrade) UPGRADE=1; shift ;;
    --build) BUILD=1; shift ;;
    --binary) BINARY_SRC="$2"; shift 2 ;;
    --daemon-dir) DAEMON_DIR="$2"; DAEMON_BIN="$2/qioqio-daemon"; shift 2 ;;
    -h|--help) sed -n '2,33p' "$0"; exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

die() { echo "ERROR: $*" >&2; exit 1; }

# --- 环境检测 ---
[[ "$(uname)" == "Darwin" ]] || die "launchd is macOS-only"
[[ -f "$TEMPLATE" ]] || die "template not found: $TEMPLATE"

if [[ "$BUILD" -eq 1 ]]; then
  echo "== building release qioqiod (daemon binary) =="
  (cd "$WORKSPACE_ROOT" && RUSTC_WRAPPER= cargo build --release -p qioqiod --offline)
  BINARY_SRC="$WORKSPACE_ROOT/target/release/qioqiod"
fi

# --- 定位待安装的 Rust binary ---
# 搜索顺序：--binary / QIOQIO_DAEMON_BIN → workspace release → workspace debug。
if [[ -z "$BINARY_SRC" ]]; then
  for candidate in "$WORKSPACE_ROOT/target/release/qioqiod" \
                   "$WORKSPACE_ROOT/target/debug/qioqiod"; do
    if [[ -x "$candidate" ]]; then BINARY_SRC="$candidate"; break; fi
  done
fi
[[ -n "$BINARY_SRC" ]] || die "no qioqiod (daemon) binary found; build first:
  cargo build --release -p qioqiod
or pass --binary /path/to/qioqiod"
[[ -x "$BINARY_SRC" ]] || die "--binary is not executable: $BINARY_SRC"
# 拒绝把 Python 归档目录里的东西当 daemon（红线：release 不含 Python）
case "$(file -b "$BINARY_SRC" 2>/dev/null || echo '?')" in
  *"Mach-O"*) : ;;
  *script*|*Python*) die "refusing to install non-Mach-O file as daemon: $BINARY_SRC" ;;
esac

SRC_SHA="$(shasum -a 256 "$BINARY_SRC" | awk '{print $1}')"
SRC_VER="$("$BINARY_SRC" --version 2>/dev/null || echo 'version: unknown')"

echo "== install plan: $LABEL (Rust daemon) =="
echo "   binary src : $BINARY_SRC"
echo "   $(echo "$SRC_VER" | head -1)"
echo "   sha256     : $SRC_SHA"
echo "   binary dst : $DAEMON_BIN"
echo "   app support: $APP_DIR"
echo "   plist out  : $PLIST_OUT"
echo "   mode       : $([[ $APPLY -eq 1 ]] && echo APPLY || echo DRY-RUN)$([[ $UPGRADE -eq 1 ]] && echo ' +UPGRADE')"

render_plist() {
  sed -e "s|@DAEMON_BIN@|$DAEMON_BIN|g" \
      -e "s|@QIOQIO_APP_DIR@|$APP_DIR|g" \
      -e "s|@LOG_DIR@|$LOG_DIR|g" \
      -e "s|RENDERED-MARKER|$MANAGED_MARKER|g" \
      "$TEMPLATE"
}

# --- 冲突检测：外部创建/修改过的 plist 不覆盖 ---
PLIST_ACTION="create"
CONFLICT=0
if [[ -f "$PLIST_OUT" ]]; then
  if ! grep -q "$MANAGED_MARKER" "$PLIST_OUT"; then
    echo
    echo "CONFLICT: $PLIST_OUT exists and was NOT created by this installer."
    echo "  按安全规则不覆盖。请先人工确认："
    echo "    plutil -p '$PLIST_OUT'"
    echo "  确认安全后手动删除该文件再重跑本脚本。"
    CONFLICT=1
  elif ! diff -q <(render_plist) "$PLIST_OUT" >/dev/null 2>&1; then
    # 我们创建过、但内容与当前模板渲染不一致 = 升级场景
    if [[ "$UPGRADE" -eq 1 ]]; then
      PLIST_ACTION="upgrade"
    else
      echo
      echo "CONFLICT: $PLIST_OUT was installed by us but differs from the current"
      echo "  template（升级改动）。如确认要升级，重跑并显式加 --upgrade："
      echo "    ./packaging/install-daemon.sh --apply --upgrade"
      echo "  （--upgrade 会先把旧 plist 备份为 <name>.plist.bak-<ts>）"
      CONFLICT=1
    fi
  else
    PLIST_ACTION="unchanged"
  fi
fi
if [[ "$CONFLICT" -eq 1 ]]; then
  echo "ABORT: 遇冲突，未做任何修改。" >&2
  exit 1
fi
echo "   plist      : $PLIST_ACTION"

# --- 升级保留声明（这些文件本脚本永不触碰）---
echo
echo "-- user data preserved (never touched by this script) --"
for f in "$APP_DIR/config.json" "$APP_DIR/settings.json" "$APP_DIR/providers.json"; do
  [[ -f "$f" ]] && echo "   KEEP $(basename "$f") ($(stat -f '%Sp' "$f"))"
done
for d in "$APP_DIR/config" "$APP_DIR/runtime"; do
  [[ -d "$d" ]] && echo "   KEEP dir ${d#$APP_DIR/}/（策略存储 / 运行时与 CA / journal）"
done
if [[ -d "$APP_DIR" ]]; then
  echo "   (Provider Key 只在 macOS Keychain 服务 QioQio.ProviderKeys，不受影响)"
fi

if [[ "$APPLY" -ne 1 ]]; then
  echo
  echo "DRY-RUN complete. Re-run with --apply to install. No files were written."
  exit 0
fi

# --- 1) 安装 binary（原子替换；旧 binary 留单份滚动备份）---
mkdir -p "$DAEMON_DIR"
chmod 700 "$DAEMON_DIR"
if [[ -e "$DAEMON_BIN" ]]; then
  TS="$(date +%Y%m%d-%H%M%S)"
  cp -p "$DAEMON_BIN" "$DAEMON_BIN.bak-$TS"
  echo "binary backup: $DAEMON_BIN.bak-$TS"
fi
TMP_BIN="$DAEMON_DIR/.qioqio-daemon.tmp-$$"
cp "$BINARY_SRC" "$TMP_BIN"
chmod 755 "$TMP_BIN"
mv -f "$TMP_BIN" "$DAEMON_BIN"
echo "installed binary: $DAEMON_BIN ($SRC_VER)"

if [[ -f "$SCPROXY_SRC" ]] && command -v swiftc >/dev/null 2>&1; then
  SCPROXY_DST="$DAEMON_DIR/scproxy"
  SCPROXY_TMP="$DAEMON_DIR/.scproxy.tmp-$$"
  if swiftc -O "$SCPROXY_SRC" -o "$SCPROXY_TMP"; then
    chmod 755 "$SCPROXY_TMP"
    mv -f "$SCPROXY_TMP" "$SCPROXY_DST"
    echo "compiled sibling scproxy helper: $SCPROXY_DST"
  else
    rm -f "$SCPROXY_TMP"
    echo "WARN: failed to pre-compile sibling scproxy helper; daemon will compile on demand if takeover is requested" >&2
  fi
fi

# --- 2) 渲染 + 安装 plist ---
mkdir -p "$LAUNCH_AGENTS"
if [[ "$PLIST_ACTION" == "upgrade" ]]; then
  TS="$(date +%Y%m%d-%H%M%S)"
  cp -p "$PLIST_OUT" "$PLIST_OUT.bak-$TS"
  echo "plist backup: $PLIST_OUT.bak-$TS"
fi
# WorkingDirectory / StandardOutPath 目录先就位（launchd 要求存在）
mkdir -p "$APP_DIR" "$LOG_DIR"
chmod 700 "$APP_DIR"
render_plist > "$PLIST_OUT"
plutil -lint "$PLIST_OUT" >/dev/null || die "rendered plist failed plutil -lint"
chmod 644 "$PLIST_OUT"
echo "installed: $PLIST_OUT"

# --- 3) 后续人工步骤提示（本脚本不代跑）---
echo
echo "next steps (manual, in order):"
echo "  1. $DAEMON_BIN ca init    # 本地生成 CA（0600；MITM 需要后才可开 HTTPS 检查）"

if [[ "$NO_START" -eq 1 ]]; then
  echo "  2. launchctl bootstrap gui/\$(id -u) '$PLIST_OUT'"
  exit 0
fi

# --- 4) 停止任何未受 LaunchAgent 托管却占用 Control API 端口的旧 qioqio-daemon ---
CONTROL_PORT="$(sed -n 's/.*"control"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$APP_DIR/config.json" 2>/dev/null | head -n 1 || true)"
[[ -n "$CONTROL_PORT" ]] || CONTROL_PORT=18082

stop_unmanaged_control_holder() {
  local holders pid cmd token_file token
  command -v lsof >/dev/null 2>&1 || return 0
  holders="$(lsof -nP -t -iTCP:"$CONTROL_PORT" -sTCP:LISTEN 2>/dev/null || true)"
  [[ -n "$holders" ]] || return 0
  token_file="$APP_DIR/runtime/router/state/control-api-token"
  for pid in $holders; do
    cmd="$(ps -p "$pid" -o command= 2>/dev/null || true)"
    case "$cmd" in
      *qioqio-daemon*)
        echo "stopping existing qioqio-daemon on control port $CONTROL_PORT (pid $pid)"
        if [[ -f "$token_file" ]]; then
          token="$(head -c 256 "$token_file" 2>/dev/null || true)"
          /usr/bin/curl --max-time 5 -fsS -o /dev/null \
            -X POST -H "Authorization: Bearer $token" -H "Content-Type: application/json" \
            --data '{}' "http://127.0.0.1:${CONTROL_PORT}/api/shutdown" >/dev/null 2>&1 || true
        fi
        for _ in $(seq 1 20); do
          kill -0 "$pid" 2>/dev/null || break
          sleep 0.25
        done
        if kill -0 "$pid" 2>/dev/null; then
          kill -TERM "$pid" 2>/dev/null || true
          for _ in $(seq 1 12); do
            kill -0 "$pid" 2>/dev/null || break
            sleep 0.25
          done
        fi
        ;;
      *)
        die "port $CONTROL_PORT is held by non-qioqio process (pid $pid: $cmd)"
        ;;
    esac
  done
}

# --- 5) 加载并验证新版本 LaunchAgent（gui 域，无需 root）---
UID_="$(id -u)"
if launchctl print "gui/$UID_/$LABEL" >/dev/null 2>&1; then
  launchctl bootout "gui/$UID_/$LABEL" >/dev/null 2>&1 || true
  for _ in $(seq 1 12); do
    launchctl print "gui/$UID_/$LABEL" >/dev/null 2>&1 || break
    sleep 0.25
  done
fi
stop_unmanaged_control_holder
launchctl bootstrap "gui/$UID_" "$PLIST_OUT"
launchctl kickstart -k "gui/$UID_/$LABEL"
echo "bootstrapped and kickstarted: gui/$UID_/$LABEL"

# 兼容两种版本输出：旧 "qioqio-daemon 0.1.0+sha.release (...)" 与新 "qioqiod 0.8.0"；
# buildId 形如 "<version>+<sha>.<profile>"，故按前缀匹配（不闭合引号）
EXPECTED_BUILD_ID="$(printf '%s' "$SRC_VER" | awk 'NR==1{print $2}')"
EXPECTED_REV="$(printf '%s' "$SRC_VER" | sed -n 's/.*(api-rev \([0-9][0-9]*\)).*/\1/p')"
HEALTH_URL="http://127.0.0.1:${CONTROL_PORT}/api/health"
HEALTH_BODY=""
for _ in $(seq 1 30); do
  if HEALTH_BODY="$(/usr/bin/curl -fsS --max-time 2 "$HEALTH_URL" 2>/dev/null)"; then
    break
  fi
  sleep 0.5
done
[[ -n "$HEALTH_BODY" ]] || die "launchd job started but $HEALTH_URL did not become reachable; check $LOG_DIR/daemon.launchd.err.log"
if [[ -n "$EXPECTED_BUILD_ID" ]] && ! printf '%s' "$HEALTH_BODY" | grep -q "\"buildId\":\"$EXPECTED_BUILD_ID"; then
  if ! printf '%s' "$HEALTH_BODY" | grep -q "\"buildId\"[[:space:]]*:[[:space:]]*\"$EXPECTED_BUILD_ID"; then
    die "running daemon buildId does not match installed $EXPECTED_BUILD_ID: $HEALTH_BODY"
  fi
fi
if [[ -n "$EXPECTED_REV" ]] && ! printf '%s' "$HEALTH_BODY" | grep -q "\"apiRevision\"[[:space:]]*:[[:space:]]*$EXPECTED_REV"; then
  die "running daemon apiRevision does not match installed $EXPECTED_REV: $HEALTH_BODY"
fi
echo "verified health: $HEALTH_BODY"

echo
echo "verify: launchctl print gui/$UID_/$LABEL"
echo "        curl -s $HEALTH_URL   # 仅 health 免 token"
