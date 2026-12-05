#!/usr/bin/env bash
# 校验一个 .app bundle 的打包红线（阶段 8 B 节红线保持 + Stage 9 Rust 迁移新增项）：
#   1) bundle 内绝不允许出现 CA 私钥材料（ca.key / *.p12 / 含 PRIVATE KEY 的
#      *.pem / mitmproxy 目录）；
#   2) entitlements 绝不允许包含未申请的 Network Extension 权限；
#   3) bundle 内不得包含 Python 运行时/脚本材料（Rust daemon 迁移红线：
#      正式运行不依赖 Python/mitmdump，release 不含 Python runtime/venv）；
#   4) 官方 Redirector.app（Network Extension 宿主）必须保持**独立外部依赖**：
#      不得嵌入本 bundle、不得出现在 Contents/ 下（不重签、不分发）；
#   5) 打印真实签名状态（unsigned dev build 是合法结果，只要如实标注）。
#
# 用法：./packaging/verify-bundle.sh /path/to/QioQio.app
set -euo pipefail

APP="${1:-}"
die() { echo "ERROR: $*" >&2; exit 1; }
[[ -d "$APP" ]] || die "usage: $0 /path/to/App.app"
[[ "$APP" == *.app ]] || die "not a .app bundle: $APP"

FAIL=0

echo "== bundle red-line check: $APP =="

# --- 1) CA 私钥材料不得进包 ---
echo "-- private key / CA material scan --"
PKEY_HITS="$(find "$APP" \
  \( -name '*.key' -o -name '*.p12' -o -name '*.pfx' -o -name 'mitmproxy*' -o -name '*ca-key*' \) 2>/dev/null || true)"
if [[ -n "$PKEY_HITS" ]]; then
  echo "FAIL: suspicious key/CA files inside bundle:" >&2
  echo "$PKEY_HITS" >&2
  FAIL=1
fi
# 对所有 .pem / .cer / .crt 做内容级检查（包含 PRIVATE KEY 即违规，证书本身允许）
while IFS= read -r f; do
  [[ -f "$f" ]] || continue
  if grep -qs "BEGIN .*PRIVATE KEY" "$f"; then
    echo "FAIL: private key material inside $f" >&2
    FAIL=1
  fi
done < <(find "$APP" \( -name '*.pem' -o -name '*.cer' -o -name '*.crt' \) 2>/dev/null)
PEM_COUNT="$(find "$APP" \( -name '*.pem' -o -name '*.cer' -o -name '*.crt' \) 2>/dev/null | wc -l | tr -d ' ')"
echo "   cert-like files in bundle: $PEM_COUNT (private key scan done)"

# --- 2) Network Extension entitlement 红线 ---
echo "-- entitlement scan --"
if command -v codesign >/dev/null 2>&1 && codesign -d --entitlements - "$APP" >/dev/null 2>&1; then
  ENT="$(codesign -d --entitlements - "$APP" 2>/dev/null || true)"
  if echo "$ENT" | grep -qE "network-extension|networkextension"; then
    echo "FAIL: network-extension entitlement present (never approved for qioqio)" >&2
    FAIL=1
  else
    echo "   entitlements present; no network-extension keys"
  fi
else
  echo "   no code signature / no embedded entitlements (OK for unsigned dev build)"
fi

# --- 3) Python runtime / 脚本材料不得进包（Rust 迁移红线）---
echo "-- python runtime scan --"
PY_HITS="$(find "$APP" \
  \( -name 'libpython*' -o -name 'python3*' -o -name 'python' -o -name '*.pyc' \
     -o -name 'pyvenv.cfg' -o -name 'mitmdump*' \) 2>/dev/null || true)"
if [[ -n "$PY_HITS" ]]; then
  echo "FAIL: python runtime material inside bundle:" >&2
  echo "$PY_HITS" >&2
  FAIL=1
else
  echo "   no python interpreter / venv / mitmdump inside bundle"
fi

# --- 4) Redirector.app 必须是独立外部依赖（不嵌入、不重签）---
echo "-- redirector embedding scan --"
REDIR_HITS="$(find "$APP" -name '*Redirector*.app' -o -name '*redirector*.app' 2>/dev/null || true)"
if [[ -n "$REDIR_HITS" ]]; then
  echo "FAIL: Redirector.app must stay an external dependency; never embed it:" >&2
  echo "$REDIR_HITS" >&2
  FAIL=1
else
  echo "   no embedded Redirector.app (external dependency preserved)"
fi

# --- 5) 签名状态如实报告 ---
echo "-- signature status --"
if command -v codesign >/dev/null 2>&1; then
  if codesign -dv "$APP" 2>&1 | sed 's/^/   /'; then
    :
  else
    echo "   UNSIGNED (acceptable only as a local dev build; never distribute)"
  fi
fi
if command -v spctl >/dev/null 2>&1; then
  spctl -a -vv "$APP" 2>&1 | sed 's/^/   spctl: /' || true
fi

# --- 6) 基本身份信息 ---
APP_NAME_DIR="$(basename "$APP")"
[[ "$APP_NAME_DIR" == "QioQio.app" ]] || { echo "FAIL: bundle directory must be QioQio.app, got $APP_NAME_DIR" >&2; FAIL=1; }
PLIST="$APP/Contents/Info.plist"
read_plist_key() {
  local plist="$1" key="$2"
  if [[ -x /usr/libexec/PlistBuddy ]]; then
    /usr/libexec/PlistBuddy -c "Print :${key}" "$plist" 2>/dev/null || echo '?'
  elif command -v python3 >/dev/null 2>&1; then
    python3 -c 'import plistlib,sys; print(plistlib.load(open(sys.argv[1],"rb")).get(sys.argv[2],"?"))' "$plist" "$key" 2>/dev/null || echo '?'
  else
    echo '?'
  fi
}

if [[ -f "$PLIST" ]]; then
  ID="$(read_plist_key "$PLIST" CFBundleIdentifier)"
  BUNDLE_NAME="$(read_plist_key "$PLIST" CFBundleName)"
  DISPLAY_NAME="$(read_plist_key "$PLIST" CFBundleDisplayName)"
  VER="$(read_plist_key "$PLIST" CFBundleShortVersionString)"
  echo "-- identity: bundleId=$ID name=$BUNDLE_NAME displayName=$DISPLAY_NAME version=$VER"
  [[ "$ID" == "com.qioqio.desktop" ]] || { echo "FAIL: unexpected bundle id $ID" >&2; FAIL=1; }
  [[ "$BUNDLE_NAME" == "QioQio" ]] || { echo "FAIL: CFBundleName must be QioQio, got $BUNDLE_NAME" >&2; FAIL=1; }
  [[ "$DISPLAY_NAME" == "QioQio" ]] || { echo "FAIL: CFBundleDisplayName must be QioQio, got $DISPLAY_NAME" >&2; FAIL=1; }
fi

if [[ "$FAIL" -ne 0 ]]; then
  echo "== VERIFY: FAIL ==" >&2
  exit 1
fi
echo "== VERIFY: PASS (red-lines clean; signature status printed above) =="
