# BabelTele Context Optimizer 实验验证与评估报告

> [!NOTE]
> 以下所有耗时、Token 用量、缓存命中、`cargo test` 与审计结果均来自本仓库代码实测与受控真实 API 调用，严格区分**上游真实计费报告 Token** 与 **QioQio 本地 BPE 估算 Token**。

---

## 1. 实验设计（小型真实编程任务对比）

### 1.1 任务定义：HTTP Retry Policy（纯标准库 Rust 模块）
- **输入结构**：连续 5 轮自然语言历史对话（每轮分布核心工程约束，模拟多轮积累的历史上下文；主模型 `system` 含严格架构要求）+ 第 6 轮实现请求（完整 `src/lib.rs` 及至少 9 个单元测试）。
- **11 条硬性约束**：
  1. 仅允许 `GET`、`HEAD`、`OPTIONS` 重试；
  2. `POST`、`PUT`、`PATCH`、`DELETE` 等非幂等方法禁止重试；
  3. 仅状态码 `429`、`500`、`502`、`503`、`504` 允许重试（`200`/`400`/`401`/`403`/`404` 等禁重试）；
  4. 存在有效 `Retry-After`（非负整数秒，允许前后空白）时优先使用并换算为毫秒；
  5. `Retry-After` 超过 `30` 秒必须截断封顶为 `30000ms`；
  6. `Retry-After` 缺失或无效（空串、负数、非数字）时回退默认指数退避；
  7. 指数退避从 `500ms` 起（`attempt=0 -> 500`, `1 -> 1000`, `2 -> 2000`），最大退避上限 `30` 秒（`30000ms`）；
  8. 严禁随机抖动（`jitter`），行为完全确定；
  9. 只用 Rust 标准库，禁止第三方依赖；
  10. 精确保留函数签名 `pub fn should_retry(method: &str, status: u16) -> bool` 与 `pub fn retry_delay_ms(attempt: u32, retry_after: Option<&str>) -> u64`；
  11. 对超大 `attempt`（如 `attempt=100`）安全使用饱和计算封顶 `30000ms`，不溢出崩溃。

### 1.2 受控组别与真实模型环境
- 同一会话载荷经由隔离启动的 `qioqio-daemon`（独立临时 `QIOQIO_HOME` 与 `--ephemeral-ports`，未修改用户真实配置）发往 Anthropic 协议兼容端点：
  - **主对比组（火山方舟 Anthropic 兼容端点）**：模型 `deepseek-v4.1-flash`，端点 `https://ark.cn-beijing.volces.com/api/plan/v1/messages`，`stream: true`，`temperature: 0`，`max_tokens: 8192`。
  - **补充验证组（智谱 BigModel Anthropic 兼容端点）**：模型 `glm-5.3-flash`，端点 `https://open.bigmodel.cn/api/anthropic/v1/messages`，分别观测了默认强制思考与显式 `"thinking": {"type": "disabled"}` 下的表现。
- 对比组别：
  - **Baseline (`off`)**：原始请求直发。
  - **Mode A (`direct`)**：仅输入历史压缩为 `#BT` + `@out=zh-CN` 协议说明，原生流式直接返回；另测一轮热缓存复用（`mode_a_warm`）。
  - **Mode B (`decoder`)**：输入压缩 + Mode B 输出协议；同时包含编码主任务（`mode_b_coding`）与纯自然语言回答验证（`mode_b_prose`）以实测真实上游 LLM `BT-Decoder` 端到端链路。

---

## 2. 主实验实测数据：`deepseek-v4.1-flash`

| 指标 | Baseline (`off`) | Mode A (`direct`, cold) | Mode A (`direct`, warm) | Mode B (`decoder`, coding) | Mode B (`decoder`, prose 实测解码) |
| :--- | :--- | :--- | :--- | :--- | :--- |
| HTTP 状态 / 流完整性 | 200 / SSE 完整 | 200 / SSE 完整 | 200 / SSE 完整 | 200 / SSE 完整 | 200 / SSE 重建完整 |
| QioQio 实际执行模式 | `off` | `direct` | `direct` | `decoder_skipped`（模型直出中文总结，未带 `#BT`） | `decoder`（真实调用上游 `BT-Decoder`） |
| **上游真实 `input_tokens`** | **802** | **910**（`+108` / `+13.5%`） | **910**（含自动前缀缓存命中 `896` + 新输入 `14`） | **930**（`+128` / `+16.0%`） | 主请求 **333** + Decoder **348** = **681** |
| **上游真实 `output_tokens`** | 8,151（`end_turn`） | 8,192（`max_tokens` 截断） | 5,428（`end_turn`，全部用于 thinking） | 3,326（`end_turn`） | 主请求 739 + Decoder 1,517 = **2,256** |
| QioQio 本地 BPE 估算（上下文） | —（未启用） | `892 -> 651`（`-27.0%`） | `892 -> 651`（`-27.0%`） | `892 -> 651`（`-27.0%`） | `180 -> 84`（`-53.3%`） |
| 压缩段数 / 本地缓存命中 | 0 / — | 6 段 / 0 hit, 6 miss | 6 段 / 6 hit, 0 miss | 6 段 / 6 hit, 0 miss | 2 段 / 0 hit, 2 miss |
| 编译耗时 / Hard Anchor 审计 | — | 126 ms / 50/50 保留（0 回退） | 0 ms / 50/50 保留 | 1 ms / 50/50 保留 | 10 ms / 11/11 保留 |
| 首字节延迟（Client TTFT） | **1,638.8 ms** | 1,903.1 ms | 1,503.2 ms | **28,057.9 ms**（全流缓冲） | **23,004.3 ms**（缓冲 + 解码） |
| 端到端总耗时 | 66,732.6 ms | 66,045.8 ms | 46,746.4 ms | 28,058.3 ms | 23,006.5 ms（含 Decoder 14,825 ms） |
| 独立 Rust Crate 编译通过 | **通过** | **失败**（`max_tokens: 8192` 在第 9 个单测尾部截断） | 无可见正文 | **通过** | 不适用 |
| 模型自写单元测试 | **10/10 通过** | 0/0 | — | **11/11 通过** | — |
| 独立 11 约束外部审计（7 组） | **7/7 全部通过** | — | — | **7/7 全部通过** | — |

---

## 3. 补充观测数据：`glm-5.3-flash`（纯思考模型特性验证）

1. **默认开启思考模式的致命吞吐风险**：
   - 在 `max_tokens: 4096` 下，`glm-5.3-flash` 在三组中均将全部 `4096` 输出 Token 耗尽于 `thinking_delta` 思考链，导致最终可见正文为 `0` 字符（Mode B 因无文本安全跳过 `decoderReason: "empty_text"`）。
   - 提升至 `max_tokens: 16384` 后，Baseline 耗时 `139.95 s`（`output_tokens: 8,842`），Mode A 耗时 `233.25 s`（`16,384`），而 **Mode B 在主生成 + 缓冲阶段直接触发客户端 `180 s` HTTP Header 读取超时失败**——充分暴露 Mode B「必须等完整输出结束才能返回 SSE 状态行」在长思考模型上的实用瓶颈。
2. **显式附带 `"thinking": {"type": "disabled"}` 对比结果**（网关识别 `thinking_protected` 并保持原样透传）：
   - 上游真实 `input_tokens` 仍为：**Baseline `792` vs Mode A `868`（`+9.6%`）vs Mode B coding `896`（`+13.1%`）**（与 `deepseek-v4.1-flash` 趋势完全一致）。
   - 独立 Rust 验证：
     - **Baseline (`off`)**：生成代码调用不存在的 `1u64.saturating_shl(exp)`，**编译失败**。
     - **Mode A (`direct`)**：编译通过、自测 **10/10 通过**；按大小写敏感匹配大写 `GET`/`HEAD`/`OPTIONS`，除额外小写 `"get"` 用例外所有 11 项约束与边界（`Retry-After`、指数退避、30s 封顶、`attempt=100` 饱和、无抖动）全部准确通过。
     - **Mode B (`decoder`, coding)**：模型仍输出自然中文设计要点 + 代码块（安全跳过 Decoder，`decoderReason: "not_babeltele_response"`），但生成代码误用 `BASE_DELAY_MS.checked_shl(63)`（Rust 中 `checked_shl` 仅检查位移位数 `< 64` 而非算术溢出，导致 `500 << 63` 溢出返回 `0`），自测与审计均在 `attempt=100` 用例失败。
   - **Mode B (`decoder`, prose)**：实测真实调用上游 `BT-Decoder`（`decoderExecuted: true`，耗时 `22,430 ms`，额外消耗 `311 in / 1,381 out` tokens），总耗时 `25,574 ms`；并暴露出模型在解码 `?` 条件算子时产生轻微语义过度阐释（输出 `（该条件尚待确认）`）及保留少量标识符（`3rd_party_deps`、`exp_backoff`）的问题。

---

## 4. 真实 `Claude Code CLI` 集成兼容验证

使用 `/opt/homebrew/bin/claude -p` 经隔离 QioQio Frontend（`HTTPS_PROXY` + `NODE_EXTRA_CA_CERTS`）直连 `deepseek-v4.1-flash` 执行 3 轮真实代理对话（含 `--allowedTools=Read` 读取工作区文件与 `--continue` 多轮延续）：

1. **第 1 轮（`off`，含工具调用）**：`req-29`（`tokensIn: 11,036`, `cached: 0`）触发 `Read` Tool Use，随后 `req-31`（`tokensIn: 222`, **`cached: 11,008`**）返回中文摘要，原生 SSE 与 Tool Use 完整无损。
2. **第 2 轮（`direct` / Mode A）**：`req-33` 实测 `usage: { tokensIn: 248, cached: 11,136, tokensOut: 128 }`，`babelTele.effectiveMode = "skipped"`，`skipReasons` 包含 `cache_boundary` / `latest_user_turn` / `role_protected` / `tool_schema_or_call` / `thinking_protected`。因 Claude Code 将 `cache_control: {"type": "ephemeral"}` 置于历史前缀尾部，QioQio **字节级保留了完整受保护前缀，成功守住 `97.8%` 的 Prompt Cache 命中率**。
3. **第 3 轮（`decoder` / Mode B）**：`req-35` 实测 `usage: { tokensIn: 201, cached: 11,264, tokensOut: 138 }`，`effectiveMode = "skipped"`，`decoderReason = "cache_boundary"`，同样保护了 **`98.2%`** 的缓存前缀命中且完整返回原生响应。

---

## 5. 关键现象剖析与结论建议

### 为什么「本地 BPE 估算节省 27%」，但两个真实模型「上游 `input_tokens` 反而增加了 9.6%～16.0%」？

1. **协议注入固定开销**：Mode A 每次必须向 `system`（或缓存断点后消息）注入约 `~95` Tokens 的 `[BabelTele Context Note @out=...]` 解释说明；Mode B 则需要 `~125` Tokens。
2. **中文 Tokenizer 编码密度 vs ASCII 缩写符号反膨胀**：在 GLM 与 DeepSeek 等现代中文友好的 BPE Tokenizer 中，`第三方依赖`、`只用标准库`、`指数退避` 等紧凑汉字通常只需 `2~3` 个 Token；一旦被确定性规则改写为 `!ban:3rd_party_deps`、`+stdlib_only`、`exp_backoff`、`max_backoff=<=` 等多段 ASCII + 下划线 + 标点组合，反而会被切分为 **更多 subword tokens**，抵消了去礼貌词带来的有限缩减。
3. **与 Prompt Cache 的经济性矛盾**：在火山方舟（以及 Claude Code 真实工作负载）中，自动前缀缓存或 `cache_control` 带来的是 **`97%~98%` 的输入 Token 缓存命中折扣**。一旦对早期轮次做任意文本重写，即使上下文压缩 20%，也远不如**保持前序字节完全不变以换取 90% 缓存折扣**划算；这解释了为何 Claude Code 下保留缓存边界会使 BabelTele 在短/中对话中几乎无段可改写。
4. **Mode B（Decoder）的双向代价过高**：即使在纯文本短问场景，`glm-5.3-flash` 与 `deepseek-v4.1-flash` 的真实 LLM Decoder 仍带来了 **+14.8 s ～ +22.4 s 延迟**、**2～4 倍额外输出 Token 消耗**（尤其当上游 Decoder 模型开启推理/思考时，解码几句话仍产生 `1,381～1,517` 输出 tokens），并伴随 **SSE 首字流式消失（TTFT 等于整段生成耗时）** 与符号歧义 risk。

### 最终建议：**仅保留为默认关闭的实验模式 / `observe` 分析能力，暂不向生产主力路径继续重投入**

- **不建议将确定性规则版 Mode A / Mode B 作为默认开启或核心产品路线**：
  - **Mode B** 在现有推理模型与流式交互架构下弊远大于利（延迟翻倍、成本翻倍、破坏 TTFT、极易触发流式超时），仅适合作为离线研究原型保留在实验开关后。
  - **Mode A** 在短/中规模中文历史上下文（< ~2,000 tokens）以及已有 `cache_control` / 自动前缀缓存的主流 Agent（如 Claude Code）中均未能实现真实上游 Token 净节省。
- **若未来仍考虑局部延续（低投入方向）**：只建议利用现有的 **`observe` 模式** 识别**未命中 Prompt Cache 的超长纯文本工具输出/检索回灌上下文**（例如单段 > 2,000 tokens 的冗余英文/日志检索片段），或在**离线/非缓存批次总结场景**中使用语言感知、基于真实模型 Tokenizer 校验增益后才放行的重压缩策略——且必须继续严格遵守 Prompt Cache 前缀不破坏原则。
