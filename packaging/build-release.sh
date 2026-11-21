#!/usr/bin/env bash
# Release 构建管线骨架（阶段 8 B 节）。本脚本可重复执行，但 release 级步骤
# （签名 / 公证）需要用户本人的 Developer ID 与 App Store Connect 凭据；
# 无凭据时只在本地产出 unsigned dev build 并显式标注，绝不伪造 release。
#
# 用法：
#   ./packaging/build-release.sh            # 本地 unsigned dev build + 校验 + 校验和
#   QIOQIO_SIGNING_IDENTITY="Developer ID Application: ..." ./packaging/build-release.sh
#   QIOQIO_NOTARIZE=1 +APPLE_ID+TEAM+PASSWORD 环境变量（见下方 NOTarization 段）
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="$(grep -m1 '^version' "$ROOT/Cargo.toml" | sed 's/.*"\(.*\)".*/\1/')"

echo "== qioqio release pipeline (skeleton) =="
echo "   version: $VERSION"
echo

# --- 0) 预检 ---
command -v pnpm >/dev/null 2>&1 || { echo "MISSING: pnpm"; exit 1; }
command -v cargo >/dev/null 2>&1 || { echo "MISSING: cargo"; exit 1; }
if ! command -v rustup >/dev/null 2>&1; then
  echo "WARN: rustup 不在 PATH；--universal 需要它管理 x86_64 target"
fi

# --- 1) 测试门（快速子集；完整套件由外部统一复验，见 RELEASE-CHECKLIST）---
echo "== step 1/5: quick gates =="
cargo test -p qioqio-app -q
cargo test -p qioqio-core -q
echo "   rust gates OK"

# --- 2) 构建（arm64 优先）---
echo "== step 2/5: build (unsigned unless identity provided) =="
"$ROOT/packaging/build-app.sh" "$@"

# --- 3) 公证（仅当显式提供全部凭据；本轮/无人值守绝不执行）---
if [[ "${QIOQIO_NOTARIZE:-0}" == "1" ]]; then
  if [[ -z "${APPLE_ID:-}" || -z "${APPLE_TEAM_ID:-}" || -z "${APPLE_APP_SPECIFIC_PASSWORD:-}" ]]; then
    echo "SKIP: notarization requires APPLE_ID / APPLE_TEAM_ID / APPLE_APP_SPECIFIC_PASSWORD"
    echo "      产物保持为「已签名未公证」并如实标注"
  else
    echo "== step 3/5: notarization (user-authorized run only) =="
    APP_FILE="$(find "${QIOQIO_PACK_OUT:-$ROOT/target/pack}" -maxdepth 2 -name '*.app' -newer "$ROOT/Cargo.toml" | head -1)"
    ZIP_FILE="${APP_FILE%.app}.zip"
    ditto -c -k --keepParent "$APP_FILE" "$ZIP_FILE"
    xcrun notarytool submit "$ZIP_FILE" \
      --apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" \
      --password "$APPLE_APP_SPECIFIC_PASSWORD" --wait
    xcrun stapler staple "$APP_FILE"
  fi
else
  echo "== step 3/5: notarization SKIPPED (QIOQIO_NOTARIZE != 1) =="
fi

# --- 4) 校验 ---
echo "== step 4/5: bundle red-line verify =="
APP_FILE="$(find "${QIOQIO_PACK_OUT:-$ROOT/target/pack}" -maxdepth 2 -name '*.app' | sort | tail -1)"
[[ -n "$APP_FILE" ]] || { echo "MISSING: built .app"; exit 1; }
"$ROOT/packaging/verify-bundle.sh" "$APP_FILE"

# --- 5) 校验和 ---
echo "== step 5/5: checksums =="
OUT_DIR="$(dirname "$APP_FILE")"
(
  cd "$OUT_DIR"
  shasum -a 256 "$(basename "$APP_FILE")" > SHA256SUMS.txt
  cat SHA256SUMS.txt
)

cat <<'EOF'

== 产物清单 ==
  .app bundle        （BUILD-INFO.txt 内标注 unsigned-dev-build 或 signed-dev-build）
  SHA256SUMS.txt
  注意：以上都不是可分发 release。分发的 release 需完成
  RELEASE-CHECKLIST.md 中的签名/公证/人工验收项。
EOF
