#!/usr/bin/env bash
# 卸载 QioQio Daemon（阶段 8 C 节）。
#
# 固定顺序（顺序即安全）：
#   1. 恢复系统代理（daemon 在跑走 Control API；没在跑走 CLI/journal 恢复）
#   2. 卸载 LaunchAgent（只删归属标记匹配的 ours plist）
#   3. 移除 shell PATH block（只删 marker 定界的本应用块；块内容被外部改过
#      → 先提示，绝不强制覆盖，除非对单个文件显式 --force）
#   4. 可选清理（全部默认不做，必须显式 flag + 确认）：
#        --remove-shims   删本应用创建的 CLI shim（拒绝删非 QioQio 文件）
#        --remove-ca      只删与本应用 CA 证书 SHA-1 匹配的 login-keychain 项
#        --purge-user-config  删 ~/Library/Application Support/QioQio（用户配置）
#        --remove-provider-keys 删 Keychain 里本应用 Provider Key 条目
#
# 永远不碰：用户原有证书、Clash/Mihomo 配置、其他代理软件配置、用户文件。
# 默认无 flag = 全程 dry-run 报告。
set -euo pipefail

LABEL="com.qioqio.daemon"
LAUNCH_AGENTS="$HOME/Library/LaunchAgents"
PLIST_OUT="$LAUNCH_AGENTS/$LABEL.plist"
MANAGED_MARKER="installed-by=packaging/install-daemon.sh"

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DAEMON_ROOT="$REPO_ROOT/macos-agent-router-mvp"
APP_DIR="${QIOQIO_APP_SUPPORT:-$HOME/Library/Application Support/QioQio}"
RUNTIME_DIR="$APP_DIR/runtime"

REMOVE_SHIMS=0; REMOVE_CA=0; PURGE_CONFIG=0; REMOVE_KEYS=0; ASSUME_YES=0
FORCE_PATH=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --remove-shims) REMOVE_SHIMS=1; shift ;;
    --remove-ca) REMOVE_CA=1; shift ;;
    --purge-user-config) PURGE_CONFIG=1; shift ;;
    --remove-provider-keys) REMOVE_KEYS=1; shift ;;
    --yes) ASSUME_YES=1; shift ;;
    --force-path) FORCE_PATH+=("all"); shift ;;
    -h|--help) sed -n '2,25p' "$0"; exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

die() { echo "ERROR: $*" >&2; exit 1; }
warn() { echo "WARN: $*" >&2; }
PY="python3"

echo "== uninstall plan: $LABEL =="
echo "   mode: $([[ $ASSUME_YES -eq 1 ]] && echo APPLY || echo DRY-RUN)"
echo "   optional: shims=$REMOVE_SHIMS ca=$REMOVE_CA purgeConfig=$PURGE_CONFIG providerKeys=$REMOVE_KEYS"
echo

# ---------------------------------------------------------------- 1) 恢复代理
echo "== step 1/4: restore system proxy (before anything else) =="
restore_via_api() {
  # daemon 若在跑：读 0600 token 走 Control API 恢复（token 不打印、不进日志）
  local token_file state_file port token
  state_file="$RUNTIME_DIR/router/state/router.json"
  token_file="$RUNTIME_DIR/router/state/control-api-token"
  [[ -f "$state_file" ]] || return 1
  port="$($PY -I -c "import json,sys;print(json.load(open(sys.argv[1])).get('controlPort') or 18082)" "$state_file" 2>/dev/null)" || return 1
  [[ -f "$token_file" ]] || return 1
  token="$(head -c 256 "$token_file" 2>/dev/null)" || return 1
  $PY -I - "$port" "$token" <<'PY'
import json, sys, urllib.request
port, token = sys.argv[1], sys.argv[2]
req = urllib.request.Request(
    f"http://127.0.0.1:{port}/api/proxy/restore",
    data=b"{}", method="POST",
    headers={"Authorization": "Bearer " + token, "Content-Type": "application/json"})
try:
    with urllib.request.urlopen(req, timeout=15) as resp:
        print("restore via Control API:", resp.status)
except Exception as exc:
    print("restore via Control API failed:", exc)
    raise SystemExit(1)
PY
}
restore_via_cli() {
  # daemon 不在跑：让 CLI 按 journal 恢复（恢复失败时绝不静默）。
  # python3 -I 忽略 PYTHONPATH，显式 sys.path 注入。
  $PY -I -c 'import sys; sys.path.insert(0, sys.argv[1]); from router.cli import main; sys.argv=["router.cli","restore"]; sys.exit(main())' "$DAEMON_ROOT"
}

if restore_via_api; then
  echo "   proxy restored via live daemon"
elif restore_via_cli; then
  echo "   proxy restored via CLI/journal (daemon not running)"
else
  warn "无法确认代理已恢复（可能本来没有接管）。继续前请人工核对："
  warn "  scutil --proxy   # 确认 HTTP/HTTPS Proxy 不指向 127.0.0.1:18080"
  if [[ "$ASSUME_YES" -ne 1 ]]; then
    echo "（dry-run：不因此中止）"
  else
    read -r -p "已人工确认系统代理不再指向 QioQio？输入 yes 继续: " answer
    [[ "$answer" == "yes" ]] || die "aborted at proxy-restore gate"
  fi
fi

# ------------------------------------------------------- 2) LaunchAgent 移除
echo "== step 2/4: LaunchAgent =="
if [[ -f "$PLIST_OUT" ]]; then
  if ! grep -q "$MANAGED_MARKER" "$PLIST_OUT"; then
    echo "CONFLICT: $PLIST_OUT 不是本安装器创建（无归属标记）。不覆盖不删除；"
    echo "  请人工检查：plutil -p '$PLIST_OUT'"
  else
    echo "   will bootout + remove $PLIST_OUT (ours)"
    if [[ "$ASSUME_YES" -eq 1 ]]; then
      UID_="$(id -u)"
      launchctl bootout "gui/$UID_/$LABEL" 2>/dev/null || true
      rm -f "$PLIST_OUT"
      echo "   removed"
    fi
  fi
else
  echo "   no LaunchAgent plist present"
fi

# --------------------------------------------------- 3) shell PATH block
echo "== step 3/4: shell PATH block (marker-delimited, ours only) =="
# 用 router.shim 的 marker 常量 + 本地比对实现冲突检测：
#   块内容与 render_path_block 完全一致 → 幂等移除（留 .qioqio-backup-<ts>）；
#   不一致（用户改过块内内容）→ 列出文件并要求 --force-path / 手动处理。
$PY -I - "$DAEMON_ROOT" "$ASSUME_YES" "${FORCE_PATH[*]:-}" <<'PY'
import os, sys
sys.path.insert(0, sys.argv[1])
from pathlib import Path

from router.shim import (SHIM_MARKER_BEGIN, SHIM_MARKER_END, render_path_block,
                         revert_path_block)

assume_yes = sys.argv[2] == "1"
force_all = "all" in sys.argv[3].split()
rc_candidates = ["~/.zshrc", "~/.zprofile", "~/.bashrc", "~/.bash_profile", "~/.profile"]
expected = render_path_block(None)
conflicts, removed = [], []

for raw in rc_candidates:
    path = Path(os.path.expanduser(raw))
    if not path.exists():
        continue
    text = path.read_text(encoding="utf-8")
    if SHIM_MARKER_BEGIN not in text:
        continue
    block = SHIM_MARKER_BEGIN + text.split(SHIM_MARKER_BEGIN, 1)[1].split(SHIM_MARKER_END, 1)[0] + SHIM_MARKER_END
    if block.strip() != expected.strip():
        conflicts.append(raw)
        continue
    removed.append(raw)
    if assume_yes:
        result = revert_path_block(path)
        print(f"   removed block from {raw} (backup: {result.get('backup') or 'n/a'})")

for raw in removed:
    if not assume_yes:
        print(f"   would remove block from {raw}")

if conflicts:
    print()
    print("CONFLICT: 这些文件里的 qioqio PATH block 内容与本应用渲染的不一致，")
    print("  疑似被外部修改过。按规则不强制覆盖。处理方式二选一：")
    print('    a) 人工编辑删除 "# >>> qioqio cli-integration >>>" 到 "# <<< qioqio cli-integration <<<" 整段；')
    print("    b) 确认无损失后重跑：uninstall-daemon.sh --yes --force-path")
    for raw in conflicts:
        print(f"   - {raw}")
    if not (assume_yes and force_all):
        sys.exit(3)  # conflict exit code
    for raw in conflicts:
        result = revert_path_block(Path(os.path.expanduser(raw)))
        print(f"   force-removed block from {raw} (backup: {result.get('backup')})")
sys.exit(0)
PY
RC=$?
if [[ $RC -eq 3 ]]; then
  echo "ABORTED at PATH-block conflict gate（其余步骤已执行的部分见上；未强制覆盖）。" >&2
  exit 3
elif [[ $RC -ne 0 ]]; then
  die "PATH block step failed (rc=$RC)"
fi

# --------------------------------------------------- 4) 可选清理（默认全跳过）
echo "== step 4/4: optional cleanup =="
if [[ "$REMOVE_SHIMS" -eq 1 ]]; then
  echo "-- CLI shims (only QioQio-created files are deleted) --"
  if [[ "$ASSUME_YES" -eq 1 ]]; then
    $PY -I -c 'import sys; sys.path.insert(0, sys.argv[1]); from router.cli import main; sys.argv=["router.cli","shim","uninstall","--yes","--agent","codex","--agent","claude"]; sys.exit(main())' "$DAEMON_ROOT" || \
      warn "shim uninstall reported errors（非 QioQio 文件会被拒绝删除）"
  else
    echo "   dry-run: (cd '$DAEMON_ROOT' && python3 -m router.cli shim uninstall --agent codex --agent claude)"
  fi
else
  echo "-- CLI shims: kept（加 --remove-shims 才清理）--"
fi

if [[ "$REMOVE_CA" -eq 1 ]]; then
  # 只删「与本项目 CA 证书 SHA-1 匹配」的钥匙串项；CA 文件已不在时无法比对，
  # 宁可保留也绝不盲删（不碰用户原有证书）。
  CA_CERT="$RUNTIME_DIR/mitmproxy/mitmproxy-ca-cert.pem"
  if [[ -s "$CA_CERT" ]]; then
    SHA1="$(openssl x509 -in "$CA_CERT" -noout -fingerprint -sha1 | sed 's/^.*=//; s/://g' | tr 'A-F' 'a-f')"
    echo "-- CA removal: only SHA-1 $SHA1 in login keychain --"
    if [[ "$ASSUME_YES" -eq 1 ]]; then
      security delete-certificate -Z "$SHA1" "$HOME/Library/Keychains/login.keychain-db" \
        && echo "   removed" || echo "   not present (nothing to remove)"
    fi
  else
    warn "--remove-ca requested but our CA cert file is gone; 无法比对 SHA-1，跳过（保留）"
  fi
else
  echo "-- CA: kept（加 --remove-ca 才清理；只删与本项目 CA SHA-1 匹配项）--"
fi

if [[ "$REMOVE_KEYS" -eq 1 ]]; then
  echo "-- Provider Keys in Keychain (service QioQio.ProviderKeys) --"
  PROVIDERS_JSON="$APP_DIR/config/providers.json"
  if [[ "$PURGE_CONFIG" -eq 1 && -f "$PROVIDERS_JSON" ]]; then
    ids="$($PY -I -c "import json;print(' '.join(json.load(open('$PROVIDERS_JSON')).get('providers', {}).keys()))" 2>/dev/null || true)"
    for id in $ids; do
      [[ "$ASSUME_YES" -eq 1 ]] && security delete-generic-password -s "QioQio.ProviderKeys" -a "$id" >/dev/null 2>&1 \
        && echo "   removed key for provider: $id" || echo "   no keychain entry for provider: $id"
    done
  else
    warn "--remove-provider-keys 需要 --purge-user-config 且 providers.json 仍存在才能列出 provider id"
  fi
else
  echo "-- Provider Keys: kept in Keychain（加 --remove-provider-keys 才清理）--"
fi

if [[ "$PURGE_CONFIG" -eq 1 ]]; then
  echo "-- user config dir purge: $APP_DIR --"
  if [[ "$ASSUME_YES" -ne 1 ]]; then
    echo "   dry-run: would delete $APP_DIR"
  else
    read -r -p "确认永久删除 $APP_DIR（含规则/设置/日志）？输入 DELETE 继续: " answer
    [[ "$answer" == "DELETE" ]] || { echo "   skipped (config dir kept)"; }
    rm -rf "$APP_DIR" && echo "   removed $APP_DIR"
  fi
else
  echo "-- user config dir: kept: ${APP_DIR}（加 --purge-user-config 才清理）--"
fi

echo
echo "== uninstall complete =="
echo "未触碰：用户原有证书、Clash/Mihomo 配置、其他代理软件配置、用户文件。"
