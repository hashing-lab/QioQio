# QioQio 协作规范

## Git 提交规范

- **阶段完成后自动 Commit**：每完成一个明确阶段（功能、重构或修复）并通过对应验证门禁（如 `RUSTC_WRAPPER= cargo test --workspace --offline`、`RUSTC_WRAPPER= cargo clippy --workspace --all-targets --offline -- -D warnings`、`npm --prefix app run build` 等）后，自动执行本地 `git commit`，无需等待额外确认。
- **提交范围约束**：提交前先检查 `git status`，按路径明确暂存，禁止使用无差别 `git add -A` 把本机临时或渲染产物（如根目录 `.plist`、日志、缓存等）混入提交；默认只做本地 `commit`，未经用户明确要求不执行 `git push`。
- **提交信息规范**：沿用仓库现有中文简洁风格，在主题与正文中写明本阶段核心改动与验证状态。
