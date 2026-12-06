#!/usr/bin/env bash
# Release 构建管线（v0.8 纯 Rust 统一架构：qioqiod + qioqio-harness + 原生 GPUI QioQio.app）。
# 无 Tauri、无 Node/pnpm、无 Python 运行时。
set -euo pipefail

GATEWAY_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORKSPACE_ROOT="$(cd "$GATEWAY_ROOT/.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$WORKSPACE_ROOT/target}"
VERSION="$(grep -m1 '^version' "$WORKSPACE_ROOT/Cargo.toml" | sed 's/.*"\(.*\)".*/\1/')"
TARGET_TRIPLE="$(uname -m)-$(uname | tr '[:upper:]' '[:lower:]')"
OUT_ROOT="${QIOQIO_PACK_OUT:-$WORKSPACE_ROOT/target/pack}"
STAGE_DIR="$OUT_ROOT/qioqio-rust-$VERSION-unsigned-$(date +%Y%m%d-%H%M%S)"
MANIFEST="$STAGE_DIR/RELEASE-MANIFEST.txt"

echo "== qioqio release pipeline (pure Rust qioqiod + GPUI desktop) =="
echo "   version: $VERSION   target: $TARGET_TRIPLE"
echo "   stage  : $STAGE_DIR"
echo

command -v cargo >/dev/null 2>&1 || { echo "MISSING: cargo"; exit 1; }
mkdir -p "$STAGE_DIR"

# sccache 编译 objc2-app-kit 这类巨型生成绑定时会打满文件描述符（EMFILE: Too many open files）。
# 打包管线直接调用 rustc 绕过 sccache：cargo 将空值 RUSTC_WRAPPER 视为禁用，
# 且优先级高于 ~/.cargo/config.toml 里的 rustc-wrapper 配置。
export RUSTC_WRAPPER=""
export RUSTC_WORKSPACE_WRAPPER=""

echo "== step 1/5: quick gates (contract + desktop) =="
(cd "$WORKSPACE_ROOT" && cargo test -p qioqio-contract -p qioqio-desktop -q)

echo "== step 2/5: build unified daemon & CLI (pure Rust) =="
(cd "$WORKSPACE_ROOT" && cargo build --release -p qioqiod -p qioqio-cli)
cp -p "$TARGET_ROOT/release/qioqiod" "$STAGE_DIR/qioqiod"
cp -p "$TARGET_ROOT/release/qioqio-harness" "$STAGE_DIR/qioqio-harness"

echo "== step 3/5: build native GPUI desktop bundle =="
"$GATEWAY_ROOT/packaging/build-app.sh" --out "$STAGE_DIR" "$@"

APP_FILE="$(find "$STAGE_DIR" -maxdepth 2 -name 'QioQio.app' | head -1)"
[[ -n "$APP_FILE" ]] || { echo "MISSING: built QioQio.app"; exit 1; }

echo "== step 4/5: bundle red-line verify =="
"$GATEWAY_ROOT/packaging/verify-bundle.sh" "$APP_FILE"

echo "== step 5/5: manifest + checksums =="
{
  echo "version=$VERSION"
  echo "target=$TARGET_TRIPLE"
  echo "runtime=pure-rust-gpui (zero Tauri/WebView/Python)"
  echo "artifacts=qioqiod,qioqio-harness,QioQio.app"
  echo "external-dependency=Redirector.app (never embedded)"
} > "$MANIFEST"
cat "$MANIFEST"
