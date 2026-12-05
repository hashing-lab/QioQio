# RELEASE-CHECKLIST — 从代码到可分发

依据：`.qioqio-pack/QioQio_Implementation_Prompt_Pack/prompts/09_STAGE_8_PRODUCTIZATION_AND_FINAL_ACCEPTANCE.md` **B 节（打包与签名）/ F 节（最终交付）**。
日期：2026-11-21（阶段 8 首版）· **2026-11-22 Stage 9 Rust 迁移更新** · 分支 `main` · 无人值守执行。

> **Stage 9 更新摘要**：正式后端已切换为 Rust 原生 daemon（`qioqio-daemon`），
> Python 实现整体归档至 `archive/python-legacy/`（见
> `stage-9-rust-migration.md`）。打包/安装/卸载链路改为
> `packaging/build-release.sh`（daemon 与 Tauri app 分开构建）+
> `packaging/install-daemon.sh` / `uninstall-daemon.sh`（默认 dry-run、
> `--apply` 显式执行）。2026-11-21 的阶段 8 记录（Python MVP 形态）保留为历史，
> 以「阶段 8（Python MVP）」标注。

**标注规则**（遵循任务书 E/F 节：不把未实测项写成 PASS）：

| 标记 | 含义 |
|---|---|
| ✅ 实测 | 本轮（2026-11-21）在本工作区实际运行并通过，附命令与结果 |
| 🟡 可运行未实测 | 环境具备条件、命令已核对，但本轮未运行（安全边界或时间原因） |
| 🚫 BLOCKED | 当前环境无法执行（缺证书/缺凭据），附人工执行步骤 |
| ❌ 未实现 | 仓库中不存在对应实现，需先补代码 |

---

## 0. 产品组成与可分发物（如实盘点 · Stage 9 Rust 态）

当前仓库的实际形态（2026-11-22 逐项核实）：

| 组件 | 位置 | 状态 |
|---|---|---|
| 后端 daemon（Rust 原生） | `crates/qioqio-daemon`（bin `qioqio-daemon`；数据面在 `crates/qioqio-gateway`，决策面 `qioqio-policy`，平台层 `qioqio-platform`） | 正式后端；`cargo build -p qioqio-daemon` 与全管线实测通过（§14） |
| CLI（Rust 原生） | `crates/qioqio-cli`（bin `qioqio`） | 随 build-release 一并产出（§14） |
| 桌面 UI（React） | `app/src/`，构建产物 `app/dist/` | 阶段 7 已交付并接真实 daemon（stage-7 报告） |
| 桌面壳（Tauri 2） | `app/src-tauri/` | `window.__QIOQIO_BRIDGE__` 注入已实现（阶段 5/7）；只读桥、不 spawn daemon |
| Python MVP | `archive/python-legacy/` | **整体归档**，仅作行为对照/考古；正式运行不再依赖 Python/mitmdump |
| 打包/安装/卸载 | `packaging/`（Rust 迁移版脚本） | build-release / install-daemon / uninstall-daemon / dev-stack / verify-bundle（本轮全链路实测，§14） |
| 官方 Redirector.app | **外部依赖** | 独立分发、不嵌入 bundle、不重签（verify-bundle.sh 强制检查） |

> **发布含义**：本轮可分发物 =「Rust daemon + CLI binary + 未签名 Tauri .app +
> RELEASE-MANIFEST/SHA256SUMS」。签发面向真实用户的正式版前，必须完成 §4 签名
> + §5 公证与 §11 人工验收项。

---

## 1. 工具链与环境前置检查

✅ 实测（2026-11-21，darwin 24.6.0 arm64）：

```bash
xcodebuild -version          # → Xcode 26.3 (Build 17C529)
cargo --version              # → cargo 1.93.1
rustup target list --installed  # → aarch64-apple-darwin（另有 iOS/Android target；无 x86_64-apple-darwin）
pnpm --version               # → 12.21.0
node --version               # → v26.13.1
command -v mitmdump python3 openssl swiftc networksetup lsof uv
#   全部存在：mitmdump 12.3.1（/opt/homebrew/bin）、python3 3.15.1、
#   OpenSSL 4.0.3、swiftc（/usr/bin）、networksetup、lsof、uv
security find-identity -v -p codesigning   # → "0 valid identities found"
xcrun notarytool history --keychain-profile qioqio  # → "No Keychain password item found for profile: qioqio"
```

结论：**构建/打包链路可用；签名与公证在当前环境被证书缺失阻塞（🚫）**，与任务书 B 节「无证书时只做 unsigned dev build 并标明」一致。

---

## 2. 构建

### 2.1 后端测试套件（Rust workspace）

```bash
cargo test -p qioqio-contract -p qioqio-core -q   # 快速门（build-release.sh step 1 内置）
cargo test --workspace -q                          # 全量（外部统一复验）
```

✅ 实测（2026-11-22，build-release step 1）：`qioqio-contract` 23 passed + 3 passed（doc/单元各段）、`qioqio-core` 3 passed（详见 §14）。
阶段 8（Python MVP）历史记录：pytest 完整套件由外部脚本统一运行，阶段报告有记录（131 passed 等），见 §13。

### 2.2 UI 类型检查 + 生产构建

```bash
cd app && pnpm build        # = tsc && vite build
```

✅ 实测：exit 0，`dist/assets/index-Bm8z76yc.js` 793.41 kB（gzip 252.17 kB），单 chunk >500 kB 有 Rollup 体积警告（非阻断）。生产 bundle 无 demo 符号（stage-7 §5 已做双向门限验证）。

### 2.3 scproxy 系统代理 helper（Rust 路径）

Rust 侧 helper 由 `qioqio-platform::scproxy::ScProxySystemProxyBackend::ensure_helper`
在 daemon 需要时**显式编译**：资源副本 `crates/qioqio-platform/resources/scproxy.swift`
→ 产物 `<runtime>/bin/scproxy`（0700/0600 权限由调用方保证）。属于运行期构建，
**不进应用包**。真实 takeover 路径仍属 NOT TESTED（见 KNOWN-LIMITATIONS §2.1）。

阶段 8（Python MVP）历史：`./scripts/build-scproxy.sh` 实测产出
`.runtime/router/bin/scproxy`（64,648 字节）。

### 2.4 桌面壳编译 + 打包（未签名）

```bash
cd app && pnpm tauri build   # beforeBuildCommand 自动先跑 pnpm build
# 产物（workspace 根 target/，非 app/src-tauri/target/）：
#   target/release/qioqio-app                                    ← 可执行文件
#   target/release/bundle/macos/qioqio.app                       ← .app bundle
#   target/release/bundle/dmg/qioqio_0.1.0_aarch64.dmg           ← DMG（见下方环境限制）
```

✅ 实测（2026-11-21）：编译 1m14s 完成；`qioqio.app` 产出成功（`Bundling qioqio.app`）。
❌ 实测：**DMG 打包在本环境失败**——`bundle_dmg.sh` 报 `Finder遇到一个错误：AppleEvent已超时 (-1712)`，残留 `rw.*.dmg` 中间产物；无 GUI 自动化会话的 headless 环境典型问题。人工在桌面会话重跑 `pnpm tauri build`，或 `pnpm tauri build --bundles app` 只产出 .app。

### 2.5 可重复构建（任务书 B 节要求项）

✅ **已补齐（Stage 9）**：`packaging/build-release.sh` 单一入口串起
快速测试门 → `cargo build --release -p qioqio-daemon`（+qioqio-cli）→
`packaging/build-app.sh`（tauri，`--bundles app` 默认）→ verify-bundle →
RELEASE-MANIFEST.txt（version/target/sha256）+ SHA256SUMS.txt → release 目录
红线扫描（无 Python runtime / 无 CA 私钥）。2026-11-22 全管线实测 **rc=0**（§14）。
workspace `[profile.release] lto="thin"` + `strip=true` 保持。

---

## 3. 打包（unsigned dev build）

- `tauri.conf.json`：`productName=qioqio`、`identifier=com.qioqio.desktop`、`version=0.1.0`、`bundle.targets="all"`、图标齐全（`app/src-tauri/tauri.conf.json:1-42`）。
- ✅ 实测产物签名状态（`codesign -dv target/release/bundle/macos/qioqio.app`）：
  `Signature=adhoc`、`flags=0x20002(adhoc,linker-signed)`、`TeamIdentifier=not set`、`Sealed Resources=none`；
  `codesign --verify --deep --strict` → **失败**（"code has no resources but signature indicates they must be present"）；
  `spctl -a -vv -t execute` → **拒绝**。
  → 这就是预期的 **unsigned dev build**：本机可运行、**绝对不可对外分发**。分发前必须完成 §4 签名 + §5 公证并复验两条命令均通过。
- DMG 未产出（§2.4 环境限制）。

---

## 4. 签名（Developer ID + Hardened Runtime + entitlements）

🚫 **BLOCKED**：`security find-identity -v -p codesigning` → 0 valid identities（§1 实测）。无证书，**任何签名步骤本轮不得执行、不得标 PASS**。

人工执行步骤（拿到 Developer ID 证书后）：

```bash
# 1) 确认证书
security find-identity -v -p codesigning
# 2) 准备最小 entitlements（当前仓库无 Entitlements.plist，需新建 app/src-tauri/Entitlements.plist）
#    本应用只用用户态 loopback 监听 + networksetup/scutils 写系统代理 + security CLI 访问 Keychain，
#    无需任何特殊 entitlement；按任务书 B 节明确【不申请 Network Extension entitlement】。
# 3) 签名
codesign --force --options runtime --timestamp \
  --entitlements app/src-tauri/Entitlements.plist \
  --sign "Developer ID Application: <TEAM NAME> (<TEAM ID>)" \
  target/release/bundle/macos/qioqio.app
# 4) 校验（两条都必须通过才可分发）
codesign --verify --deep --strict --verbose=2 target/release/bundle/macos/qioqio.app
spctl -a -vv -t execute target/release/bundle/macos/qioqio.app
```

红线（任务书 B 节，逐条对照仓库现状）：
- ❗不复制/冒用第三方签名：透明接管依赖的 **Mitmproxy Redirector**（System Extension `org.mitmproxy.macos-redirector.network-extension`）由 mitmproxy 项目 **Team ID S8XHQB96PW** 签名公证，本仓库不重签、不修改、不冒领（`scripts/install.sh:84-86`、`THIRD_PARTY_NOTICES.md`）。
- ❗CA 私钥不入包：CA 由 `scripts/gen-ca.sh` 在首次启动时生成于项目本地 `.runtime/mitmproxy/`（`gen-ca.sh:1-16`、`lib.sh:8-10`），应用包内无任何 CA 材料。
- ❗不申请未使用的 Network Extension entitlement：Tauri/Rust 应用代码 0 处 NetworkExtension 引用（本轮 grep `app/src-tauri` + `crates` 实测 0 命中）；Python router 中的 `network_extension` 仅是「接入方式」枚举/只读展示（stage-7 报告步骤 2 说明），本应用不内嵌任何 NE。

---

## 5. 公证与 stapler

🚫 **BLOCKED**：`xcrun notarytool history --keychain-profile qioqio` → 无凭据 profile（§1 实测）。

人工执行步骤（需 Apple Developer 账号）：

```bash
xcrun notarytool store-credentials qioqio --apple-id <ID> --team-id <TEAM_ID> --password <APP_SPECIFIC_PWD>
xcrun notarytool submit target/release/bundle/dmg/qioqio_0.1.0_aarch64.dmg \
  --keychain-profile qioqio --wait
xcrun stapler staple target/release/bundle/dmg/qioqio_0.1.0_aarch64.dmg
xcrun stapler staple target/release/bundle/macos/qioqio.app
spctl -a -vv -t execute <已 staple 的 .app>
```

---

## 6. 双架构（universal）

任务书 B 节：arm64 首要目标；若已支持 x86_64 则保持 universal/双架构。现状：`rustup target list --installed` 无 `x86_64-apple-darwin`（§1 实测），仓库从未声明支持 x86_64 → **按 arm64-only 发布**。若未来需要 universal：`rustup target add x86_64-apple-darwin` + Tauri `--target universal-apple-darwin`，并在 §2.1 全量测试后重验（🟡 可运行未实测）。

---

## 7. 安装（实现核对；本清单不执行安装 —— 任务书 C 节）

Stage 9（Rust）安装路径（默认 dry-run，真实操作显式 `--apply`）：

| 步骤 | 命令/实现 | 状态 |
|---|---|---|
| 构建 | `./packaging/build-release.sh`（产出 qioqio-daemon / qioqio / qioqio.app + 清单） | ✅ 实测 rc=0（§14） |
| 安装 daemon binary | `./packaging/install-daemon.sh --apply`：binary → `~/.local/share/qioqio/bin/qioqio-daemon`（原子替换+滚动备份），plist 渲染 + `plutil -lint` + launchctl bootstrap | ✅ 逻辑隔离实测（dry-run 零写入 / `--apply --no-start` 产物权限+lint+标记全对 / 幂等 / 漂移冲突 rc=1 / `--upgrade` 备份后 rc=0 / 外部 plist rc=1，§14）；**真实 launchd 安装 NOT TESTED（无人值守禁止）** |
| launchd plist 模板 | `packaging/launchd/com.qioqio.daemon.plist.template`：`@DAEMON_BIN@ serve --log-level info`（Rust binary；services-only=恒无 `--takeover`；KeepAlive={SuccessfulExit:false}） | ✅ 渲染 + `plutil -lint` OK（§14） |
| 用户数据保留 | config.json/settings.json/providers.json/config//runtime/ 原样保留；config schema 迁移由 daemon 启动自动完成（`config.rs::load_migrating`，损坏隔离 `*.corrupt-<epoch>`） | ✅ 安装器声明输出 + 单元测试覆盖迁移语义 |
| 配置目录 | `~/Library/Application Support/QioQio/`（0600/0700；`crates/qioqio-daemon/src/paths.rs`） | ✅（`layout_matches_tauri_reader_paths` 测试钉住） |
| CLI PATH Shim | Rust CLI 尚无 shim 子命令；`packaging/install-cli-shim.sh` 如实退出并给替代说明 | ✅ 如实报缺（§14）；真实 shim 安装 = 未来项 |
| 用户级 CA（明确同意） | `qioqio-daemon ca init`（本地生成 0600）→ 信任步骤属 Keychain 写入，人工执行 | 🚫 无人值守禁止安装/信任证书 |

阶段 8（Python MVP）安装路径（`scripts/install.sh` / `python3 -m router.cli`）已随
Python 归档，历史记录见 git 历史与本文件原 §7（stage-8 原文）。

---

## 8. 升级（Stage 9 Rust 路径）

- **应用内自动更新：未实现**（`tauri.conf.json` 无 updater 配置）→ 升级 = 手动替换 .app + 重跑安装器。
- 升级保留用户数据（Rust 实现的机制）：
  - 配置迁移：daemon 启动 `load_migrating`（`crates/qioqio-daemon/src/config.rs:100`）：schema 偏旧→升级回写；权限过宽→收紧 0600；损坏→原字节隔离为 `config.json.corrupt-<epoch>` 再写默认（有测试覆盖）；
  - Provider Key 存 macOS Keychain 服务 `QioQio.ProviderKeys`（`crates/qioqio-platform/src/keychain.rs:20`）→ 替换 binary/.app 不触碰钥匙串；
  - 安装器侧：plist 漂移需显式 `--upgrade`（先备份 `.plist.bak-<ts>`）；binary 原子替换并留 `.bak-<ts>`。
- 升级流程（人工执行）：

```bash
./packaging/uninstall-daemon.sh          # ① dry-run 预检（含系统代理恢复门；真卸载才 --apply）
./packaging/build-release.sh             # ② 构建新版本（或拿到发布产物）
./packaging/install-daemon.sh            # ③ dry-run 查看计划
./packaging/install-daemon.sh --apply    # ④ 安装（漂移 plist 需 --upgrade）
curl -s http://127.0.0.1:18082/api/health   # ⑤ health 确认（仅 health 免 token）
```

🟡 全流程真实升级本轮未实测（无旧版本可升）；各步命令均经隔离目录实测（§14）。

---

## 9. 卸载（Stage 9 Rust 路径）

`./packaging/uninstall-daemon.sh [--remove-shims] [--remove-ca] [--remove-provider-keys] [--purge-user-config] [--apply]`
默认 dry-run 报告；真实操作必须显式 `--apply`（`--yes` 兼容别名）。

固定顺序（顺序即安全，实现在 `packaging/uninstall-daemon.sh`）：

1. **系统代理恢复门**：scutil 只读探测启用的 HTTP/HTTPS/SOCKS 代理是否指向
   127.0.0.1 的 QioQio 契约端口（18080/18081/18082）；指向本应用→daemon 可达则
   POST /api/shutdown 优雅停止（daemon 停止路径自带恢复）后复查；**仍指向 →
   rc=3 零删除**，给出人工处理指引；`recovery.json` 非终态 phase 同样 rc=3
   （恢复只能由 daemon 启动路径完成）。
2. 只删带归属标记（`installed-by=packaging/install-daemon.sh`）的 LaunchAgent plist；
   无标记 → CONFLICT 提示保留。
3. 只删安装器命名空间的 binary（`qioqio-daemon`/`.bak-*`/`.tmp-*`）。
4. 可选清理（默认全跳过）：`--remove-shims`（只删首行为
   `# qioqio cli-integration shim` 的文件；PATH block 只删 marker 段且先备份）、
   `--remove-ca`（只删与本项目 CA SHA-1 匹配的钥匙串项）、
   `--remove-provider-keys`（providers.json 列出的 `QioQio.ProviderKeys` 条目）、
   `--purge-user-config`（交互确认，输入 DELETE 才删；EOF 安全跳过）。

明确不删除：用户原有证书、Clash/Mihomo 配置、其他代理软件配置、用户文件。
隔离目录实测记录见 §14。

阶段 8（Python MVP）卸载路径（`scripts/uninstall.sh` 等）已随 Python 归档。

---

## 10. 第三方分发合规（任务书 B 节）

- `THIRD_PARTY_NOTICES.md` 已含 mitmproxy / mitmproxy_rs（MIT）与官方 Redirector 二进制（S8XHQB96PW 签名公证、不重签不冒领）声明；分发包需随附该文件与上游 MIT notice。✅ 文件存在；🟡 未随包打包验证（打包后核对 .app 内 Resources）。
- Codex 仅作协议研究参考、未复制源码（THIRD_PARTY_NOTICES.md 末节）。

---

## 11. 需用户亲自授权/手动验证的步骤（汇总，勿标 PASS）

1. 真实系统代理 takeover/restore/retake/conflict（stage-7 §7 明确本轮禁止执行）；
2. Mitmproxy Redirector 的系统扩展审批（系统设置 → 登录项与扩展 → 网络扩展）；
3. `trust-ca.sh --yes` 证书信任与 `untrust-ca.sh --yes` 撤销；
4. `shim install --yes` 真实 PATH 写入；
5. 真实 Keychain 写入（`router/providers.py:156`：写真实钥匙串是用户授权操作）;
6. Developer ID 签名 + 公证（§4/§5，当前环境 BLOCKED）；
7. launchd 安装与真实 reboot 验证（E 节：未真实执行必须标 NOT TESTED）；
8. 真实 Provider 流量（全程禁用，一律 Mock）。

---

## 12. F 节交付物核对表（Stage 9 更新）

| 交付物 | 状态 |
|---|---|
| 统一 release 构建脚本 | ✅ `packaging/build-release.sh`（2026-11-22 全管线 rc=0，§14） |
| 安装/卸载脚本 | ✅ `packaging/install-daemon.sh` / `uninstall-daemon.sh`（默认 dry-run，隔离实测；真实安装 NOT TESTED） |
| `FINAL-ACCEPTANCE.md` | ✅ 存在（2026-11-21 阶段 8 轮产出） |
| `RELEASE-CHECKLIST.md` | ✅ 本文件（Stage 9 已更新） |
| `USER-MANUAL.md` | ✅ 存在（2026-11-21） |
| `KNOWN-LIMITATIONS.md` | ✅ 存在（含 §10 Rust daemon 端点状态） |
| Rust 架构 / 依赖图 / 迁移报告 | ✅ `RUST-ARCHITECTURE.md` / `CRATE-DEPENDENCY-GRAPH.md` / `stage-9-rust-migration.md`（2026-11-22 新增） |
| UI build / backend tests / integration tests 真实结果 | ✅ 各阶段报告 + §14 本轮记录；全量复验由外部脚本统一执行 |
| 用户需亲自授权/手动验证步骤 | ✅ §11 |

---

## 13. 本轮执行记录（2026-11-21，全部命令与结果）

- ✅ `cd app && pnpm build` → exit 0（tsc + vite，793.41 kB chunk，体积警告非阻断）
- ✅ `cd macos-agent-router-mvp && python3 -m router.cli --help` → 17 个子命令正常列出
- ✅ `./scripts/build-scproxy.sh` → `.runtime/router/bin/scproxy` 编译成功
- ✅ `security find-identity -v -p codesigning` → 0 valid identities（签名 BLOCKED 依据）
- ✅ `xcrun notarytool history --keychain-profile qioqio` → 无 profile（公证 BLOCKED 依据）
- ✅ `rustup target list --installed` → 仅 aarch64-apple-darwin（arm64-only 依据）
- ✅ `pnpm tauri build` → release 编译 1m14s 通过，`target/release/bundle/macos/qioqio.app` 产出；`codesign -dv` = adhoc/linker-signed、TeamIdentifier 未设置；`codesign --verify --deep --strict` 失败、`spctl` 拒绝（= unsigned dev build，不可分发）
- ❌ 同命令的 DMG 步骤失败：`bundle_dmg.sh` Finder AppleEvent 超时 (-1712)，headless 环境限制；残留 `rw.44578.qioqio_0.1.0_aarch64.dmg` 中间文件
- （期间检测到外部验证脚本的 `cargo test -p qioqio-app` 持有 cargo 锁，本构建排队等待后正常完成，未干扰）

> 未执行且不得在本环境执行：全量 pytest（外部脚本统一跑）、签名、公证、安装、真实 takeover/restore、证书安装/信任/删除、真实重启、真实 Provider。

---

## 14. Stage 9 执行记录（2026-11-22，打包/文档轮，全部命令与结果）

构建（Rust）：

- ✅ `cargo build -p qioqio-daemon` → exit 0，`Finished dev profile in 6.12s`（增量）
- ✅ `./packaging/build-release.sh` → **rc=0** 全管线：
  - step1 快速门：`cargo test -p qioqio-contract -q` → `23 passed` + `3 passed`；`cargo test -p qioqio-core -q` → `3 passed`
  - step2 `cargo build --release -p qioqio-daemon`（+ `-p qioqio-cli`）→ exit 0
  - step3 `build-app.sh`：`tsc && vite build`（2608 modules）→ `tauri build --bundles app` → `qioqio.app` 7.08 MiB 产出
  - step5 `verify-bundle.sh` ×2 → VERIFY: PASS（bundleId=com.qioqio.desktop version=0.1.0；无 CA 私钥/NE entitlement/Python runtime/嵌入 Redirector；签名状态如实：adhoc/linker-signed、spctl 拒绝 = unsigned dev build）
  - step6 RELEASE-MANIFEST.txt + SHA256SUMS.txt：qioqio-daemon 0.1.0 sha256=2a355b25…、qioqio(cli) 0.1.0 sha256=c1aed6a8…、qioqio.app.zip sha256=71b10f24…；红线扫描（无 python/libpython/pyvenv/*.pyc、无 PRIVATE KEY）→ 干净
  - 修复过程如实记录：tauri bundle 实际落 workspace 根 `target/aarch64-apple-darwin/release/bundle/macos/`，`build-app.sh` 原收集路径只找 `app/src-tauri/target/`（stage-8 §2.4 已录此布局）→ 补 workspace 根候选路径；`.app` 为目录，校验和改经 `ditto -c -k` zip
- ✅ `cargo tree -p qioqio-app -e normal` → exit 0；561 行输出中含 "qioqio" 的行恰 3（自身 + contract + core）；全 crate `--depth 1` 实测见 `CRATE-DEPENDENCY-GRAPH.md`

打包脚本（本轮全部 `bash -n` 通过；隔离目录演练，绝不触碰真实系统）：

- ✅ 渲染 plist `plutil -lint` → OK；`plutil -p` 复核 ProgramArguments=`qioqio-daemon serve --log-level info`（无 --takeover）、KeepAlive.SuccessfulExit=false、RunAtLoad=true
- ✅ `install-daemon.sh`（隔离 HOME）：dry-run 零写入 rc=0；`--apply --no-start` → binary 0755 于 0700 目录、plist lint OK + 归属标记 1 处；幂等重跑 `plist: unchanged`；plist 漂移 → rc=1 并指引 `--upgrade`；`--apply --upgrade` → 备份 `.plist.bak-<ts>` 后 rc=0；外部 plist（无标记）→ rc=1
- ✅ `uninstall-daemon.sh`（隔离 HOME + 隔离 QIOQIO_HOME）：干净 dry-run rc=0；journal `phase=active` 时 `--apply` → **rc=3 且 plist/binary/备份一个未删**；`phase=restored` 后 `--apply` → rc=0，LaunchAgents 与 bin 目录清空；`--remove-shims` → 只删 marker 首行匹配的 shim（用户 `user-tool` 保留）、PATH block 删除留备份且 `.zshrc` 其余内容（`export OTHER=1`）原样保留；`--remove-ca`（真实自签证书）→ 仅按本项目 SHA-1 比对（keychain 无此证书 → not present）；`--remove-provider-keys` → 按 providers.json 列出 p1/p2（无条目 → not present）；`--purge-user-config` → 交互确认，EOF 安全跳过
  - 修复过程如实记录：①`$VAR` 紧跟全角 `（` 在 bash 3.2 被并入变量名 → unbound variable（README 边界 8 的已知陷阱，本轮在 uninstall-daemon.sh:320,328 复发并修复）②`read -p` EOF 非零 + `set -e` 中止 → `|| answer=""` 兜底
- ✅ `verify-bundle.sh` 独立用例：阴性假 bundle PASS；阳性 4 用例各自 rc=1（种 `BEGIN RSA PRIVATE KEY` / 塞 `python3` / 嵌入 `Redirector.app` / 改 bundleId）
- ✅ `dev-stack.sh`：`status`（无 daemon）→ 如实 rc=1；`start` → 隔离 `.runtime-dev`（内存 Keychain）启动 dev daemon，`GET /api/health` → `status=ok, phase=services_only, systemProxy=disabled`（pid 88834）；**再次 start → health 门拦截「daemon already healthy — 不构建、不启动」，rc=0**；`stop` → 优雅退出、端口释放
- ✅ `install-cli-shim.sh` / `migrate-config.sh` retired stub：分别 rc=1（如实报缺 + 替代指引）/ rc=0（迁移已内置于 daemon 启动）
- ✅ `tauri.conf.json`：`beforeDevCommand` 确认仍为 `pnpm dev`（只启动 Vite；未改，无 daemon 自动拉起）

> NOT TESTED（无人值守禁止，人工验收项）：真实 launchd bootstrap 与 reboot、
> 真实系统代理 takeover/restore（scproxy helper 真路径）、真实 Keychain 读写、
> CA 信任安装/撤销、真实 Codex/Claude 流量、签名与公证（环境无证书）。
