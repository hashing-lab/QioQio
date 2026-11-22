#!/usr/bin/env bash
# 卸载 QioQio Daemon（Rust 原生 binary；Stage 9 Rust 迁移版）。
#
# 固定顺序（顺序即安全）：
#   1. 系统代理恢复门（先于一切删除动作）：
#      a) scutil --proxy 检查是否有启用的 HTTP/HTTPS/SOCKS 代理指向 127.0.0.1
#         的 QioQio 契约端口（18080/18081/18082）；只看元数据，不读任何秘密；
#      b) 若指向本应用且 daemon 可达 → POST /api/shutdown 优雅停止
#         （daemon 停止路径自带恢复；本阶段 daemon services-only，通常无接管）；
#      c) 复查 scutil 仍指向本应用 → **中止卸载（exit 3），一个文件都不删**；
#      d) <state>/recovery.json 处于非终态 phase（prepared|applied|active|
#         stopping）或不可解析 → 同样中止（恢复只能由 daemon 启动路径完成）。
#   2. 卸载 LaunchAgent（只删归属标记匹配的 ours plist）
#   3. 删除 Rust daemon binary（~/.local/share/qioqio/bin/qioqio-daemon 与本
#      安装器创建的 .bak-* / .tmp-*）
#   4. 可选清理（全部默认不做，必须显式 flag + --apply）：
#        --remove-shims        删 Python 归档时代遗留的 CLI shim（只删首行为
#                              "# qioqio cli-integration shim" 的文件）与 rc 里
#                              marker 定界的 PATH block（删除前留时间戳备份）
#        --remove-ca           只删与本项目 CA 证书 SHA-1 匹配的 login-keychain 项
#                              （CA 文件已丢时无法比对，宁可保留绝不盲删）
#        --remove-provider-keys 删 Keychain 服务 QioQio.ProviderKeys 里 providers.json
#                              列出的 provider 条目
#        --purge-user-config   删 ~/Library/Application Support/QioQio（确认后）
#
# 永远不碰：用户原有证书、Clash/Mihomo 配置、其他代理软件配置、用户文件。
# 默认（无 --apply）= 全程 dry-run 报告，零写入。
#
# 环境变量：
#   QIOQIO_HOME              覆盖数据目录（测试隔离用）；
#   QIOQIO_DAEMON_DIR_OVERRIDE 覆盖 binary 目录（测试隔离用）；
#   QIOQIO_PYTHON3           覆盖 python3 路径（默认 /usr/bin/python3；仅为测试
#                            钩子——指向 exit 127 的 stub 即可模拟无 CLT 机器）。
# 运行时依赖：/usr/bin/curl（macOS 保证项）、sed/grep/awk；python3 仅在
#   recovery/config/providers JSON 提取处作为主路径，全部带 sed/grep 兜底
#   （无 python3 全程可完成，见 packaging/README.md「运行时依赖披露」）。
# 退出码：0 成功；1 环境错误；2 用法错误；3 安全门中止（代理未确认恢复）。
set -euo pipefail

LABEL="com.qioqio.daemon"
LAUNCH_AGENTS="$HOME/Library/LaunchAgents"
PLIST_OUT="$LAUNCH_AGENTS/$LABEL.plist"
MANAGED_MARKER="installed-by=packaging/install-daemon.sh"
SHIM_ID_LINE="# qioqio cli-integration shim"
SHIM_MARKER_BEGIN="# >>> qioqio cli-integration >>>"
SHIM_MARKER_END="# <<< qioqio cli-integration <<<"

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_DIR="${QIOQIO_HOME:-$HOME/Library/Application Support/QioQio}"
STATE_DIR="$APP_DIR/runtime/router/state"
DAEMON_DIR="${QIOQIO_DAEMON_DIR_OVERRIDE:-$HOME/.local/share/qioqio/bin}"
# python3 测试钩子：默认仍是 macOS 自带的 /usr/bin/python3（有它=行为与历史版本
# 完全一致）；下面所有 python3 调用点都带无 python3 的 sed/grep 兜底。
PYTHON3_BIN="${QIOQIO_PYTHON3:-/usr/bin/python3}"
# 系统代理若指向这些契约端口，视为「指向本应用」（唯一来源 qioqio-contract::ports）
QIOQIO_PORTS="18080 18081 18082"

APPLY=0
REMOVE_SHIMS=0; REMOVE_CA=0; PURGE_CONFIG=0; REMOVE_KEYS=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --apply|--yes) APPLY=1; shift ;;
    --remove-shims) REMOVE_SHIMS=1; shift ;;
    --remove-ca) REMOVE_CA=1; shift ;;
    --purge-user-config) PURGE_CONFIG=1; shift ;;
    --remove-provider-keys) REMOVE_KEYS=1; shift ;;
    -h|--help) sed -n '2,40p' "$0"; exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

die() { echo "ERROR: $*" >&2; exit 1; }
warn() { echo "WARN: $*" >&2; }

# —— 无 python3 时的兜底字段提取（机器写 JSON；daemon 侧 to_string_pretty / ——
# —— journal to_vec_pretty，每字段独占一行；compact 单行同样匹配）——
# 提取首个 "key": "value" 的字符串值；无匹配输出空（调用方走保守分支）。
json_str_field() {
  [[ -f "$1" ]] || return 0
  sed -n 's/.*"'"$2"'"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$1" 2>/dev/null | head -n 1
}
# 提取首个 "key": <digits> 的数值；无匹配输出空。
json_num_field() {
  [[ -f "$1" ]] || return 0
  sed -n 's/.*"'"$2"'"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$1" 2>/dev/null | head -n 1
}

# 读取启用中的系统代理 host:port 组合（scutil 元数据，只读）。
# 输出行形如 "HTTP 127.0.0.1:18080"。
active_system_proxies() {
  scutil --proxy 2>/dev/null | awk '
    /HTTPEnable|HTTPSEnable|SOCKSEnable/ { enabled[$1] = ($3 == 1) }
    /HTTPProxy|HTTPSProxy|SOCKSProxy/    { sub(/;/, "", $3); host[$1] = $3 }
    /HTTPPort|HTTPSPort|SOCKSPort/       { sub(/;/, "", $3); port[$1] = $3 }
    END {
      for (k in enabled) {
        if (enabled[k]) {
          base = substr(k, 1, length(k) - length("Enable"))
          print base, host[base "Proxy"] ":" port[base "Port"]
        }
      }
    }'
}

# 是否指向 QioQio 契约端口。
points_at_qioqio() {
  local line host port
  while IFS=' ' read -r _ hp; do
    [[ "$hp" == 127.0.0.1:* ]] || continue
    port="${hp##*:}"
    for p in $QIOQIO_PORTS; do
      [[ "$port" == "$p" ]] && return 0
    done
  done <<< "$(active_system_proxies)"
  return 1
}

# recovery.json 是否处于非终态/不可解析（保守：解析不了按非终态处理）。
journal_is_open() {
  local journal="$STATE_DIR/recovery.json"
  [[ -f "$journal" ]] || return 1
  local phase=""
  # 主路径 python3（语义与历史版本一致）；调用失败（无 CLT = 无 python3）时
  # 走 sed 兜底：同样只认机器写格式里的首个 "phase" 行；提取不到 = 空 = 保守
  # 判 open（与 python 缺失时的历史降级方向一致，只会中止、绝不误删）。
  if ! phase="$("$PYTHON3_BIN" -I -c "
import json,sys
try:
    doc = json.load(open(sys.argv[1]))
    print(str(doc.get('phase', '')))
except Exception:
    print('__unparseable__')
" "$journal" 2>/dev/null)"; then
    phase="$(json_str_field "$journal" phase)"
  fi
  case "$phase" in
    restored|failed|external_change) return 1 ;;  # 终态：无需恢复
    "") return 0 ;;                                # 无 phase 字段 = 保守视为打开
    *) return 0 ;;                                 # prepared/applied/active/stopping/…
  esac
}

# 经 live daemon 优雅停止（其停止路径自带系统代理恢复）。token 不打印。
shutdown_via_api() {
  local token_file="$STATE_DIR/control-api-token" port token
  [[ -f "$token_file" ]] || return 1
  # 端口提取：主路径 python3（解析不到回落 18082，与历史一致）；无 python3 时
  # sed 兜底（同样回落 18082）；两者都失败才放弃优雅停止（调用方 || true 继续）。
  port=""
  if ! port="$("$PYTHON3_BIN" -I -c "
import json,sys
try:
    print(json.load(open(sys.argv[1])).get('ports', {}).get('control') or 18082)
except Exception:
    print(18082)
" "$APP_DIR/config.json" 2>/dev/null)"; then
    port="$(json_num_field "$APP_DIR/config.json" control)"
    [[ -n "$port" ]] || port=18082
  fi
  token="$(head -c 256 "$token_file" 2>/dev/null)" || return 1
  # POST 用 /usr/bin/curl（macOS 保证项，无 CLT 机器也在；替代 urllib 后本函数
  # 不再依赖 python3）。失败只回元数据行，不回显 token。
  if ! /usr/bin/curl --max-time 15 -fsS -o /dev/null \
      -w 'graceful shutdown via Control API: %{http_code}\n' \
      -X POST -H "Authorization: Bearer $token" -H "Content-Type: application/json" \
      --data '{}' "http://127.0.0.1:${port}/api/shutdown"; then
    echo "shutdown via Control API failed (daemon may be down)" >&2
    return 1
  fi
}

echo "== uninstall plan: $LABEL (Rust daemon) =="
echo "   mode: $([[ $APPLY -eq 1 ]] && echo APPLY || echo DRY-RUN)"
echo "   optional: shims=$REMOVE_SHIMS ca=$REMOVE_CA providerKeys=$REMOVE_KEYS purgeConfig=$PURGE_CONFIG"
echo "   app dir : $APP_DIR"
echo

# ------------------------------------------------ 1) 系统代理恢复门
echo "== step 1/4: system-proxy restore gate (before any deletion) =="
PROXY_AT_US=0
if points_at_qioqio; then
  PROXY_AT_US=1
  echo "   system proxy currently points at 127.0.0.1 QioQio port(s):"
  active_system_proxies | sed 's/^/     /'
  if [[ "$APPLY" -eq 1 ]]; then
    shutdown_via_api || true
    sleep 2
    if points_at_qioqio; then
      echo "ABORT: after daemon shutdown the system proxy STILL points at 127.0.0.1 QioQio ports." >&2
      echo "  恢复系统代理是删除动作的前置条件。请人工处理后再重跑：" >&2
      echo "    scutil --proxy" >&2
      echo "    网络设置 → 详细信息 → 代理 → 关闭指向 127.0.0.1:18080 的 HTTP/HTTPS/SOCKS 代理" >&2
      echo "  （本脚本绝不直接替你改写系统代理：那是 crash-recovery 之外唯一允许的" >&2
      echo "    写系统代理路径，必须由人工确认后执行。）" >&2
      exit 3
    fi
    echo "   proxy no longer points at QioQio (gate passed)"
  else
    echo "   dry-run: would POST /api/shutdown then re-verify; still-pointing → abort"
  fi
else
  echo "   no enabled system proxy points at QioQio ports ($QIOQIO_PORTS) — gate passed"
fi

if journal_is_open; then
  echo "   recovery journal open at: $STATE_DIR/recovery.json" >&2
  if [[ "$APPLY" -eq 1 ]]; then
    echo "ABORT: journal is in a non-terminal phase; restore must run through the daemon" >&2
    echo "  first (daemon 启动路径 NET-3 先恢复再服务)。操作：" >&2
    echo "    launchctl kickstart -k gui/\$(id -u)/$LABEL   # 让 daemon 恢复后再优雅停止" >&2
    echo "  恢复完成后（phase=restored）再重跑本脚本。" >&2
    exit 3
  fi
  echo "   dry-run: would ABORT (journal open; restore first via daemon restart)"
else
  echo "   recovery journal: terminal or absent — ok"
fi

# ------------------------------------------------------- 2) LaunchAgent 移除
echo "== step 2/4: LaunchAgent =="
if [[ -f "$PLIST_OUT" ]]; then
  if ! grep -q "$MANAGED_MARKER" "$PLIST_OUT"; then
    warn "CONFLICT: $PLIST_OUT 不是本安装器创建（无归属标记）。不覆盖不删除；"
    warn "  请人工检查：plutil -p '$PLIST_OUT'"
  else
    echo "   $([[ $APPLY -eq 1 ]] && echo removing || echo would remove) $PLIST_OUT (ours)"
    if [[ "$APPLY" -eq 1 ]]; then
      UID_="$(id -u)"
      launchctl bootout "gui/$UID_/$LABEL" 2>/dev/null || true
      rm -f "$PLIST_OUT"
      echo "   removed"
    fi
  fi
else
  echo "   no LaunchAgent plist present"
fi

# --------------------------------------------------- 3) daemon binary 移除
echo "== step 3/4: daemon binary =="
# 只删安装器命名空间内的文件：qioqio-daemon 本体 + 我们写的 .bak-* / .tmp-*。
if compgen -G "$DAEMON_DIR/qioqio-daemon*" >/dev/null 2>&1; then
  for f in "$DAEMON_DIR"/qioqio-daemon "$DAEMON_DIR"/qioqio-daemon.bak-* "$DAEMON_DIR"/.qioqio-daemon.tmp-*; do
    [[ -e "$f" ]] || continue
    echo "   $([[ $APPLY -eq 1 ]] && echo removing || echo would remove) $f"
    [[ "$APPLY" -eq 1 ]] && rm -f "$f"
  done
else
  echo "   no daemon binary present under $DAEMON_DIR"
fi

# --------------------------------------------------- 4) 可选清理（默认全跳过）
echo "== step 4/4: optional cleanup =="

if [[ "$REMOVE_SHIMS" -eq 1 ]]; then
  echo "-- legacy CLI shims + PATH block (marker-ownership only) --"
  # shim 文件：只删首行精确等于 SHIM_ID_LINE 的文件（内容级归属判定）。
  if [[ -d "$DAEMON_DIR" ]]; then
    for f in "$DAEMON_DIR"/*; do
      [[ -f "$f" ]] || continue
      first="$(head -n 1 "$f" 2>/dev/null || true)"
      if [[ "$first" == "$SHIM_ID_LINE" ]]; then
        echo "   $([[ $APPLY -eq 1 ]] && echo removing || echo would remove) shim $f (marker match)"
        [[ "$APPLY" -eq 1 ]] && rm -f "$f"
      fi
    done
    # shims.json 元数据是本应用命名文件。
    [[ -f "$DAEMON_DIR/shims.json" ]] && {
      echo "   $([[ $APPLY -eq 1 ]] && echo removing || echo would remove) $DAEMON_DIR/shims.json"
      [[ "$APPLY" -eq 1 ]] && rm -f "$DAEMON_DIR/shims.json"
    }
  fi
  # rc PATH block：marker 定界即归属；删除前一律留时间戳备份（块内容可能含用户改动）。
  for rc in ~/.zshrc ~/.zprofile ~/.bashrc ~/.bash_profile ~/.profile; do
    [[ -f "$rc" ]] || continue
    if grep -q "$SHIM_MARKER_BEGIN" "$rc"; then
      if [[ "$APPLY" -eq 1 ]]; then
        backup="$rc.qioqio-backup-$(date +%Y%m%d-%H%M%S)"
        cp -p "$rc" "$backup"
        # sed 定界删块（替代原 python3 改写；写入方 render_path_block 保证
        # marker 独立成行，行锚定 range delete 与其字符串切分等价）。
        # marker 无 sed 元字符（仅 #、空格、<、>）；begin 在而 end 缺失时保留
        # 原文件只告警——绝不半删，也绝不让 set -e 在已备份后中止整个清理。
        if grep -q "$SHIM_MARKER_END" "$rc"; then
          tmp_rc="$rc.qioqio-tmp-$$"
          # 写回走 cat >（穿透 symlink，保持软链/mode 与原 python open("w") 语义
          # 一致；失败时 rc 可能被截断，但 backup 就在旁边可手工恢复）。
          if sed "/^${SHIM_MARKER_BEGIN}\$/,/^${SHIM_MARKER_END}\$/d" "$rc" > "$tmp_rc" \
            && cat "$tmp_rc" > "$rc"; then
            rm -f "$tmp_rc"
            echo "   removed PATH block from $rc (backup saved beforehand)"
          else
            rm -f "$tmp_rc"
            warn "failed to rewrite $rc; PATH block kept (backup: $backup)"
          fi
        else
          warn "$rc has begin marker without end marker; PATH block kept (backup: $backup)"
        fi
      else
        echo "   would remove PATH block from $rc (backup first)"
      fi
    fi
  done
else
  echo "-- legacy CLI shims / PATH block: kept（加 --remove-shims 才清理）--"
fi

if [[ "$REMOVE_CA" -eq 1 ]]; then
  CA_CERT="$STATE_DIR/ca/qioqio-ca.crt"
  if [[ -s "$CA_CERT" ]]; then
    SHA1="$(openssl x509 -in "$CA_CERT" -noout -fingerprint -sha1 | sed 's/^.*=//; s/://g' | tr 'A-F' 'a-f')"
    echo "-- CA removal: only SHA-1 $SHA1 in login keychain --"
    if [[ "$APPLY" -eq 1 ]]; then
      security delete-certificate -Z "$SHA1" "$HOME/Library/Keychains/login.keychain-db" \
        && echo "   removed" || echo "   not present (nothing to remove)"
    else
      echo "   dry-run: would security delete-certificate -Z $SHA1"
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
  if [[ -f "$PROVIDERS_JSON" ]]; then
    # 主路径 python3：支持两种文档形状——dict（早期手写/旧测试夹具）与数组
    # （archive providers.py 与 Rust ProviderRegistry 两个真实写入方都是数组，
    #   原实现 .keys() 对数组抛异常 → 恒空列 → keychain 清理静默无效）。
    ids=""
    if ! ids="$("$PYTHON3_BIN" -I -c "
import json,sys
try:
    doc = json.load(open(sys.argv[1]))
    provs = doc.get('providers', {})
    if isinstance(provs, dict):
        ids = [str(k) for k in provs.keys()]
    elif isinstance(provs, list):
        ids = [str(p.get('id')) for p in provs
               if isinstance(p, dict) and p.get('id') is not None]
    else:
        ids = []
    print(' '.join(ids))
except Exception as exc:
    print('', end='')
    print('could not parse providers.json: %s' % exc, file=sys.stderr)
" "$PROVIDERS_JSON" 2>/dev/null)"; then
      # 无 python3 兜底：逐行提取数组形状的 "id": "..."（两代写入方一致）。
      ids="$(grep -o '"id"[[:space:]]*:[[:space:]]*"[^"]*"' "$PROVIDERS_JSON" 2>/dev/null \
        | sed 's/.*:[[:space:]]*"//; s/"$//' | tr '\n' ' ')" || ids=""
      if [[ -z "$ids" && -s "$PROVIDERS_JSON" ]]; then
        warn "providers.json 无法无 python3 解析；Keychain 条目全部保留"
      fi
    fi
    for id in $ids; do
      if [[ "$APPLY" -eq 1 ]]; then
        security delete-generic-password -s "QioQio.ProviderKeys" -a "$id" >/dev/null 2>&1 \
          && echo "   removed key for provider: $id" || echo "   no keychain entry for provider: $id"
      else
        echo "   would remove keychain entry for provider: $id"
      fi
    done
  else
    warn "--remove-provider-keys 需要 $PROVIDERS_JSON 仍存在才能列出 provider id（跳过）"
  fi
else
  echo "-- Provider Keys: kept in Keychain（加 --remove-provider-keys 才清理）--"
fi

if [[ "$PURGE_CONFIG" -eq 1 ]]; then
  echo "-- user config dir purge: $APP_DIR --"
  if [[ "$APPLY" -ne 1 ]]; then
    echo "   dry-run: would delete $APP_DIR"
  else
    read -r -p "确认永久删除 ${APP_DIR}（含规则/设置/日志/CA/journal）？输入 DELETE 继续: " answer || answer=""
    if [[ "$answer" == "DELETE" ]]; then
      rm -rf "$APP_DIR" && echo "   removed $APP_DIR"
    else
      echo "   skipped (config dir kept)"
    fi
  fi
else
  echo "-- user config dir: kept: ${APP_DIR}（加 --purge-user-config 才清理）--"
fi

echo
echo "== uninstall complete =="
echo "未触碰：用户原有证书、Clash/Mihomo 配置、其他代理软件配置、用户文件。"
