#!/usr/bin/env bash
# uninstall-daemon.sh 隔离演练（t-uninstall-python，第 9 轮）。
#
# 隔离边界（硬约束 3/4）：
#   - HOME/QIOQIO_HOME/QIOQIO_DAEMON_DIR_OVERRIDE 全部指向 mktemp 临时目录；
#   - PATH 前置 shim 目录：scutil（探测走向可控）、launchctl / security
#     （只记日志、零副作用；security 全程必须零调用）、python3 stub
#     （QIOQIO_PYTHON3 指向 exit 127 stub = 模拟无 CLT 机器）；
#   - shutdown POST 打 127.0.0.1:18099（非契约端口 18080-18082；即使有进程
#     也只会 401 → curl -f 失败 → 调用方 || true，同一 abort 路径）；
#   - 全程不触真实系统设置、不触真实 Keychain、不触 18080-18082。
#
# 用法：bash packaging/tests/uninstall-drill.sh   （任何非 0 退出 = 有断言失败）
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
UNINSTALL="$REPO_ROOT/packaging/uninstall-daemon.sh"
SHIM_ID_LINE="# qioqio cli-integration shim"
MARK_BEGIN="# >>> qioqio cli-integration >>>"
MARK_END="# <<< qioqio cli-integration <<<"
CONTROL_PORT=18099   # 非契约端口（18080-18082 上有调试 daemon，绝不触碰）
TOKEN="qioqio-drill-token-DO-NOT-PRINT"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/qioqio-uninstall-drill.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

PASS=0; FAIL=0
ok()  { echo "  PASS: $1"; PASS=$((PASS + 1)); }
bad() { echo "  FAIL: $1"; FAIL=$((FAIL + 1)); }
check_eq()      { if [[ "$2" == "$3" ]]; then ok "$1 (got: $2)"; else bad "$1 (got: $2, want: $3)"; fi; }
check_has()     { if grep -q "$3" "$2" 2>/dev/null; then ok "$1"; else bad "$1（$2 缺少: $3）"; fi; }
check_lacks()   { if grep -q "$3" "$2" 2>/dev/null; then bad "$1（$2 不应含: $3）"; else ok "$1"; fi; }
check_absent()  { if [[ -e "$2" ]]; then bad "$1（仍存在: $2）"; else ok "$1"; fi; }
check_present() { if [[ -e "$2" ]]; then ok "$1"; else bad "$1（缺失: $2）"; fi; }

# ---- shim 可执行文件（PATH 前置；行为由环境变量驱动） ----
SHIM_DIR="$WORK/shims"
mkdir -p "$SHIM_DIR"
cat > "$SHIM_DIR/scutil" <<'EOF'
#!/bin/sh
# 演练 shim：QIOQIO_DRILL_SCUTIL=pointing 时报告 127.0.0.1:18080 启用代理。
case "${QIOQIO_DRILL_SCUTIL:-clean}" in
  pointing)
    printf '<dictionary> {\n  HTTPEnable : 1\n  HTTPProxy : 127.0.0.1\n  HTTPPort : 18080\n}\n'
    ;;
  *)
    printf '<dictionary> {\n  HTTPEnable : 0\n  HTTPPort : 0\n}\n'
    ;;
esac
exit 0
EOF
cat > "$SHIM_DIR/launchctl" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >> "$QIOQIO_DRILL_LAUNCHCTL_LOG"
exit 0
EOF
cat > "$SHIM_DIR/security" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >> "$QIOQIO_DRILL_SECURITY_LOG"
exit 0
EOF
printf '#!/bin/sh\n# stub: simulate machine without CLT python3\necho "py3stub: python3 unavailable" >&2\nexit 127\n' \
  > "$SHIM_DIR/py3stub"
chmod +x "$SHIM_DIR"/*

# ---- 夹具：一台「装过 QioQio」的隔离机器 ----
# $1=scenario dir  $2=recovery phase  $3=compact(optional)
make_fixture() {
  local sdir="$1" phase="$2" compact="${3:-}"
  local home="$sdir/home" appdir="$sdir/app" dbin="$sdir/daemon-bin"
  mkdir -p "$home/Library/LaunchAgents" "$appdir/runtime/router/state" \
           "$appdir/config" "$dbin" "$home/.local"
  cat > "$home/Library/LaunchAgents/com.qioqio.daemon.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!-- installed-by=packaging/install-daemon.sh (drill fixture) -->
<plist version="1.0"><dict/></plist>
EOF
  cat > "$appdir/config.json" <<EOF
{
  "schemaVersion": 3,
  "ports": {
    "gateway": 18080,
    "socks": 18081,
    "control": $CONTROL_PORT
  },
  "launchAtLogin": false
}
EOF
  if [[ "$compact" == "compact" ]]; then
    printf '{"version":2,"phase":"%s","generation":1}\n' "$phase" \
      > "$appdir/runtime/router/state/recovery.json"
  else
    cat > "$appdir/runtime/router/state/recovery.json" <<EOF
{
  "version": 2,
  "generation": 1,
  "phase": "$phase",
  "owner": {"pid": 424242}
}
EOF
  fi
  printf '%s\n' "$TOKEN" > "$appdir/runtime/router/state/control-api-token"
  cat > "$appdir/config/providers.json" <<'EOF'
{
  "version": 1,
  "providers": [
    {"id": "alpha", "name": "Alpha", "enabled": true},
    {"id": "beta", "name": "Beta", "enabled": false}
  ]
}
EOF
  printf '#!/bin/sh\necho fake-daemon\n' > "$dbin/qioqio-daemon"; chmod +x "$dbin/qioqio-daemon"
  cp "$dbin/qioqio-daemon" "$dbin/qioqio-daemon.bak-1"
  printf '.tmp leftover\n' > "$dbin/.qioqio-daemon.tmp-123"
  printf '%s\nexec "$(dirname "$0")/qioqio-daemon" "$@"\n' "$SHIM_ID_LINE" > "$dbin/qioqio"; chmod +x "$dbin/qioqio"
  printf '#!/bin/sh\necho user-tool (NOT ours)\n' > "$dbin/user-tool"; chmod +x "$dbin/user-tool"
  printf '{"shims": {}}\n' > "$dbin/shims.json"
  cat > "$home/.zshrc" <<EOF
# user rc first line
export FOO=1
$MARK_BEGIN
export PATH="$home/.local/share/qioqio/bin:\$PATH"
$MARK_END
export BAR=2
EOF
}

# ---- 运行（每场景独立 HOME/appdir/daemon-bin；stdout+stderr 落盘断言） ----
# $1=scenario dir  $2=python3 path  $3=scutil 模式(clean|pointing)  其余=脚本参数
run_uninstall() {
  local sdir="$1" py3="$2" scutil_mode="$3"; shift 3
  local home="$sdir/home" appdir="$sdir/app"
  : > "$sdir/launchctl.log"; : > "$sdir/security.log"
  local rc=0
  PATH="$SHIM_DIR:$PATH" \
    QIOQIO_DRILL_LAUNCHCTL_LOG="$sdir/launchctl.log" \
    QIOQIO_DRILL_SECURITY_LOG="$sdir/security.log" \
    QIOQIO_DRILL_SCUTIL="$scutil_mode" \
    HOME="$home" QIOQIO_HOME="$appdir" \
    QIOQIO_DAEMON_DIR_OVERRIDE="$sdir/daemon-bin" \
    QIOQIO_PYTHON3="$py3" \
    bash "$UNINSTALL" "$@" >"$sdir/out.log" 2>"$sdir/err.log" </dev/null || rc=$?
  echo "$rc"
}

count_fixture_files() {  # 供零删除断言：夹具全部应存在文件数
  local sdir="$1"; local n=0
  for f in \
    "$sdir/home/Library/LaunchAgents/com.qioqio.daemon.plist" \
    "$sdir/app/config.json" \
    "$sdir/app/runtime/router/state/recovery.json" \
    "$sdir/app/runtime/router/state/control-api-token" \
    "$sdir/app/config/providers.json" \
    "$sdir/daemon-bin/qioqio-daemon" \
    "$sdir/daemon-bin/qioqio-daemon.bak-1" \
    "$sdir/daemon-bin/.qioqio-daemon.tmp-123" \
    "$sdir/daemon-bin/qioqio" \
    "$sdir/daemon-bin/user-tool" \
    "$sdir/daemon-bin/shims.json" \
    "$sdir/home/.zshrc"; do
    [[ -e "$f" ]] && n=$((n + 1))
  done
  echo "$n"
}

PY3_REAL="/usr/bin/python3"
PY3_STUB="$SHIM_DIR/py3stub"

echo "== uninstall-daemon.sh 隔离演练（tmp: ${WORK}） =="

# ---------------------------------------------------------- S1: 无 python3 全程 --apply
echo "-- S1: QIOQIO_PYTHON3=exit127 stub（模拟无 CLT）+ --apply --remove-shims --purge-user-config"
s="$WORK/s1"; make_fixture "$s" restored
rc="$(run_uninstall "$s" "$PY3_STUB" clean --apply --remove-shims --purge-user-config)"
check_eq "S1 rc" "$rc" "0"
check_has   "S1 代理门通过（clean）输出" "$s/out.log" "no enabled system proxy points at QioQio ports"
check_has   "S1 journal 终态（sed 兜底判读）输出" "$s/out.log" "recovery journal: terminal or absent"
check_absent "S1 plist 已删" "$s/home/Library/LaunchAgents/com.qioqio.daemon.plist"
check_absent "S1 daemon binary 已删" "$s/daemon-bin/qioqio-daemon"
check_absent "S1 .bak 已删" "$s/daemon-bin/qioqio-daemon.bak-1"
check_absent "S1 .tmp 已删" "$s/daemon-bin/.qioqio-daemon.tmp-123"
check_absent "S1 marker shim 已删" "$s/daemon-bin/qioqio"
check_absent "S1 shims.json 已删" "$s/daemon-bin/shims.json"
check_present "S1 用户文件保留 user-tool" "$s/daemon-bin/user-tool"
check_lacks  "S1 .zshrc 无 begin marker 残留" "$s/home/.zshrc" "qioqio cli-integration"
check_has    "S1 .zshrc 保留用户行 FOO" "$s/home/.zshrc" "export FOO=1"
check_has    "S1 .zshrc 保留用户行 BAR" "$s/home/.zshrc" "export BAR=2"
check_has    "S1 PATH block 删除成功行" "$s/out.log" "removed PATH block from"
check_eq     "S1 .zshrc 时间戳备份存在" "$(find "$s/home" -name '.zshrc.qioqio-backup-*' | wc -l | tr -d ' ')" "1"
check_has    "S1 备份含原块" "$(find "$s/home" -name '.zshrc.qioqio-backup-*' | head -1)" "cli-integration"
check_present "S1 purge 确认 EOF 安全跳过 → recovery.json 保留" "$s/app/runtime/router/state/recovery.json"
check_eq     "S1 launchctl shim 被调用（bootout）" "$(grep -c bootout "$s/launchctl.log")" "1"
check_eq     "S1 security shim 零调用" "$(wc -c < "$s/security.log" | tr -d ' ')" "0"
check_lacks  "S1 输出无 token 泄漏" "$s/out.log" "$TOKEN"
check_lacks  "S1 错误流无 token 泄漏" "$s/err.log" "$TOKEN"

# ---------------------------------------------------------- S2: 代理门中止（零删除）
echo "-- S2: scutil 报告仍指向 127.0.0.1:18080 + stub python3 + --apply → rc=3 零删除"
s="$WORK/s2"; make_fixture "$s" restored
rc="$(run_uninstall "$s" "$PY3_STUB" pointing --apply)"
check_eq "S2 rc" "$rc" "3"
check_has "S2 仍指向 ABORT 输出" "$s/err.log" "STILL points at 127.0.0.1 QioQio ports"
check_has "S2 走到 curl 优雅停止尝试（失败元数据行）" "$s/err.log" "shutdown via Control API failed"
check_eq "S2 零文件删除（12/12 夹具文件仍在）" "$(count_fixture_files "$s")" "12"
check_has "S2 .zshrc 块原样保留" "$s/home/.zshrc" "qioqio cli-integration"
check_eq "S2 security shim 零调用" "$(wc -c < "$s/security.log" | tr -d ' ')" "0"
check_lacks "S2 输出无 token 泄漏" "$s/out.log" "$TOKEN"
check_lacks "S2 错误流无 token 泄漏" "$s/err.log" "$TOKEN"

# ---------------------------------------------------------- S3: journal 门中止（零删除）
echo "-- S3: phase=prepared（非终态）+ stub python3 → sed 兜底判 open → rc=3 零删除"
s="$WORK/s3"; make_fixture "$s" prepared
rc="$(run_uninstall "$s" "$PY3_STUB" clean --apply)"
check_eq "S3 rc" "$rc" "3"
check_has "S3 journal 非终态 ABORT 输出" "$s/err.log" "journal is in a non-terminal phase"
check_eq "S3 零文件删除（12/12）" "$(count_fixture_files "$s")" "12"

# ---------------------------------------------------------- S4a: 默认 dry-run（真实 python3）零写入
echo "-- S4a: 真实 python3 + 默认 dry-run → 输出语义不回归 + 零写入"
s="$WORK/s4a"; make_fixture "$s" restored
rc="$(run_uninstall "$s" "$PY3_REAL" clean)"
check_eq "S4a rc" "$rc" "0"
check_has "S4a DRY-RUN 模式行" "$s/out.log" "mode: DRY-RUN"
check_has "S4a would remove plist 行" "$s/out.log" "would remove.*com.qioqio.daemon.plist"
check_has "S4a would remove binary 行" "$s/out.log" "would remove.*qioqio-daemon"
check_eq "S4a 零写入（12/12 夹具文件仍在）" "$(count_fixture_files "$s")" "12"

# ---------------------------------------------------------- S4b: 真实 python3 --apply（主路径零回归）
echo "-- S4b: 真实 python3 + --apply --remove-shims → 与 S1 同终态（python3 主路径不回归）"
s="$WORK/s4b"; make_fixture "$s" restored
rc="$(run_uninstall "$s" "$PY3_REAL" clean --apply --remove-shims)"
check_eq "S4b rc" "$rc" "0"
check_absent "S4b plist 已删" "$s/home/Library/LaunchAgents/com.qioqio.daemon.plist"
check_absent "S4b binary 已删" "$s/daemon-bin/qioqio-daemon"
check_absent "S4b marker shim 已删" "$s/daemon-bin/qioqio"
check_present "S4b 用户文件保留" "$s/daemon-bin/user-tool"
check_lacks  "S4b .zshrc 无 marker 残留" "$s/home/.zshrc" "qioqio cli-integration"
check_has    "S4b .zshrc 保留用户行" "$s/home/.zshrc" "export FOO=1"
check_eq     "S4b 备份存在" "$(find "$s/home" -name '.zshrc.qioqio-backup-*' | wc -l | tr -d ' ')" "1"

# ---------------------------------------------------------- S5: providers.json 数组形状列举（修 latent bug）
echo "-- S5a: 真实 python3 + --remove-provider-keys（dry-run）→ 数组形状 id 列出（原实现恒空列）"
s="$WORK/s5a"; make_fixture "$s" restored
rc="$(run_uninstall "$s" "$PY3_REAL" clean --remove-provider-keys)"
check_eq "S5a rc" "$rc" "0"
check_has "S5a 列出 provider alpha" "$s/out.log" "would remove keychain entry for provider: alpha"
check_has "S5a 列出 provider beta" "$s/out.log" "would remove keychain entry for provider: beta"
check_eq "S5a security shim 零调用（dry-run 不触 keychain）" "$(wc -c < "$s/security.log" | tr -d ' ')" "0"
echo "-- S5b: stub python3 + --remove-provider-keys（dry-run）→ sed/grep 兜底列举"
s="$WORK/s5b"; make_fixture "$s" restored
rc="$(run_uninstall "$s" "$PY3_STUB" clean --remove-provider-keys)"
check_eq "S5b rc" "$rc" "0"
check_has "S5b 兜底列出 provider alpha" "$s/out.log" "would remove keychain entry for provider: alpha"
check_has "S5b 兜底列出 provider beta" "$s/out.log" "would remove keychain entry for provider: beta"
check_eq "S5b security shim 零调用" "$(wc -c < "$s/security.log" | tr -d ' ')" "0"

# ---------------------------------------------------------- S6: 边角
echo "-- S6a: compact 单行 recovery.json + stub → sed 兜底同样判终态并完成 --apply"
s="$WORK/s6a"; make_fixture "$s" restored compact
rc="$(run_uninstall "$s" "$PY3_STUB" clean --apply)"
check_eq "S6a rc" "$rc" "0"
check_has "S6a journal 终态行" "$s/out.log" "recovery journal: terminal or absent"
echo "-- S6b: 损坏 recovery.json + stub → 保守判 open → rc=3 零删除"
s="$WORK/s6b"; make_fixture "$s" restored
printf 'not json at all !!!\n' > "$s/app/runtime/router/state/recovery.json"
rc="$(run_uninstall "$s" "$PY3_STUB" clean --apply)"
check_eq "S6b rc" "$rc" "3"
check_eq "S6b 零删除（12/12）" "$(count_fixture_files "$s")" "12"
echo "-- S6c: --help / 未知参数"
s="$WORK/s6c"; make_fixture "$s" restored
rc="$(PATH="$SHIM_DIR:$PATH" HOME="$s/home" bash "$UNINSTALL" --help >/dev/null 2>&1; echo $?)"
check_eq "S6c --help rc" "$rc" "0"
rc="$(PATH="$SHIM_DIR:$PATH" HOME="$s/home" bash "$UNINSTALL" --bogus >/dev/null 2>&1; echo $?)"
check_eq "S6c unknown arg rc" "$rc" "2"

echo
echo "== 演练汇总: PASS=$PASS FAIL=$FAIL =="
if [[ "$FAIL" -ne 0 ]]; then
  echo "失败场景产物保留在: $WORK"
  trap - EXIT
  exit 1
fi
exit 0
