# packaging/ — Rust 迁移版打包与安装脚本（Stage 9）

**本目录所有安装/卸载类脚本默认 dry-run；真实操作必须显式 `--apply`。**
本轮（2026-11-22，无人值守）从未真实安装、签名、公证或修改系统代理；
全部演练在隔离目录（`/tmp/qioqio-pack-test`、假 bundle、隔离 `HOME`）完成。

## 稳定安装位置（全仓唯一约定）

| 对象 | 路径 |
|---|---|
| Rust daemon binary | `~/.local/share/qioqio/bin/qioqio-daemon`（0700 目录 / 0755 binary；与 CLI shim 历史目录约定一致） |
| LaunchAgent | `~/Library/LaunchAgents/com.qioqio.daemon.plist`（归属标记 `installed-by=packaging/install-daemon.sh`） |
| daemon 数据 | `~/Library/Application Support/QioQio/`（config.json / settings.json / config/ 策略 / runtime/ 状态与 CA / journal，全部 0600/0700） |
| Provider Key | macOS Keychain 服务 `QioQio.ProviderKeys`（不在文件系统） |

改动安装路径需同步：`install-daemon.sh`、`uninstall-daemon.sh`、
`build-release.sh`、`launchd/com.qioqio.daemon.plist.template` 与本文档。

## 脚本一览

| 脚本 | 作用 | 默认行为 | 本轮实测（2026-11-22） |
|---|---|---|---|
| `build-release.sh` | release 管线：快速测试门（contract/core）→ `cargo build --release -p qioqio-daemon`（daemon）→ `build-app.sh`（Tauri app，**分开构建**）→（可选公证）→ verify-bundle → RELEASE-MANIFEST.txt（version/target/sha256）+ SHA256SUMS.txt → release 目录红线扫描（无 Python runtime、无 CA 私钥） | 本地 unsigned 构建 | **实跑 PASS**：daemon release binary + .app bundle + 清单产出，红线扫描干净（见 §本轮实测） |
| `build-app.sh` | Tauri 桌面壳构建（`--bundles app` 默认；DMG 曾因 Finder AppleScript 无人值守超时失败——stage-8 报告 §D，需要时 `QIOQIO_TAURI_BUNDLES="app dmg"`）；写 BUILD-INFO.txt 标注 unsigned | 构建 | stage-8 实测 .app 产出过红线；本轮随 build-release 复验 |
| `verify-bundle.sh` | bundle 红线：①无 CA 私钥材料 ②无 Network Extension entitlement ③**无 Python runtime/venv/mitmdump**（Rust 迁移新增）④**不嵌入 Redirector.app**（保持独立外部依赖）⑤签名状态如实报告 | 只读检查 | 阴性 PASS；阳性 FAIL×4 实测（种私钥 / python3 / 嵌入 Redirector / 错 bundleId，各自 rc=1） |
| `install-daemon.sh` | 安装/升级 Rust daemon：binary → `~/.local/share/qioqio/bin/`（原子替换+滚动备份）→ 渲染 plist（`@DAEMON_BIN@`/`@QIOQIO_APP_DIR@`/`@LOG_DIR@`）→ `plutil -lint` → launchctl bootstrap；**绝不改写用户数据**；plist 无标记=CONFLICT 拒绝；我们装过但漂移=需 `--upgrade`（先备份） | **dry-run**（`--apply` 才安装；`--yes` 为兼容别名） | 隔离 HOME 实测：dry-run 零写入 / `--apply --no-start` 产物权限+lint+标记全对 / 幂等 unchanged / 漂移 rc=1、`--upgrade` 备份后 rc=0 / 外部 plist rc=1 |
| `uninstall-daemon.sh` | 固定顺序：①系统代理恢复门（scutil 只读探测 QioQio 端口；指向本应用→daemon 可达则优雅 shutdown 后复查；仍指向→**rc=3 零删除**；journal 非终态→rc=3）②只删带归属标记的 plist ③只删安装器命名空间的 binary/备份 ④可选清理 | **dry-run**（`--apply` 才执行） | 隔离实测：干净路径 rc=0；journal phase=active 时 rc=3 且文件一个没少；`--remove-shims` 只删 marker 首行匹配文件（用户文件保留）、PATH block 删除留备份且保留 rc 其余内容；`--remove-ca` 只比对本项目 SHA-1；`--purge-user-config` 需交互确认、EOF 时安全跳过 |
| `dev-stack.sh` | UI 开发栈：**先探测 `/api/health`——已运行就绝不 build/run**；未运行才 build+在隔离 `.runtime-dev`（内存 Keychain）启动 services-only dev daemon | start；`status`/`stop` | 实测：无 daemon→启动成功（phase=services_only, systemProxy=disabled）；再次 start→「daemon already healthy」不构建不启动；stop→优雅退出、端口释放 |
| `install-cli-shim.sh` | **RETIRED**：Python shim 实现已归档（archive/python-legacy），Rust CLI 尚无 shim 子命令；如实退出 rc=1，零写入 | 如实报缺 | 实测输出指引到 install-daemon.sh |
| `migrate-config.sh` | **RETIRED**：配置迁移已内置于 daemon 启动路径（`config.rs::load_migrating`：schema 升级/损坏隔离/0600 收紧，supervisor.rs:538 接线）；退出 0 并说明 | 说明后退出 0 | 实测 |
| `launchd/com.qioqio.daemon.plist.template` | LaunchAgent 模板：`@DAEMON_BIN@ serve --log-level info`（**Rust binary；无 Python、无 PYTHONPATH**；services-only=恒不含 `--takeover`）；`KeepAlive={SuccessfulExit:false}` + RunAtLoad + ThrottleInterval 保留 | 由 install-daemon.sh 渲染 | 渲染 + `plutil -lint` OK（本轮实测）；ProgramArguments 形状经 plutil -p 复核 |
| `entitlements/com.qioqio.desktop.plist` | 最小 entitlements：仅 `allow-jit`（WKWebView/Hardened Runtime）；无 App Sandbox、**无** network-extension | — | 模板人工核查（未变） |

## 边界与不变量

1. **升级保留**：安装/升级脚本只新增/替换属于 QioQio 的文件；
   `~/Library/Application Support/QioQio/` 下已有内容（config.json /
   settings.json / providers.json / config/ 策略 / runtime/ 含 CA 与 journal）
   原样保留；config schema 迁移由 daemon 启动自动完成（损坏文件隔离为
   `*.json.corrupt-<epoch>`，不删除）。
2. **卸载顺序即安全**：任何删除动作之前必须先确认系统代理不再指向 QioQio
   （scutil 只读探测）；daemon 在跑走优雅 shutdown；journal 非终态一律中止
   （恢复只能由 daemon 启动路径完成——本脚本绝不直接改写系统代理设置）。
3. **只删自己创建的**：plist 靠归属标记；binary 只删安装器命名空间
   （`qioqio-daemon`/`.bak-*`/`.tmp-*`）；shim 只删首行精确等于
   `# qioqio cli-integration shim` 的文件；PATH block 只删 marker 定界段且
   先留时间戳备份；CA 只删与本项目 CA SHA-1 匹配的钥匙串项。
4. **release 不含**：Python runtime/venv/mitmdump、CA 私钥材料——build-release.sh
   与 verify-bundle.sh 双重强制。
5. **Redirector.app 是独立外部依赖**：不嵌入 bundle、不重签、不随本仓库分发；
   verify-bundle.sh 检出嵌入即 FAIL。
6. **entitlement 最小化**：不申请 Network Extension entitlement；不使用 App Sandbox。
7. **launchd plist 恒 services-only**：ProgramArguments 不含 `--takeover`；
   KeepAlive={SuccessfulExit:false}——显式停止（POST /api/shutdown）以 0 退出后
   launchd 不再拉起；异常退出才重启。
8. macOS 自带 bash 3.2 兼容：变量后紧跟全角字符一律 `${VAR}` 花括号
   （本轮实测再次踩到并在 uninstall-daemon.sh 修复）；空数组展开用
   `${ARR[@]+"${ARR[@]}"}`。
9. 打包脚本**不 import 归档 Python**（stage-9 迁移红线）；旧 Python 工具链只在
   `archive/python-legacy/` 供考古。

## 开发工作流（UI）

```bash
./packaging/dev-stack.sh start        # health 门 → 按需 build + 隔离启动 dev daemon
export QIOQIO_APP_SUPPORT="$PWD/.runtime-dev"
pnpm -C app tauri dev                 # beforeDevCommand 恒为 pnpm dev（只起 Vite）
./packaging/dev-stack.sh stop         # 优雅停止 dev daemon
```

dev daemon 恒 services-only、绑 127.0.0.1、内存 Keychain，绝不触碰系统代理 /
真实 Keychain / 真实 CA。

## 相关文档

- Rust 架构：`docs/implementation/RUST-ARCHITECTURE.md`
- crate 依赖图：`docs/implementation/CRATE-DEPENDENCY-GRAPH.md`
- 迁移总报告：`docs/implementation/stage-9-rust-migration.md`
- Release 清单：`docs/implementation/RELEASE-CHECKLIST.md`
- 端口/配置契约：`docs/implementation/00-port-map.md`
