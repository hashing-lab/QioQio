# Stage 10 — QioQio 跨阶段集成验收与发布级收敛报告

> **实施日期**：2026-11-24  
> **验收范围**：Stages `00`–`10` 全链路能力回归、实测性能基线、安全/隐私边界审计与对 Magpie 的诚实能力差距更新  
> **前置声明**：**严禁宣称“全面兼容 Magpie”或“功能完全对等”**。本报告严格区分 **已完成 / 部分完成 / 未完成（含明确延期）/ 未测试** 能力，所有结论均对应仓库现有源码、最新门禁日志与真实测试输出。

---

## 一、已完成能力（Stages 00–10 主线提交与交付）

截至本验收前，`main` 分支按阶段顺序完成并已本地提交 Stages `00`–`09`，Stage `10` 新增跨领域端到端验收测试 `crates/qioqio-daemon/tests/stage10_acceptance.rs` 与本验收报告：

| Stage | Commit | 核心交付能力 |
|---|---|---|
| **00** | `3cf8bd5` | 仓库能力现状审计、真假边界剥离与 10 阶段竞争路线图（`docs/implementation/COMPETITIVE_ROADMAP.md`） |
| **01** | `9e8b13a` | 新一版 7 模块信息架构 UI（`#home` / `#agents` / `#traffic` / `#routing` / `#providers` / `#diagnostics` / `#settings`）、UI 基元与本地 JSON 导入解析器，生产构建剔除 `mockData` / 9s 假请求 / 假 `magpie.ai` 扫描（`docs/implementation/stage-01-ui-migration.md`） |
| **02** | `c586c04` | Agent 生命周期与进程归因（`(pid, start_time)` 防 PID 复用）、诚实分级（`Authoritative` / `BestEffort` / `Unknown`）、Unknown 应用分流（忽略/转正/Bypass）、Agent Profiles、可控 `ConsoleLaunch` 池与 `qioqio shim` / `launch` 子命令（`docs/implementation/stage-02-agent-management.md`） |
| **03** | `e46fd0f` | Provider CRUD、Keychain 隔离凭据与探测、同模型 ID 多 Provider Catalog（缺失价格/能力显式标 `Unknown`）、官方 OAuth 2.0 PKCE + Device Auth 订阅账号状态机与 `invalid_grant -> reauth_required`（`docs/implementation/stage-03-provider-model-subscription.md`） |
| **04** | `6aaccd2` | 一等公民 `RoutingGroup`、配置版本冻结快照、7 步可解释路由管线与 12 种策略排序、Ordered Rules CRUD/重排、以及可选解耦 Intent Routing 与确定性回退（`docs/implementation/stage-04-routing-engine.md`） |
| **05** | `9dcb136` | 五态 Session Affinity（`auto` / `session` / `turn` / `off` / `strict`）与可追溯 Session Key、协议语义保真 Failover、流式已交付字节硬禁重放守卫与三态渐进熔断器（`Closed` / `Open` / `HalfOpen`）（`docs/implementation/stage-05-session-affinity-failover.md`） |
| **06** | `45fd81e` | 可组合、按 `(order, id)` 确定性执行的 Middleware 管道（超时 + `catch_unwind` + `FailOpen`/`FailClosed` + 安全头禁止修改护栏）与异步隔离 Lifecycle `HookBus`（仅允许 loopback Webhook，响应体零全量缓冲）（`docs/implementation/stage-06-gateway-middleware-hooks.md`） |
| **07** | `8329107` | Deny-by-Default `PluginHost`（9 阶段生命周期、semver/JSON Schema 校验、升级失败自动回滚、停用/卸载零残留清理关联 `mw-plugin-*`/`hk-plugin-*`）、5 个内置官方插件及**纯配置型** External MCP 管理（`docs/implementation/stage-07-plugin-system.md`） |
| **08** | `6c8cbae` | 抗抖动 `SystemProxyWatchdog`（瞬态 RPC 免疫 + 失败阈值/冷却去抖 + 零覆写外部手改冲突）、`QuicPassthroughRelay` 与 `inspect_quic_datagrams`（明确与 HTTP/3 MITM 隔离为 `passthrough_only`）、TLS Pinning 安全透传、`observed_ingress` 显式 opt-in Egress TLS Profile、SOCKS5、`loop_guard_ports` + `upstream_epoch`、`AttributionTier` 与 `ps` 元数据（`docs/implementation/stage-08-network-compatibility.md`） |
| **09** | `92ce462` | 服务端 `RequestFilter` 筛选/排序/游标分页（列表零正文）、基于 Catalog 真实单价的成本核算（缺价或无用量返回 `None`/UI 显 `Unknown`）、`/api/usage` 支持按时间等维度聚合与计费覆盖度统计、`/api/sessions` 聚合与来源标注（`launch_session` vs `local_inferred`）、7-Tab `RequestDrawer` 与客户端高敏脱敏导出、运维导向 `Home` 总览（`docs/implementation/stage-09-request-monitor-dashboard.md`） |
| **10** | *(本阶段提交)* | 跨场景 A–H 真实 `FrontendServer -> MitmServer -> MockUpstream` 集成验收 + 独立子进程二进制性能基准（`crates/qioqio-daemon/tests/stage10_acceptance.rs`）与本验收报告 |

---

## 二、部分完成能力

以下能力在代码与可控集成测试中已打通闭环，但受环境、平台或配置边界限制，属于“**部分完成**”：

1. **System Proxy 生产接管与 Watchdog 运行期恢复**：
   - `SystemProxyTransaction`、Recovery Journal v2、`SystemProxyWatchdog` 及 `Control API` 写端点（`/api/takeover`、`PATCH /api/ingress/{mode}`、`/api/proxy/*`）均已完成并通过 `FakeSystemProxyBackend` 全量测试。
   - **限制**：`ServeOptions::system_proxy_backend` 未在自动化测试中注入宿主机真实系统代理写入；真实 macOS 上 `scproxy.swift` / `networksetup` 的接管、外改触发 Watchdog 冲突与唤醒恢复依赖人工沙盒实测。
2. **Egress 兼容性回退与 TLS Pinning 判定**：
   - `EgressTransportManager` 支持多种预设/自定义 TLS 与 H2 模拟、`observed_ingress` opt-in 及 Pinning 失败检测后向 `Passthrough` 的安全切换（绝不关闭证书校验），但在受控测试网外，针对任意公网第三方的实网兼容覆盖有限。
3. **QUIC / UDP 观测与透明透传**：
   - 具备离线/本地 `QuicInitialAssembler` + `inspect_quic_datagrams`（RFC 9001 v1 / RFC 9369 v2 解密、`JA4 q` 提取）与 UDP `QuicPassthroughRelay`，但生产进程内**不做 HTTP/3 完整 MITM**，`/api/fingerprints/profiles` 保持旧契约兼容。
4. **Session 身份与跨轮关联粒度**：
   - 优先使用显式协议头/体 Session ID 与 `launch_session`，缺失时明确以 `local_inferred` / `local_derived` 标记并在 UI 与 `session_key_limitation` 如实提示其共享作用域限制，不支持强行改写客户应用报文注入伪身份。
5. **配置项生效与 Tauri 桌面壳收敛**：
   - `crates/qioqio-daemon/src/settings.rs` 中 `settings.retries` 与 `settings.concurrency` 仍为只持久化/回显的保留字段（实际重试策略在 `RoutingGroup.failover_policy` 上独立配置并消费）；`settings.devMode` 与 `settings.timeout` 需重启 daemon 后对网关快照生效。
   - `app/src-tauri/tauri.conf.json` 中 `app.security.csp` 当前仍为 `null`，且 `app/src-tauri/src/lib.rs` 中 `runtime_state_dirs()` 第 4 项仍保留 `macos-agent-router-mvp/.runtime/router/state` 历史开发兜底路径。

---

## 三、未完成与明确延期能力

以下能力按项目架构边界与路线图约束**故意未实现（Explicitly Deferred / Non-Goals）**或尚未支持：

1. **QioQio 自建 MCP Tool Server / Tool Registry / Tool Execution Runtime / Gateway Tool Calling Loop（明确禁止/延期）**：
   - 严守竞品边界，Gateway 与 Daemon 仅提供路由、观测、Middleware/Hooks 与插件生命周期宿主，绝不内建 Agent 工具执行运行时或伪 Prompt Tool Loop。
   - `ExternalMcpServerConfig` 与内置 `qioqio.builtin.external-mcp-adapter` 仅保留纯配置元数据与密钥变量名校验（拒绝内联 `sk-` / `Bearer ` / `=`）。
2. **Windows 原生平台支持（未实现）**：
   - 当前平台适配层（`scproxy` / `lsof` + `ps` / `SecurityCliKeychain` / `launchd`）仅面向 macOS；Windows 系统代理、凭据库与进程/Socket 归因均未实现，不在 Stage 10 支持宣称范围内（`not_tested_on_macos_host`）。
3. **HTTP/3（QUIC）完整 MITM 解密转发（不实现）**：
   - Stage 08 已明确将 QUIC 能力边界定为“Initial 分片观测 + JA4 `q` 提取 + UDP 安全透传（`passthrough_only_http3_mitm_unsupported`）”，不进行有风险的强行 QUIC MITM。
4. **非官方逆向授权 / 桌面端 Cookie 窃取（明确禁止）**：
   - Subscription 仅实现官方 OAuth 2.0 PKCE 与 Device Authorization；未实现通过逆向本地客户端数据库或窃取浏览器 Cookie 获取第三方闭源额度。
5. **仓库 CI 工作流与 Workspace 统一格式化收尾（未配置/未重写历史）**：
   - 仓库根目录尚无 `.github/workflows` CI 配置；`cargo fmt --all -- --check` 存在 32 个文件（含历史与新增文件）格式差异（为避免误改无关历史上下文，本阶段未执行全仓自动格式化）。

---

## 四、未测试能力（Honest Untested List）

以下命令与能力受本机环境、系统权限、硬件平台或真实外部凭据限制，**在本阶段自动化验收中未实际执行或标注 `ignored`**：

| 未测试 / 跳过项 | 原因与证据 |
|---|---|
| `qioqio_capture::redirector::tests::manual_real_machine_probe` | 默认测试及 `--features mitmproxy-native` 下均标为 `#[ignore]`，需本机存在官方签名的 `Redirector.app` 与 Network Extension 授权环境。 |
| 真实 macOS System Proxy 接管、Watchdog 外部冲突触发与 CAS 恢复 | 自动化测试全部强制使用 `FakeSystemProxyBackend`（防误改宿主机网络设置）；真实 `scproxy.swift` / `networksetup` 读写与断网恢复需在独立隔离主机/测试网络接口人工执行。 |
| 真实 macOS Keychain（`/usr/bin/security`）与独立用户 CA 信任导入 | 全仓自动化测试均使用 `test_keychain = true` / `--insecure-test-keychain` 或 `FakeKeychain` 隔离；未在自动化流中触碰宿主机登录钥匙串及系统根证书信任库。 |
| 真实 Clash / Mihomo 等上游代理串联实网切换 | 目前通过本地 loopback `MockUpstream` 与 `scutil` 解析测试验证 `loop_guard_ports` 及 `upstream_epoch`，未在外部真机代理进程上跑真实网络流量。 |
| 真实公网 AI Provider（OpenAI / Anthropic / Gemini 等）与真实 OAuth 账号 | 未在 CI/本机运行环境中硬编码真实商业 API Key 或个人 OAuth 凭据，Stage 03–10 端到端链路通过本地可控 `MockUpstream` 与 OAuth/Device Auth Mock 服务端验证协议闭环。 |
| Windows 平台全链路构建与运行（`not_tested_on_macos_host`） | 构建与验收宿主机为 macOS；Windows 目标未交叉编译与实机测试。 |
| Tauri 桌面端真窗口渲染与卸载演练 | 已验证 `app/src-tauri` 单元测试（7 pass）及前端 `bun test` / `tsc` / `vite build`，未在无头终端启动原生 macOS `.app` GUI 窗口点测及执行实体卸载脚本演练。 |

---

## 五、能力 → 源码路径 → 测试证据追溯矩阵（覆盖场景 A–H）

| 验收场景 / 能力域 | 核心源码路径 | 关键测试 / 验收证据 | 状态 |
|---|---|---|---|
| **A. Agent 管理、CLI Shim 与 Launch 会话** | [agents.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/agents.rs), [launch.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/launch.rs), [shim.rs](file:///Volumes/data/git/qioqio/crates/qioqio-cli/src/shim.rs), [Agents.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Agents.tsx) | `pid_reuse_never_merges_into_old_process_instance`; `child_process_inherits_agent_with_explicit_evidence_and_best_effort_only`; `installed_shim_preserves_args_cwd_env_and_exit_code`; `stage02_agents_unknown_triage_profiles_and_launch_lifecycle`; **`stage10_cross_cutting_e2e_acceptance_scenarios_a_through_h`** | **通过** |
| **B. Provider、Keychain、Model 目录与 Subscription** | [providers.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/providers.rs), [models.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/models.rs), [subscriptions.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/subscriptions.rs), [Providers.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Providers.tsx) | `stage03_provider_model_subscription_end_to_end`; `providerImporters.test.ts` (4 pass); `catalogFilters.test.ts` (3 pass); **`stage10_cross_cutting_e2e_acceptance_scenarios_a_through_h`**（409 删除防护 + `?force=true` 迁移 + 价格注入 + Device Auth 闭环） | **通过（测试用 Fake/Test Keychain 与 Mock OAuth）** |
| **C. Routing Groups、12 策略与 Intent Routing** | [routing_engine.rs](file:///Volumes/data/git/qioqio/crates/qioqio-policy/src/routing_engine.rs), [routing.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/routing.rs), [Routing.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Routing.tsx) | `evaluator_semantics` (13 pass); `golden_fixtures` (13 pass); `qioqio-policy` unit (80 pass); **`stage10_cross_cutting_e2e_acceptance_scenarios_a_through_h`**（坏 Intent 分类确定性回退 + 真实代理路由命中与成本核算） | **通过** |
| **D. 5 态 Session Affinity、Failover 与渐进熔断** | [failover.rs](file:///Volumes/data/git/qioqio/crates/qioqio-policy/src/failover.rs), [routing.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/routing.rs), [api.rs](file:///Volumes/data/git/qioqio/crates/qioqio-contract/src/api.rs) | `five_affinity_modes_strict_guard_and_circuit_exclusion`; `stage05_affinity_failover_circuit_concurrency_cancel_end_to_end`; `stage05_clear_sessions_and_simulate_failover_half_open_recovery`; **`stage10_cross_cutting_e2e_acceptance_scenarios_a_through_h`**（Strict 故障不静默切流 + 部分流禁止重放 + 半开探测闭合恢复） | **通过** |
| **E. Middleware 管道、Lifecycle Hooks 与流式基线** | [middleware.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/middleware.rs), [hooks.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/hooks.rs), [extensions.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/extensions.rs) | `middleware_hooks` (1 pass); `streaming_middleware_order_hooks_and_disable_rollback`; `baseline_performance_overhead_measurement`; `stage06_middleware_hooks_crud_preview_and_isolation_end_to_end`; **`stage10_cross_cutting_e2e_acceptance_scenarios_a_through_h`**（Prompt 注入脱敏摘要 + 禁改安全头拦截 + loopback Webhook + 非缓冲 SSE） | **通过** |
| **F. Plugin Host 与纯配置 External MCP** | [plugins.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/plugins.rs), [Settings.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Settings.tsx), [Traffic.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Traffic.tsx) | `stage07_plugin_manifest_dto_serde_roundtrip`; `stage07_plugin_lifecycle_permissions_rollback_and_external_mcp_end_to_end`; **`stage10_cross_cutting_e2e_acceptance_scenarios_a_through_h`**（安装/启用/升级回滚/卸载清理关联扩展 + 拒绝内联密钥 + 关闭后回归直通） | **通过** |
| **G. 网络兼容性、Watchdog、QUIC 透传与恢复** | [proxy.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/proxy.rs), [quic.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/quic.rs), [quic_initial.rs](file:///Volumes/data/git/qioqio/crates/qioqio-capture/src/quic_initial.rs), [Diagnostics.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Diagnostics.tsx) | `quic_initial::tests` (3 pass); `native::tests` (10 pass, `--features mitmproxy-native`); `takeover_recovery` (11 pass); `proxy_transaction` (34 pass); `network_compatibility` (3 pass); `upstream_scutil_wire` (4 pass); **`stage10_cross_cutting_e2e_acceptance_scenarios_a_through_h`**（外部修改零覆写恢复 + QUIC `passthrough_only` + 多上游/环路端口探测） | **可控 Fake / 离线包通过；真机系统设置未实测** |
| **H. 请求监控、Usage 计费、Sessions、脱敏与总览** | [requests.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/requests.rs), [redaction.ts](file:///Volumes/data/git/qioqio/app/src/core/redaction.ts), [RequestDrawer.tsx](file:///Volumes/data/git/qioqio/app/src/components/requests/RequestDrawer.tsx), [Home.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Home.tsx) | `stage09` `control_api` 分页/计费/时间聚合/Sessions 集成测试; `redaction.test.ts` (4 pass); `requestMonitor.test.ts` (3 pass); **`stage10_cross_cutting_e2e_acceptance_scenarios_a_through_h`**（SSE 写入请求库 + 成本精准核算 vs 无定价返回 `None` + `?protocol=` 过滤与 `limit` 分页 + Session 追踪 + 列表零正文与 `redactTextSecrets`） | **通过** |

---

## 六、实测性能数据与验证门禁总览

### 6.1 Stage 10 最终验证门禁实测结果（全部于最终代码编辑后顺序执行）

| 验证门禁命令 | 实际结果 | 备注与说明 |
|---|---|---|
| `cargo fmt --all -- --check` | Exit `1`（32 个文件存在 `rustfmt` 格式差异） | 如实记录：含历史与阶段 02–10 未全局重排文件，未在验收收口时批量格式化 |
| `CARGO_INCREMENTAL=0 RUSTC_WRAPPER= cargo clippy --workspace --all-targets --offline -- -D warnings` | **Exit `0`（0 errors）** | 仅余 3 条工作区既有的 manifest `unused_dependencies` 提示（未触发 `-D warnings` 报错） |
| `CARGO_INCREMENTAL=0 RUSTC_WRAPPER= cargo test --workspace --offline` | **707 passed; 0 failed; 1 ignored** | `qioqio-app` 7 + `qioqio-capture` 25(1 ign) + `qioqio-cli` 16 + `qioqio-contract` 36 + `qioqio-core` 3 + `qioqio-daemon` 165 + `qioqio-gateway` 231 + `qioqio-platform` 118 + `qioqio-policy` 106 |
| `CARGO_INCREMENTAL=0 RUSTC_WRAPPER= cargo test -p qioqio-daemon --offline --test stage10_acceptance -- --nocapture` | **2 passed; 0 failed; 0 ignored**（`7.25s`） | 跨领域 A–H E2E + 独立 `qioqio-daemon` 二进制性能压测 |
| `CARGO_INCREMENTAL=0 RUSTC_WRAPPER= cargo test -p qioqio-capture --features mitmproxy-native --offline` | **35 passed; 0 failed; 1 ignored**（`0.30s`） | 涵盖 `native::tests` 10 项桥接通道与背压单测 |
| `CARGO_INCREMENTAL=0 RUSTC_WRAPPER= cargo build --workspace --offline` | **Exit `0`**（`1m 21s`） | 含 `app/src-tauri` 与全部 Workspace 二进制/库 |
| `cd /Volumes/data/git/qioqio/app && bun test && ./node_modules/.bin/tsc --noEmit && pnpm build` | **`bun test` 14 pass / 0 fail**；**`tsc` 0 errors**；**`vite build` `2.85s` 成功** | 49 项 `expect()` 断言全部通过，生产产物 `dist/assets/index-DkjDjtsF.js` (`950.09 kB`) |

### 6.2 实测 Gateway 延迟、吞吐、TTFT 与内存数据

来自 [stage10_acceptance.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/tests/stage10_acceptance.rs) 中 `stage10_live_binary_gateway_performance_benchmark` 启动独立子进程 `qioqio-daemon serve --ephemeral-ports --insecure-test-keychain`（未优化 **`debug` 构建**、macOS `127.0.0.1` loopback、每请求新建 TCP 短连接、`MacosSocketProcessResolver` 开启状态）下的实测打印值：

> Verbatim 实测输出：  
> `STAGE10_PERF_REPORT direct_p50_ms=0.14 direct_p95_ms=0.17 proxy_p50_ms=62.05 proxy_p95_ms=83.42 gateway_overhead_p50_ms=61.91 throughput_rps=61.5 sse_ttft_p50_ms=46.64 sse_total_p50_ms=180.54 idle_rss_mib=26.66 post_load_rss_mib=35.72`

| 指标项 | 实测值 | 测试条件与技术解释 |
|---|---|---|
| **Direct Loopback 基线延迟（P50 / P95）** | `0.14 ms` / `0.17 ms` | 直连 `MockUpstream` 的 P50 / P95 HTTP 往返延迟 |
| **经 `qioqio-daemon` HTTP 代理延迟（P50 / P95）** | `62.05 ms` / `83.42 ms` | 包含新 TCP 建连触发的 macOS `lsof` + `ps` 进程归因、策略快照决策及请求落盘审计 |
| **Gateway Proxy 端到端 P50 额外开销** | `61.91 ms` | 新建短连接场景下的单次连接初始化与进程探测开销；Stage 06 微基准测得单核内存 Middleware 管道自身开销为直通 `0.32 µs/req` / 全 4 项启用 `24.08 µs/req` |
| **HTTP 代理突发吞吐（4 并发循环短连接）** | `61.5 req/s` | 未优化 `debug` 构建、每次请求独立建连且每次均执行 Socket→PID 解析的吞吐实测 |
| **SSE 流式首包时间 `TTFT`（P50）** | `46.64 ms` | 上游故意在 chunk 1 与 chunk 2 之间 sleep `120 ms` |
| **SSE 流式总完成时间（P50）** | `180.54 ms` | `TTFT (46.64 ms) << Total (180.54 ms)`，定量证实代理**无整包缓冲（No Full Buffering）**，首块立即透传 |
| **进程内存占用 `RSS`（空闲 / 压测后）** | `26.66 MiB` → `35.72 MiB` | 通过 macOS `ps -o rss= -p <pid>` 采集，稳态增长可控，无失控泄漏 |

*(注：上述指标全部在 `debug` profile 真实子进程上采集；`release` 编译版本性能预期更优但本轮未另跑 `release` 压测，不作外推宣称。)*

---

## 七、安全与隐私边界审计

1. **内存安全与编译期 lint**：根目录 `Cargo.toml` 全局强制 `#![forbid(unsafe_code)]` 与 `unused_must_use = "deny"`，全工作区零 `unsafe` 块且 `clippy -D warnings` 通过。
2. **凭据与密钥隔离**：
   - Provider API Key 与 Subscription OAuth Token 仅读写 Keychain（测试路径显式限定 `--insecure-test-keychain` / `FakeKeychain`）；`providers.json`、`key-meta.json` 原子 `0600` 写入，Control API 禁止创建/更新明文密钥透传。
   - `ExternalMcpServerConfig` 仅持久化 `env_keys` 变量名数组，显式拦截包含 `=`、`sk-`、`Bearer ` 等内联凭据的配置写入。
   - `scrub_secrets` 与前端 `redactTextSecrets`（[redaction.ts](file:///Volumes/data/git/qioqio/app/src/core/redaction.ts)）保障错误日志与导出 JSONL 对敏感头/Query/Token 脱敏。
3. **TLS 与证书安全边界**：
   - CA 私钥限定仅存于 `<state>/ca`（`0600` 权限，不打包入 `.app`），严禁静默向系统信任库安装根证书或绕过 TLS Pinning 校验；`TlsVerifyFailed` 永不静默重试切换，Pinning 失败仅引导切换安全的未解密透传模式。
   - ClientHello 被动指纹与可选 Egress TLS Profile 在 HTTP 伪装层之前即剥离/隔离，仅 `observed_ingress` 在用户显式 opt-in 时生效。
4. **System Proxy 零覆盖与扩展隔离**：
   - Recovery Journal v2 与 `SystemProxyWatchdog` 在检测到外部手工改动（指纹/字段不一致）时**严格零覆写**并上报告警交由用户裁决；所有自动化测试不触碰宿主机系统代理。
   - Middleware 管道禁止篡改 `authorization` / `proxy-authorization` / `x-api-key` / `x-goog-api-key` / `host` / `content-length` / `transfer-encoding`，Webhook Hook 强限制仅可指向 loopback 地址；Plugin 宿主采用 Deny-by-Default 能力授权模型。
5. **诚实可观测性与反幻觉**：
   - 未启用 `storeBodies` 或 Tunnel/Bypass 流量列表/导出严格标为无解密正文；定价或用量缺失时后端 `costEstimate = null`、前端展示 `Unknown`；Session 来源明确区分 `launch_session` / 显式 ID 与 `local_inferred`。

---

## 八、与 Magpie 的能力差距更新（对比 Stage 00 14 维基线）

下表对照 [COMPETITIVE_ROADMAP.md §4](file:///Volumes/data/git/qioqio/docs/implementation/COMPETITIVE_ROADMAP.md#L172-L190) 的 14 项能力维度，反映 Stages `01`–`10` 收口后的真实状态变化：

| # | 能力维度 | Stage 00 基线差距 | Stage 10 收口状态 | 剩余差距 / 诚实注记 |
|---|---|---|---|---|
| 1 | **Agent 管理** | 高差距（控制面/CLI 断链） | **核心闭环已完成**（Discovery / Unknown / Launch / Profiles / Rust `qioqio shim` + `Agents.tsx`） | 系统代理下非受控桌面进程仍为 Socket `BestEffort` 归因，无法提供像 Launch/Shim 那样彻底绕过网关的单进程隔离 Bypass |
| 2 | **Provider 管理** | 高差距（仅只读 `GET`） | **核心闭环已完成**（CRUD / Keychain 隔离 / 探测发现模型 / 409 引用迁移 / UI 批量导入） | 真机 Keychain 与各官方商业端点实网探测未跑在 CI（仅本地 loopback + Test Keychain） |
| 3 | **Subscription 账号** | 全缺失 | **核心闭环已完成**（合规 OAuth 2.0 PKCE + Device Auth、`reauth_required`、Quota `Unknown` 诚实态） | 依赖真实第三方账号线上授权才能逐一核验真实额度字段，无真实公网账号实测 |
| 4 | **Routing Groups** | 中高差距 | **已完成**（一等公民分组 + `config_version` 冻结快照 + UI 增删改与防环级联清理） | — |
| 5 | **Routing Strategies** | 高差距 | **已完成**（7 步可解释管线 + 12 种策略 + 缺失指标明确降级 + `RoutingExplainTab`） | — |
| 6 | **Intent Routing** | 全缺失 | **已完成**（规则/轻量分类模型解耦、最小输入、不跨轮静默继承、坏响应确定性回退） | 未接公网真实小模型验证分类准确率基准，已验证异常/畸形响应安全回退 |
| 7 | **Session Affinity** | 高差距 | **已完成**（5 态 `auto`/`session`/`turn`/`off`/`strict`、Session Key 分级与局限提示） | 缺乏显式 Session ID 的本地客户端仍依赖 `local_derived` / `local_inferred` |
| 8 | **Failover & Retry** | 高差距 | **已完成**（12 细分 `FailureKind`、流前重试、`Strict` 拒切、三态 25%→50%→100% 渐进熔断） | `settings.retries` / `concurrency` 保留字段尚未统一映射到全局覆盖策略 |
| 9 | **Gateway Middleware** | 中高差距 | **已完成**（7 类热更新有序管道 + `catch_unwind`/超时隔离 + 安全头硬阻断 + Preview API） | 无独立 Wasm / 外部进程自定义脚本插件沙盒，当前为内置声明式算子组合 |
| 10 | **Gateway Hooks** | 中高差距 | **已完成**（10 生命周期节点 `HookBus` + 异步隔离 + loopback Webhook + 200 条投递历史） | Webhook 限定本机 loopback（防敏感载荷外泄设计使然） |
| 11 | **Plugin System** | 全缺失 | **核心宿主已完成**（Deny-by-Default、版本回滚、5 内置插件、零残留卸载、纯配置 MCP） | **明确不含** Magpie 式内建 MCP Tool Server / Tool Calling Runtime；未支持签名第三方原生动态插件包加载 |
| 12 | **Usage 统计与计费** | 中差距 | **已完成**（基于 Catalog 真实单价计费、`Unknown` 保底、时间/多维聚合、覆盖率告知） | 若模型 Catalog 未收录或缺失用量，成本坚持报 `Unknown` |
| 13 | **Sessions 视图** | 高差距 | **已完成**（`/api/sessions` 聚合、时间线请求联动、来源诚实徽章） | — |
| 14 | **UI 体验与信息架构** | 结构迁移期 | **已完成**（7 大页面统一视觉语言、紧凑表格 + 7-Tab 抽屉、无 Mock 数据污染生产包） | Tauri `csp` 与历史目录兜底待后续桌面打包加固收口 |

> **跨平台总差距补充**：QioQio 当前网络/代理/密钥/自启全部聚焦 **macOS 优先实现**；Windows 原生后端与真实 Redirector Network Extension 商业交付签名链路仍为重要后续缺口。

---

## 九、已知问题与下一阶段建议

1. **高频并发下的进程归因缓存（性能优化建议）**：
   - `stage10_live_binary_gateway_performance_benchmark` 测得每条新 TCP 短连接 P50 耗时 `62.05 ms`、`61.5 req/s`（debug 版每次 `FrontendServer` 新连接均触发 `MacosSocketProcessResolver` 的 `lsof` + `ps` 子进程采集）。建议下一阶段在保证 `(pid, start_time)` 安全前提下为同客户端端口复用/短时高频建连增加有界短 TTL 进程元数据缓存，并补测 `--release` 吞吐指标。
2. **`Settings.retries` / `concurrency` 与网关配置一致性**：
   - [settings.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/settings.rs) 中的 `retries` 与 `concurrency` 当前仍未接入运行时消费者；建议评估是彻底下线还是作为默认全局上限同步至 `FailoverPolicy` 与 Gateway 信号量，避免用户误解设置生效。
3. **Tauri 桌面壳安全加固（`app/src-tauri/`）**：
   - 收紧 [tauri.conf.json](file:///Volumes/data/git/qioqio/app/src-tauri/tauri.conf.json) 的 `"csp": null` 配置，并清理 [lib.rs](file:///Volumes/data/git/qioqio/app/src-tauri/src/lib.rs) 中 `runtime_state_dirs()` 指向 `macos-agent-router-mvp/.runtime/router/state` 的历史开发兜底。
4. **人工沙盒验收清单（需实机权限）**：
   - 在隔离测试 macOS 虚拟机或测试网络接口下逐项实测：`SystemProxy` 真实 `scproxy` 接管 → 手改触发 Watchdog 零覆写冲突 → 唤醒恢复、`SecurityCliKeychain` 真实写入清理、`Redirector.app` 取消 `#[ignore]` 实机探针、以及打包后 `./packaging/tests/uninstall-drill.sh`。
5. **工程质量收尾（CI 与格式整理）**：
   - 添加自动化 CI 工作流；在独立格式化提交中集中运行 `cargo fmt --all` 消除 32 个文件的格式差异，并清理 3 处 `Cargo.toml` `unused_dependencies` 警告（`qioqio-app` / `qioqio-contract` / `qioqio-policy`）。
