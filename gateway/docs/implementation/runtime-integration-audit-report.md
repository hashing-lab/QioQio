# QioQio 全应用真实运行态接线与端到端验收审计报告

> 审计日期：2026-11-24（基于 Git baseline `93abb7f` 及其后本地工作区修复）
> 工作区路径：`/Volumes/data/git/qioqio`
> 宿主机环境：macOS arm64（`aarch64-apple-darwin`）

---

## 1. 问题根因分析

### 1.1 Agent Discovery 返回 501 / 版本失配的真实根因

本次调查确认 `/api/discovery` 与新 UI 在宿主机出现 `501` 与状态失配，**并非源码缺失或单一 Handler 未编写**，而是以下运行态、默认数据与桌面端渲染根因叠加所致：

1. **宿主机端口被未托管的旧调试进程占用**：
   - `127.0.0.1:18082`（Control API）长期由一个未受 `launchd` 托管的旧 `target/debug/qioqio-daemon` 调试进程（`PID 42779`）占用，同时系统内残留多个 `tauri dev` 开发遗留进程（`16528` / `16627` / `16655` / `70421`），且宿主机当时尚未安装 `com.qioqio.daemon` LaunchAgent。
   - App 与 Daemon 之间缺少强制构建身份与 API 版本兼容握手，导致新版 UI 静默连接到了接口集不兼容的旧版本进程并收到 501 / 契约失配。
2. **生产路径默认值注入 Mock Provider 缺陷（首次真实 GUI 验收暴露）**：
   - `crates/qioqio-daemon/src/providers.rs` 中的 `ProviderRegistry::with_defaults()` 在生产启动时默认注入了 `"id": "mock"`（`QioQio Mock Provider`，`http://127.0.0.1:8787`，`configSource: "builtin"`）。
   - 该默认项在干净环境触发 Onboarding 第 5 步 `POST /api/gateway/test-request` 真实探活时直接因无本地 Upstream 报 `Connection refused`，并在主界面顶部长期弹出「QioQio Mock Provider 连接超时」`IncidentBanner`。
   - **修复**：生产 Daemon 默认改为 `ProviderRegistry::empty()`；`Onboarding.tsx` 在未配置真实/本地 Provider 时使用 `dryRun: !hasConfiguredProvider`；并清除了宿主机配置目录中残留的 `"mock"` 预设项。
3. **macOS WKWebView 遮挡/后台状态动画冻结导致主内容区空白与侧栏双高亮（真实截图 visual inspection 暴露）**：
   - 第一次通过 `/usr/sbin/screencapture -x -o -l <windowNumber>` 采集原生窗口截图时，发现 Topbar 标题已切换，但 `<main>` 主内容区呈现纯灰空白且侧边栏旧选中项保留白色背景。
   - 通过实时 DOM 与 `getComputedStyle` 探针确认：`document.visibilityState === "hidden"`（macOS 非激活或被遮挡窗口）下，WebKit 暂停了 CSS `@keyframes qio-view-in`（起始 `opacity: 0`）、Sidebar 按钮 `transition-colors` 背景渐变以及 Base UI `Dialog.Backdrop` 的 `transition-opacity` 退出事件监听，导致视图切换冻结在 `opacity: 0` 首帧、Onboarding 弹窗卸载延迟。
   - **修复**：`app/src/index.css` 移除 `@keyframes qio-view-in` 首帧 `opacity: 0`；`app/src/components/shell/Sidebar.tsx` 移除导航按钮 `transition-colors` 实现瞬时高亮切换；`app/src/onboarding/Onboarding.tsx` 移除 `Dialog.Backdrop` 对 CSS `transitionend` 的退出阻塞。

---

## 2. 修复前后运行环境对比

| 检查项 | 修复前 | 修复后（实测） |
|---|---|---|
| `127.0.0.1:18082` 持有者 | 未受托管的旧调试进程（`PID 42779`）与残留 `tauri dev` 进程 | 单一 `launchd` 托管 `gui/501/com.qioqio.daemon`（`PID 45296`） |
| Daemon 二进制路径 | 调试工作区产物 | `/Users/jay/.local/share/qioqio/bin/qioqio-daemon`（含同目录 sibling `scproxy`） |
| LaunchAgent 配置 | 未安装 | `/Users/jay/Library/LaunchAgents/com.qioqio.daemon.plist`（含 `/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin` 增强 `PATH` 与 `QIOQIO_HOME`） |
| QioQio CLI | 无一致发布版 | `/Users/jay/.local/share/qioqio/bin/qioqio-cli`（符号链接 `qioqio`）：`qioqio 0.1.0+93abb7ff0d57.release (api-rev 12)` |
| 桌面应用安装 | 调试运行态且无版本校验 | `/Users/jay/Applications/QioQio.app`（`PID 45470`，窗口 ID `64134`，`1040×680`） |
| Gateway / Frontend / MITM 端口 | 运行旧实现且默认带 `QioQio Mock Provider` | Gateway `127.0.0.1:8787` / MITM `127.0.0.1:18081` / Frontend `127.0.0.1:18080` / Control `127.0.0.1:18082`，零假 Provider |
| `QIOQIO_HOME` 与用户数据 | `/Users/jay/Library/Application Support/QioQio`、`.qioqio`、`.plist` | 原样完整保留（`config.json`、`settings.json`、`config/fingerprint-profiles.json`、`runtime/router/state/ca/*`、`~/.qioqio`、仓库 `.plist` 未受损） |
| 宿主机系统代理（`scutil --proxy`） | `127.0.0.1:7890`（HTTP / HTTPS / SOCKS） | **原样保持 `127.0.0.1:7890` 未修改** |

---

## 3. 实际 App 与 Daemon 版本一致性信息

- **App Version**：`0.1.0`（`name: "qioqio"`，`bundleId: "com.qioqio.desktop"`）
- **Daemon Version**：`0.1.0`（`service: "qioqio-daemon"`，`pid: 45296`）
- **Git Commit SHA / Build ID**：`93abb7ff0d57` / `0.1.0+93abb7ff0d57.release`（`buildProfile: "release"`，`buildTimestamp: 1795504545`）
- **Control API Revision & Contract**：`apiRevision: 12`、`contractVersion: 1`
- **Control API 监听地址**：`http://127.0.0.1:18082`
- **Daemon 实际二进制路径**：`/Users/jay/.local/share/qioqio/bin/qioqio-daemon`
- **QIOQIO_HOME**：`/Users/jay/Library/Application Support/QioQio`
- **版本兼容与诊断机制**：
  - `crates/qioqio-core/{build.rs, src/lib.rs}` 与 `crates/qioqio-contract/src/api.rs` 注入 `GIT_SHA`、`BUILD_PROFILE`、`BUILD_TIMESTAMP`、`DAEMON_API_REVISION = 12` 与 `DaemonBuildInfo`。
  - 前端 `app/src/core/versionCompat.ts` 在 `Settings.tsx` 与 `IncidentBanner.tsx` 中显式区分：`outdated_missing_metadata`、`api_revision_mismatch`、`contract_mismatch`、`auth_rejected`、`build_skew` 与 `compatible`，避免旧版 Daemon 静默连接。

---

## 4. 全项目功能接线审计矩阵

> 状态定义严格遵循：
> - `REAL_VERIFIED`：真实运行态（宿主机 Daemon + 真实 QioQio.app GUI）已验证通过。
> - `IMPLEMENTED_NOT_VERIFIED`：已在源码及隔离集成/单元测试中实现，但因保护宿主机网络/钥匙串/缺少第三方付费实号而未在真实外部账号或宿主机网络环境实装执行。
> - `PARTIAL`：部分核心路径可用，特定子能力受架构边界或当前宿主条件约束。
> - `NOT_IMPLEMENTED`：按既定范围明确延后至后续阶段（如 Stage 12）或暂未提供。
> - `BLOCKED`：受外部未安装软件/宿主机依赖阻塞。

| 模块 / 能力 | 接线链路摘要 | 当前状态 | 关键证据与说明 |
|---|---|---|---|
| **Dashboard（总览）** | `Home.tsx` → `useQio` / `selectors.ts` → `/api/status` + `/api/capabilities/snapshot` | `REAL_VERIFIED` | 真实显示 `Gateway 运行中`、`系统代理: 未接管`、`直连`、活跃 Agent（`3/7`）、今日请求与 Token 统计、Claude Code/Pi/Codex 能力来源 |
| **Gateway & HTTP Proxy 转发** | `qioqio-gateway` → `qioqio-daemon` HTTP Frontend (`18080`) / Gateway (`8787`) | `REAL_VERIFIED` | GUI E2E 经 `127.0.0.1:18080` 发送代理请求到受控测试上游，成功重写逻辑模型、注入测试密钥且无原请求头泄漏，返回 `200` |
| **Agent Discovery（实时发现）** | `Agents.tsx` → `/api/discovery` + `/api/discovery/refresh` → `agents.rs` | `REAL_VERIFIED` | 启动与点击「刷新发现」均真实扫描到 7 个本机 Agent（ChatGPT、Claude Code、Zed、Codex CLI、Gemini CLI[仅配置目录]、OpenCode、Pi CLI），兼容 launchd 增强 PATH |
| **Agent 管理（增删改隐/策略）** | `AgentDialog.tsx` / `AgentInspector.tsx` → `/api/applications/*` | `REAL_VERIFIED` | GUI 端到端完成新增、改名、Dock 隐藏、删除及安装状态区分（`installed` vs `config_only`） |
| **Console Launch（控制台启动）** | `AgentInspector.tsx` → `POST /api/launch` / `stop` → `launch.rs` | `REAL_VERIFIED` | 成功受控启动并停止 `/bin/sleep`；对 `config_only` Agent 拦截启动并返回 HTTP `400` 阻断校验 |
| **未知应用发现** | `/api/requests` 套接字进程归因 → `agents.rs` unknown 表 → `Agents.tsx` | `REAL_VERIFIED` | 真实代理流量（`run_gui_e2e` `/opt/homebrew/bin/node`）被归因并显示 `启发式推断` + `socket_attribution` 证据 |
| **Providers 与密钥管理** | `Providers.tsx` → `/api/providers*` → `providers.rs` + macOS Keychain | `REAL_VERIFIED` | 创建/绑定 Upstream Host/注入并删除 Keychain 测试密钥均通过；已清理默认内置 `mock` 假 Provider |
| **Models Catalog（模型目录）** | `Providers.tsx` → `/api/models/catalog*` → `models.rs` | `REAL_VERIFIED` | 支持模型目录增删及逻辑模型与上游模型映射并在 Gateway 转发中生效；`/api/providers/:id/models/discover` 已接入 UI 按钮 |
| **Routing / 模型组 / 意图路由** | `Routing.tsx` → `/api/rules*` / `/api/routing/groups*` / `/api/routing/intent` → `routing.rs` | `REAL_VERIFIED` | 支持有序规则、`group:<id>` 模型组与 `intent:auto` 动作验证（`policy/rules.rs`），实际请求命中数 `ruleHits24h` 实时递增 |
| **Middleware & Hooks & Plugins** | `Routing.tsx` / `Capabilities` → `/api/plugins*` → `plugins.rs` + `routing.rs` | `REAL_VERIFIED` | 声明式管线与 Deny-by-Default 插件宿主已加载 5 个声明式插件并对接 UI；插件与能力中心冲突统计联动 |
| **Capability Center 发现与去重** | `Capabilities` → `/api/capabilities/snapshot` / `scan` → `capabilities.rs` | `REAL_VERIFIED` | 实时只读扫描外部来源（Claude Code 56S/11M、Pi 49S/0M、Codex 17S/1M）及 QioQio 自有能力，正确识别 49 组重复与 2 组同名冲突 |
| **Capability Governance 持久化** | `Capabilities` / `PoliciesView.tsx` → `PUT /api/capabilities/governance` → `capabilities.rs` | `REAL_VERIFIED` | `write_lock` + 修订版本合并消除并发扫描覆盖；`stale`/`resolved_variant_hashes` 检测来源内容变化失效；策略在 App 重启后持久化保留 |
| **Traffic / Sessions / Usage** | `Traffic.tsx` / `RequestDrawer.tsx` → `/api/requests*` / `/api/sessions` / `/api/usage` | `REAL_VERIFIED` | 请求列表、模型重写映射、Session 追踪、Usage 聚合与缺单价诚实展示 `Unknown` 全部实测通过；支持 `ws` 协议过滤 |
| **Endpoint 白名单与 Bypass** | `Diagnostics.tsx` / `client.ts` → `/api/endpoints*` / `/api/bypass*` → `qioqio-policy` | `REAL_VERIFIED` | 补齐 serde `default_true_bool` 默认值，GUI 创建与清理 `e2e-gui-ep`、Endpoint/Bypass 列表保存同步正常 |
| **网络健康检查与 Gateway 自检** | `Diagnostics.tsx` (`GatewaySmokeTestPanel`) → `/api/gateway/smoke-test` / `/api/diagnostics/checks` | `REAL_VERIFIED` | Gateway 自检提示 `自检通过`，后台真实执行端口、配置、CA 与上游健康检查 |
| **Settings 与存储管理** | `Settings.tsx` → `/api/settings` / 存储配额与清理接口 → `control.rs` | `REAL_VERIFIED` | 外观切换跨 App 重启持久化、`restartDirtyLabels` 提示 Daemon 重启生效、`ports` 变更正确处理 `409 restart_required` |
| **App 与 Daemon 启停/重启恢复** | `useQio.ts` + `sse.ts` + `lib.rs` + `launchctl` | `REAL_VERIFIED` | `qioqio.app` 冷重启后状态完整恢复；运行期间执行 `launchctl kickstart -k` 重启 Daemon，App 自动通过 SSE 重连并恢复 `版本一致` |
| **系统代理查看与 Dry-Run 演练** | `Diagnostics.tsx` → `GET /api/proxy/current`、`POST /api/takeover {"dryRun":true}` | `REAL_VERIFIED` | 在宿主机执行只读查看与 Dry-Run 计划生成（均返回 `200`），`scutil --proxy` 全程保持 `127.0.0.1:7890` 未受任何更改 |
| **宿主机系统代理实装接管与冲突仲裁** | `POST /api/takeover` / `POST /api/proxy/conflict` / `restore` | `IMPLEMENTED_NOT_VERIFIED` | 已在 `control_api` 与 `stage10_acceptance` 隔离测试桩（含 `keep_user`/`retake`/`restore_backup`）完整验证；为保护用户宿主机正在使用的 `127.0.0.1:7890` 代理，未在宿主机实写 `networksetup` |
| **第三方商业 Provider 实网与 OAuth** | `Providers.tsx` / `Subscriptions` → `/api/subscriptions*` / 上游密钥 | `IMPLEMENTED_NOT_VERIFIED` | 已对接本地受控测试上游与 Keychain 注入闭环；真实 Anthropic / OpenAI / CPA 付费账号与 OAuth 实网刷新因无商业测试实号暂未执行实号验证 |
| **系统钥匙串写入根 CA 信任** | `/api/ca/*` / `ca.rs` | `IMPLEMENTED_NOT_VERIFIED` | 已存在隔离 CA 生成与状态检查（宿主机 `manual_isolated_ca_probe` 为手动只读探针），为保留用户现有 `runtime/router/state/ca/*` 与系统钥匙串未强制覆写信任项 |
| **登录时启动 / 原生菜单栏托盘** | `Settings.tsx` (`launchAtLogin` / `showTrayIcon`) | `PARTIAL` | `launchAtLogin` 持久化写入 `config.json` 但实际开机自启由 `launchd` plist 控制；原生托盘尚未接线（UI 已明确标注「仅偏好 · 原生托盘未接线」） |
| **未知应用直连捕获** | `qioqio-platform/src/process.rs` 套接字归因 | `PARTIAL` | 仅可归因流经本机代理的进程套接字；未接管系统代理或未经过本地前端端口的直连流量不主动抓取 |
| **TLS / QUIC Fingerprint 伪装** | `Diagnostics.tsx` / `qioqio-capture` | `PARTIAL` | JA3/JA4 与 QUIC Initial（v1/v2 `ja4_q`）识别解析及 Profile 配置已完整实现；出站完整浏览器级 TLS 栈仿冒受限于安全 Rust 栈并在 UI 诚实提示边界 |
| **Gateway Tool Calling Loop / 活跃 MCP Runtime** | Capability Center（Stage 12 预留边界） | `NOT_IMPLEMENTED` | 遵守既定边界：仅管理外部只读发现、去重冲突与 QioQio 复用治理策略；尚未实现执行期 Gateway Tool Calling Loop、活跃 MCP 工具执行或运行时策略强制拦截，UI 已明确标注「Stage 12」边界 |
| **Redirector.app 硬件级透明接管** | `qioqio-capture/src/redirector.rs` | `BLOCKED` | 当前宿主机未安装官方签名 `/Applications/Redirector.app`，仅可通过代理接入（`manual_real_machine_probe` 诚实 `ignored`） |

---

## 5. 各模块发现的问题与修复结果

1. **后端 (`crates/qioqio-*`)**：
   - `crates/qioqio-core/{build.rs, src/lib.rs}`、`crates/qioqio-contract/src/api.rs`、`crates/qioqio-cli/src/main.rs`：引入构建指纹（`GIT_SHA`、`BUILD_PROFILE`、`BUILD_TIMESTAMP`）、`DAEMON_API_REVISION = 12` 与 `DaemonBuildInfo`。
   - `crates/qioqio-daemon/src/providers.rs`：生产注册表改用 `ProviderRegistry::empty()`，消除 `QioQio Mock Provider` 默认假节点。
   - `crates/qioqio-daemon/src/{control.rs, routing.rs, launch.rs, supervisor.rs}`：完善 Discovery PATH 扫描隔离、`validate_action` 支持 `group:<id>` 与 `intent:auto`、修复 Clippy（`collapsible_if`、`PlanProviderRequest`、`resolve_launch_executable` 顺序）及 SSE 异步测试锁释放时序。
   - `crates/qioqio-daemon/src/capabilities.rs`：新增 `write_lock` 锁序防止并发扫描用旧 Governance 覆盖最新用户变更；新增 `resolved_variant_hashes`、`stale`、`stale_reason` 检测源 Skill 内容变化后自动作废旧冲突裁决；强化敏感 URL / CLI 参数脱敏展示。
   - `crates/qioqio-policy/src/{endpoints.rs, bypass.rs, rules.rs}`：补齐 `default_true_bool` 契约默认值，放行 `group:`/`intent:auto` 策略校验。
2. **前端与 Tauri (`app/src/*` & `app/src-tauri/src/lib.rs`)**：
   - `app/src/core/versionCompat.ts`、`Settings.tsx`、`IncidentBanner.tsx`：实现 App/Daemon 兼容判定矩阵、版本一致诊断面板与不兼容/鉴权失败精准错误引导（彻底区分版本过旧与 501）。
   - `app/src/index.css`、`Sidebar.tsx`、`Onboarding.tsx`：修复 WKWebView `visibilityState === "hidden"` 冻结 `@keyframes qio-view-in` `opacity: 0` 导致的主面板空白、Sidebar `transition-colors` 双高亮残影及 `Dialog.Backdrop` 退出卡滞。
   - `app/src/store/{useQio.ts, serverSync.ts}`：补齐 `ConflictAction`（`keep_user`/`retake`/`restore_backup`）与 `confirm: true` 契约、`setTakeover` 不误覆盖 Gateway、`setPorts` 处理 `409 restart_required`、`Onboarding` 移除自动系统代理接管并在无真实 Provider 时切 `dryRun`。
   - `app/src/pages/{Agents.tsx, Providers.tsx, Routing.tsx, Traffic.tsx, Diagnostics.tsx, Settings.tsx}`：接入 `installState` 与 `config_only` 启动保护、`hosts` 保存、模型发现按钮、`DEMO_MODE` 隔离 `FALLBACK_ADAPTERS`、Gateway 自检面板、`ws` 协议筛选与 Session/Drawer 错误态。
3. **打包与安装升级 (`packaging/*`)**：
   - 修复 `packaging/launchd/com.qioqio.daemon.plist.template` 最小 `PATH` 问题（纳入 Homebrew `/opt/homebrew/bin` 与 `/usr/local/bin`），完善 `packaging/install-daemon.sh --apply --upgrade` 停止旧进程并同步编译 sibling `scproxy` 再重装 LaunchAgent，防止多实例争抢端口或旧调试进程残留。

---

## 6. 实际 API 验证结果

在真实运行中的 `gui/501/com.qioqio.daemon`（`http://127.0.0.1:18082`，`PID 45296`）上全部实测通过：

- `GET /api/health` → `200 OK`：`{"service":"qioqio-daemon","status":"ok","pid":45296,"contractVersion":1,"daemon":{"apiRevision":12,"version":"0.1.0","gitSha":"93abb7ff0d57","buildProfile":"release","buildId":"0.1.0+93abb7ff0d57.release","controlAddr":"127.0.0.1:18082"}}`
- `GET /api/discovery` / `POST /api/discovery/refresh` → `200 OK`：返回 7 个本机 Agent 及 `installState`（ChatGPT、Claude Code、Zed、Codex CLI、Gemini CLI `config_only`、OpenCode、Pi CLI）。
- `POST/PATCH/DELETE /api/applications*` & `POST /api/launch` / `stop` → 正常创建、改名、Dock 隐藏、启动与停止 `/bin/sleep`，对 `config_only` 应用返回 `400`。
- `POST /api/providers` + 密钥存储/删除、`POST /api/models/catalog`、`POST /api/routing/groups`、`POST /api/rules`、`POST /api/endpoints` → 全链路创建与清理均 `200`，经 HTTP Proxy Frontend `127.0.0.1:18080` 实发请求至本地测试上游完成模型改写与密钥注入（`origin-must-not-leak` 未泄漏）。
- `GET /api/capabilities/snapshot` & `PUT /api/capabilities/governance` → `200 OK`，治理规则跨重启持久化。
- `GET /api/proxy/current` & `POST /api/takeover {"dryRun":true}` → `200 OK`，`willChangeServices: false`，宿主机 `scutil --proxy` 保持 `127.0.0.1:7890`。
- `PATCH /api/settings` & `GET /api/status` → 外观、端口、存储与运行态同步正常，已确认清理全部临时 `e2e-*` 测试实体。

---

## 7. 实际 GUI 验收结果及截图

使用真实发布的 `/Volumes/data/git/qioqio/target/pack/qioqio-unsigned-dev-aarch64-apple-darwin-20261124-160335/qioqio.app`（及同源安装至 `/Users/jay/Applications/QioQio.app`）运行自动化真实窗口交互，并全部通过 DOM 可见性断言（`mainOpacity: "1"`、`mainHeight: 632`、`mainWidth: 816`、`activeNavCount: 1`）与原生 `screencapture` 逐张人工视觉核验：

- **总览 (`#home`)**：![总览](assets/runtime-audit/01-home.png)
- **Agents 与未知应用发现 (`#agents`)**：![Agents](assets/runtime-audit/02-agents-discovery.png)
- **模型供应商与目录 (`#providers/models`)**：![模型供应商](assets/runtime-audit/03-providers-models.png)
- **路由规则 (`#routing`)**：![路由规则](assets/runtime-audit/04-routing.png)
- **能力中心 (`#capabilities`)**：![能力中心](assets/runtime-audit/05-capabilities.png)
- **请求监控 (`#traffic`)**：![请求监控](assets/runtime-audit/06-traffic.png)
- **网络与接入诊断 (`#diagnostics/diagnostics`)**：![网络与接入](assets/runtime-audit/07-diagnostics.png)
- **偏好设置与版本一致性 (`#settings`)**：![版本一致性](assets/runtime-audit/08-settings-version.png)

实测关键指标：
- `scutilPreserved: true`、`has501Banner: false`
- `liveGatewayAndTraffic`: `proxyHttp200: true`, `upstreamRewroteModel: true`, `upstreamInjectedSecretNoLeak: true`, `ruleHits24h: 4`, `sessionsCount: 8`
- `diagnostics`: `gatewaySmokeOk: true`, `proxyCurrentStatus: 200`, `dryTakeoverStatus: 200`
- `appRestartRecovery`: `appearancePersisted: true`, `darkClassMatches: true`, `govPersisted: true`
- `daemonRestartReconnect`: `startedBefore: 1795507581010` → `launchctl kickstart -k` → `newStartedAt: 1795508054870`, UI 自动显示「已连接」与「版本一致」

---

## 8. 构建、安装、升级与重启验证结果

1. **Daemon 安装与升级（`./packaging/install-daemon.sh --apply --upgrade`）**：停用旧调试进程、备份旧二进制、构建发布版 `qioqio-daemon` 与 sibling `scproxy`（`/Users/jay/.local/share/qioqio/bin/`）、生成并加载 `gui/501/com.qioqio.daemon` LaunchAgent。
2. **CLI 安装（`packaging/install-cli-shim.sh` + release binary）**：`qioqio --version` 输出 `qioqio 0.1.0+93abb7ff0d57.release (api-rev 12)`。
3. **Desktop 应用打包与安全扫描（`./packaging/build-app.sh`）**：通过 `verify-bundle.sh` 全部安全红线扫描（零 CA 私钥、无 python 运行时、无内嵌 `Redirector.app`、无多余 NetworkExtension entitlements），生成 `7.27 MiB` Apple Silicon `qioqio.app` 并安装启动 `/Users/jay/Applications/QioQio.app`（`PID 45470`，窗口 `64134`）。
4. **卸载隔离演练（`bash packaging/tests/uninstall-drill.sh`）**：`PASS=59 FAIL=0`（覆盖无 CLT `python3` 兜底、代理仍被占用中断 `rc=3`、journal 非终态保护、零 token 泄漏与 `.zshrc` 块清理回滚）。
5. **App 与 Daemon 重启恢复**：GUI 验证中 `qioqio-app` 冷重启后 UI 与存储态 100% 恢复；`launchctl kickstart -k gui/501/com.qioqio.daemon` 重启 Daemon 后 UI 无需重启即自动 SSE 重连恢复正常状态。

---

## 9. 自动化测试结果（最终编辑后全量实跑）

- **Rust 格式、静态检查与 Workspace 测试**：
  - `RUSTC_WRAPPER= cargo fmt --all -- --check`：通过（exit 0）
  - `RUSTC_WRAPPER= cargo clippy --workspace --all-targets --offline -- -D warnings`：零告警通过（exit 0）
  - `RUSTC_WRAPPER= cargo test --workspace --offline`：跨 45 个测试目标共计 **756 passed, 0 failed, 3 ignored**（被忽略的 3 项为显式宿主机硬件/钥匙串手动探针：`qioqio-capture` `redirector::tests::manual_real_machine_probe`、`ca::tests::manual_isolated_ca_probe`、`keychain::tests::manual_isolated_keychain_crud_probe`）
  - `RUSTC_WRAPPER= cargo test -p qioqio-capture --features mitmproxy-native --offline`：**35 passed, 0 failed, 1 ignored**（`redirector::tests::manual_real_machine_probe`）
- **前端单元测试与构建**：
  - `bun test --cwd app`：**46 pass, 0 fail**（12 个测试文件、177 条断言，覆盖 `versionCompat`、`adapters`、`capabilitiesSelectors`、`catalogFilters`、`hashRouting`、`layout`、`providerImporters`、`redaction`、`requestMonitor`、`selectOptions`、`subscriptionFormatting`、`windowChrome`）
  - `pnpm --dir app run build`：`tsc && vite build` 编译构建通过（`2637 modules transformed`，产物 `dist/assets/index-DNqfs9bL.js`）
- **打包安装脚本演练**：
  - `bash packaging/tests/uninstall-drill.sh`：**PASS=59 FAIL=0**

---

## 10. CI 修复情况

已验证并修复 `.github/workflows/ci.yml`：
1. **Rust Job (`rust-workspace`)**：保留 `dtolnay/rust-toolchain@master`（`rustfmt, clippy`）并对齐工作区所有 `cargo fmt --all -- --check` 与 `clippy -- -D warnings` 规范（已本机全量复现通过）。
2. **Desktop UI Job (`desktop-frontend`)**：引入 `oven-sh/setup-bun@v2`、调整 `pnpm/action-setup@v4` 先于 `actions/setup-node@v4` 执行，并把 `cache-dependency-path` 明确指向 `app/pnpm-lock.yaml`，避免根目录下无 lockfile 导致 `setup-node` 失败。
3. 新增工作流步骤在 CI 中执行 `cargo test -p qioqio-capture --features mitmproxy-native` 与 `bash packaging/tests/uninstall-drill.sh`。

---

## 11. 尚未完成或受限能力清单

1. **宿主机实装系统代理接管（`IMPLEMENTED_NOT_VERIFIED`）**：为避免破坏用户当前活跃系统代理 `127.0.0.1:7890`，本轮仅在宿主机执行只读与 Dry-Run 验证，真实 `networksetup` 写入/冲突裁决由隔离集成测试覆盖。
2. **第三方付费商业账号与 OAuth 实网刷新（`IMPLEMENTED_NOT_VERIFIED`）**：本轮使用本地受控 HTTP 上游验证完整 Gateway 改写、密钥注入与流量审计链路，尚未接入外部商业付费实号验证。
3. **官方签名 `Redirector.app` 硬件透明捕获（`BLOCKED`）**：当前测试机未安装官方签名的 `/Applications/Redirector.app`，无法开启硬件级透明流量重定向。
4. **Stage 12 Capability Runtime 与原生托盘（`NOT_IMPLEMENTED` / `PARTIAL`）**：Gateway Tool Calling Loop、活跃 MCP Tool Runtime 执行、运行时策略强制执行属于 Stage 12 独立目标；macOS 原生菜单栏托盘与完整浏览器级 TLS 栈仿冒尚处于部分接线或只读偏好状态，界面已如实标明边界。

---

## 12. Git Diff 摘要

- `git diff --stat`（相对基准提交工作区变更）：
  - **72 个已跟踪文件变更，6511 行新增，672 行删除**（核心涵盖 `.github/workflows/ci.yml`、`crates/qioqio-{cli,contract,core,daemon,gateway,platform,policy}`、`app/src-tauri/src/lib.rs`、`app/src/*`、`packaging/*`）。
- 新增源码与测试文件：
  - `crates/qioqio-core/build.rs`
  - `app/src/core/versionCompat.ts`
  - `app/tests/adapters.test.ts`
  - `app/tests/versionCompat.test.ts`
- 本轮验收交付产物：
  - `docs/implementation/runtime-integration-audit-report.md`
  - `docs/implementation/assets/runtime-audit/01-home.png` .. `08-settings-version.png`
- 保留未提交状态：按约束未执行 `git commit` 与 `git push`，仓库根目录 `.plist`、`/Users/jay/.qioqio` 及用户配置与密钥完整保留。
