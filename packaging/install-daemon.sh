#!/usr/bin/env bash
# 安装 QioQio Daemon LaunchAgent（阶段 8 C 节）。
#
# 默认 dry-run：只打印安装计划，不写任何文件。
# 显式传 --yes 才真正安装。升级安全：绝不改写 ~/Library/Application
# Support/QioQio/ 下的任何既有文件（config.json/settings.json/providers.json
# 原样保留，迁移走 packaging/migrate-config.sh）。
#
# 用法：
#   ./packaging/install-daemon.sh            # 打印计划（dry-run）
#   ./packaging/install-daemon.sh --yes      # 安装并 launchctl bootstrap
#   ./packaging/install-daemon.sh --yes --no-start   # 安装但不启动
set -euo pipefail

LABEL="com.qioqio.daemon"
LAUNCH_AGENTS="$HOME/Library/LaunchAgents"
PLIST_OUT="$LAUNCH_AGENTS/$LABEL.plist"
MANAGED_MARKER="installed-by=packaging/install-daemon.sh"

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DAEMON_ROOT="$REPO_ROOT/macos-agent-router-mvp"
APP_DIR="$HOME/Library/Application Support/QioQio"
RUNTIME_DIR="$APP_DIR/runtime"
CONFIG_DIR="$APP_DIR/config"
LOG_DIR="$APP_DIR/logs"

ASSUME_YES=0
NO_START=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --yes) ASSUME_YES=1; shift ;;
    --no-start) NO_START=1; shift ;;
    -h|--help) sed -n '2,14p' "$0"; exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

die() { echo "ERROR: $*" >&2; exit 1; }

# --- 环境检测 ---
[[ "$(uname)" == "Darwin" ]] || die "launchd is macOS-only"
[[ -d "$DAEMON_ROOT/router" ]] || die "daemon code not found at $DAEMON_ROOT/router"

PYTHON_BIN=""
for candidate in "$DAEMON_ROOT/.venv/bin/python" \
                 "$(command -v python3 || true)" \
                 /opt/homebrew/bin/python3 /usr/bin/python3; do
  if [[ -n "$candidate" && -x "$candidate" ]]; then
    PYTHON_BIN="$(cd "$(dirname "$candidate")" && pwd)/python"
    break
  fi
done
[[ -n "$PYTHON_BIN" ]] || die "no python3 interpreter found"

echo "== install plan: $LABEL =="
echo "   python     : $PYTHON_BIN"
echo "   daemon root: $DAEMON_ROOT"
echo "   app support: $APP_DIR"
echo "   plist out  : $PLIST_OUT"
echo "   mode       : $([[ $ASSUME_YES -eq 1 ]] && echo APPLY || echo DRY-RUN)"

# --- 冲突检测：外部创建/修改过的 plist 不覆盖 ---
CONFLICT=0
if [[ -f "$PLIST_OUT" ]]; then
  if ! grep -q "$MANAGED_MARKER" "$PLIST_OUT"; then
    echo
    echo "CONFLICT: $PLIST_OUT exists and was NOT created by this installer."
    echo "  按安全规则不覆盖。请先人工确认："
    echo "    plutil -p '$PLIST_OUT'"
    echo "  确认安全后手动删除该文件再重跑本脚本。"
    CONFLICT=1
  elif ! diff -q \
      <(sed -e "s|@PYTHON_BIN@|$PYTHON_BIN|g" \
            -e "s|@QIOQIO_ROOT@|$DAEMON_ROOT|g" \
            -e "s|@QIOQIO_APP_DIR@|$APP_DIR|g" \
            -e "s|@RUNTIME_DIR@|$RUNTIME_DIR|g" \
            -e "s|@CONFIG_DIR@|$CONFIG_DIR|g" \
            -e "s|@LOG_DIR@|$LOG_DIR|g" \
            -e "s|RENDERED-MARKER|$MANAGED_MARKER|g" \
            "$REPO_ROOT/packaging/launchd/com.qioqio.daemon.plist.template") \
      "$PLIST_OUT" >/dev/null 2>&1; then
    # 我们创建过、但内容与当前模板渲染结果不一致 = 升级冲突
    echo
    echo "CONFLICT: $PLIST_OUT was installed by us but differs from the current"
    echo "  template (升级改动)。不覆盖；如需升级，人工比对后删除旧 plist 重跑。"
    CONFLICT=1
  fi
fi
if [[ "$CONFLICT" -eq 1 ]]; then
  echo "ABORT: 遇外部修改冲突，未做任何修改。" >&2
  exit 1
fi

# --- 升级保留声明 ---
echo
echo "-- user data preserved (never touched by this script) --"
for f in "$APP_DIR/config.json" "$APP_DIR/settings.json" "$APP_DIR/providers.json"; do
  if [[ -f "$f" ]]; then
    echo "   KEEP $(basename "$f") ($([[ -f $f ]] && stat -f '%Sp' "$f"))"
  fi
done
if [[ -d "$APP_DIR" ]]; then
  echo "   (Provider Key 只在 macOS Keychain，服务 QioQio.ProviderKeys，不受影响)"
fi

if [[ "$ASSUME_YES" -ne 1 ]]; then
  echo
  echo "DRY-RUN complete. Re-run with --yes to apply. No files were written."
  exit 0
fi

# --- 执行安装 ---
mkdir -p "$LAUNCH_AGENTS"
# 目录权限：app 目录 0700，内部目录 0700（不递归改既有文件权限）
for d in "$APP_DIR" "$RUNTIME_DIR" "$CONFIG_DIR" "$LOG_DIR"; do
  mkdir -p "$d"
  chmod 700 "$d"
done

# 渲染 plist（模板内含 RENDERED-MARKER 注释，供卸载/升级做归属判定）
sed -e "s|@PYTHON_BIN@|$PYTHON_BIN|g" \
    -e "s|@QIOQIO_ROOT@|$DAEMON_ROOT|g" \
    -e "s|@QIOQIO_APP_DIR@|$APP_DIR|g" \
    -e "s|@RUNTIME_DIR@|$RUNTIME_DIR|g" \
    -e "s|@CONFIG_DIR@|$CONFIG_DIR|g" \
    -e "s|@LOG_DIR@|$LOG_DIR|g" \
    "$REPO_ROOT/packaging/launchd/com.qioqio.daemon.plist.template" \
  | sed "s|RENDERED-MARKER|$MANAGED_MARKER|" > "$PLIST_OUT"
plutil -lint "$PLIST_OUT" >/dev/null || die "rendered plist failed plutil -lint"
chmod 644 "$PLIST_OUT"

echo "installed: $PLIST_OUT"

# --- 建议的迁移步骤提示（本脚本不代跑 --apply）---
echo
echo "next steps (manual, in order):"
echo "  1. $REPO_ROOT/packaging/migrate-config.sh          # dry-run"
echo "  2. $REPO_ROOT/packaging/migrate-config.sh --apply  # 显式迁移"

if [[ "$NO_START" -eq 1 ]]; then
  echo "  3. launchctl bootstrap gui/\$(id -u) '$PLIST_OUT'"
  exit 0
fi

# --- 加载（gui 域，无需 root）---
UID_="$(id -u)"
if launchctl print "gui/$UID_/$LABEL" >/dev/null 2>&1; then
  launchctl kickstart -k "gui/$UID_/$LABEL"
  echo "restarted existing job: gui/$UID_/$LABEL"
else
  launchctl bootstrap "gui/$UID_" "$PLIST_OUT"
  echo "bootstrapped: gui/$UID_/$LABEL"
fi

echo
echo "verify: launchctl print gui/$UID_/$LABEL"
echo "        curl -s http://127.0.0.1:18082/api/health   # 仅 health 免 token"
