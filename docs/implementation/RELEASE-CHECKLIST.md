# RELEASE-CHECKLIST — 从代码到可分发

依据：`.qioqio-pack/QioQio_Implementation_Prompt_Pack/prompts/09_STAGE_8_PRODUCTIZATION_AND_FINAL_ACCEPTANCE.md` **B 节（打包与签名）/ F 节（最终交付）**。
日期：2026-11-21 · 分支 `main` · 无人值守执行。

**标注规则**（遵循任务书 E/F 节：不把未实测项写成 PASS）：

| 标记 | 含义 |
|---|---|
| ✅ 实测 | 本轮（2026-11-21）在本工作区实际运行并通过，附命令与结果 |
| 🟡 可运行未实测 | 环境具备条件、命令已核对，但本轮未运行（安全边界或时间原因） |
| 🚫 BLOCKED | 当前环境无法执行（缺证书/缺凭据），附人工执行步骤 |
| ❌ 未实现 | 仓库中不存在对应实现，需先补代码 |

---

## 0. 产品组成与可分发物（如实盘点）

当前仓库的实际形态（逐项核实过，非假设）：

| 组件 | 位置 | 状态 |
|---|---|---|
| 后端 daemon / Frontend / Gateway / Watchdog | `macos-agent-router-mvp/`（Python + mitmdump，经 `python3 -m router.cli` 驱动） | 阶段 1–7 已交付并验证（见 `docs/implementation/stage-1..7-*.md`） |
| 桌面 UI（React） | `app/src/`，构建产物 `app/dist/` | 阶段 7 已交付；本轮 `pnpm build` 实测通过（§2.2） |
| 桌面壳（Tauri） | `app/src-tauri/` | **骨架**：`src/lib.rs` 仅含演示命令 `app_info`，未实现 `window.__QIOQIO_BRIDGE__` 注入 → 生产 WebView 尚无法认证 Control API（stage-7 报告 §7 如实列出） |
| Rust workspace（crates/qioqio-*） | `crates/` | 骨架（gateway+core 共约 260 行；`qioqio-cli` 仅 `--version`/`--print-config`），非发布后端 |
| 运维脚本 | `macos-agent-router-mvp/scripts/` | install/stop/status/start/uninstall/gen-ca/trust-ca/untrust-ca/build-scproxy 等 21 个 |

> **发布含义**：本轮可分发物 =「MVP 后端（源码/脚本形态运行）+ 未签名 Tauri .app（壳未接线）」。签发面向真实用户的正式版前，必须先完成 Tauri 桥装配（stage-7 §7 首项遗留）。本清单按「每一步怎么走 + 当前能走到哪」如实编写。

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

### 2.1 后端测试套件（门禁，外部脚本统一复验）

```bash
cd macos-agent-router-mvp
.venv/bin/pytest            # 完整套件；由外部脚本统一运行（本轮未跑，不计 PASS）
```

已记录的真实结果（各阶段报告）：阶段 1 全量 `131 passed`（stage-1 §0）；阶段 7 针对性子集 `test_stage7_events.py` 等 13 个文件全过、contract sweep 255/255、SSE 端到端 49/49（stage-7 §7）。

### 2.2 UI 类型检查 + 生产构建

```bash
cd app && pnpm build        # = tsc && vite build
```

✅ 实测：exit 0，`dist/assets/index-Bm8z76yc.js` 793.41 kB（gzip 252.17 kB），单 chunk >500 kB 有 Rollup 体积警告（非阻断）。生产 bundle 无 demo 符号（stage-7 §5 已做双向门限验证）。

### 2.3 scproxy 系统代理快照 helper

```bash
cd macos-agent-router-mvp && ./scripts/build-scproxy.sh
```

✅ 实测：产出 `.runtime/router/bin/scproxy`（64,648 字节，swiftc -O 编译）。该 helper 是 takeover 前置产物，属于运行期构建，**不进应用包**。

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

❌ 仓库尚无单一入口的可重复构建脚本（`scripts/` 均为 MVP 运维脚本）。Rust 侧已具备确定性配置：workspace `Cargo.toml` `[profile.release] lto="thin"` + `strip=true`。**缺口**：需补一个 `scripts/build-release.sh` 串起 §2.2–§2.4 并写入版本号/commit。本清单 §2 命令序列在脚本补齐前即为事实上的构建流程。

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

| 步骤 | 命令/实现 | 状态 |
|---|---|---|
| 依赖与环境检查 | `./scripts/install.sh`（只检查 macOS/mitmdump/python3/curl/openssl 等，不装证书不改代理，`install.sh:1-3,23-46,102`） | 🟡 可运行未实测（本轮未执行；依赖均在，§1） |
| 安装/启动 Daemon | `python3 -m router.cli takeover`（含 takeover 事务，stage-1 §2.2） | 🚫 涉及真实系统代理接管，无人值守禁止执行；人工验收走 stage-5 流程 |
| launchd plist 安装 | **❌ 未实现**：stage-1 报告 ：103 明确「launchd plist 打包器归阶段 8」，仓库至今无 plist 模板（grep 证实仅 `process_info.py` 读 Info.plist）→ 需先补实现 | ❌ |
| 配置目录 | `~/Library/Application Support/QioQio/config.json`（0600 原子写，stage-1 :26；`router/config.py`） | ✅ 已实现（阶段 1 测试覆盖） |
| CLI PATH Shim | `python3 -m router.cli shim install` 默认 dry-run，`--yes` 才写（本轮 `shim install --help` 实测；`router/cli.py:694-707`） | 🟡 真实写入需用户授权，本轮未执行 |
| 用户级 CA（明确同意） | `./scripts/gen-ca.sh`（项目本地生成）→ `./scripts/trust-ca.sh --yes`（login keychain；无 `--yes` 拒绝修改，`trust-ca.sh:29-33`）；可撤销 `./scripts/untrust-ca.sh --yes` | 🚫 无人值守禁止安装/信任证书；人工执行 |

---

## 8. 升级

- **应用内自动更新：❌ 未实现**（`tauri.conf.json` 无 updater 配置，grep `updater` 0 命中）→ 升级 = 手动替换 .app/.dmg。
- 升级保留用户数据（已实现的机制）：
  - 配置迁移：`schemaVersion` v0→v1，未知字段原样保留，损坏 JSON 隔离为 `config.json.corrupt-<epoch>`（`router/config.py:238,270,278-283,308`；stage-1 :28）；
  - Provider Key 存 macOS Keychain、绝不入配置文件（`router/providers.py:6,151-156`）→ 替换 .app 不触碰钥匙串，Key 自动保留。
- 升级流程（人工执行）：

```bash
python3 -m router.cli restore      # ① 升级前恢复原系统代理（若有接管）
./scripts/stop.sh                  # ② 停服务
# ③ 替换 .app / 更新仓库或二进制（保留 ~/Library/Application Support/QioQio/ 与 .runtime/）
python3 -m router.cli doctor       # ④ 体检：config schema/依赖/端口/journal/单实例
./scripts/status.sh                # ⑤ 状态确认
```

🟡 全流程本轮未实测（无新版本可升）；①②④⑤ 为既有已验证命令。

---

## 9. 卸载

`./scripts/uninstall.sh [--remove-redirector] [--purge-runtime] [--yes]`（本轮 `uninstall.sh` 全文核对：默认只停进程；`--remove-redirector` 删官方 Redirector 需管理员授权并二次确认 ：36-55；**永不触碰 Clash/Mihomo、系统代理、VPN、项目外证书** ：62-65）。

完整卸载顺序（人工执行）：

```bash
python3 -m router.cli restore          # ① 先恢复系统代理（卸载前必做）
./scripts/uninstall.sh                 # ② 停进程（可选 --remove-redirector / --purge-runtime）
./scripts/untrust-ca.sh --yes          # ③ 仅当曾 trust-ca 时：撤销本项目 CA
python3 -m router.cli shim uninstall --yes   # ④ 仅删除本应用创建的 PATH shim（router/cli.py:694-707）
rm -rf "/Applications/qioqio.app"      # ⑤ 删应用包
rm -rf ~/Library/Application\ Support/QioQio   # ⑥ 用户明确选择时才删配置
# 明确不删除：用户原有证书、Clash 配置、其他代理软件配置、用户文件（uninstall.sh:26-27,64-65）
# 外部修改冲突时先提示、不强制覆盖：uninstall.sh 对 Redirector 删除失败只 warn 并给出手动命令（:46-55）
```

🟡 顺序各步命令均已核对存在；整链路本轮未执行（无人值守禁止）。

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

## 12. F 节交付物核对表

| 交付物 | 状态 |
|---|---|
| 构建脚本 | ❌ 缺统一 release 构建脚本（§2.5）；流程以本清单命令序列为准 |
| 安装/卸载脚本 | ✅ `scripts/install.sh` / `uninstall.sh` 存在（本次未执行安装） |
| `FINAL-ACCEPTANCE.md` | ❌ 尚未创建（E 节要求，待阶段 8 验收轮产出） |
| `RELEASE-CHECKLIST.md` | ✅ 本文件 |
| `USER-MANUAL.md` | ❌ 尚未创建 |
| `KNOWN-LIMITATIONS.md` | ❌ 尚未创建 |
| 全部阶段报告 | ✅ `docs/implementation/00-*` + `stage-1..7-*.md` 共 11 份 |
| UI build / backend tests / integration tests 真实结果 | ✅ 各阶段报告有记录（§2.1）；全量复验由外部脚本统一执行 |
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
