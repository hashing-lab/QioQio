#!/usr/bin/env bash
# QioQio CLI PATH Shim 安装包装器：转交 Rust CLI `qioqio shim` 执行。
#
# 安全约束：
# - 仅安装/卸载带 `# qioqio cli-integration shim` 标记的 wrapper；
# - 绝不覆盖既有的非 QioQio 可执行文件；
# - 绝不静默修改 shell rc 文件（仅在显式传入 `--rc-file` 时修改可逆 marker 块）。
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

find_qioqio_bin() {
  if [[ -n "${QIOQIO_BIN:-}" && -x "${QIOQIO_BIN}" ]]; then
    printf '%s\n' "${QIOQIO_BIN}"
    return 0
  fi
  if command -v qioqio >/dev/null 2>&1; then
    command -v qioqio
    return 0
  fi
  for cand in \
    "${HOME}/.local/share/qioqio/bin/qioqio" \
    "${ROOT_DIR}/target/release/qioqio" \
    "${ROOT_DIR}/target/debug/qioqio"; do
    if [[ -x "${cand}" ]]; then
      printf '%s\n' "${cand}"
      return 0
    fi
  done
  return 1
}

if ! BIN="$(find_qioqio_bin)"; then
  echo "qioqio binary not found; build with 'cargo build --release -p qioqio-cli --offline' or set QIOQIO_BIN" >&2
  exit 1
fi

if [[ $# -eq 0 ]]; then
  exec "${BIN}" shim install
fi
exec "${BIN}" shim "$@"
