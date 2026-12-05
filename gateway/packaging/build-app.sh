#!/usr/bin/env bash
# 构建桌面壳（Tauri 2）dev bundle。arm64 优先；无签名证书时产出 unsigned
# dev build 并在产物名与输出中明确标注。
#
# 用法：
#   ./packaging/build-app.sh [--universal] [--debug] [--out DIR]
#
# 行为边界：
#   - 不签名、不公证、不修改系统；--identity 需要 macOS 钥匙串中的合法
#     Developer ID（未提供即 unsigned）；
#   - 不把任何 CA 私钥/运行时秘密放进 bundle（build 后可用 verify-bundle.sh 复核）；
#   - daemon（Rust binary，target/release/qioqio-daemon）不在此构建；
#     由 build-release.sh 分开构建，launchd 安装见 install-daemon.sh。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_ROOT="${QIOQIO_PACK_OUT:-$ROOT/target/pack}"
ARCH="$(uname -m)"
TARGET="aarch64-apple-darwin"   # arm64 优先（阶段 8 B）
UNIVERSAL=0
DEBUG=0
IDENTITY="${QIOQIO_SIGNING_IDENTITY:-}"

for arg in "$@"; do
  case "$arg" in
    --universal) UNIVERSAL=1 ;;
    --debug) DEBUG=1 ;;
    --out) : ;;          # 值在下一个循环元素里，见 shift 处理
    --out=*|*) true ;;
  esac
done
# 简单解析 --out DIR（成对参数）
while [[ $# -gt 0 ]]; do
  case "$1" in
    --out) OUT_ROOT="$2"; shift 2 ;;
    *) shift ;;
  esac
done

die() { echo "ERROR: $*" >&2; exit 1; }
command -v pnpm >/dev/null 2>&1 || die "pnpm not found"
command -v cargo >/dev/null 2>&1 || die "cargo not found"

if [[ "$UNIVERSAL" -eq 1 ]]; then
  TARGET="universal-apple-darwin"
  rustup target list --installed | grep -q aarch64-apple-darwin || rustup target add aarch64-apple-darwin
  rustup target list --installed | grep -q x86_64-apple-darwin || rustup target add x86_64-apple-darwin
fi

STAMP="$(date +%Y%m%d-%H%M%S)"
SIGN_TAG="unsigned"
[[ -n "$IDENTITY" ]] && SIGN_TAG="signed"
OUT_DIR="$OUT_ROOT/qioqio-$SIGN_TAG-dev-$TARGET-$STAMP"
mkdir -p "$OUT_DIR"

echo "== qioqio desktop shell dev build =="
echo "   host arch : $ARCH"
echo "   target    : $TARGET"
echo "   signing   : $SIGN_TAG (identity: ${IDENTITY:-<none>})"
echo "   out       : $OUT_DIR"

# 1) 前端产物（tsc + vite build，生产无 demo）
pnpm -C "$ROOT/app" build

# 2) Tauri bundle
# 默认只产 .app（--bundles app）：DMG 步骤走 Finder AppleScript，无人值守
# 下曾实测超时失败（stage-8 报告 §D）；需要 DMG 时显式
# QIOQIO_TAURI_BUNDLES="app dmg" 重跑。
PROFILE_DIR=release
[[ "$DEBUG" -eq 1 ]] && PROFILE_DIR=debug
# 清理大小写不敏感 APFS 上遗留的小写 qioqio.app，确保严格产出 QioQio.app
for bdir in \
  "$ROOT/app/src-tauri/target/$TARGET/$PROFILE_DIR/bundle/macos" \
  "$ROOT/target/$TARGET/$PROFILE_DIR/bundle/macos" \
  "$ROOT/target/$PROFILE_DIR/bundle/macos"; do
  [[ -d "$bdir" ]] && rm -rf "$bdir"/*.app
done
BUILD_ARGS=(--target "$TARGET" --bundles "${QIOQIO_TAURI_BUNDLES:-app}")
[[ "$DEBUG" -eq 1 ]] && BUILD_ARGS+=(--debug)
if [[ -n "$IDENTITY" ]]; then
  # 仅当用户显式提供 identity 才签名；本脚本绝不自行选择证书。
  (cd "$ROOT/app" && QIOQIO_SIGNING_IDENTITY="$IDENTITY" pnpm tauri build "${BUILD_ARGS[@]}")
else
  (cd "$ROOT/app" && pnpm tauri build "${BUILD_ARGS[@]}")
fi

# 3) 收集产物 + 明确标注
# Tauri 是 workspace 成员：bundle 落在 workspace 根 target/（stage-8 清单 §2.4
# 实录），不在 app/src-tauri/target/；两处都探测以兼容独立/成员两种布局。
SRC_BUNDLE="$ROOT/app/src-tauri/target/$TARGET/$PROFILE_DIR/bundle/macos"
[[ -d "$SRC_BUNDLE" ]] || SRC_BUNDLE="$ROOT/target/$TARGET/$PROFILE_DIR/bundle/macos"
[[ -d "$SRC_BUNDLE" ]] || SRC_BUNDLE="$ROOT/target/$PROFILE_DIR/bundle/macos"
[[ -d "$SRC_BUNDLE" ]] || die "bundle directory not found after build (looked under workspace and app/src-tauri target dirs)"

APP_PATH="$(find "$SRC_BUNDLE" -maxdepth 1 -name '*.app' | head -1)"
[[ -n "$APP_PATH" ]] || die "no .app found in $SRC_BUNDLE"
cp -R "$APP_PATH" "$OUT_DIR/"

{
  if [[ -n "$IDENTITY" ]]; then
    echo "buildKind=signed-dev-build (not notarized)"
  else
    echo "buildKind=unsigned-dev-build"
  fi
  echo "target=$TARGET"
  echo "hostArch=$ARCH"
  echo "appBundle=$(basename "$APP_PATH")"
  echo "builtAt=$STAMP"
  echo "gitHead=$(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)"
} > "$OUT_DIR/BUILD-INFO.txt"

if [[ -z "$IDENTITY" ]]; then
  cat >> "$OUT_DIR/BUILD-INFO.txt" <<'EOF'
NOTICE: this is an UNSIGNED DEVELOPMENT BUILD.
        It has not been signed, notarized, or scanned by Gatekeeper.
        It must never be distributed to end users.
EOF
fi

# 4) 立即自检：bundle 里不允许出现 CA 私钥材料 / 未申请的 entitlement
"$ROOT/packaging/verify-bundle.sh" "$OUT_DIR/$(basename "$APP_PATH")" || {
  echo "ERROR: verify-bundle failed; removing output" >&2
  rm -rf "$OUT_DIR"
  exit 1
}

echo
echo "== done =="
echo "bundle: $OUT_DIR/$(basename "$APP_PATH")"
echo "info:   $OUT_DIR/BUILD-INFO.txt"
