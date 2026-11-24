# QioQio × Magpie 竞争能力审计与分阶段实施路线图

> **审计基准日期**：2026-11-24  
> **Stage 00（Repository Audit）交付物**：依据 [00_REPO_AUDIT.md](file:///Users/jay/.gemini/antigravity/brain/c140ca33-b178-4562-a145-35ae2bfdca8d/.user_uploaded/media_1795456609955_a1e66ea2.zip) 与当前仓库代码、配置、测试及实际命令结果生成。本阶段**未改动业务代码**，仅完成审计并规划阶段 `01` → `10`。

---

## 0. 审计基线与产品约束

### 0.1 仓库与工作区基线（实测）

| 仓库 / 目录 | 分支 / HEAD | 状态 | 技术栈与定位 |
|---|---|---|---|
| `/Volumes/data/git/qioqio` | `main` / `bd12412`（ahead 10 of `origin/main`） | 存在未跟踪的根目录 `.plist`（3728B，2026-11-22 打包演练渲染残留）；无 `.github/` CI 目录 | Rust 1.100.0（`rust-toolchain.toml`，`unsafe_code = "forbid"`，`unused_must_use = "deny"`）+ Tauri 2 + React 19 + TypeScript 5 + Vite 7 |
| `/Volumes/data/git/QioQio-UI` | `main` / `f47f6b7` | 独立新 UI 原型仓（18,346 LOC across `src/`），无 `node_modules` | React 19 + Vite 8 + Tailwind v4 + Zustand 5 + Lucide Icons + `motion` + `recharts`（纯 Mock 原型） |
| `archive/python-legacy/` | 随 `qioqio` 归档 | 已归档遗留 Python MVP | 只读历史参考，禁止打包脚本或 Rust 运行时依赖 |
| `macos-agent-router-mvp/` | `git ls-files` 为 0 | 仅保留本机未跟踪 `.venv` / `.runtime*` | 已迁移/归档，但 `app/src-tauri/src/lib.rs` 仍有第 4 顺位兜底路径指向它 |

### 0.2 本轮实测验证基线

| 检查项 | 命令 | 实测结果 | 备注 |
|---|---|---|---|
| Rust 全工作区测试 | `RUSTC_WRAPPER= cargo test --workspace --offline` | **639 passed, 0 failed, 1 ignored** | `ignored`: `qioqio_capture::redirector::tests::manual_real_machine_probe`；另见 3 个 `unused_dependencies` manifest warning（`qioqio-app` 中的 `qioqio-contract`、`qioqio-contract` 中的 `thiserror`、`qioqio-policy` 中的 `qioqio-core`） |
| Rust Clippy 门禁 | `RUSTC_WRAPPER= cargo clippy --workspace --all-targets --offline -- -D warnings` | **通过（exit 0）** | 零代码告警（仅上述 3 条 manifest 未使用依赖告警） |
| Rust 格式检查 | `cargo fmt --all -- --check` | **存在历史差异** | `crates/qioqio-daemon/src/media_strip.rs` 与 `crates/qioqio-gateway/src/json_model.rs` 有既有格式差异 |
| `app/` TypeScript 检查 | `cd /Volumes/data/git/qioqio/app && ./node_modules/.bin/tsc --noEmit` | **通过（exit 0）** | 现桌面前端类型检查干净 |
| `QioQio-UI` 单元测试 | `cd /Volumes/data/git/QioQio-UI && bun test` | **31 passed, 0 failed** | 覆盖 8 个 `src/core/*.test.ts` 模块；未装 `node_modules`，`vite build`/`tsc` 未在此仓运行 |

### 0.3 产品定位与明确延期边界

- **直接竞争关系**：QioQio 与 Magpie 为独立直接竞争产品；QioQio **不作** Magpie 的网络代理后端，不依赖 Magpie 运行，也不在生产导入器中使用虚假 Magpie 扫描结果冒充真实扫描。
- **本次明确延期（禁止提前实现）**：
  - Gateway 内部拦截模型 Tool Call 并自行执行的 Tool Calling Runtime；
  - QioQio 自建 Tool Registry + Tool Execution Runtime；
  - 由 QioQio 统一托管并执行所有内置工具的 MCP Hub；
  - 通过提示词模拟工具调用并由 Gateway 解析执行的伪 Tool Calling Loop。
  - 外部 MCP Server 配置管理仅在后续 `07_PLUGIN_SYSTEM` 作为外部配置适配评估，不得做成 QioQio 自己的工具执行 Runtime。

---

## 1. 当前真实架构图

### 1.1 进程、端口与数据面拓扑（实测）

```text
+-----------------------------------------------------------------------------------+
|                                   macOS 用户态                                     |
|                                                                                   |
|  [CLI / Desktop Agents] (codex / claude / opencode / custom)                      |
|     |  (System Proxy 或显式 HTTP_PROXY/HTTPS_PROXY；CLI shim 安装脚本当前已退休)       |
|     v                                                                             |
|  +-----------------------------------------------------------------------------+  |
|  | qioqio-daemon (launchd gui 域, services-only, plist 无 --takeover)           |  |
|  |                                                                             |  |
|  |  1. Control API: 127.0.0.1:18082 (HTTP/1 + Bearer token + Host/Origin 校验)  |  |
|  |     - 匿名仅放行 GET /api/health (120 req/min); 认证请求 240 req/min           |  |
|  |     - 响应统一注入 X-QioQio-Contract: 1 + JSON 顶层 contractVersion: 1         |  |
|  |     - SSE 事件流: GET /api/events (Last-Event-ID 重放 + 15s 心跳)             |  |
|  |     - 当前无 UDS (control.sock) 监听                                         |  |
|  |                                                                             |  |
|  |  2. HTTP Frontend: 127.0.0.1:18080 (qioqio_gateway::FrontendServer)         |  |
|  |     - 明文 HTTP / HTTPS CONNECT; 代理防环; 可选 session secret (407)          |  |
|  |     - SocketIdentityResolver (lsof + ps + start_time -> best_effort PID)    |  |
|  |     - ConnectionFingerprintStore (被动只读 ClientHello -> JA3/JA4, 上限4096) |  |
|  |                                                                             |  |
|  |  3. Internal MITM: 127.0.0.1:18081 (qioqio_gateway::MitmServer)             |  |
|  |     - 常量时间比对 X-Agent-Router-Token + X-Agent-Router-App + Conn-Id       |  |
|  |     - LeafCertAuthority TLS 终止 (client 支持 h2 + http/1.1)                 |  |
|  |     - PolicyPlane (pre_tls + request 唯一评估器)                              |  |
|  |     - LlmGateway::plan (三协议 codec: OpenAI Chat/Responses, Anthropic)      |  |
|  |     - BabelTeleContextOptimizer (实验性, 默认 Off)                           |  |
|  |     - EgressTransportManager (standard hyper/rustls 或 wreq 0.16.4 TLS/H2)  |  |
|  |     - TapBody (零全流缓冲透传 + SSE usage/TTFT) / RFC6455 WS Relay           |  |
|  |     - FlowBridge -> DiskLogStore (5 GiB 配额) & FingerprintAttributionStore |  |
|  |                                                                             |  |
|  |  4. 契约预留但本阶段未绑定/未实现端口 (qioqio_contract::ports::PortsConfig):   |  |
|  |     - gateway = 8787 (逻辑内嵌于 MITM, 未独立监听)                            |  |
|  |     - socks = 18083 (未实现, RuntimeStatus 恒 disabled)                      |  |
|  |     - launchPool = [18100, 18199] (Rust daemon 未接线 /api/launch)           |  |
|  |     - upstream = "auto" (只读 scutil --proxy 解析, 如 Clash 127.0.0.1:7890)   |  |
|  +-----------------------------------------------------------------------------+  |
|     ^                                            |                                |
|     | Bearer token (0600 文件注入内存)            | 只读探测 (非 Ready 不静默回退)   |
|  +----------------------------------------+    +-------------------------------+  |
|  | QioQio.app (app/src-tauri, Tauri 2)    |    | /Applications/Mitmproxy       |  |
|  | - 不 spawn/kill/等待 daemon            |    |   Redirector.app (外部宿主)   |  |
|  | - initialization_script 注入 bridge    |    | - qioqio-capture::redirector  |  |
|  | - React 19 UI + serverSync REST/SSE    |    | - mitmproxy-native 默认关闭   |  |
|  +----------------------------------------+    +-------------------------------+  |
|  | qioqio-cli (crates/qioqio-cli)         |                                       |
|  | - 独立 HTTP 客户端 + 本地 ca init/info  |                                       |
|  +----------------------------------------+                                       |
+-----------------------------------------------------------------------------------+
```

### 1.2 Workspace Crate 依赖与持久化存储边界

- **Crate 划分**（根 [Cargo.toml](file:///Volumes/data/git/qioqio/Cargo.toml)）：
  - `qioqio-contract`：唯一 canonical DTO、错误码与端口/契约常量（`CONTRACT_VERSION = 1`、`CONTRACT_HEADER = "X-QioQio-Contract"`、`PortsConfig`）。
  - `qioqio-core`：轻量基础配置类型（`AppConfig`、`LogLevel`）。
  - `qioqio-policy`：唯一决策引擎（`PolicyEvaluator`、`OrderedRuleStore`、`EndpointRegistry`、`BypassConfig`、`ProviderRegistry`、`ModelSelectionStrategy`）。
  - `qioqio-capture`：流元数据（`FlowMetadata`、`RawFlow`）、TLS ClientHello 被动解析与 JA3/JA4（`tls_fingerprint.rs`）、离线 QUIC Initial 解析（`quic_initial.rs`）、Redirector 只读探测（`redirector.rs`）与可选 `mitmproxy-native`（`native.rs`）。
  - `qioqio-gateway`：`FrontendServer`、`MitmServer`、`PolicyPlane`、`LlmGateway`（`llm/`）、`EgressTransportManager`（`egress.rs`）、`ConnectionFingerprintStore`（`fingerprint.rs`）、`BabelTeleContextOptimizer`（`babeltele/`）、`upload.rs`（2 GiB 上限 + 8 MiB `.spool`）、`ws.rs`、`sse.rs`、`tap.rs`。
  - `qioqio-platform`：macOS `SystemProxyTransaction`（`transaction.rs`、`journal.rs`、`restore.rs`、`recover.rs`、`scproxy.rs` + `resources/scproxy.swift`）、`SecurityCliKeychain`（`keychain.rs`，service `QioQio.ProviderKeys`）、`MacosSocketProcessResolver`（`socket_process.rs`）、`CaStorePaths` / `SecurityCliCaProbe`（`ca.rs`）。
  - `qioqio-daemon`：服务组合根 `supervisor.rs`、Control API `control.rs`、持久化请求存储 `storage.rs` + `requests.rs` + `media_strip.rs`、归因融合 `attribution.rs`、配置/设置加载 `config.rs` + `settings.rs`、`EventBus`、`HealthSnapshot`。
  - `qioqio-cli`：独立 loopback CLI（不依赖 `qioqio-daemon`；`ca init` 直接使用 `rcgen`）。
  - `app/src-tauri`（`qioqio-app`）：桌面壳，仅暴露 `app_info`、`close_behavior`、`hide_main_window`、`quit_app` 4 个 Tauri 命令。

- **存储布局**（`crates/qioqio-daemon/src/paths.rs`，`QIOQIO_HOME > QIOQIO_APP_SUPPORT > ~/Library/Application Support/QioQio`，全部原子写 `0600/0700`）：
  - **无 SQLite 数据库**：配置与请求存储全部为 JSON / JSONL + CAS 压缩文件。
  - `<home>/config.json`、`settings.json`；`<home>/config/{rules,endpoints,policy,providers,models,fingerprint-profiles}.json`。
  - `<home>/runtime/router/state/{control-api-token,daemon.lock,daemon-state.json,runtime-ports.json,recovery.json,ca/}`。
  - `<home>/runtime/router/logs/events.jsonl`（体积轮转）。
  - `<home>/runtime/router/store/{meta/records.jsonl,bodies/,chunks/,media/}`（`DiskLogStore`，默认 `5120 MiB` = 5 GiB，超限 1/5 自动淘汰）。

---

## 2. 能力状态矩阵（已实现 / 部分实现 / 仅 UI 原型 / 未实现 / 未测试）

| 能力域 | 当前状态 | 源码路径 / 关键类型与函数 | 自动化测试 / 实测证据 |
|---|---|---|---|
| **Daemon 核心骨架与 Control API 认证门** | **已实现** | `crates/qioqio-daemon/src/{supervisor.rs,control.rs,token.rs,instance.rs,config.rs,settings.rs}`（`start_runtime`, `run_control_server`, `InstanceLock`, `load_migrating`） | `qioqio-daemon`: 81 unit + 50 integration（含 `control_api` 32、`spawn_binary` 3、`settings_timeout_wire` 2、`cli_end_to_end` 1）全部通过 |
| **HTTP Frontend + MITM + 三协议 LLM 转发与流式 Tap** | **已实现** | `crates/qioqio-gateway/src/{frontend.rs,mitm.rs,llm/,sse.rs,tap.rs,ws.rs,upload.rs,json_model.rs}`（`FrontendServer`, `MitmServer`, `LlmGateway::plan`, `TapBody`） | `qioqio-gateway`: 141 unit + 101 integration（含 `gateway_proxy` 29、`streaming_llm_ws` 26）全部通过；Gemini adapter 显式返回 501（不支持伪装） |
| **持久化请求存储、5 GiB 配额、Base64 媒体剥离与 `modelOnly` 过滤** | **已实现** | `crates/qioqio-daemon/src/{storage.rs,media_strip.rs,requests.rs}`, `crates/qioqio-contract/src/api.rs`（`DiskLogStore`, `strip_inline_media`, `RequestLog::is_model_invocation`） | `storage::tests` / `requests::tests` / `control_api` 覆盖；含 `/api/storage*` 与 `GET /api/requests?modelOnly=true` |
| **入站 ClientHello JA3/JA4 + Socket-PID 归因融合 + `wreq` Egress TLS 模拟** | **已实现** | `crates/qioqio-capture/src/tls_fingerprint.rs`, `crates/qioqio-gateway/src/{fingerprint.rs,egress.rs}`, `crates/qioqio-platform/src/socket_process.rs`, `crates/qioqio-daemon/src/attribution.rs`（`EgressTransportManager`, `ConnectionFingerprintStore`, `MacosSocketProcessResolver`, `FingerprintAttributionStore`） | `ingress_fingerprint` (3), `wreq_egress_adapter` (5), `wreq_egress_poc` (4), `socket_process::tests` (5), `attribution::tests` (3), `tls_fingerprint::tests` (5) 通过；真机 CLI 采样见 `docs/local-agent-fingerprint-samples.md` |
| **实验性 BabelTele 上下文优化器** | **已实现（实验性，默认 Off）** | `crates/qioqio-gateway/src/babeltele/{mod.rs,compiler.rs,compressor.rs,decoder.rs,protocol.rs,cache.rs}`（`BabelTeleContextOptimizer`） | `babeltele_gateway` (12) + 单元/控制面测试通过；`GET/PATCH /api/experimental/babeltele` 已接通 |
| **策略评估与 Dry-Run（`PolicyEvaluator`）** | **部分实现** | `crates/qioqio-policy/src/{evaluator.rs,rules.rs,endpoints.rs,bypass.rs,providers.rs,model_selection.rs}` | `qioqio-policy`: 71 unit + 13 `evaluator_semantics` + 13 `golden_fixtures` 通过；但 Control API 的 rules/endpoints/bypass/providers-write/models-catalog 全部 **501**，运行时无热编辑 |
| **System Proxy 事务、Recovery Journal 与 CAS 恢复** | **部分实现 / 生产未接线 / 未实测** | `crates/qioqio-platform/src/{transaction.rs,journal.rs,restore.rs,recover.rs,scproxy.rs}`, `crates/qioqio-daemon/src/{proxy.rs,supervisor.rs}` | `qioqio-platform`: 80 unit + 34 `proxy_transaction` + `takeover_recovery` (11) 全跑在 `FakeSystemProxyBackend`；**生产路径 `ServeOptions::system_proxy_backend` 为 `None`**, `/api/takeover` 与 `/api/proxy/*` 返回 **501**；**真实 macOS 接管/恢复 NOT TESTED** |
| **QUIC Initial 解密与 JA4 `q` 计算** | **部分实现（离线解析就绪，运行期无 UDP 入口）** | `crates/qioqio-capture/src/quic_initial.rs`（`QuicInitialAssembler`, `parse_quic_initial_datagram`, `current_runtime_quic_capability`） | `quic_initial::tests` (3 项 RFC 9001/9369 测试) 通过；运行期无 UDP/QUIC 监听，API 如实返回 `status = "unobservable"` |
| **Keychain 凭据存储与脱敏** | **部分实现 / 真实 Keychain 未实测** | `crates/qioqio-platform/src/keychain.rs`（`SecurityCliKeychain`, `FakeKeychain`, `SecretString`）, `crates/qioqio-gateway/src/redact.rs` | 测试仅走 `FakeKeychain`；`PUT/DELETE /api/providers/{id}/key` 与 `POST /api/providers/{id}/test` 在 `control.rs` 返回 **501**；**真实 `/usr/bin/security` 写入 NOT TESTED** |
| **Redirector.app 只读探测与 `mitmproxy-native` 桥** | **部分实现 / 真实流量未实测** | `crates/qioqio-capture/src/{redirector.rs,native.rs}` | `redirector::tests` 通过（真实探测用例 `manual_real_machine_probe` 被 `#[ignore]`）；`--features mitmproxy-native` 非默认构建，真实 NE 流量过桥 **NOT TESTED** |
| **Agent 发现、Unknown 分流、Console Launch 与 CLI Shim** | **未实现（Rust 态）/ 仅原型** | `crates/qioqio-daemon/src/control.rs:422-436`, `packaging/install-cli-shim.sh`, `QioQio-UI/src/views/AgentsView.tsx` | `/api/discovery`, `/api/applications/*`, `/api/agents/unknown*`, `/api/launch*` 全部 **501**；`install-cli-shim.sh` 为 `[RETIRED]` exit 1；`qioqio-cli` 无 `shim` 子命令 |
| **Subscription OAuth / 额度、Routing Groups、高级策略、Intent、Session Affinity、Failover/熔断、Middleware/Hooks、Plugin System** | **未实现（或仅 `QioQio-UI` 纯 Mock）** | `QioQio-UI/src/components/providers/SubscriptionsTabPanel.tsx`, `QioQio-UI/src/core/{routingEngine,providerImporters}.ts` | Rust workspace 中仅存在 `model_selection.rs` 基础静态 map 与 `ProviderRegistry::resolve_route` 单次解析期 fallback；其余均未实现 |
| **SOCKS5 Frontend（18083）与 Windows 平台支持** | **未实现** | `crates/qioqio-contract/src/ports.rs:25`, `crates/qioqio-platform/` | `socks` 在 `RuntimeStatus` 中恒为 `disabled`；全仓系统层仅针对 macOS（`scproxy.swift` / `networksetup` / `lsof` / `security`） |

---

## 3. 前端 Mock 与真实 Daemon 的准确边界

### 3.1 现有桌面端 `app/`（`/Volumes/data/git/qioqio/app`）

1. **Mock 隔离机制（干净但依赖大量 501 端点）**：
   - `app/src/lib/demo/demoMode.ts` 由 `VITE_DEMO_MODE === "1"` 控制。生产构建下 `DEMO_MODE` 为 `false`，`app/src/App.tsx` 不动态加载 `demoRuntime.ts`，因此 `app/src/data/mock.ts` 与 `app/src/lib/simulator.ts` 会被构建树消除，**不会进入生产包**。
   - `app/src/store/useQio.ts` 严格区分 `uiState`（持久化到 `localStorage`）与 `serverState`（仅内存缓存，由 `app/src/store/serverSync.ts` 通过 `GET/PATCH/POST` 与 `/api/events` SSE 驱动）。离线时 `ConnectionBar` 如实显示 `127.0.0.1:18082` 不可达。
   - **遗留耦合**：`app/src/lib/routing.ts` 仍保留演示用前端第二套规则引擎 `resolveRoute()`（生产干跑在 `app/src/pages/Routing.tsx:368` 已改调 `POST /api/rules/dry-run`），但其余组件仍广泛引用 `routing.ts` 的格式化与辅助函数；`app/src/store/serverSync.ts` 使用 `swallow()` 静默吞掉 501 失败，导致当前生产连接真实 Rust daemon 时，`Agents`、`Unknown`、`Rules`、`Endpoints`、`Bypass`、`Models`、`LaunchSessions` 均保持空数组。
   - **Tauri 壳边界**：`app/src-tauri/src/lib.rs` 通过 `initialization_script` 注入 `window.__QIOQIO_BRIDGE__ = { controlPort, token }`；但 `app/src-tauri/tauri.conf.json` 仍配置 `"csp": null`，且 `runtime_state_dirs()` 第 4 项仍兜底指向归档目录 `macos-agent-router-mvp/.runtime/router/state`。

### 3.2 下一版原型 `QioQio-UI`（`/Volumes/data/git/QioQio-UI`）

1. **现状**：100% 前端 Mock 与内存模拟：
   - `src/store/useQioStore.ts` 直接从 `src/data/mockData.ts` 初始化全部业务数据（Agents、DiscoveredApps、Requests、RoutingRules、Providers、Models、Subscriptions、NetworkComponents、Recovery 等）。
   - `src/App.tsx:76-81` 每 9 秒调用 `injectSimulatedRequest()` 注入假请求；`src/core/routingEngine.ts` 在浏览器内存运行 4 层本地路由判断；`src/core/providerImporters.ts` 的 `getLocalScannedProviders()` 硬编码返回含 `https://gateway.magpie.ai/v1` 和 `~/.cc-switch/config.json` 的假扫描结果；`src/core/onboardingPresets.ts` 使用静态 Agent 列表。
   - 存在与 QioQio 桌面产品无关的依赖（`package.json` 中的 `@google/genai`、`express`）及装饰性占位趋势图组件库依赖（`recharts`）。
2. **可复用资产与迁移边界**：
   - **直接复用设计体系与纯逻辑**：7 个目标导航视图（`OverviewView`, `AgentsView`, `RequestsView`, `RoutingView`, `ProvidersView`, `NetworkView`, `SettingsView`）、分 Tab 布局（`ProvidersTabPanel` / `ModelsTabPanel` / `SubscriptionsTabPanel`、`NetworkOverviewTab` / `NetworkConfigTab` / `NetworkRulesTab` / `NetworkDiagnosticsTab`）、`BrandIcons` / `Primitives` / `StatusIndicator` / `PayloadViewer`、`core/{i18n,catalogFilters,metrics,payloads,theme}.ts` 及 `providerImporters.ts` 中的**纯格式解析函数**（剔除虚假本地扫描函数）。
   - **禁止迁入生产路径**：`mockData.ts` 初始数据、9 秒定时器 `injectSimulatedRequest`、`routingEngine.ts` 作为生产权威决策器、硬编码 `magpie.ai` 扫描数据，以及 `app/` 已有的真实功能（`modelOnly` 过滤、`/api/storage*` 磁盘治理与媒体查看、`BabelTele` 配置与指标、入出站 TLS 指纹画像/手工绑定/Egress Profile）**不得丢失**。

### 3.3 `qioqio-daemon` Control API 端点真实状态清点（`crates/qioqio-daemon/src/control.rs`）

| 端点分类 | 已实现（返回真实状态 / 2xx-4xx） | 条件 501（`system_proxy_backend = None` 时 501） | 固定 501 `not_implemented`（`known_unimplemented`） |
|---|---|---|---|
| **系统与状态** | `GET /api/health`（匿名）, `GET /api/status`, `GET /api/daemon/health`, `GET/PATCH /api/config`, `GET/PATCH /api/settings`, `POST /api/shutdown`, `GET /api/events` (SSE), `GET/POST /api/diagnostics/checks`, `GET /api/diagnostics/events`, `GET /api/recovery` | `GET /api/proxy/current`, `POST /api/takeover`, `POST /api/proxy/restore`, `POST /api/proxy/retake`, `POST /api/proxy/conflict/resolve`（`GET /api/proxy/backup` 只读 journal 可返回 200） | `PATCH /api/ingress/{mode}`, `POST /api/onboarding/{env-check,backup,provider}`, `POST /api/gateway/test-request` |
| **流量与存储** | `GET /api/requests`（含 `modelOnly`）, `GET /api/requests/{id}`, `GET /api/usage`, `GET /api/storage`, `POST /api/storage/{clear-media,clear-bodies,clear-all}`, `GET /api/storage/media/{sha256}` | — | — |
| **策略与模型** | `GET /api/policy`, `POST /api/rules/dry-run`, `GET /api/providers`, `GET /api/ingress` | — | `GET/POST/PATCH/DELETE /api/rules` + `POST /api/rules/reorder`; `GET/PUT/POST/PATCH/DELETE /api/endpoints`; `GET/PUT/POST/PATCH/DELETE /api/bypass`; `POST/PATCH/DELETE /api/providers`, `PUT/DELETE /api/providers/{id}/key`, `POST /api/providers/{id}/test`; `GET/PUT /api/models`, `GET/PATCH /api/models/catalog` |
| **Agent 与发现** | — | — | `GET /api/discovery`, `GET/PATCH /api/applications/{id}`, `GET /api/agents/unknown`, `POST /api/agents/unknown/{id}/{ignore,convert}`, `GET/POST /api/launch`, `GET /api/launch/{id}`, `POST /api/launch/{id}/stop` |
| **指纹与实验** | `GET/PATCH /api/experimental/babeltele`, `GET /api/fingerprints/profiles`, `PUT/DELETE /api/fingerprints/bindings*`, `GET/PATCH /api/fingerprints/egress` | — | — |

> **配置生效边界注记**（`crates/qioqio-daemon/src/settings.rs`）：`settings.retries` 与 `settings.concurrency` 当前仅持久化/回显，**全仓无运行时消费者**；`settings.telemetry` 已在契约中明确为无遥测出口；`settings.devMode` 与 `settings.timeout` 修改后需重启 daemon 才能生效。

---

## 4. 对 Magpie 的能力差距矩阵（14 维度）

| # | 能力维度 | Magpie 基准能力 | QioQio 当前实现与依据 | 差距评估 | 目标实施阶段 |
|---|---|---|---|---|---|
| 1 | **Agent 管理** | Agent 列表、自动发现、CLI/环境接入、按 Agent 切换模型/Profile、未知应用处理 | Rust 侧 `AppIdentity`/`stableKey` 与 `SocketIdentityResolver` 已在数据面运行，但控制面 `/api/discovery`、`/api/applications/*`、`/api/agents/unknown*`、`/api/launch*` 均为 501；`install-cli-shim.sh` 退休 | **高差距**：控制面与 CLI launcher/shim 断链，无 Agent Profiles | `02_AGENT_MANAGEMENT` |
| 2 | **Provider 管理** | 多官方/兼容/本地 Provider CRUD、安全密钥存储、测试连接、自动拉取模型列表、批量导入 | 仅 `GET /api/providers` 只读（默认仅 `mock` 8787）；Keychain 仅 `SecurityCliKeychain` 实现，未接入 `/api/providers*` CRUD 与测试端点（均 501） | **高差距**：无法在运行时增删改测 Provider 与拉取模型 | `03_PROVIDER_MODEL_SUBSCRIPTION` |
| 3 | **Subscription 账号** | 官方 OAuth / Device Code 授权、账号健康、真实额度/重置时间、Token 自动刷新 | Rust 后端 **0 实现**；仅 `QioQio-UI` `SubscriptionsTabPanel.tsx` 存在 Mock 界面 | **全缺失**：需建立合规官方 OAuth/Device Auth 状态机与诚实 Unknown 额度模型 | `03_PROVIDER_MODEL_SUBSCRIPTION` |
| 4 | **Routing Groups** | 命名路由组包含多候选 Provider/Model/Account、组级优先级与版本快照 | 仅有扁平 `OrderedRuleStore` + 单一 `fallbackProvider`；`FrozenPolicy` 已支持请求级快照 | **中高差距**：缺少一等公民 RoutingGroup 抽象与嵌套/回退编排 | `04_ROUTING_ENGINE` |
| 5 | **Routing Strategies** | Fixed / In Order / Round Robin / Weighted / Least Used / Speed First / Cheapest First / Small Context First / Quota First / Free First / Drain | 仅静态优先级 `manual > session > application > endpoint > default`（`model_selection.rs`），无动态指标排序与可解释排除原因 | **高差距**：需拆分 Candidate Discovery → Eligibility Filter → Strategy Ranking 管线 | `04_ROUTING_ENGINE` |
| 6 | **Intent Routing** | 基于请求摘要/规则或轻量分类模型的意图识别路由与确定性回退 | **0 实现**（`model_selection.rs:8` 显式注释未实现） | **全缺失**：需实现可选、解耦、最小输入、不静默跨轮继承的可解释分类器 | `04_ROUTING_ENGINE` |
| 7 | **Session Affinity** | `auto` / `session` / `turn` / `off` / `strict` 粘性模式，保障多轮上下文缓存命中 | 仅 `model_selection.rs` 存在进程内 `sessions` 映射，只记 model 不锁 provider，未暴露为 5 种策略模式且无 Session ID 溯源 | **高差距**：需要 Session Key 解析与跨规则粘性语义 | `05_SESSION_AFFINITY_FAILOVER` |
| 8 | **Failover & Retry** | 细分错误分类、安全预发送重试、流式首包后禁重放、多候选 fallback 与熔断恢复探测 | `LlmGateway::plan` 与 `egress.rs` 刻意严格「提交后绝不重试」（`retry::Policy::never()`）；无熔断器、无多级 fallback 链；`settings.retries` 未消费 | **高差距**：需在确保流式安全边界下实现预发送重试、熔断器与半开探测 | `05_SESSION_AFFINITY_FAILOVER` |
| 9 | **Gateway Middleware** | 请求参数重写、别名映射、Header 清洗、协议转换、显式 System Prompt 注入、History Trimming | 逻辑散落在 `mitm.rs` 与独立的 `BabelTeleContextOptimizer` 中，无统一可组合、带超时与错误策略的 Middleware 管线 | **中高差距**：需抽象声明式/顺序确定/流式安全的 Middleware 接口 | `06_GATEWAY_MIDDLEWARE_HOOKS` |
| 10 | **Gateway Hooks** | 生命周期事件订阅、异步统计/通知/扩展隔离 | `EventBus`（`RuntimeEvent`）仅发出固定系统事件并落 `events.jsonl` + SSE，无外部/插件异步 Hook 订阅与失败隔离机制 | **中高差距**：需补充非阻塞 Hook 分发、错误隔离与 Trace 耗时记录 | `06_GATEWAY_MIDDLEWARE_HOOKS` |
| 11 | **Plugin System** | 版本化 Manifest、权限校验、生命周期管理（install→rollback/uninstall）、P0/P1 扩展点 | **0 实现** | **全缺失**：需先做 Typed 接口与内置扩展验证，再做 Manifest/权限隔离与安装管理 | `07_PLUGIN_SYSTEM` |
| 12 | **Usage 统计与计费** | 按 Agent/Provider/Model/时间统计请求、Tokens、成本与错误率 | `GET /api/usage` 已按 `agent|provider|model|endpoint` 聚合 tokens/requests/errors，但无价格注册表，`costEstimate` 恒 `None` | **中差距**：需接入 Model 价格注册表（带来源与时间），缺失价格严格展示 `Unknown` | `03` + `09_REQUEST_MONITOR_DASHBOARD` |
| 13 | **Sessions 视图** | 会话列表、关联请求与时间线、Session ID 来源展示 | 无持久化 Session 实体与 `/api/sessions` 接口；只有短暂 `launchSessionId` 字段 | **高差距**：需建立 Session 聚合存储、ID 来源溯源（显式头 / 本地推断）与时间线 API | `05` + `09_REQUEST_MONITOR_DASHBOARD` |
| 14 | **UI 体验与信息架构** | 简洁浅色中性界面、分 Tab 对象管理、紧凑列表 + Drawer Inspector | `app/` 真实连通 daemon 但交互与 IA 较重；`QioQio-UI` 符合目标 IA 视觉但为 100% Mock | **结构迁移期**：将 `QioQio-UI` 7 模块 IA 渐进迁入 `app/` 并保留真实后端能力 | `01_UI_MIGRATION` + 各阶段增量联动 |

---

## 5. QioQio 网络层能力矩阵（核心差异化能力）

| 网络能力域 | 现有 Rust 实现 | 关键路径与模块 | 已有边界 / 局限与安全约束 | 下一阶段补强目标（主要在 `02` / `08`） |
|---|---|---|---|---|
| **1. 进程身份识别** | `MacosSocketProcessResolver` + `FingerprintAttributionStore` | `qioqio-platform/src/socket_process.rs`, `qioqio-daemon/src/attribution.rs`, `qioqio-policy/src/identity.rs` | `lsof` + `ps` + `start_time` 防 PID 复用（`BestEffort`）；融合优先级 `authoritative > manual_binding > unique_fingerprint > shared_fingerprint/unknown`；严格禁止弱指纹写回 `stable_key`；System Proxy 下无 NE `audit_token`；Windows 0 实现 | 补齐 CLI launcher / PATH shim 强归因、进程实例表与父子进程关联、`unknown` 归并分流 UI 与 API |
| **2. Endpoint 控制** | `EndpointRegistry` + pre-TLS/request 双阶段匹配 | `qioqio-policy/src/endpoints.rs`, `tests/fixtures/endpoints.json` | 支持 host/port/protocol（`https`/`websocket`）与 `re:` 路径匹配；内置 7 项 Endpoint 定义；Gemini adapter 显式 501；`/api/endpoints` CRUD 未接线 | 打通 `/api/endpoints` 热更新 CRUD 与测试，扩展自定义协议/端口/WebSocket 匹配可视化 |
| **3. System Proxy 接管** | `SystemProxyTransaction` 状态机 + `ScProxySystemProxyBackend` | `qioqio-platform/src/{transaction.rs,scproxy.rs}`, `resources/scproxy.swift`, `crates/qioqio-daemon/src/{proxy.rs,upstream_auto.rs}` | `scproxy.swift` 只读 + `/usr/sbin/networksetup` 写；PAC/WPAD 冲突拒绝接管；`upstream_auto` 只读 `scutil --proxy` 防环；**生产 daemon `system_proxy_backend = None` 致 `/api/takeover` 返回 501**；SOCKS5 18083 未实现 | 在明确平台/权限门禁下安全接线 `ScProxySystemProxyBackend` 与 `PATCH /api/ingress/{mode}`，评估 SOCKS5 18083 |
| **4. TLS（MITM 与 Egress）** | 本地 CA + h2/http1.1 入站终止 + `wreq` Egress | `qioqio-gateway/src/{tls.rs,mitm.rs,egress.rs}`, `qioqio-platform/src/ca.rs`, `qioqio-cli/src/ca.rs` | CA 私钥仅存 `<state>/ca`（0600，绝不进 `.app`）；严禁静默安装信任或绕过 TLS pinning；`EgressTransportManager` 支持 11+ 浏览器预设与自定义 TLS/H2（剥离伪装 HTTP 头、strict 证书校验、仅发送前兼容性回退）；标准 forwarder 上游仅 http/1.1 | 明确暴露 pinning 失败诊断与一键切换安全透传，明确 `ca trust` 用户授权流程（不静默信任），补充实际握手兼容性验证 |
| **5. QUIC / JA4 QUIC** | 离线 QUIC Initial 解密与 JA4 `q` 计算 | `crates/qioqio-capture/src/quic_initial.rs`, `crates/qioqio-capture/src/native.rs` | 纯 Rust RFC 9001 v1 + RFC 9369 v2 密钥派生、HP 剥离、AES-128-GCM、16 KiB 乱序 CRYPTO 重组、JA4 `q`；**但运行期未监听 UDP/QUIC**，`current_runtime_quic_capability()` 如实报 `unobservable` | 区分「QUIC Initial 指纹识别 / UDP 安全透传」与「HTTP/3 MITM（不强行实现）」，接入真实 UDP/QUIC 观测或 Redirector 采样路径 |
| **6. Bypass 策略** | `BypassConfig`（global / endpoint / app） | `crates/qioqio-policy/src/bypass.rs`, `evaluator.rs` | 支持域名通配与 TLS 后 path 级 bypass；明确 `BYPASS_UNAVAILABLE_REASON`（System Proxy 下无法做进程级完全绕过，诚实降级）；`/api/bypass` CRUD 501 | 补全 `/api/bypass` CRUD、与 Agent 接入方式联动的策略可用性提示 |
| **7. Watchdog 与监督** | `RestartBudget` + launchd KeepAlive | `crates/qioqio-daemon/src/supervisor.rs`, `packaging/launchd/com.qioqio.daemon.plist.template` | 对 Frontend/MITM 监听器做指数退避重启预算监控；launchd 仅非 0 异常退出重启；尚无运行期定期检测外部系统代理漂移（conflict）的去抖 Watchdog 循环 | 实现去抖的运行期 Proxy 状态监控与健康检查，避免短暂 RPC 失败误触发代理抖动 |
| **8. Recovery（恢复）** | v2 Journal + 指纹/字段级 CAS 恢复 | `crates/qioqio-platform/src/{journal.rs,restore.rs,recover.rs}` | `flock` 防并发、`generation/lease/heartbeat`、v1 迁移；`restore_payload` 若发现指纹或字段被用户外部改动，立即标 `external_change` **零写入**；`startup_recover` 与 `shutdown_restore` 已接入 daemon 主流程 | 配合真实 `ScProxySystemProxyBackend` 验证异常崩溃/重启/外部冲突解决端到端流程，暴露清晰备份快照状态到 UI |

---

## 6. 分阶段实施路线图（`01` → `10`）与依赖顺序

### 6.1 关键依赖洞察

1. **为什么按 `01 → 02 → 03 → 04 → 05 → 06 → 07 → 08 → 09 → 10` 执行**：
   - `01_UI_MIGRATION` 先把 `/Volumes/data/git/qioqio/app` 的信息架构重整为 7 大模块（`总览 / Agents / 请求监控 / 路由规则 / 模型供应商 / 网络与接入 / 偏好设置`），引入 `QioQio-UI` 的设计语言与可复用纯逻辑，同时**严禁引入 `mockData.ts` / 9s 假请求**；对于后端当前返回 501 的区域，前端如实展示空态 / 只读 / `未接线` 提示，为 `02–09` 准备落位空间。
   - `02`（Agent + Discovery + Shim/Launch）、`03`（Provider + Model + Keychain + Subscription）为 `04`（Routing Groups + Strategies + Intent）提供真实候选池与身份源；`04` 确立可解释决策链后，`05`（Session Affinity + Retry/Failover + Circuit Breaker）才能在提交前/流前安全切换。
   - `06`（Middleware & Hooks）在稳定路由和转发管线上提炼扩展点（同时收编或兼容 `BabelTele` 管线），再由 `07`（Plugin System）提供版本化 Manifest、权限与生命周期托管。
   - `08`（Network Compatibility & Recovery）把 `ScProxySystemProxyBackend`、Watchdog、TLS/QUIC 实测收口；`09`（Request Monitor / Usage / Sessions / Dashboard）将全链路 Trace、真实计费（Unknown 保底）、Session 时间线在 UI 完整呈现；最终由 `10` 执行真实集成验收与性能基线实测。

### 6.2 分阶段详细计划

| 阶段 | 核心交付物 | 主要改动目录 / Crate | 核心风险与缓解 | 阶段验收标准 |
|---|---|---|---|---|
| **01 UI 渐进迁移** | 将 `QioQio-UI` 的 7 模块信息架构、组件样式与 `i18n/catalogFilters/metrics/payloads/theme` 迁入 `app/src/`；保留 `lib/api/*`、`serverSync.ts`、`demoMode.ts`、`storage`、`BabelTele`、`fingerprints`；剔除 `mockData.ts`/9s 模拟器/假 Magpie 扫描；补齐 Loading/Empty/Offline/501 诚实提示 | `app/src/{App.tsx,pages/,views/,components/,store/,lib/}`, 参考 `/Volumes/data/git/QioQio-UI/src/` | **风险**：误删已有真实功能（`modelOnly`、Base64 媒体、BabelTele、JA4 绑定）或混入 mock 假绿灯。<br>**缓解**：先建页面↔API 映射表，禁用浏览器本地路由评估作为生产路径，未实现接口明确标「后端未接线」。 | `tsc --noEmit` + `pnpm --dir app build` 通过；生产包不含 `mockData`/fake Magpie；所有 Drawer/表格/空态/离线态可交互；无 501 崩溃 |
| **02 Agent 管理与发现** | 实现 `Agent` 注册/Discovery/Unknown 分流/Profile 持久化与 `/api/discovery`、`/api/applications/*`、`/api/agents/unknown*`、`/api/launch*` 端点；恢复 Rust `qioqio shim install/uninstall` 与可控 `launchPool [18100,18199]` launcher（保留参数/cwd/env/退出码）；打通 `Agents` 页 | `qioqio-contract`, `qioqio-policy`, `qioqio-platform`, `qioqio-daemon`, `qioqio-cli`, `packaging/install-cli-shim.sh`, `app/src/` | **风险**：PID 复用误归因、wrapper 破坏用户环境/退出码、System Proxy 下夸大识别精度。<br>**缓解**：沿用 `pid + start_time` 校验；区分 `authoritative` / `best_effort` / `unknown` 三级身份；绝不静默改写 Agent 原配置。 | 启动受支持 CLI Agent 保留退出码/cwd/参数；Unknown 应用可添加/忽略/bypass；PID 复用、子进程与权限不足有自动化测试 |
| **03 Provider / Model / Subscription** | 打通 `/api/providers` CRUD、Keychain 读写/删除/脱敏与连接测试、模型发现与 `/api/models/catalog`（含能力验证标记、价格来源/时间/Unknown）；设计官方 OAuth / Device Code Subscription 状态机、Token 刷新与真实额度/Unknown 展示；对接 `ProvidersView` 三 Tab | `qioqio-contract`, `qioqio-policy`, `qioqio-platform` (`keychain.rs`), `qioqio-gateway` (`llm/`), `qioqio-daemon`, `app/src/` | **风险**：API Key/OAuth Token 泄漏到前端/日志；使用非官方抓包/逆向协议；删除 Provider 导致规则悬空。<br>**缓解**：`SecretString` 严禁序列化；仅实现官方公开授权流程；额度不可读标 `Unknown`；删除前检查或安全降级引用规则。 | Provider 增删改测、模型发现、同名多 Provider、Key 脱敏单测全过；Subscription 过期/重授权/Unknown 额度状态正确 |
| **04 Routing Engine & Intent** | 实现一等公民 `RoutingGroup` 与配置版本快照；拆解 `Candidate Discovery → Eligibility Filter → Strategy Ranking`；落地 11 种策略（含明确输入/缺失处理/并列规则/fallback）；可选且解耦的 `Intent Routing`（轻量分类模型、最小输入、确定性回退、不静默跨轮继承）；打通 `/api/rules*` CRUD 与详细决策 Trace | `qioqio-contract`, `qioqio-policy`, `qioqio-gateway`, `qioqio-daemon`, `app/src/` | **风险**：Intent 分类器与自身目标形成路由环路；策略绕过资格/健康过滤；后台编辑污染在途请求。<br>**缓解**：分类模型绑定独立直连目标+防环检查；策略仅重排合格候选；沿用并扩展 `FrozenPolicy`；分类失败必走默认回退。 | 策略单测覆盖空候选/同分/缺额度/离线/协议不兼容；Intent 超时/坏 JSON/模型离线有确定性回退；UI 可解释每步筛选与排序 |
| **05 Session Affinity & Failover** | 支持 `auto` / `session` / `turn` / `off` / `strict` 5 种粘性模式与可追溯 Session Key；构建错误分类（建连/TLS/HTTP/429/超时/断流）、**流式首字节前安全重试**、熔断器与半开逐步恢复探测；跨协议转换仅走已验证转换器（如 Chat↔Responses 明确规则），禁止不安全跨协议强转 | `qioqio-contract`, `qioqio-policy`, `qioqio-gateway` (`egress.rs`, `mitm.rs`, `llm/`), `qioqio-daemon`, `app/src/` | **风险**：SSE 已向客户端吐出部分 chunk 后切换上游重放导致内容拼接错乱；多层级重复重试放大流量风暴；并发取消泄漏。<br>**缓解**：设置 `client_bytes_committed` 硬门禁，已交付字节后禁止重试；统一在单一协调层控制预算（消费 `settings.retries`）；加并发/取消测试。 | 验证 `off` 无粘性、`strict` 绝不静默切换、流式部分输出后绝不重放、熔断恢复无瞬时倾斜；并发与客户端取消测试通过 |
| **06 Gateway Middleware & Hooks** | 提炼统一生命周期事件（`request.received` / `normalized` / `before_route` / `after_route` / `upstream.before_send` / `headers` / `chunk` / `response.completed` / `failed` / `cancelled`）；实现声明式、确定性顺序、带超时与 `fail-open`/`fail-closed` 隔离的 Middleware 链及非阻塞异步 Hooks；将耗时/变更审计写入请求 Trace（不泄密钥、不强制缓冲流） | `qioqio-contract`, `qioqio-gateway`, `qioqio-daemon` | **风险**：Middleware 聚合整个 SSE 流破坏 TTFT；插件读取其他 Provider Key 或破坏安全边界。<br>**缓解**：流式 hook/middleware 逐块处理；只传脱敏/受限上下文，禁止触碰 Keychain/Proxy/CA 状态；隔离异常不崩主网关。 | Middleware 顺序、超时、取消、异常隔离单测；流式首包延迟对比基线有实测；Trace 展示命中扩展与耗时 |
| **07 Plugin System** | 定义版本化 `PluginManifest`（`plugin_api_version`、`capabilities`、`requested_permissions`、config schema）与校验器；先以官方内置扩展验证 P0 接口（Provider/Agent/Strategy/Middleware/Hooks），再做 `discover → install → enable → configure → disable → update → rollback → uninstall` 与 UI Slot / 外部 MCP 配置适配（**严守不做 Tool Calling Runtime 红线**） | 新增 `crates/qioqio-plugin`（或 `qioqio-daemon/src/plugin/`）、`qioqio-contract`, `app/src/` | **风险**：在进程内动态加载不可信代码导致崩溃或越权；越界做成内置 MCP Tool Runtime。<br>**缓解**：未知权限/版本不兼容默认拒绝；第三方向独立进程/受限 RPC 演进；P0 内置插件优先；禁止任何绕过 TLS/Bypass/System Proxy 的能力接口。 | API 版本兼容拒绝测试、未知权限拒绝、升级失败回滚、禁用/卸载清理、凭据隔离与异常隔离测试通过 |
| **08 Network Compatibility & Recovery** | 评估并受控接线 `ScProxySystemProxyBackend`（保留完整原子备份、外部修改检测、不覆盖用户更改）；实现去抖 Watchdog 循环与 `PATCH /api/ingress/{mode}`；完善 TLS pinning 失败检测与安全透传建议；完善 CA 用户显式授权引导；推进 QUIC Initial 实时采集/透传链路与 JA4 `q` 观测验证；补全 `/api/endpoints`、`/api/bypass` CRUD | `qioqio-platform`, `qioqio-capture`, `qioqio-gateway`, `qioqio-daemon`, `qioqio-cli`, `app/src/` | **风险**：自动化测试误改宿主机代理；Watchdog 因短暂抖动覆写用户手改的代理设置；伪造 HTTP/3 MITM。<br>**缓解**：所有自动化测试继续强制 Fake/注入隔离，真实系统接管使用独立受控人工/沙盒验证清单；清晰区分 QUIC 指纹与 HTTP/3 MITM。 | Fake 测试覆盖 Watchdog 误报去抖与并发冲突；QUIC Initial 多样本提取 JA4 `q`；不支持协议安全透传；Clash 防环与断网恢复验证记录完整 |
| **09 Request Monitor, Usage, Sessions & Dashboard** | 强化 `RequestsView` 分页/虚拟滚动、多维筛选与 7 Tab Inspector（含完整路由决策链 + Middleware Trace + 流式事件时间线 + 脱敏正文/头）；接入 `/api/usage` 真实计费（缺价标 `Unknown`）；新增 `/api/sessions` 聚合与来源标注；精简 `OverviewView` 总览（去装饰性 KPI） | `qioqio-contract`, `qioqio-daemon` (`requests.rs`, `storage.rs`, `control.rs`), `app/src/` | **风险**：大量历史记录一次全量加载卡死前端；对无法解密的 tunnel/bypass 流量伪造正文或凭据脱敏失效。<br>**缓解**：后端分页 + 详情按需拉取（列表不返回正文）；tunnel 行严格无正文；费用缺价格字段返回 `null`/UI 展示 `Unknown`。 | 大数据集分页性能测试；脱敏、Trace 一致性、流式时序、缺失价格/用量展示 `Unknown` 全部验证通过 |
| **10 Integration & Acceptance** | 端到端场景 A–H 全回归（CLI Agent、Provider/Keychain、Subscription、Routing/Intent、Session/Failover、Middleware/Plugin、Network/Recovery、Request Monitor）；实测 Gateway 延迟、吞吐、TTFT、内存开销；更新 `COMPETITIVE_ROADMAP.md` 与最终验收报告 | 全工作区 + `app/` + `packaging/` + `docs/implementation/` | **风险**：用 Mock 替代真实端到端或漏报未测平台。<br>**缓解**：普通 CI 用确定性 Mock server，需 macOS 权限/真实网络/真实账号的验证单独分组标注实测时间、账号范围与未测项。 | `cargo test`、`clippy -D warnings`、`fmt --check`、`tsc`、`pnpm build` 与 E2E 场景通过；输出实测性能与安全审计报告 |

---

## 7. 当前不能确认的事项与待验证命令 / 测试清单

以下能力在本阶段只读审计中**无法或尚未实测验证**，必须明确标注为 **`NOT VERIFIED` / `NOT TESTED`**：

1. **真实 macOS System Proxy 接管、Watchdog 与 CAS 恢复（`NOT TESTED`）**
   - 原因：生产 `qioqio-daemon` 当前 `ServeOptions::system_proxy_backend` 为 `None`（所有代理写端点返回 501）；现存测试均使用 `FakeSystemProxyBackend`。
   - 后续验证：接线后需在隔离测试网络服务上验证 `POST /api/takeover` → 外部手工修改 `scutil --proxy` → `POST /api/proxy/conflict/resolve` / `restore` 与 `SIGKILL` 崩溃重启 `startup_recover`（不得自动化运行触碰宿主机代理）。
2. **真实 macOS Keychain (`SecurityCliKeychain`) 读写删（`NOT TESTED`）**
   - 原因：`control.rs` 中 `/api/providers/{id}/key` 为 501，测试注入 `FakeKeychain`。
   - 后续验证：阶段 03 接线后使用独立测试账号/测试 Keychain item 验证 `/usr/bin/security` stdin 写入、读取与清理。
3. **真实 `Mitmproxy Redirector.app` + `mitmproxy-native` 流量桥（`NOT TESTED`）**
   - 原因：涉及本机 Network Extension，默认构建未开启 `--features mitmproxy-native`，且 `manual_real_machine_probe` 标记 `#[ignore]`。
   - 可运行预检命令（不驱动真实流量）：
     ```bash
     RUSTC_WRAPPER= cargo test -p qioqio-capture --features mitmproxy-native --offline
     RUSTC_WRAPPER= cargo clippy -p qioqio-capture --all-targets --features mitmproxy-native --offline -- -D warnings
     ```
4. **真实 Clash / Mihomo (`127.0.0.1:7890`) 上游串联与断网/认证故障恢复（`NOT TESTED`）**
   - 原因：当前仅测试了 mock `scutil --proxy` 解析逻辑（`tests/upstream_scutil_wire.rs`）。
5. **官方 Subscription OAuth / Device Auth 与实时额度接口（`NOT TESTED`）**
   - 原因：后端尚未实现，且受限于真实测试账号与各厂商公开协议/条款支持范围（必须在阶段 03 逐一核实官方文档）。
6. **Windows 平台支持（`NOT IMPLEMENTED / NOT TESTED`）**
   - 原因：当前系统代理、Keychain、Socket->PID、launchd 均仅实现 macOS 路径。
7. **`QioQio-UI` 独立构建与类型检查（`NOT VERIFIED`）**
   - 原因：`/Volumes/data/git/QioQio-UI` 未安装 `node_modules`，本轮仅执行了 `bun test`（31 passed），未执行 `vite build` / `tsc --noEmit`（安装依赖后在迁入 `qioqio/app` 前可执行 `cd /Volumes/data/git/QioQio-UI && bun install --frozen-lockfile && bun run lint && bun run build`）。
8. **既有遗留细节核对命令**
   - 格式检查基线：`cargo fmt --all -- --check`（需知晓 `media_strip.rs` 与 `json_model.rs` 的既有 diff，后续改动避免误覆盖无关行）。
   - 桌面包生产构建与安全校验：
     ```bash
     pnpm --dir app build
     ./packaging/tests/uninstall-drill.sh
     ```
   - `app/src-tauri/tauri.conf.json` 的 `security.csp` 收紧与 `app/src-tauri/src/lib.rs` 清理旧 `macos-agent-router-mvp` 兜底路径需在阶段 `01` 或 `08` 专项验证桌面端加载。

---

## 8. Stage 11 完成状态更新（2026-11-24）

依据 [stage-11-production-integration.md](file:///Volumes/data/git/qioqio/docs/implementation/stage-11-production-integration.md)、[stage-11-adapter-test-report.md](file:///Volumes/data/git/qioqio/docs/implementation/stage-11-adapter-test-report.md) 与 [magpie-adapter-porting-matrix.md](file:///Volumes/data/git/qioqio/docs/implementation/magpie-adapter-porting-matrix.md)，原第 7 节多个 `NOT VERIFIED` 事项已在 Stage 11 完成真实接线、隔离实测或加固清理：

1. **真实 macOS System Proxy 生产接线**：`ScProxySystemProxyBackend::resolve_for_production` 与 `--takeover` 已接入共享接管事务链，[system_proxy_production.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/tests/system_proxy_production.rs) 通过本机真实 `swiftc` 编译及只读 `scproxy` `snapshot`/`active` 校验（7 passed）；`uninstall-drill.sh` 保持 59/59 PASS，隔离 `install-daemon.sh` 新装与 `--upgrade` + `plutil -lint` 实测通过。（不改动宿主机真实系统代理。）
2. **QUIC 安全透传中继**：`QuicPassthroughRelay` 接入 daemon 运行期生命周期、`runtime-ports.json` 与 Control API `/api/network/quic{,/relay}`，[quic_relay.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/tests/quic_relay.rs)（6 passed）与 [quic_runtime.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/tests/quic_runtime.rs)（2 passed）通过；严守零 HTTP/3 MITM 边界。
3. **归因性能显著突破**：Gateway 按 TCP 连接缓存 `OnceLock<AppIdentity>` + 平台层 `sysinfo 0.36.1`（`ps_calls = 0`）+ 合并 `netstat`/`lsof` 快照 + 两级防 PID 复用缓存。真实 `qioqio-daemon` 子进程 Release 基准达到 **Keep-Alive `8619.7 req/s`（`P50 = 0.34 ms`, `P95 = 0.51 ms`）**、**并发短连接 `1181.9 req/s`（`P50 = 6.24 ms`, `P95 = 11.27 ms`）**。
4. **macOS Keychain 与 Redirector 隔离真机验证**：修复 `SecurityCliKeychain::save` 在无 TTY 场景下的 `/dev/tty` 卡死缺陷（改用 `/usr/bin/security -i` + `-X <hex>` 经 stdin 写入），隔离 Keychain 探针 `QioQio.Stage11Probe.<pid>`、隔离 CA 探针与只读 Redirector `Ready { version: "2.0" }` 探针全部实测通过；`qioqio-capture --features mitmproxy-native`（35 passed, 1 ignored）通过。
5. **Magpie 只读审计与第一批订阅适配器迁移**：产出完整对比清单，并原生 Rust 重写 `github_copilot`、`openai_chatgpt`、`openai_siwc`（连同 `generic_oauth`），打通并发刷新锁、Keychain 持久化、Control API 与 Schema 驱动前端 UI，离线矩阵与格式单测全过。
6. **工程加固与终期门禁**：补齐 `.github/workflows/ci.yml`、清除全部 3 个 manifest `unused_dependencies`、收紧 `tauri.conf.json` CSP、清除旧 `macos-agent-router-mvp` 回退路径、完成 `settings.retries` / `settings.concurrency` 真实网关接线。终期全门禁通过：`cargo fmt --check` 零差异、`cargo clippy --all-targets -- -D warnings` 零告警、`cargo test --workspace --offline` **742 passed（3 ignored）**、前端 `bun test` **19 pass** + `npm run build` 成功。

