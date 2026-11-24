# QioQio 工程收口与 Stage 12 Dynamic Capability Runtime 实现与验收报告

- **基准 Commit**: `c468eb0`（工作区增量实现；按要求未执行 `git commit` 与 `git push`）
- **报告日期**: 2026-11-25
- **交付范围**: Phase 1 工程收口 + Phase 2 统一 Agent / Web Agent + Stages 3–11 Capability Runtime（Registry / SkillRuntime / ToolRuntime / MCP Client & Server / Dynamic Sync / Gateway Site Adapter & Tool Loop / Live Capability Center UI）

---

## 1. 状态分级定义

本报告严格按实测证据分级，不夸大未实测能力：

- `REAL_VERIFIED`: 代码已实现，且在本轮中通过自动化单测、集成测试或独立真实二进制端到端验证。
- `IMPLEMENTED_NOT_VERIFIED`: 代码已实现并编译通过（含 `clippy -D warnings` / `tsc && vite build`），但未针对真实外部环境或 GUI 窗口手工点击做端到端运行验证。
- `PARTIAL`: 核心框架、接口或高优先路径已真实验证，但部分站点/传输仍保留诚实保守降级或仅被动观测（例如第三方 AI 网站登录态 / PoW 反爬保护 / `PassiveObserved` 模板）。
- `NOT_IMPLEMENTED`: 未实现。
- `BLOCKED`: 受外部条件限制阻塞。

---

## 2. 分阶段交付与验证状态总览

| 阶段 / 模块 | 核心实现位置 | 状态 | 说明与边界 |
| :--- | :--- | :--- | :--- |
| **Phase 1.1 CI 与格式/构建一致性** | 全仓 Rust workspace、`Cargo.toml`、`app/` | `REAL_VERIFIED` | `cargo fmt --all -- --check`、`clippy --workspace --all-targets --offline -- -D warnings`、`cargo test --workspace --offline`、`bun test && pnpm run build` 全部通过（exit 0）。 |
| **Phase 1.2 脱离 Daemon 独立紧急代理恢复** | [app/src-tauri/src/lib.rs](file:///Volumes/data/git/qioqio/app/src-tauri/src/lib.rs)、[crates/qioqio-cli/src/recover.rs](file:///Volumes/data/git/qioqio/crates/qioqio-cli/src/recover.rs)、[crates/qioqio-platform/src/journal.rs](file:///Volumes/data/git/qioqio/crates/qioqio-platform/src/journal.rs)、[crates/qioqio-platform/src/transaction.rs](file:///Volumes/data/git/qioqio/crates/qioqio-platform/src/transaction.rs)、[NativeMenuBarPopover.tsx](file:///Volumes/data/git/qioqio/app/src/components/shell/NativeMenuBarPopover.tsx) | `REAL_VERIFIED`（逻辑与 CLI/Tauri 单元测试） / `IMPLEMENTED_NOT_VERIFIED`（真实桌面弹窗人工点击） | 提供 `inspect_local_proxy_recovery` / `emergency_restore_proxy_local` 与 `qioqio recover`，直接读取 Recovery Journal 与系统代理快照执行幂等恢复，避免覆盖接管后用户主动修改的代理配置。 |
| **Phase 1.3 全局流量策略语义解耦** | [crates/qioqio-gateway/src/policy.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/policy.rs)、[crates/qioqio-daemon/src/settings.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/settings.rs)、[crates/qioqio-daemon/src/control.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/control.rs)、[app/src/core/menuBarState.ts](file:///Volumes/data/git/qioqio/app/src/core/menuBarState.ts) | `REAL_VERIFIED` | `GlobalTrafficMode`（Normal Routing / LLM Passthrough / Full Bypass）与持久化规则存储彻底分离，`control_api::global_traffic_mode_switches_without_mutating_agent_or_default_rules` 验证切换往返不破坏既有模型与 Agent 规则。 |
| **Phase 2 统一 Agent 模型与 Web Agent** | [crates/qioqio-contract/src/api.rs](file:///Volumes/data/git/qioqio/crates/qioqio-contract/src/api.rs)、[crates/qioqio-daemon/src/agents.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/agents.rs)、[crates/qioqio-gateway/src/policy.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/policy.rs)、[AgentDialog.tsx](file:///Volumes/data/git/qioqio/app/src/components/agents/AgentDialog.tsx)、[Agents.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Agents.tsx) | `REAL_VERIFIED`（后端与前端单测） / `IMPLEMENTED_NOT_VERIFIED`（macOS 原生文件弹窗人工点击） | 统一支持 `AgentKind::Web`、5 个内置网站模板（DeepSeek / 豆包 / ChatGPT / Claude / Gemini）、跨浏览器站点归因与 `mitm_authorized = false` 默认保护；`pick_agent_path` 已接 Tauri 命令，未人工触发系统弹窗测试。 |
| **Phase 3 升级 Capability Registry 与并发一致性** | [crates/qioqio-daemon/src/capabilities.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/capabilities.rs)、[crates/qioqio-daemon/src/plugins.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/plugins.rs) | `REAL_VERIFIED` | 明确区分五阶段 `CapabilityStage`（`discovered -> parsed -> registered -> allowed -> callable`）；去除伪 MCP/Declarative Tool；单调递增 `capability_revision` 与 `CapabilityDelta`；治理写入采用写锁与 `expectedRevision` `409 Conflict` 检查。 |
| **Phase 4 Skill Runtime（按需发现与安全加载）** | [crates/qioqio-daemon/src/skill_runtime.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/skill_runtime.rs) | `REAL_VERIFIED` | 支持 `search -> describe -> load` 按需发现、64 项 `package_hash` LRU 缓存、`canonicalize + starts_with` 路径防逃逸、`scripts_executable = false`（脚本绝不自动执行）、外部目录严格只读及 QioQio 自有 Skill CRUD 写入 `<home>/skills`。 |
| **Phase 5 统一 Tool Runtime（执行器/Schema/超时/取消）** | [crates/qioqio-daemon/src/tool_runtime.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/tool_runtime.rs) | `REAL_VERIFIED` | 统一注册 6 个能力发现与 4 个 QioQio 原生只读工具 + Opt-in 可执行插件工具 + 已连接 MCP 工具；纯 Rust JSON Schema 参数校验；`watch` 取消与有界超时；64 KiB 输出截断；每次执行前实时校验权限并写入运行审计。 |
| **Phase 6.1 真实 MCP Client（stdio / streamable_http / sse）** | [crates/qioqio-daemon/src/mcp_client.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/mcp_client.rs)、[crates/qioqio-daemon/src/paths.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/paths.rs) | `REAL_VERIFIED`（`stdio` 与 `streamable_http`） / `IMPLEMENTED_NOT_VERIFIED`（`legacy sse` 真实远端服务） | 支持 `stdio`（NDJSON + `kill_on_drop` + `notifications/tools/list_changed`）、`streamable_http`（`Mcp-Session-Id` + 分页 + `DELETE`）及 `0600` `mcp-secrets.json` 隔离；`LegacySseTransport` 已实现编译通过但缺少真实远端 SSE 服务端集成测试。 |
| **Phase 6.2 & 7 QioQio MCP Server 与本地 Agent 统一入口** | [crates/qioqio-daemon/src/mcp_server.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/mcp_server.rs)、[crates/qioqio-cli/src/mcp.rs](file:///Volumes/data/git/qioqio/crates/qioqio-cli/src/mcp.rs)、[crates/qioqio-cli/src/main.rs](file:///Volumes/data/git/qioqio/crates/qioqio-cli/src/main.rs) | `REAL_VERIFIED` | 提供 `POST/DELETE /api/mcp`（Streamable HTTP JSON-RPC 2.0）、`qioqio mcp serve`（stdio 桥接）与 `/api/mcp/client-snippets` / `qioqio mcp snippets`（只读接入片段，绝不修改 `~/.claude.json`、`~/.codex/config.toml`、`~/.pi`）。 |
| **Phase 8 动态一致性与运行中撤销** | [crates/qioqio-daemon/src/capability_sync.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/capability_sync.rs)、[crates/qioqio-daemon/src/control.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/control.rs) | `REAL_VERIFIED` | 512 会话 LRU 上界同步、`sync_delta_for_session`、`on_capability_outcome` 级联触发 Skill 缓存淘汰 + 取消运行中 Tool + 断开未授权/禁用 MCP 连接 + 发布 SSE `capabilities.delta`；承认已进入第三方历史上下文的内容不可物理擦除但禁止后续工具权限越权。 |
| **Phase 9–11 Gateway Site Adapter 与 Tool Loop** | [crates/qioqio-gateway/src/site_adapter/](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/site_adapter/mod.rs)、[prompt_tool.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/prompt_tool.rs)、[tool_loop.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/tool_loop.rs)、[capability_bridge.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/capability_bridge.rs)、[mitm.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/mitm.rs) | `REAL_VERIFIED`（OpenAI 兼容 HTTP/SSE Loop + 全局模式与授权门控） / `PARTIAL`（Web 站点） | `PromptToolStreamParser`（`qioqio.tool.v1` 防分片撕裂与 64 KiB 封顶）、有界 `MAX_TOOL_TURNS = 6` Loop 及 `DaemonCapabilityBridge` 通过本地 Mock Gateway E2E 测试；DeepSeek 检测到 `x-ds-pow-*` 或 `403`/`429` 时诚实退避为透传且绝不代算 PoW；豆包 / ChatGPT / Claude / Gemini 为 `PassiveObserved`，未在真实登录浏览器会话中抓包重放。 |
| **Capability Center Live UI** | [app/src/pages/Capabilities.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Capabilities.tsx)、[OverviewView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/OverviewView.tsx)、[SkillsView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/SkillsView.tsx)、[ToolsView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/ToolsView.tsx)、[McpServersView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/McpServersView.tsx)、[ConflictsView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/ConflictsView.tsx)、[ActivityView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/ActivityView.tsx)、[useQio.ts](file:///Volumes/data/git/qioqio/app/src/store/useQio.ts)、[serverSync.ts](file:///Volumes/data/git/qioqio/app/src/store/serverSync.ts) | `REAL_VERIFIED`（TypeScript 构建与选择器单测） / `IMPLEMENTED_NOT_VERIFIED`（真实桌面 UI 手工交互点击） | 接入全套 `/api/capabilities/*` 实时端点与 SSE `capabilities.delta` / `capability.tool_executed`，展现 5 阶段状态、`capabilityRevision`、包资产（显式 `scriptsExecutable: false`）、QioQio Skill CRUD、实时 Tool Runner、MCP 连接/断开/刷新/客户端接入片段及活动/取消控制台。 |

---

## 3. 端到端场景验收矩阵（Scenario A–K）

| 场景 | 内容描述 | 状态 | 验证依据 |
| :--- | :--- | :--- | :--- |
| **A** | **Offline Menu Bar & CLI Emergency Proxy Recovery** | `REAL_VERIFIED` | `qioqio-platform` 125 通过；`qioqio-cli` 18 通过；`app_lib` 22 通过；`menuBarState.test.ts` 通过。 |
| **B** | **Global Traffic Mode Isolation (Normal / LLM Passthrough / Full Bypass)** | `REAL_VERIFIED` | `control_api::global_traffic_mode_switches_without_mutating_agent_or_default_rules` 与 `control_api::gateway_capability_tool_loop_executes_real_tools_and_respects_traffic_mode` 通过。 |
| **C** | **Unified Agent Registry & Web Agent Lifecycle + Cross-Browser Attribution** | `REAL_VERIFIED` | `control_api::web_agent_templates_observed_sites_inspect_path_and_routing_work_end_to_end`、`qioqio-policy` 107 通过、`adapters.test.ts` 通过。 |
| **D** | **5-Stage Capability Lifecycle & Fake Tool Elimination** | `REAL_VERIFIED` | `capabilities::tests` 与 `control_api::stage12_capability_runtime_control_api_e2e` 验证无注册执行器的插件/元数据工具不可调用（`callable == false`）。 |
| **E** | **Skill Runtime On-Demand Load, Path Confinement & Script Non-Execution** | `REAL_VERIFIED` | `skill_runtime.rs` 单测 + `control_api::stage12_capability_runtime_control_api_e2e`（`references/guide.md` 正常加载、`../escape.txt` 返回 HTTP 400、`scriptsExecutable == false`、禁用立即 403）。 |
| **F** | **Tool Runtime Execution, Schema Validation, Cancellation & Truncation** | `REAL_VERIFIED` | `tool_runtime.rs` 单测 + `control_api::stage12_capability_runtime_control_api_e2e` + 独立二进制执行 `qioqio.runtime.status` 通过。 |
| **G** | **MCP Client Stdio / Streamable HTTP Discovery, Invocation & Revocation** | `REAL_VERIFIED`（`stdio` 与 `streamable_http`） / `IMPLEMENTED_NOT_VERIFIED`（真实远端 `legacy sse`） | `mcp_client.rs::stdio_mcp_requires_authorization_connects_calls_tool_and_revokes_cleanly` 与 `control_api::mcp_server_and_streamable_http_client_end_to_end_with_revocation` 通过；未授权禁止连接，撤销授权立即断开并注销动态 Tool。 |
| **H** | **QioQio MCP Server & Local CLI Entry (`qioqio mcp serve` / `snippets`)** | `REAL_VERIFIED` | 独立二进制 `qioqio-daemon` + `qioqio-cli --home ... mcp snippets` / `mcp serve` 实测返回 10 个工具与只读配置片段，且未触碰 `~/.claude*`、`~/.codex*`、`~/.pi*`。 |
| **I** | **Gateway Site Adapter & Bounded Streaming / JSON Tool Loop** | `REAL_VERIFIED`（Mock OpenAI 上游 + Gateway/Daemon） / `PARTIAL`（真实外部 Web 站点） | `tool_loop.rs` 单测 + `control_api::gateway_capability_tool_loop_executes_real_tools_and_respects_traffic_mode` 验证双轮 tool loop 与 `LlmPassthrough` 旁路；未测试真实第三方网站账号流量。 |
| **J** | **Governance Optimistic Locking (`expectedRevision`) & 0600 Secrets Isolation** | `REAL_VERIFIED` | `control_api::stage12_capability_runtime_control_api_e2e` 验证过期 `expectedRevision` 返回 HTTP 409，`mcp-secrets.json` 权限为 `0o600` 且 API 仅返回键名不泄漏密钥值。 |
| **K** | **Packaging Uninstall Drill & Host Environment Invariants** | `REAL_VERIFIED` | `bash packaging/tests/uninstall-drill.sh`（`PASS=59 FAIL=0`）；宿主机 `scutil --proxy` 保持 `127.0.0.1:7890` 未被改动；`/Users/jay/.qioqio` 及外部 Agent 配置未受影响。 |

---

## 4. 最终验证命令与实测结果（全部在最终代码修改后执行）

1. **格式检查**:
   - `CARGO_HOME=/Volumes/data/cargo_home RUSTC_WRAPPER= cargo fmt --all -- --check` -> **exit 0**
2. **工作区严格 Clippy**:
   - `CARGO_HOME=/Volumes/data/cargo_home CARGO_INCREMENTAL=0 RUSTC_WRAPPER= cargo clippy --workspace --all-targets --offline -- -D warnings` -> **exit 0**
3. **Rust 全工作区测试**（`CARGO_HOME=/Volumes/data/cargo_home CARGO_INCREMENTAL=0 RUSTC_WRAPPER= cargo test --workspace --offline` -> **exit 0**）:
   - `qioqio-app` (`app_lib`): **22 passed; 0 failed**
   - `qioqio-capture` (默认特性): **25 passed; 0 failed; 1 ignored**（`redirector::tests::manual_real_machine_probe`，需本机安装正式 `Redirector.app`）
   - `qioqio-cli`: 单元测试 **10 passed** + `tests/cli.rs` **8 passed** = **18 passed; 0 failed**
   - `qioqio-contract`: **36 passed; 0 failed**
   - `qioqio-core`: **3 passed; 0 failed**
   - `qioqio-daemon`: 单元测试 **120 passed** + 集成测试（`cli_end_to_end` 1、`control_api` 47、`quic_runtime` 2、`settings_timeout_wire` 2、`spawn_binary` 3、`stage10_acceptance` 2、`stage11_attribution_bench` 2、`subscription_adapters` 5、`system_proxy_production` 7、`takeover_recovery` 11、`upstream_scutil_wire` 4）= **206 passed; 0 failed**
   - `qioqio-gateway`: 单元测试 **158 passed** + 集成测试（`babeltele_gateway` 12、`gateway_proxy` 31、`ingress_fingerprint` 3、`middleware_hooks` 1、`network_compatibility` 3、`quic_relay` 6、`streaming_llm_ws` 26、`wreq_egress_adapter` 5、`wreq_egress_poc` 4）= **249 passed; 0 failed**
   - `qioqio-platform`: 单元测试 **91 passed; 0 failed; 2 ignored**（`ca::tests::manual_isolated_ca_probe` 与 `keychain::tests::manual_isolated_keychain_crud_probe` 均为显式人工本机 Keychain/证书探针）+ `tests/proxy_transaction.rs` **34 passed** = **125 passed; 0 failed; 2 ignored**
   - `qioqio-policy`: 单元测试 **81 passed** + `evaluator_semantics` **13 passed** + `golden_fixtures` **13 passed** = **107 passed; 0 failed**
4. **Native Capture 特性测试**:
   - `CARGO_HOME=/Volumes/data/cargo_home CARGO_INCREMENTAL=0 RUSTC_WRAPPER= cargo test -p qioqio-capture --features mitmproxy-native --offline` -> **35 passed; 0 failed; 1 ignored**（`manual_real_machine_probe`），**exit 0**
5. **前端测试与生产构建**:
   - `cd /Volumes/data/git/qioqio/app && bun test && pnpm run build` -> **`54 pass; 0 fail`（13 个文件，233 expects）**；`tsc && vite build`（2640 modules）**exit 0**
6. **卸载脚本安全演练**:
   - `bash /Volumes/data/git/qioqio/packaging/tests/uninstall-drill.sh` -> **`PASS=59 FAIL=0`**，**exit 0**
7. **独立隔离真实二进制 E2E 检查**（临时 `/tmp/qioqio-stage12-live-*` 目录 + `--ephemeral-ports --insecure-test-keychain` + `QIOQIO_CAPABILITIES_HOME` 隔离环境）:
   - `qioqio-daemon serve` 启动并暴露 `runtime-ports.json`（实测随机控制端口 `55396`）与 0600 `control-api-token`
   - `GET /api/capabilities/snapshot` 发现测试只读 Skill `live-probe`（`stage = callable`）
   - `POST /api/capabilities/tools/execute` 执行 `qioqio.runtime.status` 返回 `ok = true`
   - `POST /api/mcp` 完成 `initialize` -> `tools/list` -> `tools/call` (`qioqio.skills.search`)
   - `qioqio-cli --home ... --port 55396 mcp snippets` 返回合法只读配置片段
   - `qioqio-cli --home ... --port 55396 mcp serve` 通过 stdio JSON-RPC 返回 `initialize` 与 `tools/list`（10 个工具）
   - `POST /api/shutdown` 触发 Daemon 以 **exit 0** 退出并清理临时目录

---

## 5. 宿主机不变量与未自动化边界

- **宿主机不变量实测**:
  - `scutil --proxy` 输出 `HTTPEnable: 1`、`HTTPProxy: 127.0.0.1`、`HTTPPort: 7890`、`HTTPSProxy: 127.0.0.1`、`HTTPSPort: 7890`、`SOCKSProxy: 127.0.0.1`、`SOCKSPort: 7890`，与初始状态完全一致，未被接管逻辑破坏。
  - 所有测试均使用隔离临时目录，未写入 `/Users/jay/.qioqio`、`~/.claude*`、`~/.codex*`、`~/.pi*`、`~/.cursor*` 或仓库根目录 `.plist`。
- **明确未自动化验证边界**:
  - 第三方商业 Web AI 站点的真实线上账号登录态、浏览器真实 TLS/HTTP2 流量重放与风控挑战（DeepSeek PoW / Cloudflare Turnstile / 登录认证等）；QioQio 在网关与适配器层坚持诚实退避，不求解、不重放、不绕过任何 PoW 或 CAPTCHA。
  - macOS Tauri 桌面窗口及 Menu Bar 悬浮窗的真实人工 GUI 点击交互与系统 `NSOpenPanel` 文件选择器交互（由 Rust 后端单测、`bun test` 与 `tsc && vite build` 分别验证两侧契约，但未在真机桌面窗口自动化点按）。
  - 真实外网 `legacy sse` MCP 服务端连接（客户端传输已在 `mcp_client.rs` 实现并通过静态检查，但集成测试主要覆盖了本地 Python `stdio` Mock Server 与 QioQio 自建 `streamable_http` 服务）。
