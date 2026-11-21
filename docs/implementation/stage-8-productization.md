# 阶段 8 报告 — 产品化（本报告覆盖 A/B/C 三节的实施与验证）

日期：2026-11-21 · 分支 `main` · 执行者：打包脚本工程师（无人值守子任务）。
范围：`app/src-tauri/`（桌面壳 A）、`packaging/`（新建，B/C）、`macos-agent-router-mvp/router/migration.py` + `tests/test_migration_cli.py`（C）。
全部改动仅在工作区，未执行 git commit；**本轮从未真实安装、签名、公证、修改系统代理或触碰用户 Keychain**。
并行产出（另一轨道，本报告不覆盖）：`docs/implementation/RELEASE-CHECKLIST.md`、`USER-MANUAL.md`。

## A. 桌面壳（沿用 Tauri 2，不换技术栈）

现状核查：`app/src-tauri/` 已是 Tauri 2 最小骨架（`lib.rs` 仅 `app_info` 命令、`tauri.conf.json`、icons、capabilities 最小 `core:default`），Rust workspace（`crates/qioqio-*`）仍为骨架、非运行后端——daemon 事实上是 MVP Python daemon（`python -m router.control`，阶段 1-7 已验证）。结论：**沿用 Tauri 壳 + MVP daemon 的既有形态**，不重写。

本轮改动（`app/src-tauri/src/lib.rs` 重写，`tauri.conf.json` 仅加显式 `label:"main"`）：

1. **窗口与 Daemon 生命周期分离**：壳内零 spawn/kill/等待 daemon 代码；daemon 由 launchd 独立托管（`packaging/launchd/com.qioqio.daemon.plist.template`，`KeepAlive={SuccessfulExit:false}`+`--no-takeover`）。关窗/退出 UI 永不影响 daemon；停止 daemon 只能经 UI 显式动作（`POST /api/shutdown`）。**修复轮更新（NET-2）**：`KeepAlive` 从恒 `true` 改为 `{SuccessfulExit:false}`——显式停止（shutdown/SIGTERM）走优雅路径以 0 退出（control.py `_serve`），launchd 不再把它重新拉起；只有异常退出（非 0/信号）才重启。原「恒 true」与显式停止语义矛盾（UI 退出 ~10s 后被 launchd 复活）。
2. **关窗默认隐藏**：`CloseRequested` → 读 daemon `settings.json` 的 `closeBehavior`（`hide`/`quit`，权威写方是 daemon `PATCH /api/settings`，壳只读）→ `hide`：`prevent_close()` + 隐藏；`quit`：允许关闭（仅退 UI 进程）。文件缺失/损坏/字段非法一律回退 `hide`（关窗永不误杀）。
3. **Dock 点击恢复**：`RunEvent::Reopen`（tauri 2.12.7；`tauri-runtime-wry-2.11.2/src/lib.rs:4398` 确认事件存在）→ 无可见窗口时 show+focus。原生菜单栏常驻图标属 UI 设计后续项，本轮**不擅自引入** native tray（如实记录）。
4. **最小桥接**：新增命令仅 `close_behavior`（只读）、`hide_main_window`、`quit_app`（`app.exit(0)`，只退 UI）。

验证（本轮实际执行）：

- `cargo check -p qioqio-app` → Finished dev profile（0 错误）。
- `cargo test -p qioqio-app` → **4 passed**（parse 默认 hide、非法值不升级为 quit、缺失/损坏文件回退 hide、hide/quit 两值生效）。

未验证（如实）：关窗隐藏/Dock Reopen 的**运行时行为**需 Tauri 窗口实机人工确认。**修复轮更新（UI-API-1）**：`window.__QIOQIO_BRIDGE__` 注入已实现——`lib.rs::bridge_init_script()` 读 0600 token（`AGENT_ROUTER_RUNTIME/router/state/control-api-token`，候选路径含 App Support 布局与开发态兜底）与 config.json 的 `ports.control`，经 `WebviewWindowBuilder::initialization_script` 在页面脚本运行前注入；主窗口改为 Rust 侧创建（tauri.conf.json `windows:[]`）。配套在 daemon 侧放行「跨站 Sec-Fetch-Site + 有效 Bearer token」组合（否则 WebView fetch 会被 CSRF 门禁 403）。`cargo test -p qioqio-app` → 7 passed；WebView 内对真实 daemon 的连通/SSE 行为仍属 #26/#27 人工验证项，本轮未实机起壳，不宣称 PASS。

## B. 打包与签名（无证书环境 → unsigned dev build 明确标注）

新目录 `packaging/`：

| 文件 | 说明 |
|---|---|
| `build-app.sh` | arm64 优先（`--universal` 走 `universal-apple-darwin`）；默认 unsigned，仅显式 `QIOQIO_SIGNING_IDENTITY` 才签名；产物写 `BUILD-INFO.txt`（`buildKind=unsigned-dev-build` + NOTICE）；构建后强制过 `verify-bundle.sh` |
| `build-release.sh` | release 骨架：测试门 → build → 公证段（凭据缺失如实 SKIP，不伪造）→ verify → SHA256SUMS |
| `verify-bundle.sh` | 红线：①无 CA 私钥材料（文件名模式 + pem/cer/crt 内容级 `PRIVATE KEY` 扫描）②entitlements 无 `network-extension|networkextension` ③`codesign`/`spctl` 状态如实打印（unsigned 是合法结果但不可分发）④bundleId 必须 `com.qioqio.desktop` |
| `entitlements/com.qioqio.desktop.plist` | 仅 `com.apple.security.cs.allow-jit`（WKWebView/Hardened Runtime 必需）；无 App Sandbox、**无** NE entitlement |
| `README.md` | 脚本一览 + 边界不变量 |

验证（本轮实际执行）：

- 阳性用例（/tmp 伪造 bundle：种含 `PRIVATE KEY` 的 pem + 真实 Mach-O ad-hoc 签名嵌 `com.apple.developer.networkextension.client`）：`verify-bundle.sh` → **FAIL rc=1**，三条全命中（可疑文件名、私钥内容、NE entitlement）。修复过程发现两处问题并已修：脚本 stub 不能承载 entitlement（测试用例问题，换 `clang -arch arm64` 真 Mach-O）；真实 NE 键名无连字符（脚本 grep 已改为 `network-extension|networkextension`）。
- 阴性用例（干净 unsigned bundle）：**PASS rc=0**。
- plist 模板渲染（与 install-daemon.sh 同 sed 链渲染进 /tmp）→ `plutil -lint` **OK**。

未执行（如实）：`build-app.sh` 完整构建在本轮后台发起（结果见 §D）；签名/公证无证书，标 BLOCKED（人工步骤见 RELEASE-CHECKLIST §3）。CA 私钥不进包由 verify-bundle 强制；CA 信任/撤销流程维持 trust-ca/untrust-ca 语义未改动。

## C. 安装、升级、卸载（全部实现，本轮一律 dry-run）

### C1. launchd plist + 安装器（未安装）

`packaging/launchd/com.qioqio.daemon.plist.template` + `packaging/install-daemon.sh`：

- 模板：`ProgramArguments` 恒 `python -m router.control serve --no-takeover`（launchd 侧绝不自动接管，接管只能是显式 `POST /api/takeover`）；`KeepAlive={SuccessfulExit:false}`+`RunAtLoad`（仅异常退出后重启：崩溃由 launchd 拉起，Watchdog 的系统级补充；优雅停止不会被复活）；环境变量把 `QIOQIO_APP_SUPPORT/AGENT_ROUTER_RUNTIME/AGENT_ROUTER_CONFIG_DIR` 全部指到用户目录（消除 stage-7 §6 遗留的「MVP 写回仓库 config/」风险）；**plist 内无任何 token/秘密**。
- 安装器：默认 dry-run 打印计划；`--yes` 才渲染 → `~/Library/LaunchAgents/com.qioqio.daemon.plist`（归属标记 `installed-by=packaging/install-daemon.sh`）→ `launchctl bootstrap gui/$UID`。冲突规则：目标 plist 存在且无归属标记（外部创建）或内容与当前模板渲染不一致（升级漂移）→ **打印 CONFLICT 并中止（rc=1），绝不覆盖**。
- 升级保留：脚本只新增 QioQio 自己的文件与目录（0700），对 `config.json/settings.json/providers.json` 只打印 KEEP 声明，迁移显式走 `migrate-config.sh`。

实测：dry-run（`launchctl`/目录零写入，已核对 `~/Library/LaunchAgents` 无 qioqio 项）→ rc=0；模板渲染 + `plutil -lint` OK。

### C2. 卸载器（未卸载）

`packaging/uninstall-daemon.sh`，固定顺序：

1. **先恢复系统代理**：daemon 活着 → 读 0600 `control-api-token` 走 `POST /api/proxy/restore`（token 不打印）；没在跑 → `router.cli restore`（journal 隔离实测走 `no_active_journal`，无 journal 绝不触发 networksetup）；仍失败 → dry-run 提示人工核对 `scutil --proxy`，`--yes` 模式下要求人工确认 yes 才继续。
2. **LaunchAgent**：只删归属标记匹配的 plist；无标记 → CONFLICT 提示不删。
3. **PATH block**：只删 marker 定界的本应用块（复用 `router.shim` 常量）；块内内容与当前渲染不一致 → **CONFLICT rc=3**，列出文件，要求人工处理或 `--yes --force-path`（移除前留 `.qioqio-backup-<ts>` 只读备份）。
4. **可选清理全部默认关闭**：`--remove-shims`（只删 QioQio shim，非 QioQio 文件拒绝）、`--remove-ca`（只删与本项目 CA 证书 SHA-1 匹配的 login-keychain 项；CA 文件已丢则无法比对 → 跳过并警告，绝不盲删）、`--purge-user-config`（`--yes` 下还需输入 DELETE）、`--remove-provider-keys`（只删 `QioQio.ProviderKeys` 服务下已记录 provider id 的条目）。

实测（全程隔离：fake HOME + 隔离 runtime/app-support，零真实系统接触）：

- 基线 dry-run rc=0（restore 走 `no_active_journal`；`scutil`/`networksetup` 零调用）。
- PATH block 三态：一致块 dry-run「would remove」rc=0；**块内被外部插入一行 → CONFLICT rc=3**；`--yes --force-path` → 移除成功且备份文件生成、块归零。
- 全程未触碰：用户 Keychain、`~/Library/LaunchAgents`、真实 shell rc。

### C3. CLI PATH Shim 安装器（幂等可撤销；本轮只 dry-run）

`packaging/install-cli-shim.sh`：完全复用已验证的 `router/shim.py`（真实二进制永不被覆盖、shim 只落 `~/.local/share/qioqio/bin`、`shims.json` 元数据、marker 定界 PATH block）。`--apply` 幂等安装 shim；`--rc <file>` 幂等写 PATH block（`apply_path_block`：已存在则原位替换、首次写入留时间戳备份）；`--uninstall` 对称撤销；rc 块内容与渲染不一致 → CONFLICT 拒绝，`--force` 才替换。`--status` 透出真实状态。

实测：dry-run（隔离 `QIOQIO_SHIM_DIR=/tmp/...`）→ 输出 codex/claude 真实 target 解析（Homebrew Cask 路径）、完整 PATH block 渲染；核对 shim 目录零文件、`~/.zshrc` 无 block——**未真实安装**。

### C4. 配置迁移与升级保留（已实现 + 测试）

新模块 `macos-agent-router-mvp/router/migration.py`（`python3 -m router.migration`，`packaging/migrate-config.sh` 包装，默认 dry-run、`--apply` 才写）：

- **复用** `router/config.py::migrate_qioqio_config`（阶段 1 已验证：schemaVersion v0→v1、未知字段原样保留、7890/7891/8899 作为 Clash 上游端口**丢弃不映射**、损坏 JSON 隔离为 `config.json.corrupt-<epoch>` 原字节不覆盖）。
- 新增：settings.json 校验（closeBehavior/appearance 枚举、未知字段列出不删）、文件权限 0600 检查与 `--apply` 修复、providers.json 只列 id（Key 永不在文件里）、Keychain 只读存在性探测（`security find-generic-password` 元数据级，绝不输出秘密；`QIOQIO_KEYCHAIN_PROBE=0` 供测试关闭）。
- 升级保留语义：迁移只改 schema 形态与权限位，绝不删除用户文件；幂等（二次 apply 内容不变）。

实测：`pytest tests/test_migration_cli.py`（隔离 tmp 目录）→ **12 passed**（v0 迁移+未知字段保留、非 Clash legacy port 映射、损坏隔离原字节保留、权限位 dry-run 不动/apply 修复、settings 枚举与未知字段、providers 双形状、幂等）；`migrate-config.sh` dry-run 对人工种下的 v0 config（ports.port=7890）→ 如实报告「dropped legacy ports.port=7890 (Clash upstream collision)」，`cat` 复核文件零改动。

## D. 构建验证（本轮实际执行）

`pnpm tauri build --target aarch64-apple-darwin`（app/ 目录，unsigned，tauri CLI 2.12.6）：

- **Rust 编译 + .app 产物成功**：`Finished release profile in 51.44s`；产物 `target/aarch64-apple-darwin/release/bundle/macos/qioqio.app`（7.1MB，含 A 节壳改动，release 下零编译错误）。本机当时另有 `pnpm tauri dev`（用户/并行进程）在跑，本构建未触碰它。
- **DMG 步骤失败（如实报告）**：`bundle_dmg.sh` 报 `Finder AppleEvent 超时 (-1712)`——无人值守环境的 AppleScript/Finder 自动化限制，属打包器外围步骤；`.app` 本体完好，残留 `rw.*.dmg` 临时文件已清理。
- **对真实产物跑 `verify-bundle.sh` → PASS（红线干净）**：无 CA 私钥材料、无 network-extension entitlement；签名状态如实打印 `ad hoc, linker-signed`、`spctl: rejected`（unsigned dev build 的预期形态，不可分发）。`Info.plist` bundleId=`com.qioqio.desktop` ✓。

## E. NOT TESTED / BLOCKED（人工验收清单）

| 项 | 状态 | 人工步骤 |
|---|---|---|
| 关窗隐藏/Dock Reopen 运行时行为 | 壳代码+单测就绪，未实机 | `pnpm -C app tauri dev` → 关窗 → Dock 点击复显；settings 改 `closeBehavior=quit` 再关窗 |
| 真实安装 LaunchAgent / shim --apply / 迁移 --apply / 卸载 | 脚本就绪，无人值守一律未执行 | 按 packaging/README 顺序：install-daemon（--yes）→ migrate（dry-run→--apply）→ 需要时 shim --apply --rc |
| 签名 / Hardened Runtime / 公证 | BLOCKED（无 Developer ID 证书） | RELEASE-CHECKLIST §3（用户亲自提供 identity/凭据） |
| `verify-bundle.sh` 对真实 Tauri 产物 | **已执行 PASS**（§D） | 分发前在签名产物上复跑 |
| 真实 reboot 后 journal 恢复 | NOT TESTED（禁止真实重启） | 用户授权下重启验证 |
| native tray 菜单栏常驻图标 | 未实现（属 UI 设计决策，不擅自加） | UI 设计确认后作增量 |
| `python -m router.cli restore` 对「journal 活跃」真机恢复 | NOT TESTED（需真实 takeover 历史） | 隔离 takeover 事务后按 stage-1 §4 流程验证 |

## F. 与提示包条目对照（A/B/C）

- A 全部 6 条：窗口/daemon 分离 ✅（代码+单测）；菜单栏常驻按 UI 设计 → 如实列为未实现项（不伪造）；四组件独立可诊断 → 沿用 daemon doctor/health（阶段 1-7 已有）；最小桥接 ✅；Keychain（阶段 3/7 已实现 `QioQio.ProviderKeys`）✅ 未回归改动；权限最小化 ✅（entitlements 仅 allow-jit，无 NE）。
- B 全部 6 条：arm64 优先 ✅；Developer ID/Hardened/公证按需骨架 ✅；不申请 NE ✅（verify 强制）；不复制第三方签名/遵守 mitmproxy 分发 ✅（沿用原签名 Redirector，无重签）；CA 私钥不进包 ✅（verify 强制）；可重复构建脚本 + checklist（并行产出的 RELEASE-CHECKLIST.md 承接）+ unsigned 标注 ✅。
- C 全部 9 条：安装/启动 daemon、launchd plist、配置目录与权限、CLI shim 可选、schema migration、升级保留、卸载先恢复代理、只删自有三项、不删用户原有证书/Clash/他人配置/用户文件——脚本全部交付且 dry-run 实测；**本轮一律未执行真实安装/卸载**。
