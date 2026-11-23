# Stage 06：Gateway Middleware 与 Hooks 扩展机制完成报告

## 1. 阶段目标与概念边界

本阶段在不引入自建 Tool Calling Runtime / Agent Runtime、不污染 Routing Strategy 候选排序语义、不破坏流式响应无缓冲透传、且绝不削弱 TLS/Keychain/System Proxy 安全边界的前提下，建立了 **可组合、确定性顺序、故障隔离的 Gateway Middleware Pipeline 与 Lifecycle HookBus**。

## 2. 核心架构与文件变更

### 2.1 契约模型 (`crates/qioqio-contract/src/api.rs`)
- 新增 Stage 06强类型契约：
  - `MiddlewareKind`：`param_transform`、`model_alias`、`header_normalize`、`system_prompt_inject`、`history_trim`、`sensitive_redact`、`response_header_fix`；
  - `MiddlewarePhase`：`request` | `response_headers`；
  - `MiddlewareErrorPolicy`：`fail_open` | `fail_closed`；
  - `MiddlewareStatus`：`applied` | `skipped` | `timed_out` | `error_fail_open` | `error_fail_closed` | `blocked_security`；
  - `MiddlewareSpec`、`MiddlewareTraceEntry`、`MiddlewarePreviewResult`；
  - `GatewayHookEvent`（覆盖真实生命周期节点：`request_received`、`request_normalized`、`request_before_route`、`request_after_route`、`upstream_before_send`、`upstream_headers`、`upstream_chunk`、`response_completed`、`request_failed`、`request_cancelled`）、`HookMode`（`async` | `sync`）、`HookKind`（`runtime_event_bridge`、`metrics_counter`、`audit_log`、`local_webhook`）、`GatewayHookSpec`、`HookDeliveryRecord`。
- 扩展 `RequestLog::middleware_trace`，通过 `FlowRecord.middleware_trace -> flow_to_request_log_with_attribution` 全链路透传至 Control API，并增加 `stage06_middleware_hooks_dto_serde_roundtrip` 单测。

### 2.2 Gateway Middleware 管道与 HookBus (`crates/qioqio-gateway/src/{middleware.rs,hooks.rs,flow.rs,tap.rs,mitm.rs,lib.rs}`)
- **`MiddlewarePipeline`**：
  - 入口 `freeze()` 原子快照，在途请求与控制面并发变更完全隔离；无启用规则时零 JSON 解析直接快速直通；
  - 严格按 `(order, id)` 确定性顺序执行；每步均受 `tokio::time::timeout`（1–5000ms）与 `catch_unwind` 保护，`FailOpen` 自动回滚本步改写，`FailClosed` 显式阻断为 `502` 并记录完整 Trace；
  - 安全硬防线：静态校验与运行时双重拒绝修改 `authorization`、`proxy-authorization`、`x-api-key`、`x-goog-api-key`、`x-agent-router-*`、`host`、`content-length`、`transfer-encoding` 及敏感 JSON 凭据键（`BlockedSecurity`）；
  - `SystemPromptInject` 默认不自动开启，启用时仅在 Trace 中写入 `prompt_mutated:+<bytes>B sha256:<8hex>` 审计摘要，绝不泄露原始 Prompt 正文；
  - `HistoryTrim` 保留 `system` / `developer` 消息并按 OpenAI (`assistant tool_calls` + `tool`) 与 Anthropic (`assistant tool_use` + `user tool_result`) 原子配对整体裁剪；
  - `apply_response_headers` 仅在上游响应头抵达时原地修正安全响应头，绝不缓冲 SSE/chunked 响应体。
- **`HookBus`**：
  - 异步 Hook 经 `tokio::spawn` 后台隔离投递，流式路径（`TapBody::poll_frame` 的 `UpstreamChunk` 与终态事件）走零阻塞 `emit_nonblocking`；
  - 同步 Hook 受超时上限保护；`LocalWebhook` 强校验仅允许 `127.0.0.1` / `localhost` / `::1`，拒绝非 loopback 地址防外泄；
  - 近 200 条 `HookDeliveryRecord` 与各 Hook `delivered/failed/timedOut` 统计留存。

### 2.3 Daemon 持久化、Control API 与前端 (`crates/qioqio-daemon/` & `app/`)
- 新增 `ExtensionStore`（`<home>/config/{middleware,hooks}.json` 0600 原子持久化），在 `supervisor.rs` 启动期挂载至 `DaemonRuntime` 与 `MitmDeps`。
- 新增 Control API：
  - `GET/POST /api/middleware`、`PATCH/DELETE /api/middleware/{id}`、`POST /api/middleware/reorder`、`POST /api/middleware/preview`
  - `GET/POST /api/hooks`、`PATCH/DELETE /api/hooks/{id}`、`POST /api/hooks/test`
  - 变更发布 `"middleware.updated"` 与 `"hooks.updated"` SSE 通知前端。
- 前端接入：扩展 `schema.ts`、`types.ts`、`adapters.ts`、`client.ts`、`serverSync.ts`、`useQio.ts`；在 `Routing.tsx` 新增 **「中间件与 Hooks」** Tab（支持排序、开关、FailOpen/FailClosed 切换、新增配置、离线 Preview 与 Hook 测试触发），并在 `RequestDrawer.tsx` 展示单次请求的 `middlewareTrace`。

## 3. 基线性能与验证结果

- **基线开销实测**（`RUSTC_WRAPPER= cargo test -p qioqio-gateway baseline_performance_overhead_measurement --offline -- --nocapture`，1,000 次请求平均耗时）：
  - **禁用全量 Middleware（零解析直通基线）**：`0.32 µs/req`
  - **开启 4 项常见 Middleware（HeaderNormalize + ModelAlias + ParamTransform + HistoryTrim）**：`24.08 µs/req`（< 0.03 ms/req，远低于 1ms 阈值）
- **Rust Clippy 零警告门禁**：
  `RUSTC_WRAPPER= cargo clippy --workspace --all-targets --offline -- -D warnings` → **Exit 0（0 errors）**
- **Rust 全 Workspace 测试**：
  `RUSTC_WRAPPER= cargo test --workspace --offline` → **686 passed; 0 failed; 1 ignored**（其中 `qioqio-gateway` 含新增 7 项单测与 `streaming_middleware_order_hooks_and_disable_rollback` SSE 非缓冲端到端测试，`qioqio-daemon` 含 `extension_store_crud_reorder_preview_and_loopback_guard` 与 `stage06_middleware_hooks_crud_preview_and_isolation_end_to_end`）。
- **前端测试、类型检查与构建**：
  `cd /Volumes/data/git/qioqio/app && bun test && ./node_modules/.bin/tsc --noEmit && pnpm build` → **`bun test` 10 pass / 0 fail；`tsc` 0 errors；`vite build` 生产构建成功**。
