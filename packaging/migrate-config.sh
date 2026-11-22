#!/usr/bin/env bash
# [RETIRED — Stage 9 Rust 迁移] 配置迁移入口。
#
# Python MVP 时代本脚本复用 router/migration.py（阶段 8 C 节）。Stage 9 后
# 迁移逻辑由 Rust daemon **启动时自动执行**（红线：打包脚本不得 import 归档
# Python）：
#   - crates/qioqio-daemon/src/config.rs load_migrating()：
#       · 文件缺失 → 写默认（首次运行）；
#       · schema_version 偏旧 → 升到当前版本后回写；
#       · 权限过宽 → 收紧 0600；
#       · 损坏 → 原字节保留、隔离为 <name>.json.corrupt-<epoch>，再写默认；
#   - 接线点：crates/qioqio-daemon/src/supervisor.rs:538（daemon serve 启动路径）。
#
# 因此本脚本**无事可做**：退出 0，零写入。传 --apply 只会得到同样的说明
# （迁移不再需要显式批准——写回的只有 daemon 自己 config 文件的 schema/权限位，
# 用户字段内容原样保留；损坏隔离永不删除原文件）。
set -euo pipefail

cat <<'EOF'
== migrate-config.sh: RETIRED（Rust 迁移阶段）==

配置迁移已内置于 Rust daemon 启动路径（自动、原子、0600）：
  load_migrating() @ crates/qioqio-daemon/src/config.rs
  调用点          @ crates/qioqio-daemon/src/supervisor.rs（serve 启动）

行为摘要（与 Python 时代语义对齐）：
  - 文件缺失            → 写默认
  - schema_version 偏旧 → 升级回写
  - 权限过宽            → 收紧 0600
  - 文件损坏            → 原字节隔离为 *.json.corrupt-<epoch>，再写默认（不删除）

如需查看迁移结果：
  qioqio --port 18082 config get        # 读当前生效配置
  ls ~/Library/Application\ Support/QioQio/*.corrupt-*   # 检查隔离文件
EOF
exit 0
