#!/usr/bin/env bash
# 配置迁移入口（阶段 8 C 节）。默认 dry-run；--apply 才写盘。
# 升级保留保证：本脚本只改写 config.json / settings.json 的权限位与
# 迁移后的 schema，绝不删除用户文件；Provider Key 只在 Keychain，不经过本脚本。
#
# 用法：
#   ./packaging/migrate-config.sh           # dry-run 报告
#   ./packaging/migrate-config.sh --apply   # 显式迁移（写回 + chmod 600）
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DAEMON_ROOT="$REPO_ROOT/macos-agent-router-mvp"
command -v python3 >/dev/null 2>&1 || { echo "ERROR: python3 not found" >&2; exit 1; }

echo "== qioqio config migration =="
# python3 -I 忽略 PYTHONPATH，显式 sys.path 注入。
MIG_ARGS=()
[[ "${1:-}" == "--apply" ]] && MIG_ARGS+=(--apply)
QIOQIO_KEYCHAIN_PROBE="${QIOQIO_KEYCHAIN_PROBE:-1}" python3 -I -c \
  'import sys; sys.path.insert(0, sys.argv[1]); from router.migration import main; sys.argv=["router.migration"]+sys.argv[2:]; sys.exit(main())' \
  "$DAEMON_ROOT" ${MIG_ARGS[@]+"${MIG_ARGS[@]}"}
