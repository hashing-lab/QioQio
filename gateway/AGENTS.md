# QioQio 协作规范

## Git 提交规范

- **阶段完成后自动 Commit**：每完成一个明确阶段（功能、重构或修复）并通过对应验证门禁（如 `RUSTC_WRAPPER= cargo test --workspace --offline`、`RUSTC_WRAPPER= cargo clippy --workspace --all-targets --offline -- -D warnings`、`npm --prefix app run build` 等）后，自动执行本地 `git commit`，无需等待额外确认。
- **提交范围约束**：提交前先检查 `git status`，按路径明确暂存，禁止使用无差别 `git add -A` 把本机临时或渲染产物（如根目录 `.plist`、日志、缓存等）混入提交；默认只做本地 `commit`，未经用户明确要求不执行 `git push`。
- **提交信息规范**：沿用仓库现有中文简洁风格，在主题与正文中写明本阶段核心改动与验证状态。

## 本地应用与 Daemon 自动更新规范

- **阶段后自动构建并更新本机 QioQio App**：凡涉及 `app/`、`crates/` 或 `packaging/` 的实质改动，在通过对应验证门禁并完成本地 `git commit` 后，自动基于当前 `HEAD` 离线构建并更新本机 `/Users/jay/Applications/QioQio.app`（执行 `RUSTC_WRAPPER= CARGO_NET_OFFLINE=true ./packaging/build-app.sh`），无需等待额外确认。
- **App 与 Daemon 同 Commit 对齐**：当 `crates/` 有改动，或当前 `HEAD` 与运行中 `qioqio-daemon` 的 `gitSha` / `apiRevision` 不一致时，在同一 `HEAD` 下同步执行 `RUSTC_WRAPPER= CARGO_NET_OFFLINE=true ./packaging/install-daemon.sh --apply --build --upgrade`，避免出现 `api_revision_mismatch` 或 `build_skew`。
- **规范命名与安装重启**：始终保持 macOS 应用名称为大写 `QioQio`（`QioQio.app`、`CFBundleName=QioQio`、`CFBundleDisplayName=QioQio`）；安装前退出旧实例，使用 `ditto` 覆盖安装至 `/Users/jay/Applications/QioQio.app`，随后执行 `/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f /Users/jay/Applications/QioQio.app` 刷新注册并用 `open -a` 重启，最后核验 `http://127.0.0.1:18082/api/health` 与应用进程存活。
- **跳过条件**：纯文档、协作规范或仅测试文件改动（不影响实际运行产物）可跳过重复打包。
- **高频开发模式（热更新优先）**：若本机正在运行热更新开发模式（`./packaging/dev-app.sh` 启动的 Tauri Dev + Vite `:5173` 活跃），针对 `app/src/` 的纯前端修改经 Vite HMR 毫秒级自动热更新生效，**无需**重复执行 `build-app.sh` 重打 release `.app`；若改动涉及 `crates/` 或 `app/src-tauri/`，仍需按上述规范同步升级 `qioqio-daemon` 或重启 `dev-app.sh`。

## UI 设计与文案规范

- 涉及 `app/src/` 的任何页面、组件或交互文案修改，须遵循 [UI 简化与信息架构规范](docs/design/ui-simplification-guidelines.md)：保持三层信息模型、精简公共组件与文案，不在默认界面暴露研发阶段编号、API 路径、内部模块名或自证性标语。
