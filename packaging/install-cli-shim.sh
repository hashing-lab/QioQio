#!/usr/bin/env bash
# [RETIRED — Stage 9 Rust 迁移] CLI PATH Shim 安装器。
#
# 本脚本在 Python MVP 时代复用 router/shim.py 实现（阶段 8 C 节）。Stage 9
# Python→Rust 迁移后：
#   - router/shim.py 已随 Python 实现归档至 archive/python-legacy/（红线：
#     打包脚本不得 import 归档 Python）；
#   - Rust CLI（crates/qioqio-cli）尚未实现 shim 子命令（现状子命令仅：
#     health/status/config/settings/requests/usage/providers/policy/ingress/
#     diagnostics/dry-run/events/shutdown/ca）。
# 因此本脚本**当前无可用实现**：直接如实退出，绝不假装安装成功，
# 也绝不写任何文件。qioqio-daemon binary 的安装见 install-daemon.sh
# （binary 落位于 ~/.local/share/qioqio/bin，与旧 shim 目录约定一致）。
#
# 未来 Rust CLI 补齐 `qioqio shim install/uninstall` 后，本脚本恢复为
# 对应包装器（保留 marker PATH block + 内容级归属判定语义）。
set -euo pipefail

cat >&2 <<'EOF'
== install-cli-shim.sh: NOT AVAILABLE（Rust 迁移阶段）==

原因：
  - Python 实现（router/shim.py）已归档至 archive/python-legacy/；
  - Rust CLI 尚无 shim 子命令（见 crates/qioqio-cli/src/main.rs）。

替代路径：
  1) 安装 daemon binary：./packaging/install-daemon.sh（dry-run 默认，--apply 生效）
  2) 若你需要把 `qioqio` CLI 加入 PATH：手动 export PATH="$HOME/.local/share/qioqio/bin:$PATH"
     （安装器只装 binary，绝不自动改写你的 shell rc 文件）

现状记录：docs/implementation/KNOWN-LIMITATIONS.md（CLI shim 缺口）。
EOF
exit 1
