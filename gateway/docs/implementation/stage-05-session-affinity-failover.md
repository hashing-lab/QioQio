# Stage 05：Session Affinity、Failover 与健康熔断机制完成报告

## 1. 阶段目标与交付范围

本阶段在不自建 Gateway-internal Tool Calling Runtime / Hub、不破坏现有 TLS 校验与证书固定策略、不伪造真实未观测指标的前提下，围绕多 Provider 路由池落地了 **五态 Session Affinity、协议语义保真 Failover、安全重试边界、以及带半开渐进放量的三态熔断器（Circuit Breaker）**，并通过 Control API 与前端面板完整暴露控制面与可解释轨迹。

## 2. 核心架构与文件变更

### 2.1 契约模型 (`crates/qioqio-contract/src/api.rs`)
- 新增 Stage 05 强类型契约：
  - `AffinityMode`：`auto` | `session` | `turn` | `off` | `strict`；
  - `SessionKeySource`：`explicit_header` | `explicit_body` | `launch_session` | `local_derived` | `none`；
  - `FailureKind`：细分 `connect_failed`、`tls_handshake_failed`、`tls_verify_failed`、`upstream_timeout`、`response_aborted`、`partial_stream_delivered`、`http_auth_error`、`http_rate_limited`、`http_server_error`、`http_client_error`、`protocol_incompatible`、`client_cancelled`；
  - `CircuitState`：`closed` | `open` | `half_open`；
  - `FailoverPolicy`、`AttemptRecord`、`ProviderCircuitSnapshot`、`RequestAffinityInfo`。
- 扩展 `RoutingGroup`（`affinity_mode`、`failover_policy`）、`RoutingExplanation`（`affinity_mode`、`session_key_source`、`session_key_limitation`、`strict_error`、`attempts`）与 `RequestLog`（`affinity_info`、`retry_attempts`），并补充 Daemon 存储/请求组装兼容与 Serde 往返测试 `stage05_affinity_failover_dto_serde_roundtrip`。

### 2.2 策略与熔断核心 (`crates/qioqio-policy/src/{failover.rs,routing_engine.rs,lib.rs}`)
- **Session Key 诚实分级 (`resolve_session_key`)**：严格按 `explicit_header > explicit_body > launch_session > local_derived > none` 解析会话粘性键；若 Agent 未显式传递会话 ID 而退化为 `launch_session` 或 `local_derived`，如实在 `session_key_limitation` 中披露共享作用域局限，绝不假装拥有全局精确对话隔离。
- **Retry / Failover 硬安全守卫 (`classify_retry_decision`)**：
  - 一旦已向客户端交付任何字节（`bytes_delivered > 0` 或 `PartialStreamDelivered`）立即硬拒重放；
  - `ClientCancelled`、`TlsVerifyFailed`（严禁静默旁路证书校验）与 `HttpClientError`（4xx）永不重试切换；
  - `AffinityMode::Strict` 绑定目标故障时拒绝静默切流并显式报错 `strict_affinity_no_silent_switch`；
  - 非幂等请求（未开启 `allow_non_idempotent_retry`）对 5xx / 超时禁止盲目重放。
- **协议兼容性守卫 (`check_protocol_failover_compatibility`)**：严禁跨越不兼容协议语义静默转发（如 `anthropic_messages` ↔ `openai_chat` / `openai_responses` ↔ `gemini`），特别是含 Tool Calls 时强制保留结构语义。
- **三态渐进熔断器 (`CircuitBreakerRegistry`)**：按 Provider 隔离状态；`Open` 冷却期满进入 `HalfOpen` 后受 `half_open_probe_limit` 限制并发探针，并经 `25% -> 50% -> 100%` 渐进恢复回 `Closed`。
- **5 种 Affinity 模式接入 (`routing_engine.rs`)**：将 `circuit_open` / `circuit_probe_saturated` 纳入候选资格过滤，`Strict` 在粘性候选不可用时直接返回 `strict_error` 阻止静默切换。

### 2.3 Daemon 运行时与 Control API (`crates/qioqio-daemon/src/{routing.rs,control.rs,requests.rs,storage.rs}`)
- 更新 `RoutingStore`：接入 `CircuitBreakerRegistry` 与 `resolve_session_key`，抽出共享事实构建辅助 `build_candidate_facts`，新增：
  - `circuit_snapshots(now_secs)`：输出各 Provider 实时熔断快照及活跃会话粘性计数；
  - `clear_sessions(session_id)`：精确按单会话或其前缀键清理，或一键全局重置；
  - `simulate_failover(input)`：串联 `resolve_group`、`check_protocol_failover_compatibility`、`CircuitBreakerRegistry::check_access` / `record_failure` / `record_success` 与 `classify_retry_decision`，输出逐次 `AttemptRecord` 轨迹。
- 新增 3 个控制面端点：
  - `GET /api/routing/health`（支持可选 `?nowSecs=` 查询供诊断与仿真）；
  - `POST /api/routing/sessions/clear`（清理后发布 `routing.updated` SSE）；
  - `POST /api/routing/simulate-failover`（故障注入仿真并同步刷新状态）。

### 2.4 前端控制面与可观测性 (`app/src/...`)
- 补全 `schema.ts`、`types.ts`、`adapters.ts`、`client.ts`、`serverSync.ts` 与 `useQio.ts` 对 Stage 05 契约与动作（`routingCircuits`、`activeAffinitySessions`、`clearRoutingSessions`、`simulateFailover`）的支持。
- `app/src/pages/Routing.tsx`：
  - 在 `RoutingGroupsTab` 与 `AddGroupSheet` 增加 5 态 Affinity 模式选择器与 semantics 说明、完整 `FailoverPolicy` 策略配置项、候选级熔断状态徽章，以及顶部「清理会话粘性」按钮；
  - 在 `RoutingExplainTab` 与 `ExplanationSummary` 增加 Failover 故障注入触发与尝试时间线、`sessionKeySource`、`sessionKeyLimitation`、`strictError` 展示。
- `app/src/components/requests/RequestDrawer.tsx`：在请求 `routing` Tab 展示 `affinityInfo` 命中/切换及局限提示与 `retryAttempts` 逐次记录。

## 3. 验证结果（Stage 05 门禁全部通过）

- **Rust Clippy 零警告门禁**：
  `RUSTC_WRAPPER= cargo clippy --workspace --all-targets --offline -- -D warnings` → **Exit 0（0 errors）**。
- **Rust 全 Workspace 测试**：
  `RUSTC_WRAPPER= cargo test --workspace --offline` → **675 passed; 0 failed; 1 ignored**（其中 `qioqio-capture` 1 项需本机官方 `Redirector.app` 手工探针已标 `ignored`；新增含 `stage05_affinity_failover_dto_serde_roundtrip`、`stage05_clear_sessions_and_simulate_failover_half_open_recovery`、`five_affinity_modes_strict_guard_and_circuit_exclusion` 及集成测试 `stage05_affinity_failover_circuit_concurrency_cancel_end_to_end` 覆盖 5 种模式、部分流防重放、跨协议拒切、16 并发多会话零串流及在途请求取消后健康/零退出）。
- **前端测试、类型校验与生产构建**：
  `cd /Volumes/data/git/qioqio/app && bun test && ./node_modules/.bin/tsc --noEmit && pnpm build` → **`bun test` 10 pass / 0 fail；`tsc` 0 errors；`vite build` 生产构建成功**。
