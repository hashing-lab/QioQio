# 实验性功能说明：BabelTele Context Optimizer

> [!WARNING]
> 本模块为**实验性上下文优化功能**，默认在所有 Agent 上均为 **OFF（关闭）**。开启任何非 `off` 模式前，应理解其仅作为现有 Rust Gateway 内的独立请求/响应上下文处理层运行，不改变路由、代理、TLS/MITM 握手或故障恢复逻辑，且绝不修改主任务模型自身的推理/思考配置（`thinking` / `reasoning`）。

---

## 1. 设计目标与架构边界

`BabelTele Context Optimizer` 以增量模块 `qioqio_gateway::babeltele` 的形式集成在现有 `qioqio-gateway`（[lib.rs](../crates/qioqio-gateway/src/lib.rs) 与 [mitm.rs](../crates/qioqio-gateway/src/mitm.rs)）中，遵循以下边界约束：

- **纯 Rust 网关内实现**：不引入 Python 运行时、mitmproxy 或独立请求调度器/Agent Runtime；所有辅助调用复用现有 `forward_request` 与 `UpstreamTls`。
- **不侵入策略与传输层**：不改动 TLS 握手、JA3/JA4、UDP/QUIC、MITM 证书签发、bypass/passthrough 规则、模型路由、Keychain 注入与故障转移逻辑；`route` / `keep` 判定与目标改写均在进入 `BabelTeleContextOptimizer` 之前完成。
- **不篡改主模型推理参数**：`Compressor` 与 `Decoder` 均只修改自身内部辅助请求的推理配置（默认关闭深度思考），主任务请求的 `thinking` / `reasoning_effort` / `reasoning` 字段始终保持客户端原样。
- **仅作用于发往上游客体的请求副本**：原始客户端请求体、本地 `RequestStore` 抓包（`RequestCapture.body` 仍记录客户端原始正文）、以及 Agent 本地会话历史均不被修改。
- **在途请求隔离**：`mitm.rs` 在每条请求进入阶段通过 `optimizer.mode_for(identity)` 与 `optimizer.options()` 一次性快照配置；运行时通过控制面切换 Agent 模式或后端引擎只影响后续新建请求，绝不在中途改变正在执行的请求。

### 处理链路

```text
AI Client
  |
  v
Frontend -> MITM Request Parser & PolicyPlane (route / keep) -> Model/Provider Rewrite
  |
  v
BabelTeleContextOptimizer (crates/qioqio-gateway/src/babeltele/)
  |-- Off     : 原样透传，不附加 BabelTele 元数据
  |-- Observe : 执行本地规则与边界扫描（不发起付费 LLM 调用），向上游发送 100% 原文
  |-- Direct  : Mode A (Deterministic 或 LLM Compressor) — 压缩可压缩历史段落
  |             -> 校验 net_saved > 0（扣除协议说明开销）与安全注记插槽 -> 否则整体回滚透传原文
  |-- Decoder : Mode B — 仅在发生有效输入压缩且 net_saved > 0 且存在安全插槽时激活；
  |             否则整体回滚并不做全流缓冲，直接透传原生流；激活时缓冲 2xx 非压缩响应
  |             -> 仅对含 #BT 可见文本经直连 BT-Decoder（默认关闭思考）还原 -> 重建原生 JSON/SSE
  v
Existing Upstream Forwarder -> Existing Response Tap / FlowRecord
```

---

## 2. 模块组成与核心机制

| 模块 | 职责 |
| :--- | :--- |
| [mod.rs](../crates/qioqio-gateway/src/babeltele/mod.rs) | 持有按 Agent 映射表 `RwLock<BTreeMap<String, BabelTeleMode>>`、全局 `RwLock<BabelTeleOptions>`（`compression_backend`、`llm_min_segment_tokens`、`compressor_model`、`decoder_model`）、共享有界 `Arc<BabelTeleCache>` 及可选测试 `compressor_override` / `decoder_override`。 |
| [compiler.rs](../crates/qioqio-gateway/src/babeltele/compiler.rs) | 确定性中英双语（`zh-CN` / `en-US`）BabelTele 编译器、CommonMark 围栏（```` ``` ````+ / `~~~`+ / 嵌套 / 缩进 / 未闭合）与多反引号行内代码扫描器、疑似代码与压缩单行代码全放行保护（JS/TS/Rust/Python/CSS/HTML/SQL/Shell/YAML/TOML/JSONL/Diff/Stacktrace）、`estimate_tokens` 本地 BPE 估算器、`bt-rust-v3` 规则集与 fail-closed Hard Anchor Lock。 |
| [compressor.rs](../crates/qioqio-gateway/src/babeltele/compressor.rs) | 可选 **BT-Core LLM Semantic Compressor**（默认关闭，仅在 `compressionBackend = "llm"` 且片段估算达到 `llmMinSegmentTokens` 默认 `2000` 时触发）；复用 `decoder::invoke_direct_llm`（`temperature = 0`、默认关闭深度思考、`30s` 超时、输出限长与环路守卫），支持超时/异常/格式错误/Hard Anchor 失败的自动原文回退。 |
| [cache.rs](../crates/qioqio-gateway/src/babeltele/cache.rs) | 有界本地 LRU 缓存（默认上限 `1024` 条），缓存键纳入文本 `SHA-256`、`compiler_version`、`compression_backend`、`compression_prompt_version`、`compressor_model_id`、`compressor_config_version`、`reasoning_setting`、`reader_model_compat` 与 `policy_version` 9 个维度；拒绝缓存含凭据或瞬时错误段。 |
| [protocol.rs](../crates/qioqio-gateway/src/babeltele/protocol.rs) | 适配 `AnthropicMessages`、`OpenAiChat` 与 `OpenAiResponses` 的同步规则与异步 LLM 压缩流水线；强制要求「实际压缩段数 > 0 且扣除协议说明 Token 后净节省 `net_estimated_saved_tokens > 0`」；实现跨三协议的安全 `inject_protocol_note()` 与 Mode B 响应重建（透传 `decoder_reasoning_status`）。 |
| [decoder.rs](../crates/qioqio-gateway/src/babeltele/decoder.rs) | 共享 `UpstreamLlmTarget` + `invoke_direct_llm` 直连客户端（防环路端口守卫、HTTP 400/422 自动退化重试、基于真实返回体与 `usage` 的 Reasoning-OFF 状态审计：`disabled_param` / `non_reasoning_model` / `unsupported_fallback_default` / `ignored_still_thinking`）、基于 CommonMark 状态机的围栏代码块 `__BT_CODE_BLOCK_N__` 隔离还原与显式 502 失败保护。 |

---

## 3. 第二轮核心修复与机制升级

### 3.1 修复无有效输入压缩时误触发 Mode B
- 第一轮 `protocol.rs` 存在 `stats.compressed_segments > 0 || !has_cache_boundary` 判断，导致无缓存边界但也没有任何输入段被压缩的单轮/短对话请求仍注入 `Mode B` 协议并全流缓冲 SSE。
- 第二轮要求同时满足：
  1. `stats.compressed_segments > 0`；
  2. `net_estimated_saved_tokens = original_estimated_tokens - compressed_estimated_tokens - protocol_note_estimated_tokens > 0`；
  3. `inject_protocol_note()` 找到协议合法且语义安全的插入位置。
- 不满足任一条件时，**完整放弃本次请求改写**（`effective_mode = "skipped"`、`modified_body = None`、`decoder_eligible = false`、`decoder_reason = no_effective_compression / cache_boundary / insufficient_net_savings / no_safe_note_slot`），不注入 `#BT` 说明，也不强制 `Accept-Encoding: identity` 或响应全流缓冲。

### 3.2 修复 Prompt Cache 边界后的协议说明安全插入
`protocol.rs::inject_protocol_note()` 已按三类 API 协议收敛为严格白名单插入规则，找不到安全位置时整体回滚请求改写：
- **通用铁律**：绝不修改 `tool` / `tool_result` / `function_call` / `function_call_output`、`tool_use` 参数、`thinking` / `redacted_thinking` / `signature`、`assistant` 文本、原始 `system` / `developer` / `instructions`（非缓存 Anthropic Array 仅追加新 block）、Prompt Cache 保护前缀（带 `cache_control` 的 `system` 或 `0..=cache_until`），以及最新 `user` 消息原文。
- **`AnthropicMessages`**：无缓存边界时追加至非缓存 `system`；存在 `cache_control` 边界时**完全冻结 `system` 与 `messages[0..=cache_until]`**，仅在 `messages[cache_until + 1 ..]` 中查找满足「普通历史 `user` 角色 + 不含 `tool_result`/`tool_use`/`thinking`/`cache_control` + 非最新 user + 本次已被压缩」的段前置说明；若断点后仅跟随 `assistant`、`tool_result` 或最新 `user`，直接返回 `false` 并记录 `no_safe_note_slot` 回滚。
- **`OpenAiChat`**：不改写既有消息，而是跳过 `cache_until` 及其后的 `assistant` / `tool_calls` -> `tool` 工具组，在随后的安全 `user` 轮之前插入一条独立 `{"role": "system", "content": note}` 消息；若末尾仅剩 `assistant` / `tool` 而无后续 `user`，返回 `false` 回滚。
- **`OpenAiResponses`**：始终保护顶层 `instructions`，在 `input` 数组中跳过缓存前缀及 `function_call` / `function_call_output` / `reasoning` / `assistant`，仅在随后的安全 `user` 项前插入独立 `{"role": "developer", "content": note}` 项；找不到安全位置时返回 `false` 回滚。

### 3.3 Decoder 与 LLM Compressor 默认关闭深度思考（Reasoning OFF）
- 在 `decoder.rs` 抽象共享 `invoke_direct_llm`，按上游协议与模型名构造推理关闭配置，并设合理 `max_tokens` 上限（256～2048，避免简单翻译或压缩消耗大量 thinking tokens）：
  - `AnthropicMessages`：附带 `"thinking": {"type": "disabled"}`（已知纯非推理模型跳过）；
  - `OpenAiChat`：对推理型模型（`o1`/`o3`/`o4`/`gpt-5`/`deepseek-r*`/`qwq`/`glm-*thinking` 等）附带 `"reasoning_effort": "none"`；
  - `OpenAiResponses`：附带 `"reasoning": {"effort": "none"}`；
  - 若配置了 `fallback_non_reasoning_model` / `compressor_model` / `decoder_model`，由 `select_preferred_model()` 优先使用。
- **兼容性降级与诚实审计**：若上游返回 HTTP 400/422 拒绝推理开关参数，自动退回不带该参数重试一次并记录 `unsupported_fallback_default`；即使已发送关闭参数，响应审计仍检查返回值是否包含 `thinking` / `redacted_thinking` 块、`reasoning_content` / `reasoning` 字段、OpenAI Responses `reasoning` item 或 `reasoning_tokens > 0`，若发现模型仍思考则诚实标记为 `ignored_still_thinking`。

### 3.4 可选 LLM BabelTele Compressor（`deterministic` | `llm`）
- 默认保持 `compressionBackend = "deterministic"`（零额外 LLM 成本与毫秒级编译）。
- 切为 `"llm"` 时，只对非 `Observe` 请求中「非代码、非凭据、非结构化 JSON、非受保护角色且本地估算 `>= llmMinSegmentTokens`（默认 `2000`）」的历史自然语言段调用 `UpstreamCompressorTransport`：
  - 使用白皮书 BT-Core 语义压缩提示词，保留全部数字、单位、路径、标识符、HTTP 方法/状态码、因果与分支；
  - 输出经 `#BT ` 规范化后强制通过 `verify_hard_anchors`（任意硬锚点、否定词或条件算子丢失即触发 `anchor_fallback` 回退原文），并校验本地压缩后估算 Token 确实下降；
  - `timeout`（30s）、上游 5xx 或解析异常均自动记录原因并回退原文，绝不阻塞或破坏主请求。

---

## 4. 契约、Control API 与 UI 更新

- **契约 DTO**（[api.rs](../crates/qioqio-contract/src/api.rs)）：
  - 新增 `BabelTeleCompressionBackend`（`deterministic` | `llm`）与 `BabelTeleOptions`（`compressionBackend`、`llmMinSegmentTokens` 默认 `2000`、`compressorModel`、`decoderModel`）；
  - `BabelTeleMetrics` 新增 `compressionBackend`、`protocolNoteEstimatedTokens`、`netEstimatedSavedTokens`、`compressorExecuted`、`compressorCalls`、`compressorStatus`、`compressorReasoningStatus`、`compressorTokensIn`、`compressorTokensOut`、`compressorUsageQuality`、`compressorDurationMs`、`compressorCostEstimate`、`decoderReasoningStatus`，并全部通过 `FlowRecord` 禁用字段脱敏单测（不含正文字段与凭据字段）。
- **持久化与接口**（[settings.rs](../crates/qioqio-daemon/src/settings.rs)、[control.rs](../crates/qioqio-daemon/src/control.rs)）：
  - `settings.json`（权限 `0600`）向后兼容持久化 `babelTeleOptions`；`GET`/`PATCH /api/experimental/babeltele` 与 `GET`/`PATCH /api/settings` 均可读取并实时同步到运行中 Gateway。
- **React UI**（[Settings.tsx](../app/src/pages/Settings.tsx)、[RequestDrawer.tsx](../app/src/components/requests/RequestDrawer.tsx)）：
  - 高级设置页增加「BabelTele 压缩引擎」下拉框（`Deterministic（规则）` / `LLM（BT-Core）`）；
  - 请求抽屉 Usage 面板新增压缩引擎标识、协议说明 Token 开销、净节省 Token、Compressor 状态/调用数/Reasoning 状态/额外用量/成本，以及 Decoder 的真实推理状态展示。

---

## 5. 测试验证覆盖

- 单元测试（`compiler.rs` / `cache.rs` / `decoder.rs` / `compressor.rs` / `protocol.rs` / `flow.rs` / `api.rs`）：覆盖无有效压缩跳过 Mode B、`net_saved <= 0` 回滚、Anthropic/OpenAI Chat/OpenAI Responses 三协议缓存断点后跟随 `Assistant`/`Tool`/`User` 处理、LLM Compressor 成功/缓存命中/超时回退/错误回退/Hard Anchor 回退/`Observe` 不发起付费调用、Reasoning-OFF 协议参数适配与 `400/422` 降级与 `ignored_still_thinking` 检出。
- Gateway 端到端集成测试（[babeltele_gateway.rs](../crates/qioqio-gateway/tests/babeltele_gateway.rs)）：共 12 项全部通过（含闭环回环 `UpstreamCompressorTransport`、`UpstreamDecoderTransport`、SSE 与 `thinking`/`signature` 重建、防环路守卫及零压缩跳过）。
- Daemon Control API 集成测试（[control_api.rs](../crates/qioqio-daemon/tests/control_api.rs)）：验证 `/api/experimental/babeltele` 与 `/api/settings` 对 `babelTeleAgents` 及 `babelTeleOptions` 的持久化与运行时同步。
