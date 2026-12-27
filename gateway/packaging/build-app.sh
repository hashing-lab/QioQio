#!/usr/bin/env bash
# 构建纯 Rust GPUI 桌面应用（QioQio.app）。无 Tauri、无 WebView、无 Node/pnpm 依赖。
#
# 用法：
#   ./packaging/build-app.sh [--universal] [--debug] [--out DIR]
#
# 行为边界：
#   - 默认构建 unsigned dev bundle 并明确标注；仅在显式提供 QIOQIO_SIGNING_IDENTITY 时签名；
#   - 不把任何 CA 私钥/运行时秘密放进 bundle（build 后立即通过 verify-bundle.sh 复核）；
#   - daemon（qioqiod）与桌面壳分开构建，launchd 安装见 install-daemon.sh。
set -euo pipefail

GATEWAY_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORKSPACE_ROOT="$(cd "$GATEWAY_ROOT/.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$WORKSPACE_ROOT/target}"
OUT_ROOT="${QIOQIO_PACK_OUT:-$WORKSPACE_ROOT/target/pack}"
ARCH="$(uname -m)"
TARGET="${ARCH}-apple-darwin"
UNIVERSAL=0
DEBUG=0
IDENTITY="${QIOQIO_SIGNING_IDENTITY:-}"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --universal) UNIVERSAL=1; shift ;;
    --debug) DEBUG=1; shift ;;
    --out) OUT_ROOT="$2"; shift 2 ;;
    --out=*) OUT_ROOT="${1#--out=}"; shift ;;
    *) shift ;;
  esac
done

die() { echo "ERROR: $*" >&2; exit 1; }
command -v cargo >/dev/null 2>&1 || die "cargo not found"

VERSION="$(python3 "$WORKSPACE_ROOT/scripts/version.py" current)"
SHORT_VERSION="${VERSION%%-*}"
PROFILE_DIR=release
BUILD_FLAGS=(--release)
if [[ "$DEBUG" -eq 1 ]]; then
  PROFILE_DIR=debug
  BUILD_FLAGS=()
fi

STAMP="$(date +%Y%m%d-%H%M%S)"
SIGN_TAG="unsigned"
[[ -n "$IDENTITY" ]] && SIGN_TAG="signed"
OUT_DIR="$OUT_ROOT/qioqio-$SIGN_TAG-dev-$TARGET-$STAMP"
APP_DIR="$OUT_DIR/QioQio.app"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

echo "== qioqio native GPUI desktop build =="
echo "   version   : $VERSION"
echo "   host arch : $ARCH"
echo "   profile   : $PROFILE_DIR"
echo "   signing   : $SIGN_TAG (identity: ${IDENTITY:-<none>})"
echo "   out       : $APP_DIR"

if [[ "$UNIVERSAL" -eq 1 && "$(uname)" == "Darwin" ]]; then
  TARGET="universal-apple-darwin"
  (cd "$WORKSPACE_ROOT" && cargo build ${BUILD_FLAGS[@]+"${BUILD_FLAGS[@]}"} -p qioqio-desktop -p qioqiod -p qioqio-cli --target aarch64-apple-darwin)
  (cd "$WORKSPACE_ROOT" && cargo build ${BUILD_FLAGS[@]+"${BUILD_FLAGS[@]}"} -p qioqio-desktop -p qioqiod -p qioqio-cli --target x86_64-apple-darwin)
  for bin in qioqio-desktop qioqiod qioqio-harness; do
    lipo -create \
      "$TARGET_ROOT/aarch64-apple-darwin/$PROFILE_DIR/$bin" \
      "$TARGET_ROOT/x86_64-apple-darwin/$PROFILE_DIR/$bin" \
      -output "$APP_DIR/Contents/MacOS/$bin"
  done
else
  (cd "$WORKSPACE_ROOT" && cargo build ${BUILD_FLAGS[@]+"${BUILD_FLAGS[@]}"} -p qioqio-desktop -p qioqiod -p qioqio-cli)
  for bin in qioqio-desktop qioqiod qioqio-harness; do
    cp -p "$TARGET_ROOT/$PROFILE_DIR/$bin" "$APP_DIR/Contents/MacOS/$bin"
  done
fi

# 2) 官方图标与 Info.plist（严格保留 com.qioqio.desktop / QioQio / qioqio:// URI）
ICONS_DIR="$WORKSPACE_ROOT/crates/desktop/assets/icons"
[[ -f "$ICONS_DIR/icon.icns" ]] && cp -p "$ICONS_DIR/icon.icns" "$APP_DIR/Contents/Resources/icon.icns"
[[ -f "$ICONS_DIR/icon.png" ]] && cp -p "$ICONS_DIR/icon.png" "$APP_DIR/Contents/Resources/icon.png"

cat > "$APP_DIR/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key>
  <string>com.qioqio.desktop</string>
  <key>CFBundleName</key>
  <string>QioQio</string>
  <key>CFBundleDisplayName</key>
  <string>QioQio</string>
  <key>CFBundleExecutable</key>
  <string>qioqio-desktop</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${SHORT_VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${VERSION}</string>
  <key>CFBundleIconFile</key>
  <string>icon.icns</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSMicrophoneUsageDescription</key>
  <string>QioQio uses the microphone for local voice-to-text input.</string>
  <key>NSSpeechRecognitionUsageDescription</key>
  <string>QioQio uses on-device speech recognition to transcribe voice input into the composer.</string>
  <key>CFBundleURLTypes</key>
  <array>
    <dict>
      <key>CFBundleURLName</key>
      <string>com.qioqio.desktop.uri</string>
      <key>CFBundleTypeRole</key>
      <string>Viewer</string>
      <key>CFBundleURLSchemes</key>
      <array>
        <string>qioqio</string>
      </array>
    </dict>
  </array>
</dict>
</plist>
EOF

if [[ -n "$IDENTITY" && "$(uname)" == "Darwin" ]]; then
  codesign --force --options runtime --sign "$IDENTITY" "$APP_DIR"
fi

{
  if [[ -n "$IDENTITY" ]]; then
    echo "buildKind=signed-dev-build (not notarized)"
  else
    echo "buildKind=unsigned-dev-build"
  fi
  echo "runtime=native-gpui (zero Tauri/WebView)"
  echo "target=$TARGET"
  echo "hostArch=$ARCH"
  echo "appBundle=QioQio.app"
  echo "builtAt=$STAMP"
  echo "gitHead=$(git -C "$WORKSPACE_ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)"
} > "$OUT_DIR/BUILD-INFO.txt"

"$GATEWAY_ROOT/packaging/verify-bundle.sh" "$APP_DIR" || {
  echo "ERROR: verify-bundle failed; removing output" >&2
  rm -rf "$OUT_DIR"
  exit 1
}

echo
echo "== done =="
echo "bundle: $APP_DIR"
echo "info:   $OUT_DIR/BUILD-INFO.txt"
