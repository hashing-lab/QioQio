#!/usr/bin/env bash
# Release 构建管线（Stage 9 Rust 迁移版）。
#
# daemon 与桌面 app **分开构建**：
#   - daemon：cargo build --release -p qioqio-daemon（纯 Rust，无 Python 运行时）
#   - app  ：packaging/build-app.sh（Tauri 桌面壳，pnpm + tauri build）
# 产物统一收进 ${QIOQIO_PACK_OUT}（默认 target/pack），并写 RELEASE-MANIFEST.txt
# 记录 version / target / sha256；release 目录红线：不含 Python runtime/venv、
# 不含 CA 私钥材料。
#
# 本脚本可重复执行，但 release 级步骤（签名/公证）需要用户本人的 Developer ID
# 与 App Store Connect 凭据；无凭据时只在本地产出 unsigned dev build 并显式
# 标注，绝不伪造 release。
#
# 用法：
#   ./packaging/build-release.sh            # 本地 unsigned dev build + 校验 + 校验和
#   QIOQIO_SIGNING_IDENTITY="Developer ID Application: ..." ./packaging/build-release.sh
#   QIOQIO_NOTARIZE=1 +APPLE_ID/TEAM/PASSWORD 环境变量（见 NOTarization 段）
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="$(grep -m1 '^version' "$ROOT/Cargo.toml" | sed 's/.*"\(.*\)".*/\1/')"
TARGET_TRIPLE="$(uname -m)-apple-darwin"
OUT_ROOT="${QIOQIO_PACK_OUT:-$ROOT/target/pack}"
STAGE_DIR="$OUT_ROOT/qioqio-rust-$VERSION-unsigned-$(date +%Y%m%d-%H%M%S)"
MANIFEST="$STAGE_DIR/RELEASE-MANIFEST.txt"

echo "== qioqio release pipeline (Rust daemon + Tauri app) =="
echo "   version: $VERSION   target: $TARGET_TRIPLE"
echo "   stage  : $STAGE_DIR"
echo

# --- 0) 预检 ---
command -v pnpm >/dev/null 2>&1 || { echo "MISSING: pnpm"; exit 1; }
command -v cargo >/dev/null 2>&1 || { echo "MISSING: cargo"; exit 1; }
if ! command -v rustup >/dev/null 2>&1; then
  echo "WARN: rustup 不在 PATH；--universal 需要它管理 x86_64 target"
fi

mkdir -p "$STAGE_DIR"

# --- 1) 快速测试门（完整套件由外部统一复验，见 RELEASE-CHECKLIST §2.1）---
echo "== step 1/6: quick gates (contract + core) =="
cargo test -p qioqio-contract -q
cargo test -p qioqio-core -q
echo "   rust gates OK"

# --- 2) daemon 构建（与 app 分开；纯 Rust，无 Python）---
echo "== step 2/6: build daemon (cargo, no python) =="
cargo build --release -p qioqio-daemon
DAEMON_BIN="$ROOT/target/release/qioqio-daemon"
[[ -x "$DAEMON_BIN" ]] || { echo "MISSING: $DAEMON_BIN"; exit 1; }
cp -p "$DAEMON_BIN" "$STAGE_DIR/qioqio-daemon"
# CLI 一并产出（token 自动发现 / ca 子命令）。
cargo build --release -p qioqio-cli
CLI_BIN="$ROOT/target/release/qioqio-cli"
if [[ -x "$CLI_BIN" ]]; then cp -p "$CLI_BIN" "$STAGE_DIR/qioqio"; else
  echo "WARN: qioqio-cli binary not built; skipping CLI artifact"
fi

# --- 3) app 构建（Tauri 桌面壳；不嵌 daemon binary）---
echo "== step 3/6: build desktop app (tauri) =="
"$ROOT/packaging/build-app.sh" "$@"

# --- 4) 公证（仅当显式提供全部凭据；无人值守绝不执行）---
if [[ "${QIOQIO_NOTARIZE:-0}" == "1" ]]; then
  if [[ -z "${APPLE_ID:-}" || -z "${APPLE_TEAM_ID:-}" || -z "${APPLE_APP_SPECIFIC_PASSWORD:-}" ]]; then
    echo "SKIP: notarization requires APPLE_ID / APPLE_TEAM_ID / APPLE_APP_SPECIFIC_PASSWORD"
    echo "      产物保持为「已签名未公证」并如实标注"
  else
    echo "== step 4/6: notarization (user-authorized run only) =="
    APP_FILE="$(find "${QIOQIO_PACK_OUT:-$ROOT/target/pack}" -maxdepth 2 -name '*.app' -newer "$ROOT/Cargo.toml" | head -1)"
    ZIP_FILE="${APP_FILE%.app}.zip"
    ditto -c -k --keepParent "$APP_FILE" "$ZIP_FILE"
    xcrun notarytool submit "$ZIP_FILE" \
      --apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" \
      --password "$APPLE_APP_SPECIFIC_PASSWORD" --wait
    xcrun stapler staple "$APP_FILE"
  fi
else
  echo "== step 4/6: notarization SKIPPED (QIOQIO_NOTARIZE != 1) =="
fi

# --- 5) 收集 app 产物 + 校验 ---
echo "== step 5/6: bundle red-line verify =="
APP_FILE="$(find "$OUT_ROOT" -maxdepth 2 -name '*.app' -newer "$ROOT/Cargo.toml" | sort | tail -1)"
[[ -n "$APP_FILE" ]] || { echo "MISSING: built .app"; exit 1; }
cp -R "$APP_FILE" "$STAGE_DIR/"
"$ROOT/packaging/verify-bundle.sh" "$STAGE_DIR/$(basename "$APP_FILE")"

# --- 6) 清单 + 校验和 + release 红线扫描 ---
echo "== step 6/6: manifest + checksums =="
APP_BASENAME="$(basename "$APP_FILE")"
# .app 是目录，shasum 不能直接哈希：打包为 zip 再取校验和（分发物同形）。
ditto -c -k --keepParent "$STAGE_DIR/$APP_BASENAME" "$STAGE_DIR/$APP_BASENAME.zip"
APP_SHA="$(cd "$STAGE_DIR" && shasum -a 256 "$APP_BASENAME.zip" | awk '{print $1}')"
DAEMON_SHA="$(cd "$STAGE_DIR" && shasum -a 256 qioqio-daemon | awk '{print $1}')"
{
  echo "artifact=qioqio-daemon"
  echo "  version=$("$STAGE_DIR/qioqio-daemon" --version 2>/dev/null || echo "qioqio-daemon $VERSION")"
  echo "  target=$TARGET_TRIPLE (build: cargo build --release -p qioqio-daemon)"
  echo "  sha256=$DAEMON_SHA"
  if [[ -f "$STAGE_DIR/qioqio" ]]; then
    echo "artifact=qioqio (cli)"
    echo "  version=$("$STAGE_DIR/qioqio" --version 2>/dev/null || echo unknown)"
    echo "  target=$TARGET_TRIPLE"
    echo "  sha256=$(cd "$STAGE_DIR" && shasum -a 256 qioqio | awk '{print $1}')"
  fi
  echo "artifact=$APP_BASENAME (checksum via $APP_BASENAME.zip)"
  echo "  version=$(grep -m1 '"version"' "$ROOT/app/src-tauri/tauri.conf.json" | sed 's/[^0-9.]*//g')"
  echo "  target=$TARGET_TRIPLE (build: pnpm tauri build)"
  echo "  sha256=$APP_SHA"
  echo "  signature=unsigned-dev-build（分发前必须完成 RELEASE-CHECKLIST §4/§5）"
  echo "external-dependency=Redirector.app：官方 Network Extension 宿主，独立分发、"
  echo "  不嵌入本 bundle、不重签（见 packaging/README.md 边界）"
} > "$MANIFEST"
cat "$MANIFEST"

(
  cd "$STAGE_DIR"
  {
    shasum -a 256 qioqio-daemon "$APP_BASENAME.zip" RELEASE-MANIFEST.txt
    [[ -f qioqio ]] && shasum -a 256 qioqio
  } > SHA256SUMS.txt
  cat SHA256SUMS.txt
)

# --- release 红线扫描：stage 目录不得含 Python runtime / venv / CA 私钥 ---
FAIL=0
PY_HITS="$(find "$STAGE_DIR" \( -name 'libpython*' -o -name 'python3*' -o -name '*.pyc' -o -name 'pyvenv.cfg' \) 2>/dev/null || true)"
if [[ -n "$PY_HITS" ]]; then
  echo "FAIL: python runtime material inside release dir:" >&2
  echo "$PY_HITS" >&2
  FAIL=1
fi
while IFS= read -r f; do
  if grep -qs "BEGIN .*PRIVATE KEY" "$f"; then
    echo "FAIL: private key material inside $f" >&2
    FAIL=1
  fi
done < <(find "$STAGE_DIR" \( -name '*.pem' -o -name '*.key' -o -name '*.p12' \) 2>/dev/null)
if [[ "$FAIL" -ne 0 ]]; then
  echo "== RELEASE: FAIL（见上方红线违规）==" >&2
  exit 1
fi

cat <<'EOF'

== 产物清单 ==
  qioqio-daemon      （纯 Rust daemon binary；无 Python 运行时依赖）
  qioqio             （CLI，可选）
  <name>.app bundle  （BUILD-INFO.txt 内标注 unsigned-dev-build 或 signed-dev-build）
  RELEASE-MANIFEST.txt / SHA256SUMS.txt
  注意：以上都不是可分发 release。分发的 release 需完成
  RELEASE-CHECKLIST.md 中的签名/公证/人工验收项；官方 Redirector.app
  作为独立外部依赖单独分发，不嵌入上述任何产物。
EOF
