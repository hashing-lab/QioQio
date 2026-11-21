#!/usr/bin/env bash
# CLI PATH Shim 安装器（阶段 8 C 节）。幂等、可撤销、默认 dry-run。
#
# 底层实现完全复用已验证的 router/shim.py（真实二进制永不被覆盖、shim 只
# 落在 QioQio 专属目录、PATH block marker 定界且带时间戳备份）：
#   - shim 本体：~/.local/share/qioqio/bin/<name>（QIOQIO_SHIM_DIR 可覆盖）
#   - PATH block：'# >>> qioqio cli-integration >>>' … '# <<< qioqio cli-integration <<<'
#
# 用法：
#   ./packaging/install-cli-shim.sh                          # dry-run（渲染计划+PATH block）
#   ./packaging/install-cli-shim.sh --apply                  # 安装 shim 文件（不动 shell rc）
#   ./packaging/install-cli-shim.sh --apply --rc ~/.zshrc    # 同时幂等写入 PATH block
#   ./packaging/install-cli-shim.sh --uninstall              # 卸载 shim（dry-run）
#   ./packaging/install-cli-shim.sh --uninstall --apply --rc ~/.zshrc
#   ./packaging/install-cli-shim.sh --status                 # 查看现状
#
# 冲突规则：rc 文件里已有本应用 block 但内容与当前渲染不一致（外部修改）→
# 不覆盖，列出文件退出；确认无损失后加 --force 才替换该块。
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DAEMON_ROOT="$REPO_ROOT/macos-agent-router-mvp"
SHIM_DIR_OVERRIDE="${QIOQIO_SHIM_DIR:-}"
AGENTS=(codex claude)

APPLY=0; UNINSTALL=0; STATUS=0; FORCE=0; RC_FILE=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --apply) APPLY=1; shift ;;
    --uninstall) UNINSTALL=1; shift ;;
    --status) STATUS=1; shift ;;
    --force) FORCE=1; shift ;;
    --rc) RC_FILE="$2"; shift 2 ;;
    --shim-dir) SHIM_DIR_OVERRIDE="$2"; shift 2 ;;
    -h|--help) sed -n '2,19p' "$0"; exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

command -v python3 >/dev/null 2>&1 || { echo "ERROR: python3 not found" >&2; exit 1; }
# python3 -I（隔离模式）忽略 PYTHONPATH 且不注入 cwd，必须显式 sys.path.insert。
cli() {
  python3 -I -c 'import sys; sys.path.insert(0, sys.argv[1]); from router.cli import main; sys.argv=["router.cli"]+sys.argv[2:]; sys.exit(main())' \
    "$DAEMON_ROOT" "$@"
}
[[ -n "$SHIM_DIR_OVERRIDE" ]] && export QIOQIO_SHIM_DIR="$SHIM_DIR_OVERRIDE"

echo "== qioqio CLI PATH shim =="
echo "   mode: $([[ $APPLY -eq 1 ]] && echo APPLY || echo DRY-RUN)$([[ $UNINSTALL -eq 1 ]] && echo ' (uninstall)')"
echo "   shim dir: ${SHIM_DIR_OVERRIDE:-$HOME/.local/share/qioqio/bin}（QIOQIO_SHIM_DIR 可覆盖）"
echo

if [[ "$STATUS" -eq 1 ]]; then
  cli shim status
  exit 0
fi

if [[ "$UNINSTALL" -eq 1 ]]; then
  if [[ "$APPLY" -eq 1 ]]; then
    cli shim uninstall --yes --agent codex --agent claude
  else
    cli shim uninstall --agent codex --agent claude   # CLI 默认 dry-run
  fi
  if [[ -n "$RC_FILE" ]]; then
    rc="$RC_FILE"
    [[ "$rc" == ~* ]] && rc="${rc/#\~/$HOME}"
    python3 -I - "$DAEMON_ROOT" "$rc" "$APPLY" "$FORCE" <<'PY'
import sys
sys.path.insert(0, sys.argv[1])
from pathlib import Path
from router.shim import (SHIM_MARKER_BEGIN, render_path_block, revert_path_block)

rc, apply_mode, force = Path(sys.argv[2]), sys.argv[3] == "1", sys.argv[4] == "1"

rc, apply_mode, force = Path(sys.argv[1]), sys.argv[2] == "1", sys.argv[3] == "1"
if not rc.exists():
    print(f"   {rc}: 文件不存在，无需移除 block")
    raise SystemExit(0)
text = rc.read_text(encoding="utf-8")
if SHIM_MARKER_BEGIN not in text:
    print(f"   {rc}: 没有 qioqio PATH block")
    raise SystemExit(0)
block = SHIM_MARKER_BEGIN + text.split(SHIM_MARKER_BEGIN, 1)[1].split(SHIM_MARKER_END, 1)[0] + SHIM_MARKER_END
if block.strip() != render_path_block(None).strip() and not force:
    print(f"CONFLICT: {rc} 里的 qioqio block 被外部修改过；不覆盖。确认无损失后加 --force 重跑。")
    raise SystemExit(3)
if apply_mode:
    result = revert_path_block(rc)
    print(f"   removed block from {rc} (backup: {result.get('backup')})")
else:
    print(f"   would remove block from {rc} (dry-run)")
PY
    exit $?
  fi
  exit 0
fi

# --- 安装路径 ---
if [[ "$APPLY" -eq 1 ]]; then
  cli shim install --yes --agent codex --agent claude
else
  cli shim install --agent codex --agent claude   # CLI 默认 dry-run
fi

if [[ -n "$RC_FILE" ]]; then
  rc="$RC_FILE"
  [[ "$rc" == ~* ]] && rc="${rc/#\~/$HOME}"
  python3 -I - "$DAEMON_ROOT" "$rc" "$APPLY" "$FORCE" <<'PY'
import sys
sys.path.insert(0, sys.argv[1])
from pathlib import Path
from router.shim import (SHIM_MARKER_BEGIN, SHIM_MARKER_END, apply_path_block,
                         render_path_block)

rc, apply_mode, force = Path(sys.argv[2]), sys.argv[3] == "1", sys.argv[4] == "1"
expected = render_path_block(None)
if rc.exists():
    text = rc.read_text(encoding="utf-8")
    if SHIM_MARKER_BEGIN in text:
        block = SHIM_MARKER_BEGIN + text.split(SHIM_MARKER_BEGIN, 1)[1].split(SHIM_MARKER_END, 1)[0] + SHIM_MARKER_END
        if block.strip() != expected.strip() and not force:
            print(f"CONFLICT: {rc} 里的 qioqio block 与当前渲染不一致（外部修改）；不覆盖。")
            print("  确认无损失后加 --force 幂等更新该块（会先留时间戳备份）。")
            raise SystemExit(3)
if apply_mode:
    result = apply_path_block(rc)
    print(f"   PATH block {result['action']} in {rc} (backup: {result.get('backup') or 'n/a'})")
else:
    print(f"   would apply PATH block to {rc} (dry-run); block:")
    print()
    print(expected)
PY
  exit $?
fi

echo
echo "note: 未指定 --rc 时绝不改写任何 shell 配置文件；"
echo "      PATH block 见上方 dry-run 输出，或加 --rc ~/.zshrc --apply 幂等写入。"
