# QioQio Stage 12.1 — Runtime Hardening & Real-World Acceptance Report

> **报告日期**：2026-11-25  
> **代码基线**：`main` @ `e7d5f3d`（增量构建于 Stage 12 之上）  
> **验收原则**：所有分级结论严格基于**最后一次代码编辑后**实测输出与实证产物，不夸大覆盖面、不掩盖 `BLOCKED`/`PARTIAL` 边界。

---

## 1. Executive Summary & Verification Grading Matrix

Stage 12.1 聚焦运行态安全性、并发正确性、真实 CLI/GUI/协议互操作性与性能零回归，完成 P0/P1 加固并额外发现且修复了一项真实 LaunchAgent 升级启动死锁（macOS TCC `Downloads` 符号链接阻塞）。

### 分级语义说明

| Grade | 含义 |
| --- | --- |
| `UNIT_VERIFIED` | 通过确定性单元/组件测试验证 |
| `INTEGRATION_VERIFIED` | 通过进程内真实 HTTP/Proxy/SSE/MCP 状态机集成测试验证 |
| `BINARY_E2E_VERIFIED` | 通过真实编译后的独立 `qioqio-daemon` / `qioqio-cli` 二进制端到端验证 |
| `REAL_CLIENT_VERIFIED` | 通过未修改真实第三方客户端（`claude` / `codex`）连接 QioQio 实测验证 |
| `REAL_GUI_VERIFIED` | 通过实际运行编译后的 `QioQio.app` 并截图视觉检查验证 |
| `PARTIAL` | 核心路径已验证，但存在明确限定条件下未覆盖的交互步骤 |
| `BLOCKED` | 受外部账号登录、API 凭证或防火墙/网络门禁阻断，按安全边界停止未绕过 |
| `NOT_IMPLEMENTED` | 未实现（本报告中无此项） |

### 总览矩阵

| 领域 / 验证项 | 最高实证级别 | 关键结论与证据 |
| --- | --- | --- |
| P0-1: Rust CI (`socket_process.rs` + bench 诊断) | `INTEGRATION_VERIFIED` | 修复 `macos-26-arm64` `netstat`/`lsof` 解析与 PID 复用校验；`stage11_attribution_bench` 与 `control_api::socket_process_attribution_via_frontend_connect_end_to_end` 全绿 |
| P0-2: 统一 `Allow`/`Ask`/`Deny`/`Inherit` 权限语义 + 审批 | `INTEGRATION_VERIFIED` + `REAL_GUI_VERIFIED` (策略 UI) / `PARTIAL` (实时弹窗点击) | 全路径 `Ask` 严格 Fail-Closed；`ApprovalManager` + Control API + Capabilities Policies UI 实测通过；`qioqio-cli` 离线调用 `Ask` 工具实测返回 `approval_required` |
| P0-3: 撤销与执行准入并发竞态加固 | `UNIT_VERIFIED` + `INTEGRATION_VERIFIED` | 引入单调 epoch / version / handler-generation 原子重检，MCP/Skill/Tool 禁用立即取消 in-flight 并剔除失效条目 |
| P1-1: 动态能力发现与增量同步 | `UNIT_VERIFIED` + `INTEGRATION_VERIFIED` | `capability_sync` LRU 驱逐重同步、gap 检测、agent/site 作用域、revocation-first、`>12` 截断与后台 FNV-1a 目录监控 |
| P1-2: Gateway Prompt Tool Protocol & Tool Loop | `UNIT_VERIFIED` + `INTEGRATION_VERIFIED` | 代码围栏/字符串感知定界、哨兵中和、10 轮上限、原生 Tool 共存（Chat/Responses/Anthropic）、UTF-8 分片重组、幂等与断连取消 |
| P1-3: Browser `SiteAdapter` + DeepSeek Web 真实探测 | `UNIT_VERIFIED` + `INTEGRATION_VERIFIED` / `BLOCKED` (线上登录墙) | `DeepSeekWebAdapter` / `AnthropicMessagesAdapter` / `OpenAiCompatAdapter` 与 `PolicyPlane` 就绪；真实探测 `https://chat.deepseek.com` 命中登录墙，留存截图 |
| P1-4: MCP Client/Server/CLI 与去重 + Real CLIs | `BINARY_E2E_VERIFIED` + `REAL_CLIENT_VERIFIED` / `BLOCKED` (无登录态 LLM 回合) | 修复 `equivalence_hash`、Codex TOML 解析、Pi 过早跳过、CLI `runtime-ports.json` 优先与 `EventBus::subscribe_background`；`claude mcp list` Connected、`codex mcp list/get` 识别 |
| 生产升级故障收口：macOS TCC 启动死锁与内存峰值 | `UNIT_VERIFIED` + `INTEGRATION_VERIFIED` + 实机 LaunchAgent 验证 | 捕获并根治 `~/Downloads` 软链在 binary `cdhash` 变更后触发 TCC 卡死；流式 SHA-256 将驻留内存自 296.3 MiB 峰值降至 ~22.2 MiB |
| 8 路径 Release 性能与兼容性回归基线 | `BINARY_E2E_VERIFIED` | 真实 `target/release/qioqio-daemon` 8 路径 × 25 次冷 TCP 实测全过（直通/Bypass 零 Preamble 泄漏，快速路径仅 +0.37ms mean） |
| 全量 CI 门禁 + 打包演练 | `INTEGRATION_VERIFIED` | `fmt`、`clippy -D warnings`、816 workspace 测试、35 `mitmproxy-native` 测试、54 前端测试 + build、59 项卸载演练全部 exit 0 |
| 安全 Release Daemon 升级 & `QioQio.app` GUI | `REAL_GUI_VERIFIED` (`Agents`/`MenuBar`/`Capabilities`) | `install-daemon.sh --apply --build --upgrade` 启动 `<1s`，SHA-256 一致，`scutil --proxy` 保持 `127.0.0.1:7890` 零改动；GUI 6 张实景截图核验 |

---

## 2. P0-1：Rust CI 失败根因与修复 (`socket_process.rs` / `bench`)

### 根因
在 GitHub Actions `macos-26-arm64` 运行器上，`netstat -anv -p tcp` 输出列布局与 `lsof -nP -iTCP` 的 socket 进程名/FD 解析在 loopback 并发复用下出现差异：
1. `lsof` 默认带路径或长命令名截断及状态字段解析不够容错；
2. 进程退出后若操作系统快速复用 PID，未校验进程启动时间（`start_time`）会导致归因误判；
3. Loopback 本地 socket 高频解析时反复调用 `ps` 易产生性能抖动与瞬时竞争。

### 修复实现
- [socket_process.rs](file:///Volumes/data/git/qioqio/crates/qioqio-platform/src/socket_process.rs)（`start_time_matches_detects_pid_reuse_and_pid_cache_caches`、`macos_resolver_live_loopback_uses_zero_ps_and_hits_caches`、`parse_netstat_anv_tcp_supports_process_pid_colon_and_rejects_unknown_header`）：
  - 支持 `netstat -anv` 中 `procname:pid` 与分列格式解析，未知表头快速拒绝；
  - 对解析结果增加 PID `start_time` 比对，防止 PID 复用误归因；
  - 引入 PID/socket 短期缓存与零额外 `ps` 的 live loopback 快速解析路径；
  - 当 `netstat` 与 `lsof` 并发结果竞态时提供诊断上下文。
- [stage11_attribution_bench.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/tests/stage11_attribution_bench.rs)：增强归因失败诊断打印。

### 验证结果 (`INTEGRATION_VERIFIED`)
- `stage11_attribution_bench`（2 passed）与 `control_api::socket_process_attribution_via_frontend_connect_end_to_end` 在最后一次编辑后的全量 workspace 测试中稳定通过。

---

## 3. P0-2：统一 Capability 权限语义 (`Allow` / `Ask` / `Deny` / `Inherit`) 与审批体系

### 核心改动
1. **消除 `Ask` 隐式 `Allow` 漏洞**：
   - [capabilities.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/capabilities.rs)：`evaluate_tool_policy` / `evaluate_skill_policy` / `evaluate_mcp_policy` / `ensure_mcp_connect_allowed` / `check_skill_callable` / `check_tool_callable` 统一裁决 5 层策略优先级（全局开关 → 网站级 → Agent Client 级 → 来源/MCP Server 级 → 单 Capability/Tool 级 → 运行态/Handler 状态），禁止下层放行绕过上层 `Deny`。
   - 所有无交互入口（`check_skill_callable`、`check_tool_callable`、无审批客户端在线时的 Gateway Prompt Tool / Tool Loop、headless MCP CLI）遇到 `Ask` 时严格 Fail-Closed，返回 `"approval_required: ..."`。
2. **轻量级实时审批管理器 (`ApprovalManager`)**：
   - 新增 [approvals.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/approvals.rs)：实现 `ApprovalManager`、`ApprovalMode`、`ApprovalDecisionKind`、`ApprovalStatus`、`PendingApprovalRecord`、`ApprovalRequest`、`ApprovalOutcome`、`ApprovalRejection`、`summarize_args`、`side_effects_hint_for_tool`。
   - 记录调用方（Agent / Website）、Tool 名称、来源、参数摘要、副作用提示与状态；支持「允许本次」「拒绝」「显式更新持久策略」「取消等待中请求」及超时/离线自动 Fail-Closed 拒绝。
   - **关键边界修复**：在实现 `GET /api/mcp` SSE 后，曾发现后台 MCP SSE 订阅调用 `EventBus::subscribe()` 会将 `subscriber_count()` 从 `0` 抬升到 `1`，导致 `ApprovalManager` 误判“存在人工审批 UI 在线”而挂起等待直至超时。已在 [events.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/events.rs) 新增 `EventBus::subscribe_background()` 与 RAII 守护 `BackgroundEventSubscription`，确保后台 MCP SSE 绝不虚增在线交互审批端计数。
3. **跨运行时统一接管**：
   - [tool_runtime.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/tool_runtime.rs)、[skill_runtime.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/skill_runtime.rs)、[capability_bridge.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/capability_bridge.rs)、[mcp_server.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/mcp_server.rs)、[control.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/control.rs) 全量接入统一权限裁决与 `/api/capabilities/approvals` 控制面端点。
4. **前端 Capability Center Ask UI**：
   - 更新 [Capabilities.tsx](file:///Volumes/data/git/qioqio/app/src/pages/Capabilities.tsx)、[ActivityView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/ActivityView.tsx)、[PoliciesView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/PoliciesView.tsx)、[ToolsView.tsx](file:///Volumes/data/git/qioqio/app/src/components/capabilities/ToolsView.tsx)、[selectors.ts](file:///Volumes/data/git/qioqio/app/src/lib/capabilities/selectors.ts)、[types.ts](file:///Volumes/data/git/qioqio/app/src/lib/capabilities/types.ts)、[client.ts](file:///Volumes/data/git/qioqio/app/src/lib/api/client.ts)、[serverSync.ts](file:///Volumes/data/git/qioqio/app/src/store/serverSync.ts)、[useQio.ts](file:///Volumes/data/git/qioqio/app/src/store/useQio.ts) 及 [capabilitiesSelectors.test.ts](file:///Volumes/data/git/qioqio/app/tests/capabilitiesSelectors.test.ts)。

### 验证结果
- `UNIT_VERIFIED`：`approvals::tests::ask_fails_closed_when_offline_and_succeeds_only_on_explicit_allow`；`app/tests/capabilitiesSelectors.test.ts`（前端 54 项测试全过）。
- `INTEGRATION_VERIFIED`：`control_api::stage12_capability_runtime_control_api_e2e`、`tool_runtime::tests::deterministic_admission_races_revocation_and_ask_approvals`。
- `BINARY_E2E_VERIFIED`：`qioqio-cli mcp serve` 在无交互 UI 在线时调用 `Ask` 工具 `qioqio.runtime.status` 实测返回 `isError: true` / `approval_required: no interactive approval client online for Ask capability`。
- `REAL_GUI_VERIFIED`（策略面板渲染） / `PARTIAL`（交互弹窗实时点击）：内置 `QioQio.app` 的「使用策略」页已实景渲染全局 `Allow` / `Ask` / `Deny` 选择器与 `Fail-Closed` 提示；但未在真机桌面窗口上人工触发一次带外部 LLM 回合的实时审批弹窗点击。

---

## 4. P0-3：撤销与执行准入并发竞态加固

### 修复实现
- [tool_runtime.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/tool_runtime.rs) 与 [capabilities.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/capabilities.rs)：
  - 引入执行准入期版本/epoch/handler-generation 二次核验：即使请求在进入执行器前刚完成审批，真正派发前（及审批等待返回后）仍在锁内重检 `revision`、`capability_version`、handler 代际与最新治理决策；
  - 一旦 Tool/Skill/MCP 被撤销、禁用或替换，立即中断/拒绝未执行完毕或待准入调用，防止 TOCTOU 绕过。
- [mcp_client.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/mcp_client.rs)：
  - 当策略降级/撤销或断开连接时，`disconnect_blocked_servers` 与取消路径立即触发 `notifications/cancelled` 通知及通道清理（通过 `PendingRequestDropGuard` 保证异常/Drop 时表项不泄漏）。

### 验证结果
- `UNIT_VERIFIED`：`tool_runtime::tests::deterministic_admission_races_revocation_and_ask_approvals`、`mcp_client::tests::stdio_mcp_requires_authorization_connects_calls_tool_and_revokes_cleanly`。
- `INTEGRATION_VERIFIED`：`control_api::mcp_server_and_streamable_http_client_end_to_end_with_revocation`。

---

## 5. P1-1：动态能力发现与增量同步加固

### 修复实现
- [capability_sync.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/capability_sync.rs)：
  - 新增 LRU session 驱逐与 `oldest_retained_revision` 差距（gap）检测：session 若落后于保留窗口，下发 `needs_resync` 全量重同步标记；
  - 新增 `agent_id` / `site_domain` 策略作用域同步，同能力不同作用域变更仅影响目标 session；
  - 增量列表强制 **revocation-first**（撤销事件排在新增/更新之前），并在单次增量超过 12 条时显式设置截断标志与重对齐窗口；
  - 修复 `mark_session_synced` 对活跃 session 修订号的精确游标更新。
- [supervisor.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/supervisor.rs)：
  - 完善后台 `poll_capability_watch_once` 与 `compute_dirs_fingerprint` / `hash_path_metadata`，使用 FNV-1a 元数据指纹监控 `skills_dir` 以及 `.claude`、`.codex`、`.agents`、`.pi`、`.cursor` 关键子路径（见第 9 节新增 macOS TCC 软链安全跳过加固）。

### 验证结果
- `UNIT_VERIFIED`：`capability_sync::tests::bounds_512_sessions_computes_deltas_and_cascades_revocation`、`capability_sync::tests::scopes_deltas_orders_revocations_first_and_flags_truncation_and_gap`、`supervisor::capability_watch_tests::fingerprint_detects_skill_creation_edit_and_deletion`、`supervisor::capability_watch_tests::fingerprint_handles_downloads_symlink_without_target_stat`。

---

## 6. P1-2：Gateway Prompt Tool Protocol、Tool Calling Loop 与原生共存

### 修复实现
- **协议解析状态机** [prompt_tool.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/prompt_tool.rs)：
  - 在 `Outside` 状态追踪 Markdown 代码围栏（`` ``` `` / `~~~`），防止将代码示例中的标记误解析为真实工具调用；
  - 实现 JSON 字符串感知的结束符搜索 (`find_terminator_outside_strings`)，避免参数内含定界文本被提前截断；
  - 新增 `DiscardingOversizedEnvelope` 状态对超大异常信封丢弃至定界符而不泄漏原始 JSON；
  - 新增 `neutralize_json_sentinels` / `neutralize_plain_sentinels`，在回传结果前中和潜在注入哨兵；
  - 新增 4 项边界测试（`ignores_envelopes_inside_markdown_code_fences`、`terminator_inside_json_string_does_not_end_envelope_prematurely`、`oversized_envelope_discards_until_terminator_without_leaking_json`、`format_tool_result_neutralizes_injected_sentinels`）。
- **多轮执行循环** [tool_loop.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/tool_loop.rs) & [capability_bridge.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/capability_bridge.rs)：
  - 上限 `MAX_TOOL_TURNS = 10`；
  - 完整原生工具共存识别 `has_client_native_tools`（覆盖 OpenAI Chat Completions `tools`/`functions`/`tool_choice`/`function_call`、Responses API 及 Anthropic Messages `tools`）；
  - 字节级 UTF-8 SSE 行缓冲与 `event:` 帧解析，结合 `SiteSessionState` 与 `SiteAdapter` 完成编码、错误透出与结束帧；
  - 同循环内基于 `call_id` 幂等去重缓存，并在同一失败调用连续无进展重试时主动中止；
  - 通过 `watch` 通道传播客户端断连取消：`tokio::pin!(fut)` 配合 250ms 优雅排空窗，让下游 `McpClient` 能把 `notifications/cancelled` 发往后端服务后再退出；
  - 每轮切换前重检 `is_traffic_normal()`，一旦切入直通/绕过模式立即停止注入与工具调度。

### 验证结果
- `UNIT_VERIFIED`：`tool_loop::tests::{skips_native_tools_and_deepseek_pow_requests_honestly, sse_streaming_tool_loop_executes_real_tool_and_strips_envelope, split_multibyte_cjk_utf8_across_sse_chunks_stays_intact, duplicate_call_id_executes_once_and_no_progress_stops_repeated_failure, client_disconnect_cancels_inflight_tool_execution_and_stops_loop, deepseek_native_sse_thinking_and_parent_message_id_work_end_to_end, native_function_calling_coexistence_openai_chat_responses_and_anthropic}`；`prompt_tool::tests::*`。
- `INTEGRATION_VERIFIED`：`control_api::gateway_capability_tool_loop_executes_real_tools_and_respects_traffic_mode`。

---

## 7. P1-3：Browser `SiteAdapter` 与真实 `chat.deepseek.com` 探测

### 修复实现
- [site_adapter/mod.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/site_adapter/mod.rs)：重构 `SiteAdapter` trait，新增 `SiteSessionState`、`SiteSseFrame` 与有状态 `parse_sse_frame` / `encode_sse_text_frame` / `encode_sse_error_frame` / `encode_sse_done_frame`。
- [site_adapter/deepseek_web.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/site_adapter/deepseek_web.rs)：实现 `DeepSeekWebAdapter`，原生支持 DeepSeek `thinking` / `parent_message_id` 状态追踪与 PoW/挑战包识别（遇到 PoW/挑战特征 Fail-Closed 退回 passthrough，绝不尝试破解）。
- [site_adapter/known_sites.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/site_adapter/known_sites.rs)：拆分为明确的 `AnthropicMessagesAdapter` 与 `OpenAiCompatAdapter`。
- [policy.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/policy.rs) & [mitm.rs](file:///Volumes/data/git/qioqio/crates/qioqio-gateway/src/mitm.rs)：在 `NormalRouting` 下对已授权 Web Agent 域名支持 `PolicyPlane` 授权 MITM 晋升，`mitm.rs` 补充 fast-path 判定与 `origin_host` 透传；前端 [AgentDialog.tsx](file:///Volumes/data/git/qioqio/app/src/components/agents/AgentDialog.tsx) 保持诚实适配徽章。

### 真实线上网页探测结果 (`BLOCKED / AUTH_REQUIRED`)
- 通过内置 `browser` subagent 访问真实 `https://chat.deepseek.com`：
  - 目标页面立即重定向至登录墙 `https://chat.deepseek.com/sign_in`（手机号+86/密码/Apple/微信扫码认证）；
  - 按安全准则未输入或绕过任何用户凭证，按 `BLOCKED / AUTH_REQUIRED` 停机并保留 host 验证截图证据：
  - 截图证据：[final_step_2.png](file:///Users/jay/.gemini/antigravity/brain/2dc6a1d5-92c5-4498-91a0-c894a3b456c0/browser_evidence/3e4f0fe9-a750-49d0-b045-eb0213f1a70c/final_step_2.png)。
- DeepSeek 请求注入、SSE 思考链 + `parent_message_id` 多轮解析与 PoW Fail-Closed 保护已通过单元与本地协议回放验证 (`UNIT_VERIFIED`)，真实线上已登录对话增强在未登录环境下 `BLOCKED`。

---

## 8. P1-4：MCP Client/Server/CLI 加固、去重修正与真实客户端验收

### 核心修复
1. **能力去重与跨配置解析** ([capabilities.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/capabilities.rs))：
   - 在 `DiscoveredMcpRecord` 新增内部脱敏比对哈希 `#[serde(default, skip_serializing)] pub equivalence_hash: String`（绝不序列化输出至 API/磁盘）；
   - 提取共享 `parse_codex_toml_raw_map` 支持 `[mcp_servers.<name>.env]`、`.http_headers`、`.headers` 与 inline table；
   - 修复 `analyze_mcp_conflicts` 使用未脱敏 `equivalence_hash` 判断同目标冲突；
   - 修复 `scan_pi` 此前因过早 `seen_skill_names` 跳过导致的漏扫描，改为按 `canonical_path` 去重。
2. **QioQio MCP Server 安全与实时通知** ([mcp_server.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/mcp_server.rs)、[control.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/control.rs))：
   - `initialize` 强制不可变 `(agent_id, site_domain)` session 绑定，缺失 session 返回 `400`、未知/已关闭 session 返回 `404`、header 伪造跨绑定返回 `403`；
   - 新增 `GET /api/mcp` SSE 流下发 `notifications/tools/list_changed` 与 `notifications/resources/list_changed`（订阅使用 `EventBus::subscribe_background()`）；
   - `client_snippets` 统一带上 `--agent <client>`。
3. **MCP Client 传输与隔离加固** ([mcp_client.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/mcp_client.rs))：
   - `StdioTransport` 启动子进程使用 `.env_clear()` 并仅注入安全基线环境变量及该 Server 显式配置 env；
   - `LegacySseTransport` 使用无总超时限制的专用 `sse_http_client` 并校验 POST HTTP 状态码；
   - `StreamableHttpTransport` 支持 `MCP-Protocol-Version`、有界响应体读取、多行 SSE `data:` 与 `list_changed` 转发；
   - 提取 `fetch_paginated_items` 统一分页拉取 `tools`/`resources`/`prompts`；
   - Project-before-Global 外部配置解析（覆盖 Claude/Codex TOML/Pi/Cursor/Desktop，严格只读）；
   - `PendingRequestDropGuard` 与取消帧 `notifications/cancelled`，以及 `refresh_server` 重连前再审权限。
4. **CLI 端口发现修复** ([paths.rs](file:///Volumes/data/git/qioqio/crates/qioqio-cli/src/paths.rs) & [mcp.rs](file:///Volumes/data/git/qioqio/crates/qioqio-cli/src/mcp.rs))：
   - 修复实测 E2E 暴露的真实缺陷：`resolve_target` 此前忽略 `<home>/runtime/router/state/runtime-ports.json` 直接读取 `config.json`，导致连接临时端口隔离 Daemon 时误打向宿主机 `18082` 返回 HTTP `401`。现优先读取 `runtime-ports.json` 中的 `control` 端口。
   - 修复 `mcp.rs` 与 `control_api.rs` 中 TCP mock 单次 `read` 的测试片断竞态。

### 隔离真实二进制与第三方客户端 E2E 实测（最后编辑后重跑）

使用隔离临时 `$QIOQIO_HOME`、`CLAUDE_CONFIG_DIR`、`CODEX_HOME` 运行真实 `qioqio-daemon`、`qioqio-cli`、`claude` (`2.1.311`) 与 `codex` (`0.171.0`)：

| 验证目标 | 实测结果 | 等级 |
| --- | --- | --- |
| `qioqio-daemon --ephemeral-ports` + `qioqio-cli --home <tmp> mcp serve --agent claude-code` | `initialize` 成功；`tools/list` 返回全部 10 个工具（含 4 个 `[requires approval]` 标注工具）；`tools/call qioqio.skills.search` 发现隔离 `.claude/skills/runbook-check`；`tools/call qioqio.runtime.status` 在无审批 UI 在线时返回 `isError: true` (`approval_required: no interactive approval client online for Ask capability`) | `BINARY_E2E_VERIFIED` |
| 真实 Claude Code (`claude 2.1.311`, 隔离 `CLAUDE_CONFIG_DIR`) | `claude mcp list` exit 0，实时连接并返回 `qioqio: ... mcp serve --agent claude-code - ✔ Connected`；`claude -p` 因隔离目录无账号认证返回 `Not logged in · Please run /login` (exit 1) | MCP 握手 `REAL_CLIENT_VERIFIED` / LLM 回合 `BLOCKED` |
| 真实 Codex (`codex 0.171.0`, 隔离 `CODEX_HOME`) | `codex mcp list` & `codex mcp get qioqio` exit 0 完整识别配置；`codex exec` 因未登录/离线后端报错 `failed to connect to Responses WebSocket` 并超时 | CLI/配置接纳 `REAL_CLIENT_VERIFIED` / LLM 回合 `BLOCKED` |
| 宿主机 Dotfiles 不变性核验 | 对比 `~/.claude.json`、`~/.claude/settings.json`、`~/.codex/config.toml`、`~/Library/Application Support/QioQio/config.json` 与测试前完全一致 (`HOST_DOTFILES_IDENTICAL: True`) | `BINARY_E2E_VERIFIED` |

---

## 9. 生产运行态故障发现与根治：macOS TCC 启动死锁

### 故障现场（真机 LaunchAgent 升级捕获）
在 Step 8 首次执行 `./packaging/install-daemon.sh --apply --upgrade` 升级 `com.qioqio.daemon` 时：
- 新二进制（PID `27440`）虽已绑定 `127.0.0.1:18080/18081/18082`，但卡死在 `/api/health` accept 循环之前的同步启动阶段（峰值内存达 `296.3M`）。
- 通过 `sample 27440 1`、`lsof -p 27440` 与 `/usr/bin/log show` 协同诊断定位精确根因：
  1. 宿主机真实 `~/.claude/skills/cc-codex-collaborate` 是指向 `/Users/jay/Downloads/cc-codex-collaborate/skills/cc-codex-collaborate` 的软链接；
  2. 重新构建覆盖 `~/.local/share/qioqio/bin/qioqio-daemon` 后，二进制的 ad-hoc `cdhash` 变化，导致 `tccd` 日志报告 `Failed to match existing code requirement ... kTCCServiceSystemPolicyDownloadsFolder` 与 `AUTHREQ_PROMPTING`，同步调用 `fs::read`/`fs::metadata` 跟随软链触发内核/`sandboxd` 在后台 LaunchAgent 会话下永久阻塞；
  3. 同时 `scan_skill_package_assets` 原先用 `fs::read()` 整文件读入内存计算 SHA-256（扫描 18.5 MiB 可执行文件导致峰值 RSS 飙升），且 `collect_package_subdir` 缺乏目录环路防护。

### 根治措施
1. **词法级 macOS TCC 受保护目录软链守卫** ([capabilities.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/capabilities.rs))：
   - 新增 `normalize_lexical`、`tcc_protected_roots`（`Desktop`、`Documents`、`Downloads`、`Library/Mobile Documents`，兼容规范与未规范化家目录及环境变量）、`symlink_targets_tcc_dir` 与 `is_symlink_to_macos_tcc_folder`（仅使用 `lstat` + `readlink` 最多 8 跳词法跟踪，绝不向目标调用 `stat`/`open`；支持 `QIOQIO_ALLOW_TCC_SYMLINK_SCAN=1` 显式放行）；
   - 保护 `scan_skills_dir`、`scan_skill_package_assets`、`collect_package_subdir`、`build_capability_snapshot`、`scan_claude_code`、`scan_pi`、`scan_codex` 及 [supervisor.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/supervisor.rs) 的 `hash_path_metadata`。
2. **包资源循环防护与流式哈希** ([capabilities.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/capabilities.rs))：
   - 新增 16 KiB 栈缓冲流式 `hash_file_streaming` 替代 `fs::read()`；
   - `collect_package_subdir` 增加 `visited_dirs` 规范路径集合防软链环死循环。
3. **启动顺序与非阻塞容错** ([supervisor.rs](file:///Volumes/data/git/qioqio/crates/qioqio-daemon/src/supervisor.rs))：
   - `start_runtime` 先执行 `startup_recover`，再将 `scan_local_agents()` + `scan_capabilities()` 放入 `tokio::task::spawn_blocking` 并设定 3s 超时（超时打 `startup_scan_deferred` 警告而不阻断 Daemon 监听与 Control API 就绪）。
4. **回归测试**：
   - `capabilities::tests::symlink_targets_tcc_dir_detects_downloads_desktop_documents_and_allows_safe_links`
   - `capabilities::tests::collect_package_subdir_handles_symlink_cycle_without_looping`
   - `supervisor::capability_watch_tests::fingerprint_handles_downloads_symlink_without_target_stat`

---

## 10. 8 路径 Release 性能与兼容性回归基准

在**最后一次代码编辑后**编译的真实 `target/release/qioqio-daemon` 上运行 [step8_perf_bench.py](file:///Users/jay/.gemini/antigravity/brain/2dc6a1d5-92c5-4498-91a0-c894a3b456c0/scratch/step8_perf_bench.py)（每路径 25 次独立冷 TCP 连接迭代，真实 本地 HTTP / HTTPS-MITM / SSE 上游）：

| Path | 场景说明 | p50 (ms) | Mean (ms) | p95 (ms) | Min / Max (ms) | 兼容性 / 语义断言 |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| 1 | `direct_baseline`（直连本地上游，无代理） | 0.226 | 0.251 | 0.355 | 0.177 / 0.669 | 基准响应完整一致 |
| 2 | `proxy_plain_passthrough`（普通 HTTP 代理直通） | 3.987 | 4.230 | 5.170 | 3.398 / 6.839 | 响应体字节级一致 |
| 3 | `global_full_bypass`（HTTPS Tunnel 全绕过） | 4.107 | 4.480 | 5.863 | 3.844 / 8.254 | 上游收到 0 条能力注入 Preamble |
| 4 | `global_llm_passthrough`（全局 LLM 直通） | 14.103 | 14.669 | 17.081 | 12.897 / 17.833 | 上游收到 0 条 Preamble，兼容透传 |
| 5 | `normal_non_llm_observe`（正常路由非 LLM 请求） | 5.557 | 6.303 | 10.111 | 4.757 / 11.618 | 非 LLM 流量完整观测无干扰 |
| 6 | `normal_llm_keep`（正常路由 + 未改写 LLM keep） | 15.012 | 14.836 | 16.118 | 10.162 / 16.154 | 上游收到 0 条 Preamble |
| 7 | `normal_cap_disabled_fastpath`（路由已激活，所有能力全局禁用） | 14.993 | 15.203 | 16.145 | 13.967 / 18.908 | 上游收到 0 条 Preamble；较 Path 6 仅 +0.367ms mean（-0.019ms p50） |
| 8 | `normal_cap_enabled_sse_tool_loop`（2 轮真实 SSE + 执行 `qioqio.tools.search`） | 21.928 | 20.717 | 24.113 | 14.970 / 25.123 | 完整剥离工具调用信封，正确回流最终文本且无泄漏 |

---

## 11. 全量 CI 与打包门禁验证结果（最后编辑后实测）

所有门禁严格顺序执行于最后一次代码修改后（`CARGO_HOME=/Volumes/data/cargo_home CARGO_INCREMENTAL=0 RUSTC_WRAPPER= --offline`）：

| 门禁命令 | 结果 | 实测计数 / 输出 |
| --- | --- | --- |
| `cargo fmt --all -- --check` | PASS (exit 0) | 零格式差异 |
| `cargo clippy --workspace --all-targets --offline -- -D warnings` | PASS (exit 0) | 零 warning / 零 error（`unsafe_code = "forbid"`, `unused_must_use = "deny"`） |
| `cargo test --workspace --offline` | PASS (exit 0) | **816 passed, 0 failed, 3 ignored**：`qioqio-app` 22, `qioqio-capture` 25(+1 ignored `manual_real_machine_probe`), `qioqio-cli` 18 (10+8), `qioqio-contract` 36, `qioqio-core` 3, `qioqio-daemon` 218 (132+1+47+2+2+3+2+2+5+7+11+4), `qioqio-gateway` 261 (170+12+31+3+1+3+6+26+5+4), `qioqio-platform` 126 (92+34, +2 ignored), `qioqio-policy` 107 (81+13+13) |
| `cargo test -p qioqio-capture --features mitmproxy-native --offline` | PASS (exit 0) | **35 passed, 0 failed, 1 ignored** (`manual_real_machine_probe`) |
| `cd app && bun test && pnpm run build` | PASS (exit 0) | **54 passed, 0 failed** across 13 files (`244 expect()`); `tsc && vite build` clean (3.71s) |
| `./packaging/tests/uninstall-drill.sh` | PASS (exit 0) | **PASS=59 FAIL=0** |

---

## 12. 真实 Release Daemon 安全升级与 macOS `QioQio.app` GUI 验收

### Release LaunchAgent 安全升级
- 升级前后均核验宿主机 `scutil --proxy`：**完全保持 `127.0.0.1:7890` (`HTTP/HTTPS/SOCKS`) 字节级不变**，不触碰 `config.json`、`settings.json`、`config/`、`runtime/` 与 Keychain。
- 执行 `./packaging/install-daemon.sh --apply --build --upgrade` (exit 0)：
  - 源码产物 `/Volumes/data/git/qioqio/target/release/qioqio-daemon` 与已安装 `/Users/jay/.local/share/qioqio/bin/qioqio-daemon` 版本均报告 `0.1.0+e7d5f3d026f5.release (api-rev 13)`；
  - 双边 SHA-256 完全一致：`9c4cb47447c357f545e61fd62b8628ac3564cc356f46c8971c971a6a1333dbc5`；
  - LaunchAgent PID `30748` 于 `<1s` 完成启动并打印 `ready`，`curl http://127.0.0.1:18082/api/health` 返回 `status: "ok"`、`phase: "services_only"`，`RSS` 稳定于 `22,736 KiB`（~22.2 MiB，较阻塞前的 `296.3 MiB` 下降 >92%）；
  - 只读查询 `GET /api/capabilities/snapshot` 确认真实外部能力加载成功：`qioqio` (1 Skill), `claude-code` (55 Skills, 11 MCP), `pi` (49 Skills), `codex` (17 Skills, 1 MCP)，共 `122 Skills`、`12 MCP Servers`、`10 Tools`，且正确跳过指向 `~/Downloads/...` 的 `cc-codex-collaborate` 软链（`has_cc_codex_collaborate: False`）。

### macOS `QioQio.app` 打包与实景 GUI 验收
- 离线执行 `./packaging/build-app.sh` (exit 0)，生成 `/Volumes/data/git/qioqio/target/pack/qioqio-unsigned-dev-aarch64-apple-darwin-20261125-041845/QioQio.app` (9.42 MiB)；`verify-bundle.sh` 全部红线检查通过。
- 通过 `open -n` 启动该 bundle 进程（PID `33738`），使用 `screencapture -x -l` 抓图并逐张通过图像视觉查看确认：
  - **Agents 主视图 & 侧边栏**：[gui_main_initial.png](file:///Users/jay/.gemini/antigravity/brain/2dc6a1d5-92c5-4498-91a0-c894a3b456c0/gui_main_initial.png)、[gui_agents_sidebar.png](file:///Users/jay/.gemini/antigravity/brain/2dc6a1d5-92c5-4498-91a0-c894a3b456c0/gui_agents_sidebar.png) — 与新 Daemon 正常握手，无版本不兼容提示，展示 `全部 · 7 / CLI · 5 / 桌面端 · 2 / Web · 0` 及 `+ 添加 Agent`。 (`REAL_GUI_VERIFIED`)
  - **原生 Menu Bar Popover**：[gui_menubar.png](file:///Users/jay/.gemini/antigravity/brain/2dc6a1d5-92c5-4498-91a0-c894a3b456c0/gui_menubar.png) — 清晰渲染 `运行中 · 网络正常`、`系统代理接管` 开关及独立 `正常路由 / LLM 直通 / 完全绕过` 全局流量模式切换。 (`REAL_GUI_VERIFIED`)
  - **能力中心概览**：[gui_capabilities.png](file:///Users/jay/.gemini/antigravity/brain/2dc6a1d5-92c5-4498-91a0-c894a3b456c0/gui_capabilities.png) — 实景渲染 `rev v2`、`65/122` 可调用 Skills、`10/10` 可执行 Tools、`12/12` MCP Servers、2 组冲突与实时增量变更时间线。 (`REAL_GUI_VERIFIED`)
  - **Tools 清单与 Schema**：[gui_capabilities_tools.png](file:///Users/jay/.gemini/antigravity/brain/2dc6a1d5-92c5-4498-91a0-c894a3b456c0/gui_capabilities_tools.png) — 展示 10 个已注册 Tool（如 `qioqio.capabilities.list`、`qioqio.skills.search/describe/load`）及 `</> Schema 与运行测试` 入口与默认 `Ask` 提示策略。 (`REAL_GUI_VERIFIED`)
  - **MCP Servers 视图**：[gui_capabilities_mcp.png](file:///Users/jay/.gemini/antigravity/brain/2dc6a1d5-92c5-4498-91a0-c894a3b456c0/gui_capabilities_mcp.png) — 明确区分外部只读配置、仅键名约束及未授权前的禁用状态（`授权`开关未开时「连接并拉取工具」保持禁用）。 (`REAL_GUI_VERIFIED`)
  - **五层使用策略 (`PoliciesView`)**：[gui_capabilities_policies.png](file:///Users/jay/.gemini/antigravity/brain/2dc6a1d5-92c5-4498-91a0-c894a3b456c0/gui_capabilities_policies.png) — 清晰渲染全局 Skills (`Allow`) / Tools (`Ask`) / MCP (`Allow`) 下拉控件与 Fail-Closed 安全提示文案。 (`REAL_GUI_VERIFIED`)
- 验收完毕后仅退出本次拉起的测试实例 PID `33738`；复检实机 LaunchAgent Daemon (`30748`) 健康运行且 `scutil --proxy` 保持 `127.0.0.1:7890` 未受任何影响。

---

## 13. 遗留限制与外部阻塞项

1. **第三方已登录账号环境下的端到端 AI 会话** (`BLOCKED`)：
   - `https://chat.deepseek.com` 在当前浏览环境中停留在登录页，无法验证已登录态真实网页多轮 Ask/Tool 调用；
   - 隔离 `CLAUDE_CONFIG_DIR` / `CODEX_HOME` 下 `claude -p` 与 `codex exec` 无云端认证凭证，仅验证了真实的 CLI MCP 配置与 live `stdio` 握手/工具目录发现，尚未产生云端 LLM 推理往返。
2. **TCC 跳过目录的权衡** (`PARTIAL`)：
   - 当用户把 `~/.claude/skills/<name>` 软链到 macOS TCC 受保护目录（如 `~/Downloads`）且运行非签名/ad-hoc 重签名的后台 LaunchAgent 时，默认安全跳过以避免 TCC 内核阻塞；若用户显式为二进制授予对应隐私权限，可设置 `QIOQIO_ALLOW_TCC_SYMLINK_SCAN=1` 放行。
3. **跨界面实时 Ask 审批弹窗人工点击** (`PARTIAL`)：
   - 已通过 `control_api.rs` 与 `approvals.rs` 完整集成验证「请求阻塞 -> UI 决策 Allow/Deny/UpdatePolicy -> 放行执行/撤销」，但在真机 `.app` 界面尚未开展人工点击单次弹窗的端到端演示。
4. **未提交暂存区**：遵循协作约束，所有改动均保留在工作区供审阅，未执行 `git commit` 或 `git push`。
