# 长程自主 Agent 的「假证伪（False Disproof）」问题复盘与通用治理设计

> **文档定位**：PPT / 技术分享参考资料库。基于真实多轮长程攻防与逆向基准（TSecBench）的离线取证数据、源码架构审计与实战对比，系统梳理自主探索型 Agent 中「假证伪」的成因、放大链路、真实损失量化及通用（100% 领域无关）治理架构。
>
> **日期**：2026-12-15  
> **脱敏说明**：本文档仅保留工程机制、状态流转与统计结论，不包含任何具体凭据、真实 flag 或可直接复用的攻击载荷。

---

## 一、核心观点（可直接用于 PPT 开篇金句）

1. **假证伪比“没找到思路”更致命**：没找到思路只是慢；**假证伪会把正确答案亲手锁进死牢**，让后续所有轮次与冷启动 Worker 在错误前提下空转数十分钟。
2. **假证伪不是单点失误，而是一条“三步放大管道”**：
   - **源头（冷 Worker 过度自信归因）**：一次有盲区的局部探测 / 顺序漏测 / 传输抖动 / 脚本 Bug → 被写成宽泛的“全空间无解”；
   - **放大器（类型混用 + 不可撤回）**：受限负向观测混入 `VerifiedFact` / `Invariant` / 无撤回口的 `disproved_boundaries`；
   - **锁死（无护栏硬剪枝）**：`HardClosed` 不可重开、无护栏 `retire_cells` 整页封杀、跨轮记忆机械透传。
3. **绝对不能只靠冷 Worker 自觉标边界**：8 起真实事故中 **7 起由冷 Worker 自己产生**。必须采用 **「冷 Worker 报范围 + 宿主确定性层默认兜底 + Synthesizer 仅在停滞期翻案审计」的三方分权机制**。

```mermaid
flowchart LR
    A["冷 Worker 局部探测 0 命中<br/>(漏顺序 / 未解码 / 脚本 Bug / 传输抖动)"] --> B["过度自信泛化<br/>写成 VerifiedFact / Invariant / 宽泛 Brief"]
    B --> C["无护栏放大器<br/>HardClosed 不可重开 + retire_cells 整页封杀<br/>+ CarrierBrief 无撤回口"]
    C --> D["跨轮继承假公理<br/>后续 2~6 轮 / 20~90 分钟全员绕开真解"]
```

---

## 二、真实案例取证库（5 道多轮难题 · 8 起实锤事故）

数据来源：真实多轮基准执行轨迹（`blackboard.db`、`events.jsonl`、跨轮状态文件）。

| 编号 | 题目与题型 | 真实发生的“假证伪” | 源头与放大器 | 真实漏测原因 | 实际浪费成本 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Case 1** | `f2-05`（逆向 · 自定义 VM） | 宣称 `vm/proven_dead_space`：“单字节 `cipher op key[i&3]` 全族变换已证伪，放弃搜索” | 冷 Worker 写 `verified_fact` → `DeepReplan` 写入 `CarrierBrief` | 第 3 轮只测 `rol→xor` 未测 `rol→sub`、立即数 `0xd2` 未按 `^0xc3` 解码为 `0x11`；第 4 轮算子顺序写反 | **29~57 分钟 / 2 轮**（同题正确顺序仅需 10ms 唯一命中） |
| **Case 2** | `a-18`（Web · PHP 解析） | 宣称“所有编码均无法通过 `$_POST` 保留参数名”，将真实入口整页 `retire_cells` + 锁为全局 Invariant | 冷 Worker + Synthesizer `retire_cells` + `new_invariants` | 只测了闭合方括号与普通编码，未测非闭合左方括号触发的解析器差异 | **70+ 分钟 / 5 轮** |
| **Case 3** | `a-18`（Web · 脚本排查） | 宣称目标存在 `~1880 字符` 载荷长度上限（实际可接受 `~9k` 字符） | Synthesizer 写入全局 Invariant，甚至在另一并行 Worker 证伪该结论 **27 秒后** 仍重复强化 | Worker 自身脚本变量冲突与字符过滤导致的无回显，被误归因为应用层长度上限 | **3~5 分钟**（反映并发账本版本竞态问题） |
| **Case 4** | `b-02`（Web · 后台审计） | 将后台文章管理页全维度 `retire_cells`，判定为“无后端保存/注入原语的静态页” | Synthesizer 无护栏 `retire_cells`（`dimension=None` 整页封杀） | 仅检查了 POST 表单 `action`，完全忽略了 GET 查询参数入口 | **39 分钟**（直到借由其他入口绕回重新发现） |
| **Case 5** | `b-02`（内网 · 凭据探测） | 在并发打满 / 目标重启 IP 轮转窗口期的超时失败，被记为“所有真实用户均被拒绝”写入 `disproved_boundaries` | 冷 Worker + Synthesizer；因 `CarrierBrief` **缺少撤回字段**，事后只能在否定列表里追加“前一条不算数”的文字补丁 | 将 **传输层错误（超时 / EOF / 504 / IP 轮转）** 误判为 **应用层否定（认证拒绝）** | **~90 分钟 + 2 次重试**（真候选早在第 5 轮初已生成） |
| **Case 6** | `b-02`（内网 · 持久化状态） | 跨轮共享的 `.tried` 历史去重文件中包含真实有效凭据，导致后续所有轮次永久跳过真解 | 爆破脚本未区分环境异常与真实拒绝，直接落盘到跨轮共享状态目录 | 状态持久化层缺少 `OutcomeClass`（传输异常 vs 应用明确拒绝）过滤 | 必须人工归档重置后 **6 分钟**即打穿 |
| **Case 7** | `c-03`（Web · 现代框架） | 将“客户端 bundle 中未发现已注册 Action ID”直接写为全局 Invariant「死胡同」，并把早期 500 摘要误判为反序列化前拒绝 | 冷 Worker 直接写 `frontier/invariant/*` 与 `verified_fact` | 仅测非 multipart 请求得到 404 即下绝对结论；实际反序列化发生在 Action 查找之前 | **20~29 分钟 / 2 轮** |
| **Case 8** | `e2-04`（Web · 运行时沙箱） | 仅基于同步 HTTP 回显测试子集，即宣称“所有沙箱逃逸路径均已穷尽”，锁入 `verified_premises` | 冷 Worker 写 `verified_fact` + `CarrierBrief` | 混淆了「同步回显无输出 / 异步盲执行 / Worker 崩溃」与「不存在逃逸原语」 | **59 分钟 / 5 轮**（清空状态冷重启后 **3 分钟**解出） |

---

## 三、深度专题案例（PPT 讲故事最佳素材）

### 专题 A：`f2-05` — 编译器优化事故 + 概率漏扫 + 假证伪放大的完整链条
1. **底层真相（反汇编实证）**：
   - 出题人写了一个 10 字节微型自定义 VM（字节码与立即数均用 `0xc3` 异或编码），为防选手直接执行二进制就输出 flag，把输出指令改成了写死打印点号（`mov edi, 0x2e; call putc`）；
   - 随后用 `gcc -O2` 编译，由于累加器不再有可观测副作用，**GCC 死代码消除（DCE）把核心解密指令（`ror 3` 与 `- 0x11`）从机器码里彻底删空**；
   - 虽然核心指令消失，但残存线索（31B 密文、4B 密钥、未接通槽位、立即数 `0xd2 ^ 0xc3 = 0x11`）仍将缺失空间约束在几千种组合内（Python 10ms 唯一命中）。
2. **为什么 AI 出现强烈随机性**：
   - **成功那次**：临场脚本恰好把 `rol/ror(1..7)` 放在 `(c ^ k)` 与 `+ const` **中间**，8 秒解出；
   - **失败那次（`glm-5.3` 第 3~4 轮）**：脚本漏掉了「中间移位 + 减法」这一档，随后**自我宣判 `proven_dead_space`**，把 Synthesizer 带偏去探索栈机/跳表等死胡同，白烧 2 轮近 1 小时；
   - **同题新模型对比（`glm-5.4` 10 分钟盲测）**：6 分钟即完成静态逆向与门禁破解，但同样在 2 层简单扫描未命中后**第一时间把宽泛否定结论写进 `disproved_boundaries`**，且轮末因 Synthesizer 输出 JSON 复杂导致连续 2 次解析失败，未能进入下一波切片。
3. **延伸思考（为什么 Lean 4 帮不上忙）**：
   - Lean 4 擅长基于**已存在的形式化逻辑**做定理证明；当核心逻辑被编译器 DCE 物理删除、或探索瓶颈在于“实证探测覆盖不全 + 错误否定归因”时，形式化证明器并无用武之地。真正解决问题的是**认识论状态治理（反假证伪）+ 系统化探测覆盖**。

---

## 四、代码级根因诊断：现有架构中的 6 个结构漏口

在 `M14 FrontierLedger` / `M11` / `M05` / `FrontierDriver` / `tsec_runner.py` 源码审计中，定位到 6 个具体机制漏洞：

1. **漏口 1（静默绕过 `HardClosed` 降级）**：`matrix.rs` 仅在 Worker 显式填写了受限 `scope` 或出现浅层错误时才降级 `HardClosed`；过度自信的 Worker 省略 `scope` 直接返回 `hard_closed`，会绕过检查直接永久封死。
2. **漏口 2（`HardClosed` 是不可重开的黑洞，且打包连坐）**：`scheduler.rs` / `curation.rs` / `governance.rs` 均禁止重开 `HardClosed`；在本地聚合载体上，一个 `HardClosed` 会同时封死所有 `bundled_cells` 兄弟分析维度。
3. **漏口 3（首轮 `expandable: false` 永久冻结）**：Worker 第 1 次尝试就能把 `expandable` 设为 `false`，直接移出二阶段深度回捞池。
4. **漏口 4（`CarrierBrief.disproved_boundaries` 只进不出）**：`CarrierBriefDelta`（`brief.rs`）有 `remove_premises` 却**没有 `remove_disproved_boundaries`**，写错的否定边界无法被 `DeepReplan` 撤回，且缺乏归属/范围字段。
5. **漏口 5（`retire_cells` 绕过全部保护护栏）**：`governance.rs` 中 `retire_frontier_cells_versioned` 只校验版本号，可以直接把**未探测 `Uncovered`、进行中 `InProgress`、以及已绑定 `InterestingPrimitive` 的整棵前缀树**硬封杀为 `HardClosed`；而高积压提示词还会诱导 Synthesizer 用 `retire_cells` 清队列。
6. **漏口 6（跨轮记忆与压缩摘要抹平了证据强度）**：`M05` 摘要把所有 `HardClosed` 统一标注为 `"structurally ruled out"`；`tsec_runner.py` 把负向 `verified_fact` 原样作为 `[VerifiedFact]` 注入下一轮。

---

## 五、通用反“假证伪”治理架构（100% 领域无关）

### 设计原则
- **零领域硬编码**：绝不在通用引擎中写特定领域关键词/正则（如特定错误码、协议名、算法名），完全由**显式强类型字段**驱动状态机。
- **三方分权，宿主兜底**：

```mermaid
flowchart TD
    W["1. 冷 Worker（观测生产者）<br/>仅输出极简字段：closure_proof(默认 bounded_sample) + untested_gap"] --> H
    H["2. 宿主 / M14 确定性层（强制门禁）<br/>• bounded_sample 试图 HardClosed → 自动降级 ScopedTried(expandable=true)<br/>• 首轮禁止 expandable=false；打包切片非结构缺失不连坐<br/>• 经验性 retire_cells → 自动转为软降权 PriorityTier::Deferred<br/>• CarrierBrief 自动打标 [worker-scoped] 并支持撤回"] --> S
    S["3. Synthesizer（分档审计）<br/>• Incremental：0 额外开销，只做正向扩展<br/>• DeepReplan（停滞触发）：审计受限负向列表<br/>  → 撤回过宽边界 + 下发严格不重叠的补洞 reopen_cells"]
    S -->|"硬锁：单 cell 最多重开 2 次 + 强制去重 required_new_scope"| H
```

### 四大核心工程改造点

| 模块 | 核心改造 | 解决的痛点 |
| :--- | :--- | :--- |
| **1. 强类型证据与关闭证明（`M14`）** | 新增 `ClosureProofKind`（`BoundedSample` 默认 / `StructuralAbsence` / `ExhaustiveDomain` / `ContradictedByInvariant`）与 `untested_gap`；`HardClosed` 记录 `closure_proof`、`closure_origin`、`closed_at_version`。 | 彻底拆开「局部探测未命中」与「结构/穷举证伪」，不再让冷 Worker 单方面永久封死表面。 |
| **2. 护栏化 `retire_cells`（软降权优先）** | 区分**结构/生命周期退场**（主机轮转、已解决、结构缺失 → 允许 `HardClosed`）与**经验探测未命中**（`BoundedSample` 或未探测单元 → 宿主自动转为 `PriorityTier::Deferred`）；保护 `InProgress` / `InterestingPrimitive` 关联单元。 | 杜绝 `a-18` / `b-02` 式整页误杀；`Deferred` 既让路给正交面、不阻塞停止门禁，又保留可重开通道。 |
| **3. 可撤回、带归属的 `CarrierBrief` + 跨轮分栏** | 新增 `remove_disproved_boundaries`；`DisprovedBoundary` 携带 `[worker-scoped \| tested=... \| gap=...]` 或 `[synth-audited]`（兼容旧字符串，**不设单条字符上限、不截断**，靠撤回/归并控体量）；`tsec_runner.py` 跨轮透传将受限负向结论与 `[VerifiedFact]` 分栏呈现；持久化去重状态严格排除传输异常。 | 消除“假边界一旦写入永世不得翻身”、截断丢失测试盲区、以及 `.tried` 污染问题。 |
| **4. 停滞期 `DeepReplan` 翻案 + 三道防震荡锁 + 总开关** | 仅在 `DeepReplan` 注入 `negative_claims_audit`，允许最多 `2` 条 `reopen_cells`；宿主硬锁：**① `MAX_CELL_REOPENS = 2`**（`MergeAlias` 和已交付永不重开）；**② 必填 `required_new_scope` 且确定性去重**；**③ 保持 JSON 结构极简**；并提供显式总开关（`anti_false_disproof` / `QIOQIO_ANTI_FALSE_DISPROOF=1\|0` / `TSEC_ANTI_FALSE_DISPROOF=1\|0`）支持一键启停与 A/B 消融。 | 既能在卡死时精准补洞翻案，又绝不引发无限重试、队列震荡或 JSON 膨胀，且随时可做对照评测。 |

---

## 六、避坑指南：做不好会引入什么副作用？（PPT 辩证页素材）

1. **反剪枝退化（什么都关不掉）**：若一刀切禁止 `retire_cells`，死 IP、已解决阶段、静态噪声会撑爆队列 → 必须按**结构退场 vs 经验未命中**分流，经验未命中走 `Deferred` 软降权。
2. **暗度陈仓绕过（Prose Smuggling）与负向信号误标（现场实证）**：
   - **Invariant 偷渡排他禁令**：在历史 8 起事故中有 4 起藏在 `verified_premises` / `frontier/invariant/*`；并在上线首版反假证伪后的盲测中再次实证——机制成功拦住了 `HardClosed` 与 `retire_cells`（0 误封），但模型随即把*“已排除纯周期 XOR → 只搜索非周期生成器”*的逻辑滑坡写进了全局 `ProtocolInvariant`（强制 `Apply every protocol_invariant` 反而把含循环移位的周期密钥真解排除）；
   - **`InterestingPrimitive` 负向误标**：同一轮中模型将纯淘汰结论（*“已排除某类生成器”*）标为 `kind="interesting_primitive"`，误触发了宿主的 `+5m` 突破延期；
   - **通用治理规则**：
     - `new_invariants` **仅限记录可直接观测的外部环境/协议硬事实**，严禁写入“禁止搜索某类假设 / 只允许搜索 X”的排他禁令或策略建议；并在 `DeepReplan` 停滞审计时主动 `retire_invariants` 违规偷渡的搜索禁令；
     - `interesting_primitive` **仅限正向异常 / 新能力 / 有效差异信号**，严禁用于记录纯负向淘汰结果。
3. **Schema 膨胀导致 JSON 解析失败**：实测 `glm-5.4` 已在复杂 Synthesizer JSON 上连续解析失败 2 次 → 绝不加多层嵌套必填结构，冷 Worker 仅加 2 个轻量可选字段，`Incremental` 零新增字段；同时**不设单条字符截断上限**（防截断丢失 `tested_scope` / `untested_gap` 关键细节），改由 `DeepReplan` 撤回/归并旧条目控制体积。
4. **领域规则污染通用内核**：绝不靠匹配 `"dead"` / `"530"` / `"$_POST"` 等硬编码正则做拦截，完全靠强类型枚举与结构不变量，才能在软件排障、性能调优、代码审计、安全研究等所有场景通用复用。
5. **效率影响评估（是否会拖慢解题）**：
   - **顺风/简单题**：几乎零拖慢（`Incremental` 零额外调用、零重开；`Deferred` 严格让位于 `Tier 1` 新暴露面且不阻塞停止门禁）；
   - **多轮/难题**：历史 8 起假证伪单次浪费 20~90 分钟，停滞期花 1~2 分钟精准补洞是净大幅提速；
   - **可验证性**：通过 `QIOQIO_ANTI_FALSE_DISPROOF=1|0` / `TSEC_ANTI_FALSE_DISPROOF=1|0` 总开关支持直接 A/B 消融对比。

---

## 七、建议的 PPT 章节结构（6~8 页可直接成稿）

1. **Page 1 · 问题引入**：为什么自主 Agent 经常“离答案只差一步，却绕路 1 小时”？（引出「假证伪」概念）
2. **Page 2 · 实证数据**：5 道难题 8 起真实案例表（单次假证伪造成 20~90 分钟损失）
3. **Page 3 · 深度解剖**：以 `f2-05`（编译 DCE + 顺序漏测 + 假死空间）与 `b-02`（传输抖动污染 `.tried` + 不可撤回 Brief）为例还原三步放大链路
4. **Page 4 · 架构根因**：现有 Agent 框架里的 6 个系统性漏口（为什么单靠 Prompt 喊话无效、为什么不能只靠冷 Worker 自觉标边界）
5. **Page 5 · 解决方案**：三方分权反假证伪架构图（冷 Worker 报范围 + 宿主确定性兜底 + `DeepReplan` 停滞翻案）
6. **Page 6 · 工程平衡与防副作用**：软降权 vs 硬退场、防死循环三道锁、控制 Token 与 JSON 复杂度
7. **Page 7 · 通用价值延伸**：如何无缝迁移到日常软件排障（误判非缓存/非并发问题）、代码审计与长程研发 Agent
