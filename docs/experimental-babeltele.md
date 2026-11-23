# 实验性功能说明：BabelTele Context Optimizer

> [!WARNING]
> 本模块为**实验性上下文优化功能**，默认在所有 Agent 上均为 **OFF（关闭）**。开启任何非 `off` 模式前，应理解其仅作为现有 Rust Gateway 内的独立请求/响应上下文处理层运行，不改变路由、代理、TLS/MITM 握手或故障恢复逻辑。

---

## 1. 设计目标与架构边界

`BabelTele Context Optimizer` 以增量模块 `qioqio_gateway::babeltele` 的形式集成在现有 `qioqio-gateway`（[lib.rs](../crates/qioqio-gateway/src/lib.rs) 与 [mitm.rs](../crates/qioqio-gateway/src/mitm.rs)）中，遵循以下边界约束：

- **纯 Rust 网关内实现**：不引入 Python 运行时、mitmproxy 或独立请求调度器/Agent Runtime。
- **不侵入策略与传输层**：不改动 TLS 握手、JA3/JA4、UDP/QUIC、MITM 证书签发、bypass/passthrough 规则、模型路由、Keychain 注入与故障转移逻辑；`route` / `keep` 判定与目标改写均在进入 `BabelTeleContextOptimizer` 之前完成。
- **仅作用于发往上游客体的请求副本**：原始客户端请求体、本地 `RequestStore` 抓包（`RequestCapture.body` 仍记录客户端原始正文）、以及 Agent 本地会话历史均不被修改。
- **在途请求隔离**：`mitm.rs` 在每条请求进入阶段通过 `optimizer.mode_for(identity)` 一次性快照配置；运行时通过控制面切换 Agent 模式只影响后续新建请求，绝不在中途改变正在执行的请求。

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
  |-- Observe : 运行编译分析并记录估算统计，但向上游发送 100% 原文
  |-- Direct  : Mode A — 压缩历史可压缩自然语言为 #BT + 注入 @out=zh-CN/en-US 说明；原生透传响应
  |-- Decoder : Mode B — 压缩输入 + 注入输出协议 -> 缓冲完整响应 -> 提取可见文本并经直连 UpstreamDecoderTransport 解码 -> 重建原生 JSON/SSE
  v
Existing Upstream Forwarder -> Existing Response Tap / FlowRecord
```

---

## 2. 模块组成与核心机制

| 模块 | 职责 |
| :--- | :--- |
| [mod.rs](../crates/qioqio-gateway/src/babeltele/mod.rs) | 持有按 Agent 映射表 `RwLock<BTreeMap<String, BabelTeleMode>>`、共享有界 `Arc<BabelTeleCache>` 及可选测试用 `decoder_override`；按 `stable_key` -> `application_id` -> `name` / 小写 `name` 匹配模式（默认 `Off`）。 |
| [compiler.rs](../crates/qioqio-gateway/src/babeltele/compiler.rs) | 确定性中英双语（`zh-CN` / `en-US`）BabelTele 编译器、凭据/代码/结构化内容识别、`estimate_tokens` 本地 BPE 估算器、段内去重与 fail-closed Hard Anchor Lock。 |
| [cache.rs](../crates/qioqio-gateway/src/babeltele/cache.rs) | 有界本地 LRU 缓存（默认上限 `1024` 条），按输入文本 `SHA-256` + 编译器版本（`bt-rust-v1`）+ 压缩规则版本（`bt-rule-v1`）+ 压缩器版本（`deterministic-v1`）+ 读者模型兼容上下文 + 策略版本（`bt-policy-v1`）组合哈希作键；拒绝缓存含凭据段。 |
| [protocol.rs](../crates/qioqio-gateway/src/babeltele/protocol.rs) | 适配 `AnthropicMessages`、`OpenAiChat` 与 `OpenAiResponses` 请求解析/重排、跨轮重复上下文折叠、`cache_control` 边界保护，以及 Mode B 的 JSON/SSE 解析与协议重建。 |
| [decoder.rs](../crates/qioqio-gateway/src/babeltele/decoder.rs) | `BT-Decoder` 系统提示词、围栏代码块（```` ```...``` ````）占位掩码与完整性校验还原、`UpstreamDecoderTransport`（复用当前请求直连上游、强制 `Accept-Encoding: identity`、4 MiB 响应上限、60s 超时与防回环 Gateway 端口守卫）以及 502 显式失败响应构造。 |

---

## 3. 四种模式说明

1. **`off`（关闭，默认）**：完全保持 QioQio 原有行为；不解析改写内容，不附加 `babelTele` 字段。
2. **`observe`（观察模式）**：执行与 Mode A 相同的历史段扫描、Hard Anchor 检查和本地 BPE Token 估算，记录可压缩段数、跳过原因、估算原始/压缩 Token、预计节省比例与编译耗时，但**向上游转发未改动的原始请求字节**。
3. **`direct`（方案 A：直接交付）**：
   - 将符合条件的历史自然语言轮次编译为紧凑 `#BT` 表达。
   - 在安全位置附加协议说明与目标语言标签 `@out=zh-CN` 或 `@out=en-US`。
   - 原生流式 SSE（如 Anthropic `message_start` / `content_block_delta` / `message_delta` / `message_stop`）**零缓冲逐块直传**，Gateway 不再发起额外翻译调用。
4. **`decoder`（方案 B：解码交付）**：
   - 请求侧复用与 Mode A 相同的历史压缩逻辑，在非结构化输出请求中要求模型将面向用户的可见 prose 回答以 `#BT[@out=...]` 输出，同时明令代码块、JSON 与工具调用保持原生格式。
   - 响应侧（仅限 2xx 且非压缩 `Content-Encoding` 响应，上限 16 MiB）：
     - 若检测到 `tool_use` / `function_call`、纯代码块、结构化 JSON、空文本或回答本就不是 BabelTele 格式，安全跳过 Decoder，原样回放/重建。
     - 若包含 `#BT` 可见文本：先用 `__BT_CODE_BLOCK_N__` 隔离全部围栏代码块，仅将非代码部分送入独立 **LLM Decoder (`UpstreamDecoderTransport`)** 还原为目标自然语言，再按原生 JSON 或 SSE 事件序列（保留原有 `thinking`、`signature`、`stop_reason` 与主请求 `usage`）重建回传给客户端。
     - **显式防环与防泄漏**：`UpstreamDecoderTarget::check_not_gateway_loop` 禁止向 QioQio 本地服务端口发起递归调用；若 Decoder 失败、超时、返回空响应或丢失代码块占位符，Gateway 返回 HTTP `502` 原生 JSON 错误体并记录 `decoder_status=failed`，绝不静默把原始 `#BT` 文本冒充自然语言返回。

---

## 4. 压缩边界、Hard Anchor 与 Prompt Cache 保护

- **默认绝对不压缩以下内容**：
  - `system` / `developer` / `instructions` 与自定义顶层系统提示；
  - 最新一条 `user` 消息；
  - `tools` Schema、`tool_use` / `function_call` 参数、`tool_result` / `tool` 角色返回；
  - `thinking` / `redacted_thinking` 及 `signature`；
  - JSON Schema / `response_format` / `output_config.format` / `text.format` 受约束输出（且在 Mode B 下主动跳过输出 `#BT` 协议约束）；
  - 含围栏代码块 ```` ``` ````、多行源代码或合法 JSON 对象的段；
  - 命中凭据规则（如 `sk-ant-...`、`sk-...`、`ghp_...`、`Bearer ...`、`api_key=...`、`-----BEGIN ... PRIVATE KEY-----`）的段（且不写入缓存）；
  - 图片、音频、文档等非文本内容，以及溢写磁盘的大请求体（>8 MiB，`spilled_large_payload`）；
  - Anthropic `cache_control` 断点及之前的所有消息前缀（`0..=cache_until`）：若存在缓存断点，`protocol.rs` 保护 `system` 与 `messages[0..=cache_until]` 保持**字节级一致**，仅将协议说明与压缩应用在断点之后、最新用户消息之前的历史段落；若无符合条件的断点后段落，则整条请求安全跳过改写。
- **Hard Anchor Lock（Fail-Closed 审计）**：编译后检查所有行内代码 `` `...` ``、URL、IP:Port、文件路径、版本号、数字+单位（支持 `30 秒 <-> 30s`、`500 毫秒 <-> 500ms` 等价映射）、显著代码/协议标识符，以及否定极性（`!ban:`/`不允许`/`不得`/`not` 等）和条件关键词（`only:`/`?`/`=>`/`<=` 等）。任意锚点、否定词或条件关系缺失，或压缩后本地估算 Token 未下降，立即回退原文。

---

## 5. 隐私脱敏与可观测契约

- `FlowRecord.babel_tele` 与前端 `RequestLog.babelTele`（[crates/qioqio-contract/src/api.rs](../crates/qioqio-contract/src/api.rs)）只记录统计与状态（模式、实际模式、压缩/跳过段数与 reason code、估算 Token 与节省比例、编译耗时、缓存命中/未命中、锚点计数与回退次数、Decoder 是否执行及状态/原因/独立 Token/耗时/估算成本），不含请求正文、系统提示或凭据，并通过了 `FlowRecord` 禁用字段回归断言。
- Control API 端点（[crates/qioqio-daemon/src/control.rs](../crates/qioqio-daemon/src/control.rs)）：
  - `GET /api/experimental/babeltele`：返回当前活跃 Agent 模式映射（仅含非 `off` 项）及本地 LRU 缓存统计。
  - `PATCH /api/experimental/babeltele`：支持单个 `{ "agent": "...", "mode": "..." }` 或批量 `{ "agents": { ... } }` 更新，原子写回 `settings.json`（`0600`）并即时同步运行时；`PATCH /api/settings` 中的 `babelTeleAgents` 同样支持双向同步。
- React UI 集成：
  - Agent 检查器（[AgentInspector.tsx](../app/src/components/agents/AgentInspector.tsx)）：每个具体 Agent 下展示「上下文优化（实验性）」下拉选择器（关闭 / 观察模式 / A：直接交付 / B：Decoder 解码）。
  - 请求详情 Usage 面板（[RequestDrawer.tsx](../app/src/components/requests/RequestDrawer.tsx)）：仅当记录携带 `babelTele` 元数据时展示压缩前/后估算 Token、节省比例、缓存、Hard Anchor 与 Decoder 独立指标。
  - 高级设置页（[Settings.tsx](../app/src/pages/Settings.tsx)）：展示当前启用 Agent 数量并提供「全部关闭」快捷重置按钮。

---

## 6. 已知限制

1. **Decoder 需独立上游非流式非网关直连**：`UpstreamDecoderTransport` 仅在 Mode B 命中可解码 `#BT` 响应时调用当前直连上游；若上游返回非 `identity` 压缩编码（如 `gzip`）、超出 16 MiB 缓冲或本地测试目标指向 QioQio 自身监听端口，将安全跳过或返回显式 502。
2. **Mode B 破坏首字流式延迟（TTFT）**：因 Decoder 必须等待完整最终文本产出后才能一次性解码并重建 SSE，客户端在模型生成期间会一直等待响应头与首批事件（真实实验及对照验证已证明这一点）。
3. **当前规则编译器基于确定性启发式而非专用小模型**：对中文已相当紧凑的短上下文，将其替换为 ASCII 符号前缀+注入英文协议说明时，在部分模型真实 Tokenizer 下可能出现协议注入成本高于规则压缩收益的现象（详见 [experimental-babeltele-evaluation.md](./experimental-babeltele-evaluation.md)）。
