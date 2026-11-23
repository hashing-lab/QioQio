# BabelTele Context Optimizer 实验验证与评估报告（含第二轮长上下文实测）

> [!NOTE]
> 以下所有耗时、Token 用量、缓存命中、`cargo test` 与外部 11 项约束审计结果均来自本仓库代码实测与受控真实 API 调用，严格区分**上游真实计费报告 Token** 与 **QioQio 本地 BPE 估算 Token**；第一轮历史基线数据完整保留以便纵向对比。

---

## 1. 第一轮基线回顾与遗留问题

第一轮在 `deepseek-v4.1-flash`（火山方舟 Anthropic 兼容端点）与 `glm-5.3-flash` 上的短/中上下文实验（输入 `~802` tokens）暴露出四个核心问题：
1. **短对话净负收益**：本地 BPE 估算节省 `~27%`，但上游真实 `input_tokens` 反而增加 `9.6%～16.0%`（主要源于 ~95–125 tokens 协议说明注入与中文/ASCII 符号切分差异）；
2. **无压缩误触发 Mode B**：未考虑 `compressed_segments == 0` 情况，非缓存短请求也会触发 Mode B 协议注入与 SSE 全流缓冲；
3. **缓存断点后插注位置越界风险**：`inject_protocol_note` 直接覆写 `messages[cache_until + 1]`，若其为 `assistant` 或 `tool_result` 会损坏消息语义；
4. **Decoder 默认开启推理成本过高**：`deepseek-v4.1-flash` 与 `glm-5.3-flash` 的 `BT-Decoder` 分别消耗了 `1,517`（`14.8 s`）与 `1,381`（`22.4 s`）输出 tokens。

---

## 2. 第二轮实验设计：长上下文 4 组受控对比

### 2.1 任务与环境配置
- **实验任务**：纯标准库 Rust `HTTP Retry Policy` 模块实现（`should_retry` + `retry_delay_ms` + 9 个以上单测），保持全部 11 项工程约束不变。
- **输入构造（长上下文 3,500–5,500 估算 Tokens）**：将历史第 1 轮扩充为完整工程背景、历史故障复盘与依赖/溢出规范说明，后续第 2～5 轮迭代方法、状态码、`Retry-After`、指数退避与精确签名规则；整条请求 JSON `13,527` 字节，QioQio 本地 BPE 估算上下文 **`5,392` tokens**（上游真实基准计费 **`3,204` input tokens**），其中第 1 轮自然语言段落本身超过默认 `llmMinSegmentTokens = 2000` 阈值。
- **受控模型与隔离运行方式**：`deepseek-v4.1-flash`（`https://ark.cn-beijing.volces.com/api/plan/v1/messages`，Anthropic 协议，`temperature: 0`），经独立临时 `QIOQIO_HOME` + `--ephemeral-ports --insecure-test-keychain` 启动的 `qioqio-daemon` 转发，主模型推理参数保持原样，**仅对内部 Compressor 与 Decoder 启用 Reasoning OFF**（且对 4 组独立记录 `max_tokens: 8192` 无前置缓存冷启动对比与 `max_tokens: 16384` 全量完成质量审计两组观测）。
- **费用口径说明**：火山方舟 Coding Plan 端点采用套餐配额制、未在 Provider 注册公开美元单价，因此本文按独立实测 Token 拆解（`Compressor + Main + Decoder`）对比绝对 Token 净增减与缓存复用盈亏。

---

## 3. 第二轮实测数据

### 3.1 Reasoning-OFF 能力实机探针（`deepseek-v4.1-flash`）
- 向 `deepseek-v4.1-flash` 直发带 `"thinking": {"type": "disabled"}` 的 Anthropic 请求（`35` input tokens 翻译单句 `#BT`）：
  - **结果**：HTTP `200`，`content_blocks = ["text"]`，`thinking_chars = 0`，`output_tokens = 24`。
  - **运行时状态**：QioQio 诚实审计后记录为 **`disabled_param`**（第一轮未关闭思考时同模型 `BT-Decoder` 消耗 `1,517` tokens / `14,825 ms`，本轮显著收敛）。

### 3.2 长上下文 4 组编码主实验（`deepseek-v4.1-flash`）

> 下面分两组呈现：第一组为无前置服务端缓存污染、LLM Compressor 30/30 锚点全部通过时的纯压缩对比（`max_tokens: 8192`）；第二组为充分输出预算（`max_tokens: 16384`）下各组完整编码编译审计与 Hard Anchor 随机波动观测。

#### 表 A：冷启动输入压缩与真实 Upstream Tokens 对比（无前置自动缓存，`max_tokens: 8192`）

| 指标 | Group 1: Baseline (`OFF`) | Group 2: `A1` (`Direct + Deterministic`) | Group 3a: `A2` (`Direct + LLM`, cold) | Group 3b: `A2` (`Direct + LLM`, warm cache) |
| :--- | :--- | :--- | :--- | :--- |
| 实际执行模式 | `off` | `direct` | `direct` | `direct` |
| 主模型真实 `input_tokens` | **3,204**（`cached: 0`） | **2,700**（**-504 / -15.7%**） | **2,167**（**-1,037 / -32.4%**） | **2,167**（`cached: 2,048` + `119` new） |
| 本地估算上下文（含 note） | — | `5,392 -> 3,725 (+47 note)` | `5,392 -> 2,878 (+47 note)` | `5,392 -> 2,878 (+47 note)` |
| 本地净节省（Net Saved） | — | **+1,620**（`30.0%`） | **+2,467**（`45.8%`） | **+2,467**（`45.8%`） |
| Hard Anchor 审计 | — | `127/127`（0 回退） | **`30/30`**（0 回退） | `30/30`（命中缓存） |
| Compressor 额外消耗 / 耗时 | 0 / — | 0 / `232 ms`（纯本地） | **1 call：`2,176 in / 911 out` · `8,578 ms`**（`disabled_param`） | **0 calls (`cache_hit`) · `5 ms`** |
| 输入+压缩侧总 Tokens | **3,204** | **2,700**（**-15.7%**） | **`5,254`**（**+64.0%**，冷启动净亏损） | **2,167**（**分摊后低于基线**） |
| Client TTFT / 总耗时 | **2,020.9 ms** / 65.43 s | **1,963.5 ms** / 70.58 s | **10,653.9 ms** / 84.17 s | **1,614.2 ms** / 57.36 s |
| 主模型 `output_tokens` | 8,192（思考截断） | 8,192（思考截断） | 8,192（`thinking_chars: 27,137` 无正文） | **6,542**（`end_turn`，自测 **13/13** 编译通过） |

#### 表 B：高输出限额完成质量审计与 LLM Compressor 锚点波动观测（`max_tokens: 16384`）

| 指标 | Baseline (`OFF`) | `A1` (`Deterministic`) | `A2` (`LLM Compressor`, 第 2 次冷启动) | `B1` (`Decoder + LLM`, coding) |
| :--- | :--- | :--- | :--- | :--- |
| 实际执行模式 | `off` | `direct` | **`skipped`（`anchor_fallback` 回退原文）** | **`skipped`（命中缓存回退 -> `no_effective_compression`）** |
| 上游真实 `input_tokens` | `3,204`（含自动缓存 `3,200`） | **`2,700`**（自动缓存 `2,688` + `12`） | `3,204`（自动缓存 `3,200`） | `3,204`（自动缓存 `3,200`） |
| Hard Anchor 保留情况 | — | **`127/127`（100% 稳定）** | **`27/30`（丢失 3 锚点，Fail-Closed 回退）** | `27/30`（`cache_hit` 未复调 LLM） |
| Compressor 额外消耗 / 耗时 | 0 | 0（`215 ms`） | `0 in / 790 out` · `7,821 ms`（额外冷启动白费） | 0（`2 ms`） |
| 主模型 `output_tokens` | 12,272（`end_turn`） | **9,328**（`end_turn`） | 7,140（`end_turn`） | 7,686（`end_turn`，`thinking_chars: 21,759`, `out=0`） |
| Client TTFT / 总耗时 | 1,611.5 ms / 101.04 s | 1,973.7 ms / 80.85 s | 9,617.1 ms / 70.12 s | 1,746.1 ms / 86.65 s |
| 独立 Rust 编译 | **通过** | **通过** | **通过**（依赖锚点回退兜底） | 失败（模型仅思考未输出正文） |
| 模型自写单元测试 | **11/11** | **11/11** | **10/10** | — |
| 外部 11 约束审计（7 组） | **7/7** | **7/7** | **7/7** | 0/7（无代码产出） |

> 补充验证 3 次冷启动 `LLM Compressor` 稳定性：在同一模型（`deepseek-v4.1-flash`，`temperature: 0`）下，3 次独立大段历史（`> 2,000` est tokens）冷压缩中，**仅第 1 次完整保留 `30/30` 锚点并达成 `-32.4%` 输入缩减；第 2 次（`27/30`，`7,821 ms`）与第 3 次（`29/30`，`1,562 in / 256 out`，`2,967 ms`）均因大模型轻微改写/遗漏个位数锚点而被 Hard Anchor Lock 安全拦截回退**，但后续同文本会命中本地缓存 (`cache_hit`) 而不再重复浪费压缩成本，下游编码主任务在回退保护下依然保持 `100%`（`7/7`）审计通过。

### 3.3 第二轮 Mode B 修复验证与真实 `BT-Decoder`（Reasoning OFF）对比

1. **无压缩单轮请求自动跳过 Mode B（`mode_b_zero_comp_skip`）**：
   - 发送单轮问题（`41 in / 85 out`）且开启 `decoder + llm`：QioQio 输出 `effectiveMode = "skipped"`、`decoderExecuted = false`、`decoderStatus = "skipped"`、`decoderReason = "no_effective_compression"`；上游收到未注入任何 `#BT` 说明的原始请求，客户端 **`TTFT = 1,248.0 ms`（流式直出，总耗时 `1,507.6 ms`）**。
2. **真实 `BT-Decoder` 开启 Reasoning-OFF 前后对比**：
   - 在显式要求输出 `#BT[@out=zh-CN]` 摘要的长对话测试（`Deterministic + Decoder`，`751 -> 332 + 51 note` 估算 tokens，净节省 `368` / `49.0%`）中，主模型输出紧凑 `#BT` 表达式（`376 in / 100 out`），QioQio 触发真实 `UpstreamDecoderTransport`（`thinking: {"type": "disabled"}`）：
     - **`decoderStatus = "executed"`**、**`decoderReasoningStatus = "disabled_param"`**；
     - **Decoder 用量：`361 in / 98 out`**、耗时 **`1,816 ms`**；
     - 客户端收到完全自然的中文总结（零 `#BT` 泄漏），`TTFT = wall = 3,536.6 ms`；
     - **对比第一轮同模型 `BT-Decoder`（未关思考：`1,517 out` / `14,825 ms`），输出 Token 下降 `-93.5%`，Decoder 耗时下降 `-87.7%`**。
3. **非强制自然提示下主模型仍会忽略 `#BT` 输出**：当用户提示只要求「总结要点，不要输出代码」而未强约束必须 `#BT` 开头时，主模型会直接用中文回复，Gateway 记录 `decoderReason = "not_babeltele_response"` 并安全透传原文。

---

## 4. 真实 `Claude Code CLI` 端到端实测（`deepseek-v4.1-flash`）

使用 `/opt/homebrew/bin/claude -p --setting-sources "" --model deepseek-v4.1-flash --allowedTools Read --output-format json --max-turns 3` 经由隔离 QioQio Frontend 运行真实工具调用任务（读取 [lib.rs](../crates/qioqio-contract/src/lib.rs) 并总结）：

| 模式 | CLI 状态 / 轮次 | 总耗时 | 真实缓存读取 `cache_read` | 新输入 `input_tokens` | 输出 `output_tokens` | QioQio `babelTele` 决策 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **`off`** | 成功 / 2 turns | 5,348.1 ms | **11,264** | 11,715（含首轮冷建缓存） | 145 | 不附加（透传） |
| **`direct + llm`** | 成功 / 2 turns | **3,905.5 ms** | **22,912**（`11,264 + 11,648`） | **67** | 128 | `effectiveMode = skipped`，`compressorCalls = 0`（保护 `cache_control` / `tool` / `thinking`） |
| **`decoder + llm`** | 成功 / 2 turns | **3,511.6 ms** | **22,912**（`11,264 + 11,648`） | **67** | 127 | `effectiveMode = skipped`，`decoderReason = cache_boundary`，零流式缓冲、零 `#BT` 泄漏 |

实测表明：第二轮修复后，Claude Code 的 `Read` 工具调用、Anthropic 流式 SSE 及 `cache_control` 缓存前缀（**第二轮命中率 `99.7%`**）在开启实验开关下均完好无损。

---

## 5. 第一轮 vs 第二轮综合对照

| 维度 | 第一轮结果 | 第二轮实测改善 / 发现 |
| :--- | :--- | :--- |
| 短/中上下文真实输入 Token | `deepseek` `+13.5%～+16.0%`，`glm` `+9.6%～+13.1%`（负优化） | 新增协议说明净收益扣除后，短文本自动 `insufficient_net_savings` 跳过，消除负优化 |
| 长上下文真实输入 Token（`3,204` 基线） | 未测长上下文 | **`A1 Deterministic` 稳定降 `-15.7%`（`3,204 -> 2,700`）**；`A2 LLM` 通过锚点校验时主模型降 **`-32.4%`（`2,167`）** |
| Prompt Cache 边界保护 | 无条件改写 `messages[cache_until + 1]`，存在污染 `assistant` / `tool_result` 风险 | 三协议安全插槽检查；不安全则记录 `no_safe_note_slot` 回滚；Claude Code `22,912` cache tokens 零破坏 |
| Mode B 无压缩误触发 | `!has_cache_boundary` 时必缓冲全流 | 单轮/无压缩请求明确 `no_effective_compression` 跳过，保留原生 `1,248 ms` TTFT |
| Decoder 额外成本（同模型 `deepseek-v4.1-flash`） | `348 in / 1,517 out` · `14,825 ms` | 开启 `thinking: disabled` 后降至 **`361 in / 98 out` · `1,816 ms`（`-93.5%` 输出）** |
| LLM Compressor 冷启动性价比 | 未实现 | 冷调用需 `~3.0s～8.6s` 与 `1.8k～3.1k` 总压缩 Token，且通用模型 3 轮中有 2 轮丢少数锚点回退 |

---

## 6. 最终评估结论：**B（严格限定作用域：仅保留为默认 OFF 的受限实验特性 / `Direct + Deterministic` 面向无缓存超长自然语言，停止向 Mode B 与通用 LLM 实时压缩重投入）**

### 决策依据（A 放弃 / B 限定使用场景 / C 推进产品化）
1. **为什么不选 C（继续重投入产品化）**：
   - **Prompt Cache 的经济性压倒前缀改写**：在 Claude Code 及支持自动前缀缓存的上游中，历史对话缓存命中率可达 **`96%～99.7%`**（读取折扣通常 ~90%）。任意改写缓存前缀都会破坏命中，而严格保护缓存后大多数交互式多轮会话又没有足够长的新增非缓存历史段（实测 Claude Code 全部 `skipped`）。
   - **LLM Compressor 冷启动延迟与稳定性收益不对称**：在单次会话或变化多端的代码上下文中，调用一次 LLM Compressor 就要付出 `3～8.6 秒` 延迟与 `~1.8k～3.1k` Tokens 成本（冷请求总开销高于 Baseline `64%`），且通用模型在 `temperature=0` 下仍会偶发遗漏 Hard Anchor（3 次实测 2 次触发回退），必须高复用率热缓存才能回本。
   - **Mode B（Decoder）仍非通用交互答案**：即便关闭思考将解码降到 `1.8s / 98 tokens`，流式 TTFT 仍被迫退化为全段等待，且主模型在编程任务下普遍抗拒仅用 `#BT` 输出。
2. **为什么选 B（而非完全删除代码选 A）**：
   - 本轮重构后的 `A1`（`Direct + Deterministic`）已具备工业级安全边界（净节省门控、三协议缓存边界不越界、Hard Anchor Fail-Closed 回退、零额外费用与 `~215 ms` 本地编译开销），并在**无前缀缓存的超长自然语言历史（3,200+ tokens）**上真实减少了 `-15.7%` 主模型输入 Token 且 `7/7` 外部编译与约束审计 `100%` 保持质量；
   - `Observe` 模式与清晰的模块契约/遥测已经稳定落盘并有完善单测与回归守卫，适合作为默认 **OFF** 的实验性研究工具保留，用于识别和试验**无 Prompt Cache 的超长自然语言回灌 / 批量离线长文场景**，而无需再投入研发人力把 `Mode B Decoder` 或实时 `LLM Compressor` 推进为主力默认路径。
