# OpenFact Local Fact Cloud (`qioqio-facts` + `M15`) — Architecture & Implementation Specification

> **状态**：设计定稿（经 `/grill-me` 11 轮架构决策收敛，待最终评审后按 Milestone 实施）  
> **日期**：2026-12-18  
> **定位**：本地优先、100% 领域无关、带强证据与反假证伪门禁的跨会话长期事实云模块；支持确定性脱敏导出、冲突安全合并与未来 OpenFact 云端演进  
> **上游依据**：
> - 《OpenFact — Product & Architecture Handoff》（2026-12-16）
> - [ANTI_FALSE_DISPROOF_CASEBOOK.md](ANTI_FALSE_DISPROOF_CASEBOOK.md)
> - TSecBench 监控页与 `M14` 实战模型（`infra/cyber-docker/tsec/frontier_ui.html`、`tsec_runner.py`、`kb-search.py`、`crates/plugins/src/m14_frontier_ledger/`）
> - `qioqio-harness` 架构与工程纪律（[AGENTS.md](AGENTS.md)、[ARCHITECTURE.md](ARCHITECTURE.md)）

---

## 0. 核心定位与设计决策总账（Decision Ledger）

OpenFact（本地事实云）解决的是**跨会话、长期持久研究中的“可靠事实复用”问题**——让 AI Agent 与人类研究者在数周乃至数月的连续研究中，能够快速汲取已验证的组件不变量、行为机理、前置依赖图与受限负向边界，避免反复从零踩坑，同时绝不被幻觉或“假证伪”污染记忆。

### 0.1 与 `qioqio-harness` 现有记忆/状态层的清晰分工

| 层级 | 现有模块 | 生命周期 | 存什么 | 不存什么 |
| :--- | :--- | :--- | :--- | :--- |
| **流程方法论** | `M02` (`SKILL.md` + `/distill` + `/curate`) | 跨会话 | 可复用的操作 SOP、排障流程、领域工作流与触发规则 | 具体目标版本事实、实证记录、对象依赖图 |
| **单次任务前沿** | `M04` / `M14` (`FrontierMatrix`) | 单次任务/会话 | 当前活跃探索队列、临时 `AssetLease`、实时 Worker 切片与易变端口 | 跨项目的长期稳定知识储备 |
| **原始对话回溯** | `/history` (`memory_history` FTS5) | 跨会话 | 原始对话记录全文检索 | 结构化主张、范围/版本约束、修订与冲突图谱 |
| **本地事实云（本方案）** | **`crates/facts` + `M15` (`m15_fact_cloud`)** | **跨会话 / 长期** | **带范围、证据引用、反假证伪边界、前置依赖图与修订链的结构化事实** | 大型二进制/PoC 附件、长流程 SOP、无边界闲聊记忆 |

### 0.2 已确认的核心决策（D1–D10 + 通用性硬约束）

| 编号 | 决策主题 | 最终结论 |
| :--- | :--- | :--- |
| **D0** | **领域无关硬约束** | `crates/facts` 与 `M15` 内核 **100% 领域无关**，严禁任何安全/漏洞/特定垂直领域的硬编码词表、正则或专用字段；系统组件、浏览器、代码审计、智能合约以及未来的通用软件研发/编译/科研场景均通过外层 **Profile / `SKILL.md` / Vault 预设与开放 `Scope.attributes`** 表达。 |
| **D1** | **架构与包边界** | **双层解耦**：新建独立纯 Rust 核心 crate `crates/facts`（`qioqio-facts`，零 `qioqio-core` 绑定，独立承载数据模型、SQLite WAL/FTS5、反假证伪状态机、图谱、OpenFact Pack 导出导入与同步 trait），再在 `crates/plugins/` 增加薄热插拔插件 **`M15` (`m15_fact_cloud`)** 接入 Harness 生命周期、工具集、Profile 与 Desktop 模块开关。`M15` 可与 `M04`、`M14` 任意共存。 |
| **D2** | **本地存储与检索** | **纯 Rust SQLite WAL 权威主库 + 内置 FTS5 (`unicode61` + `bm25`) + 结构化 Facet/图索引**（严格遵循仓库 **Zero RAG/vector DBs** 规范，零 Docker/外置服务依赖）。导出/分享生成确定性 JSONL+manifest 便携包；代码层预留 `SearchReranker` / `RemoteSync` trait 给未来 OpenFact 云端扩展。 |
| **D3** | **五维融合 Schema** | 底层存储一次性融合 OpenFact 语义与 TSecBench UI/M14 五大实战字段组（① 结构寻址与版本 `Scope`、② 反假证伪门禁、③ 前置与可达性拓扑图、④ 修订/修剪审计流 + 可解释 `ScoreBreakdown`、⑤ 来源与下游复用效果归因）；同时**对 LLM 写入工具保持极简参数 + 宿主确定性默认值**，防 Schema 膨胀导致模型 JSON 解析失败。 |
| **D4** | **内容边界与分类** | 声明式实证事实 + 轻量机理/模式卡（通用 6 态 `FactKind`：`Invariant / Observation / Mechanism / NegativeFinding / Hypothesis / Constraint`）；允许附带精简代码/配置/触发片段（软上限 `4 KiB`），大文件/PoC/Crash/Trace 仅存轻量 `EvidenceRef`（SHA-256 + 路径/URI + `event_id`），与 `M02 SKILL.md` 双向互引。 |
| **D5** | **防投毒写入与收割** | **分级写入 + 三渠道汇聚 + 宿主门禁**：① 会话内 Agent 直写无确定性验证证据时最高仅落为 `Hypothesis / Observed`（绝不能自封 `Verified`；负向结论强制 `closure_proof = BoundedSample` + `tested_scope` + 不截断 `untested_gap`）；② 阶段/会话末 `harvest` 从 `M14` 账本/`events.jsonl` 提炼候选，仅带 `M07`/外部确定性校验的实证可直接晋升 `Verified`，其余进待复核池；③ 支持 CLI/Markdown/JSONL/旧 `experience_cards.jsonl` 批量导入，跨会话独立复现可晋升 `IndependentlyReproduced`。 |
| **D6** | **KV 安全检索与注入** | **轻量启动目录提示 + 运行中按需拉取**：`before_agent` 仅注入极简命中计数/主题目录（<= 400 tokens，不修改静态前缀、不破坏 KV-Cache）；运行中由 AI 按需调用 `fact_search / fact_get / fact_graph / fact_record / fact_revise / fact_challenge / fact_feedback`；强制返回四态查询状态（`Found / NoMatch / PartialIndex / Unavailable`）、可解释 `ScoreBreakdown`、Scope 漂移警示与正负向分栏呈现。 |
| **D7** | **库拓扑与安全隔离** | `$QIOQIO_HOME/facts/facts.db`（支持 `QIOQIO_FACTS_DIR` 覆盖）统一主库 + **逻辑 `Vault / Namespace` 隔离** + 每条事实带 `Visibility`（`private / internal / shareable`，**默认 `private`**）；会话配置 `read_vaults` 与 `write_vault`，支持脱敏晋升到通用 Vault；**硬拦截自动加载不可信目标仓库内的任何事实库**防 Prompt Injection 投毒。 |
| **D8** | **导出/导入与分享** | **双形态确定性 OpenFact Pack**：支持「目录模式（`manifest.json` + 确定性排序 JSONL，天然支持 Git 托管与 PR 评审）」和「单文件归档（`.ofpack.tar.gz`，便于直接上传分享）」。默认仅导出 `shareable` 且强制过 `M10 Redactor` + 本机路径脱敏并生成 `redaction_report`；支持全量与 `--since` 增量导出；导入保留完整溯源且同范围冲突标为 `Disputed` 不覆盖；预留 `RemoteSync` push/pull trait。 |
| **D9** | **外部互通与资产衔接** | v1 同步交付本地 **`qioqio-harness fact-mcp`**（基于 `rmcp` 的 stdio MCP 服务，供外部 Agent/脚本共用同一本地库）+ 原生 `M14` `blackboard.db`/`events.jsonl`/旧 `experience_cards.jsonl` 一键收割导入；**严守 `cyber-tsecbench.toml` 5-Lock 契约**（默认不改锁死配置，`M15` 按需显式开启）。 |
| **D10** | **MVP 范围与 UI 分期** | v1 交付核心闭环（`crates/facts` + `M15` + CLI `fact` + `fact-mcp` + `M14`/经验卡导入 + Desktop `Settings → Modules` 启停与配置）；类 `frontier_ui.html` 风格的可视化事实云浏览/图谱/审核工作台（原生 GPUI 或本地 Web）作为 **Phase 2**。 |

---

## 1. 系统架构与 Crate 边界

```mermaid
flowchart TB
    subgraph External["外部接入与共享"]
        ExtAgent["外部 Agent / IDE / 脚本"]
        Pack["OpenFact Pack<br/>(目录 Git 模式 / .ofpack.tar.gz)"]
        FutureCloud["未来 OpenFact Cloud<br/>(RemoteSync Trait 预留)"]
    end

    subgraph Harness["qioqio-harness Workspace"]
        CLI["crates/cli<br/>qioqio-harness fact ...<br/>qioqio-harness fact-mcp"]
        Desktop["crates/desktop<br/>Settings → Modules (M15 开关/Vault)"]
        MCP["crates/adapters<br/>FactMcpServer (rmcp)"]
        M15["crates/plugins/m15_fact_cloud<br/>HarnessPlugin 适配器<br/>(before_agent 轻量提示 + 精简工具 + M10 脱敏)"]
        M14["crates/plugins/m14_frontier_ledger<br/>单任务前沿与强证据账本"]
        CoreFacts["crates/facts (qioqio-facts)<br/>纯 Rust 领域无关核心引擎"]
    end

    subgraph Storage["本地持久化 ($QIOQIO_HOME/facts/)"]
        DB["facts.db (SQLite WAL + FTS5)"]
        Lock["facts.db.lock (跨进程协调)"]
    end

    ExtAgent -->|"stdio MCP"| MCP
    CLI --> CoreFacts
    CLI --> MCP
    Desktop -->|"Profile / Module Config"| M15
    M15 --> CoreFacts
    MCP --> CoreFacts
    M14 -.->|"fact harvest (单向提炼/验证门禁)"| CoreFacts
    CoreFacts --> DB
    CoreFacts --> Lock
    CoreFacts <-->|"export / import (脱敏+冲突合并)"| Pack
    CoreFacts -.->|"Phase 3 RemoteSync"| FutureCloud
```

### 1.1 Crate 职责与依赖方向

1. **`crates/facts` (`qioqio-facts`)**
   - **禁止依赖** `qioqio-core`、`qioqio-plugins`、`qioqio-cli`、`qioqio-desktop`（保证未来可零痛点独立发布为开源库或 OpenFact 客户端 SDK）。
   - 依赖均为 workspace 已有轻依赖：`rusqlite` (bundled WAL + FTS5)、`serde`、`serde_json`、`chrono`、`uuid`、`sha2`、`flate2`、`fs2`、`thiserror`、`tracing`（以及导出单文件 tar.gz 所需 `tar`）。
   - 子模块按 100–500 LOC 原则拆分：
     - `model.rs`：通用事实/证据/范围/关系边/别名/修订/来源评分卡类型定义
     - `surface.rs`：领域无关结构化寻址解析与规范化（复用并泛化 `frontier_ui.html` 的 5 类路径语法 + `AnalysisAspect`）
     - `epistemic.rs`：反假证伪状态机、独立复现判定、Prose-Smuggling 防护校验
     - `store/`：`schema.rs`（DDL 与版本迁移）、`write.rs`（事务写入/修订/冲突检测）、`query.rs`（FTS5 BM25 + Facet + 四态返回）、`graph.rs`（前置/可达性图遍历）、`scorecard.rs`（来源下游效果聚合）
     - `scoring.rs`：可解释加性+乘性 `ScoreBreakdown` 排序与 Scope 漂移评估
     - `pack/`：`export.rs`、`import.rs`、`redactor.rs`（脱敏回调接口 + 本机路径清理）、`manifest.rs`
     - `harvest/`：`m14.rs`（只读读取 `blackboard.db` 与 `events.jsonl`）、`legacy_cards.rs`（导入 `experience_cards.jsonl` 与 Markdown 笔记）
     - `sync.rs`：`RemoteSync` 与 `SearchReranker` 预留 trait（v1 仅提供 `Noop` / 本地实现）
2. **`crates/plugins/src/m15_fact_cloud/`**
   - `HarnessPlugin` 薄适配器，插件 ID `m15_fact_cloud`（代号 `M15`，`Durability::Capability`）。
   - 在 `before_agent` 注入 KV-Cache 安全的轻量目录提示；挂载精简 Agent 工具集；自动从 `PluginContext` 填充 `OriginRef`（`session_id`、`agent_id`、当前角色/模型、有效 `event_id`）；调用 `M10` `Redactor` 作为导出与写入敏感信息过滤钩子。
3. **`crates/adapters/src/fact_mcp.rs`**
   - 复用 `blackboard_mcp.rs` 的 `rmcp` 模式，提供 `FactMcpServer`，暴露只读检索/图谱/受门禁写入工具。

---

## 2. 100% 领域无关五维数据模型（Core Schema）

> **核心语义铁律**（源自 OpenFact 交接文档 §4–§6 与 [ANTI_FALSE_DISPROOF_CASEBOOK.md](ANTI_FALSE_DISPROOF_CASEBOOK.md)）：
> 1. **五维正交解耦**：`Testability`（可检验性）、`VerificationStatus`（验证状态）、`DisputeState`（争议状态）、`LifecycleState`（生命周期）与 `ScoreBreakdown`（相关性/证据支持分拆）**绝不压缩为单一真假枚举**。
> 2. **时间 ≠ 真假**：事实变老或长期未被引用只影响 `LifecycleState` 与检索排序，**绝不降低其 `VerificationStatus` 或证据支持度**。
> 3. **未检出 ≠ 不存在**：任何 `NegativeFinding` 必须携带 `ClosureProofKind`（默认 `BoundedSample`）、`tested_scope` 与**永不截断的 `untested_gap`**；传输/环境/工具异常（`OutcomeClass::EnvError`）禁止写入负向结论。
> 4. **硬事实 ≠ 策略禁令**：`FactKind::Invariant` 仅限描述外部对象可直接观测的属性，严禁写入排他性搜索禁令或主观行动指令。
> 5. **贡献者声誉 ≠ 事实真伪**：来源评分卡（Council 式下游产出归因）独立存储与展示，高分来源不能替代单条事实的 `EvidenceRef`。

### 2.1 Rust 核心类型定义（精简权威版）

```rust
/// 100% 领域无关的事实分类（覆盖软件工程、系统内核、浏览器、编译、科研、审计等全部领域）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactKind {
    /// 外部对象/组件/协议的稳定硬属性（禁止偷渡策略禁令）
    Invariant,
    /// 在特定 Scope 下的实证行为观察或测量结果
    Observation,
    /// 可复现的因果机理、缺陷模式、系统行为机制或能力原语
    Mechanism,
    /// 受限负向发现（必带 closure_proof + tested_scope + untested_gap）
    NegativeFinding,
    /// 尚未验证但具备明确检验/证伪路径的研究假设
    Hypothesis,
    /// 影响可达性/行为的外部约束、边界、保护机制或前提限制
    Constraint,
}

/// 6 维通用正交分析维度（与 M14 `AnalysisAspect` 及 frontier_ui.html 1:1 对齐）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisAspect {
    #[default]
    StructureAndSurface,     // 结构 / 暴露面 / 接口 / 布局
    StateAndIdentity,        // 状态机 / 生命周期 / 身份 / 所有权
    DataflowAndInput,        // 数据流 / 输入解析 / 序列化 / 传播
    ComputationAndTransform, // 计算 / 变换 / 优化 / 算法逻辑
    RuntimeAndTrace,         // 运行时行为 / 内存 / 并发 / 性能轨迹
    DependencyAndPivot,      // 依赖链 / 跨组件跳转 / 组合前置
}

/// 可检验性维度（OpenFact Q28/Q29/Q30）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Testability {
    #[default]
    TestableNow,           // 当前环境可独立检验/复现
    TestableConditionally, // 需特定硬件/版本/权限条件方可检验
    ClaimReportOnly,       // 仅作为“某来源提出某声明”的可核实事件记录，不评判观点真假
}

/// 证据验证状态（宿主强制门禁控制状态跃迁）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStatus {
    #[default]
    Hypothesis,              // 未验证假设
    Observed,                // 单次观察 / Agent 报告，尚无确定性验证证据
    Verified,                // 已具备确定性验证证据（M07/外部复现脚本/受控验证产物/人工确认）
    IndependentlyReproduced, // 已由 >=2 个无共同上游衍生关系的独立来源/会话复现
    Refuted,                 // 已被更强反例证据在对应 Scope 内证伪
    Superseded,              // 已被新版本/修订记录替代（保留历史供审计）
}

/// 争议状态（允许冲突主张与各自证据并存，OpenFact Q26/Q32）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisputeState {
    #[default]
    None,
    Contested, // 存在未解决冲突证据或竞争性主张
    Resolved,  // 曾有争议，已通过修订/范围拆分收敛
}

/// 生命周期（与真伪完全解耦，OpenFact Q34）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleState {
    #[default]
    Active,
    Staged,      // harvest 产生的待复核候选池（默认不混入已验证层）
    LowPriority, // 长期未用/降权，但仍可按需查到
    Archived,    // 归档（永不硬删除）
}

/// 反假证伪关闭证明等级（与 M14 `ClosureProofKind` 1:1 对齐）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClosureProofKind {
    #[default]
    BoundedSample,           // 局部样本探测未命中（默认）
    StructuralAbsence,       // 目标实体/符号/接口在结构上确实不存在
    ExhaustiveDomain,        // 有限封闭输入空间已穷举无命中
    ContradictedByInvariant, // 与已验证硬不变量直接矛盾
}

/// 执行观测结果分类（严防传输/环境故障污染负向事实）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeClass {
    #[default]
    TargetBehavior, // 目标系统本身的确定性行为/输出
    EnvError,       // 传输超时、构建失败、工具崩溃、环境抖动（禁止生成 NegativeFinding）
    Inconclusive,   // 观测不完整/盲执行无回显
}

/// 可见性与导出安全级别（默认 Private，防敏感研究/NDA 泄漏）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    #[default]
    Private,   // 仅本机可见，默认禁止导出
    Internal,  // 团队内部可分享，需显式 --include-internal
    Shareable, // 可公开导出与上传分享（仍强制过脱敏流水线）
}

/// 通用关系边类型（支撑前置依赖、利用/因果链、冲突与演进图谱）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationKind {
    Requires,    // A 成立/可用依赖前置条件 B
    Enables,     // A 解锁/促成能力或路径 B
    Reaches,     // 实体/组件 A 可达实体/组件 B（通道拓扑）
    Contradicts, // A 与 B 在重叠 Scope 下冲突（自动触发 DisputeState::Contested）
    Supersedes,  // 新事实 A 替代旧事实 B
    DerivedFrom, // A 衍生自上游证据/事实 B（用于独立复现去重）
    RelatedTo,   // 弱关联线索
}

/// 边保真度（吸收 frontier_ui.html 通道拓扑语义，保持领域无关）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeFidelity {
    #[default]
    Direct,                // 直接可达/强因果
    StatefulBidirectional, // 有状态双向/持久通道
    StatelessForward,      // 无状态单向传递
    IndirectHint,          // 间接线索/待确认路径
}
```

### 2.2 核心实体结构体（五维字段对照）

| 实体 | 关键字段 | 来源融合 |
| :--- | :--- | :--- |
| **`FactRecord`** | `id` (UUIDv7/v4)、`vault`、`visibility`、`kind` (`FactKind`)、`title`、`claim` (简明主张)、`excerpt` (可选 `<= 4 KiB` 精简片段)、`surface`、`surface_root`、`dimension` (`AnalysisAspect`)、`sub_anchors: Vec<String>`、`scope: ScopeSpec`、`testability`、`verification_status`、`dispute_state`、`lifecycle`、`closure_proof`、`tested_scope`、`untested_gap` (永不截断)、`wait_condition`、`skill_refs: Vec<String>`、`tags: Vec<String>`、`origin: OriginRef`、`revision` (`u64`)、`content_sha256`、`source_bundle_id`、`created_at`、`updated_at` | OpenFact §4 + TSecBench Kanban/Tree/Casebook |
| **`ScopeSpec`** | `subject` (如目标系统/项目/库)、`component` (子模块)、`version_range` (如 `>=128, <134` / commit / build)、`environment` (OS/arch/toolchain/runtime 简述)、`preconditions: Vec<String>`、`attributes: BTreeMap<String, String>` (领域无关开放键值对，如 `{"mitigation":"cet_off"}` 或 `{"solc":"0.8.24"}`) | OpenFact Scope + 领域无关泛化 |
| **`EvidenceRef`** | `id`、`fact_id`、`relation` (`Supports \| Refutes \| Qualifies`)、`evidence_kind` (`DeterministicCheck \| RuntimeTrace \| StaticCitation \| ReproductionRun \| ExternalDoc \| HumanReview`)、`locator` (文件路径:行号 / `event_id` / `spill_path` / commit / URL)、`content_sha256`、`summary`、`upstream_lineage_key` (辨别是否同源复制)、`origin: OriginRef`、`recorded_at`、`retired` | OpenFact Evidence + M14 `EvidenceRecord` |
| **`RelationEdge`** | `id`、`vault`、`from_id`、`to_id`、`from_kind` (`Fact \| Entity`)、`to_kind` (`Fact \| Entity`)、`relation_kind`、`fidelity`、`constraint_keys: Vec<String>`、`status` (`Active \| Stale \| Retired`)、`note`、`origin`、`updated_at` | frontier_ui 通道拓扑 + OpenFact 衍生/冲突关系 |
| **`EntityAlias`** | `id`、`vault`、`supersedes_prefix`、`active_prefix`、`entity_kind`、`mutability` (`Stable \| Volatile`)、`fingerprint_json`、`reason`、`ledger_version`、`updated_at` | frontier_ui 别名迁移 & Service 指纹 |
| **`CurationEvent`** | `id`、`fact_id` (可选)、`vault`、`kind` (`Create \| Revise \| Verify \| Reproduce \| Challenge \| Dispute \| Retract \| Supersede \| Merge \| Promote \| Archive \| Reopen`)、`from_rev`、`to_rev`、`actor`、`reason`、`diff_json`、`recorded_at` | frontier_ui 修剪审计流 + OpenFact Revision |
| **`OriginRef` & `ContributorStats`** | `origin_key` (`model@role` 或 `human:<id>` 或 `import:<bundle>`)、`model`、`role`、`session_id`、`agent_id`；评分卡聚合：`facts_created`、`verified_count`、`reproduced_count`、`reuse_hits`、`downstream_yield`、`breakthroughs`、`contradicted_rejects`、`misdirection_events`、`l1_non_redundancy`、`l2_grounding`、`l3_outcome_lift` | frontier_ui Council Scoreboard + OpenFact §5 |

---

## 3. SQLite WAL + FTS5 物理表结构（DDL v1）

数据库默认位于 `$QIOQIO_HOME/facts/facts.db`，启用：
```sql
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
```

```sql
CREATE TABLE IF NOT EXISTS schema_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
); -- schema_version = "1", ledger_version = monotonic u64

CREATE TABLE IF NOT EXISTS facts (
    seq                 INTEGER PRIMARY KEY AUTOINCREMENT, -- VACUUM 安全的稳定整数键（FTS5 rowid + 单调增量游标）
    id                  TEXT NOT NULL UNIQUE,              -- 全局稳定 UUID
    vault               TEXT NOT NULL DEFAULT 'global',
    visibility          TEXT NOT NULL DEFAULT 'private',
    kind                TEXT NOT NULL,                     -- 开放 TEXT 枚举，无僵硬 CHECK 约束，便于平滑新增类型
    title               TEXT NOT NULL,
    claim               TEXT NOT NULL,
    excerpt             TEXT,                              -- 可选精简代码/配置片段 (<= 4096 bytes)
    surface             TEXT NOT NULL DEFAULT '',          -- 通用路径/命名空间地址
    surface_root        TEXT NOT NULL DEFAULT '',          -- parseStructuralPath 提取主根，用于聚类与前缀过滤
    dimension           TEXT NOT NULL DEFAULT 'structure_and_surface',
    sub_anchors_json    TEXT NOT NULL DEFAULT '[]',
    scope_subject       TEXT NOT NULL DEFAULT '',
    scope_component     TEXT NOT NULL DEFAULT '',
    scope_version_range TEXT NOT NULL DEFAULT '',
    scope_environment   TEXT NOT NULL DEFAULT '',
    scope_json          TEXT NOT NULL DEFAULT '{}',        -- 完整 ScopeSpec (含 preconditions & 开放 attributes)
    testability         TEXT NOT NULL DEFAULT 'testable_now',
    verification_status TEXT NOT NULL DEFAULT 'hypothesis',
    dispute_state       TEXT NOT NULL DEFAULT 'none',
    lifecycle           TEXT NOT NULL DEFAULT 'active',
    closure_proof       TEXT,                              -- NegativeFinding 必填，默认 bounded_sample
    tested_scope        TEXT,                              -- NegativeFinding 必填
    untested_gap        TEXT,                              -- 永不截断
    wait_condition      TEXT,                              -- 前置等待/依赖条件摘要
    merged_into         TEXT REFERENCES facts(id),         -- 合并去重目标（原线索保留）
    skill_refs_json     TEXT NOT NULL DEFAULT '[]',
    tags_json           TEXT NOT NULL DEFAULT '[]',
    origin_key          TEXT NOT NULL,
    origin_json         TEXT NOT NULL,
    source_bundle_id    TEXT,                              -- 外部导入包标识
    revision            INTEGER NOT NULL DEFAULT 1,
    content_sha256      TEXT NOT NULL,
    reuse_count         INTEGER NOT NULL DEFAULT 0,
    positive_yield_cnt  INTEGER NOT NULL DEFAULT 0,
    misdirection_cnt    INTEGER NOT NULL DEFAULT 0,
    last_used_at        TEXT,
    ext_json            TEXT NOT NULL DEFAULT '{}',        -- 前向兼容扩展槽（低成本加新字段/无损透传未知包字段）
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_facts_vault_vis     ON facts(vault, visibility, lifecycle);
CREATE INDEX IF NOT EXISTS idx_facts_surface       ON facts(surface_root, surface, dimension);
CREATE INDEX IF NOT EXISTS idx_facts_scope         ON facts(scope_subject, scope_component);
CREATE INDEX IF NOT EXISTS idx_facts_status_kind   ON facts(kind, verification_status, dispute_state);
CREATE INDEX IF NOT EXISTS idx_facts_updated       ON facts(updated_at DESC);

-- 内置 Contentless FTS5 全文索引（SQLite 3.43+ contentless_delete=1，由 rusqlite 0.43 原生支持）：
-- 1) 不存储任何原文副本（省 25–35% 磁盘空间）；
-- 2) 由 Rust 事务调用 normalize_for_fts() 写入（CJK 单字+二元组 bigram + 英文/符号精确词元），
--    同时兼容中文子串模糊匹配与精确工程符号检索；
-- 3) 绑定显式稳定键 rowid = facts.seq，彻底免疫 VACUUM 重排；且可随时由主表一键无损重建。
CREATE VIRTUAL TABLE IF NOT EXISTS facts_fts USING fts5(
    title,
    claim,
    surface,
    sub_anchors,
    scope_text,
    tags,
    excerpt,
    tested_scope,
    untested_gap,
    content='',
    contentless_delete=1,
    tokenize = 'unicode61 tokenchars ''_:/.-@'''
);

CREATE TABLE IF NOT EXISTS evidence_refs (
    id                   TEXT PRIMARY KEY,
    fact_id              TEXT NOT NULL REFERENCES facts(id) ON DELETE CASCADE,
    relation             TEXT NOT NULL DEFAULT 'supports', -- supports|refutes|qualifies
    evidence_kind        TEXT NOT NULL,
    locator              TEXT NOT NULL,
    content_sha256       TEXT,
    summary              TEXT NOT NULL,
    upstream_lineage_key TEXT NOT NULL,                    -- 独立复现判定去重键
    origin_key           TEXT NOT NULL,
    origin_json          TEXT NOT NULL,
    retired              INTEGER NOT NULL DEFAULT 0,
    ext_json             TEXT NOT NULL DEFAULT '{}',       -- 前向兼容扩展槽
    recorded_at          TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_evidence_fact ON evidence_refs(fact_id, relation, retired);

CREATE TABLE IF NOT EXISTS relation_edges (
    id                   TEXT PRIMARY KEY,
    vault                TEXT NOT NULL,
    from_kind            TEXT NOT NULL DEFAULT 'fact',     -- fact|entity
    from_id              TEXT NOT NULL,
    to_kind              TEXT NOT NULL DEFAULT 'fact',
    to_id                TEXT NOT NULL,
    relation_kind        TEXT NOT NULL,                    -- 开放 TEXT 枚举（含 Custom 兼容）
    fidelity             TEXT NOT NULL DEFAULT 'direct',
    group_key            TEXT,                             -- 可选 AND-group 键：同 (to_id, group_key) 表达“多前置同时成立”超边
    evidence_id          TEXT REFERENCES evidence_refs(id),-- 可选支撑该关系边的证据引用
    constraint_keys_json TEXT NOT NULL DEFAULT '[]',
    status               TEXT NOT NULL DEFAULT 'active',   -- active|stale|retired
    note                 TEXT NOT NULL DEFAULT '',
    properties_json      TEXT NOT NULL DEFAULT '{}',       -- 图边开放属性（边权重、版本生效区间、置信度等零迁移扩展）
    origin_key           TEXT NOT NULL,
    created_at           TEXT NOT NULL,
    updated_at           TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_edges_from  ON relation_edges(from_id, status);
CREATE INDEX IF NOT EXISTS idx_edges_to    ON relation_edges(to_id, status);
CREATE INDEX IF NOT EXISTS idx_edges_group ON relation_edges(to_id, group_key) WHERE group_key IS NOT NULL;

CREATE TABLE IF NOT EXISTS entity_aliases (
    id                TEXT PRIMARY KEY,
    vault             TEXT NOT NULL,
    supersedes_prefix TEXT NOT NULL,
    active_prefix     TEXT NOT NULL,
    entity_kind       TEXT NOT NULL DEFAULT 'component',
    mutability        TEXT NOT NULL DEFAULT 'stable',
    fingerprint_json  TEXT NOT NULL DEFAULT '{}',
    reason            TEXT NOT NULL DEFAULT '',
    ledger_version    INTEGER NOT NULL DEFAULT 0,
    ext_json          TEXT NOT NULL DEFAULT '{}',
    updated_at        TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_aliases_vault ON entity_aliases(vault, supersedes_prefix, active_prefix);

CREATE TABLE IF NOT EXISTS curation_log (
    id          TEXT PRIMARY KEY,
    vault       TEXT NOT NULL,
    fact_id     TEXT,
    kind        TEXT NOT NULL,
    from_rev    INTEGER,
    to_rev      INTEGER,
    actor       TEXT NOT NULL,
    reason      TEXT NOT NULL,
    diff_json   TEXT NOT NULL DEFAULT '{}',
    recorded_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_curation_fact ON curation_log(fact_id, recorded_at DESC);
CREATE INDEX IF NOT EXISTS idx_curation_time ON curation_log(recorded_at DESC);

CREATE TABLE IF NOT EXISTS contributor_stats (
    origin_key           TEXT PRIMARY KEY,
    model                TEXT NOT NULL DEFAULT '',
    role                 TEXT NOT NULL DEFAULT '',
    facts_created        INTEGER NOT NULL DEFAULT 0,
    verified_count       INTEGER NOT NULL DEFAULT 0,
    reproduced_count     INTEGER NOT NULL DEFAULT 0,
    reuse_hits           INTEGER NOT NULL DEFAULT 0,
    downstream_yield     INTEGER NOT NULL DEFAULT 0,
    breakthroughs        INTEGER NOT NULL DEFAULT 0,
    contradicted_rejects INTEGER NOT NULL DEFAULT 0,
    misdirection_events  INTEGER NOT NULL DEFAULT 0,
    updated_at           TEXT NOT NULL
);
```

> **四层混合检索与 FTS5 细节（非向量 RAG）**：
> - 检索链路为：**① SQL 结构硬过滤**（Vault / subject / component / kind / 状态）→ **② `surface` / `sub_anchors` / `entity_aliases` 精确与前缀匹配** → **③ Contentless FTS5 BM25 全文检索**（复用 `memory_history/fts.rs` 的 `normalize_for_fts()` 实现 **CJK 单字+二元组 bigram + 英文前缀 + `_:/.-@` 精确符号保护**，且不存原文副本）→ **④ `fact_graph` 沿关系边扩展**；配合 Agent 多轮自主改写查询（Agentic Search）与预留的 `SearchReranker` trait，兼顾精确性与未来混合向量扩展。
> - `facts.seq` 是显式 `INTEGER PRIMARY KEY`，确保 `facts_fts` 的 `rowid` 在任何 `VACUUM` 或迁移后永不漂移；若未来升级分词策略或新增索引列，只需执行 `rebuild_fts_from_facts()` 即可从主表无损重建，零主数据风险。

### 3.1 容量规划与不同规模磁盘占用参考

按 Contentless FTS5 且严守“大文件只存 `EvidenceRef`、不入库”边界估算：
- **标准事实**（简明主张、无/极短片段、均含 ~1.8 条证据 + 1.2 条边 + 2 次修订）：主库约 **~6.0 KB / 条**（区间 5–8 KB）
- **富片段事实**（带 2–3 KB 触发/代码片段、均含 3 条证据 + 2 条边 + 3 次修订）：主库约 **~11 KB / 条**（区间 10–14 KB）

| 事实规模 | 典型使用阶段 | `facts.db`（标准事实） | `facts.db`（富片段事实） | 导出目录（JSONL） | 导出归档（`.ofpack.tar.gz`） | 本地性能预期 |
| :--- | :--- | :---: | :---: | :---: | :---: | :--- |
| **1,000 条** | 个人单领域起步 | ~6 MB | ~11 MB | 4 – 7.5 MB | 0.8 – 1.6 MB | 极轻，< 2 ms |
| **10,000 条** | 个人多领域 1–2 年沉淀 | ~60 MB | ~110 MB | 38 – 75 MB | 8 – 16 MB | 全驻 Page Cache，< 5 ms |
| **100,000 条** | 重度研究/小团队多年积累 + 导入社区包 | ~600 MB | ~1.1 GB | 380 – 750 MB | 80 – 160 MB | SQLite 舒适区，5–20 ms |
| **1,000,000 条** | 百万级本地镜像 / 机构级事实子集 | ~6.0 GB | ~11 GB | 3.8 – 7.5 GB | 0.8 – 1.6 GB | 可用；建议按 Vault 拆库 |
| **10,000,000 条** | 千万级公共事实云全量 | ~60 GB | ~110 GB | 38 – 75 GB | 8 – 16 GB | 超出单文件舒适区，切云端/分片 |

> `facts.db-wal` 默认每 1,000 页自动 checkpoint，稳态占用 **0–8 MB**。

### 3.2 架构演进与 Schema / 事实图升级机制（Evolvability & Migration）

为保证未来字段扩充、事实图升级（如复合 AND 前置边、带证据/带版本作用域的边、新图引擎/云端迁移）无需推倒重来，v1 在底层预埋 6 项前向演进机制：

1. **双版本号解耦**：严格分离 `db_schema_version`（本地 SQLite 物理表布局版本）与 `pack_schema_version`（OpenFact Pack 交换格式 `major.minor` 版本）——本地表结构重构不影响外部导出包互通。
2. **零迁移扩展槽 + 无刚性 `CHECK` 枚举**：
   - `facts` / `evidence_refs` / `entity_aliases` 均带 `ext_json`、`ScopeSpec` 带开放 `attributes`、`relation_edges` 带 `properties_json`；实验性新字段先落 JSON 扩展槽验证，稳定后再按需提为强类型索引列（SQLite `ALTER TABLE ADD COLUMN ... DEFAULT ...` 为 $O(1)$ 瞬时元数据变更，不重写表）。
   - SQLite 枚举列均存开放 `TEXT` 且不设写死 `CHECK` 约束；Rust 反序列化对可扩展枚举（`RelationKind` / `EvidenceKind` / `CurationKind`）支持 `Custom(String)` 回退并在导出时无损透传未知 `ext` 字段。
3. **事实图原生预留超边与证据锚定**：`relation_edges` 预置 `group_key`（同 `(to_id, group_key)` 原生表达「A 且 B 同时成立才解锁 C」的 AND-gate 复合前置，避免后期拆表改超图）、`evidence_id`（边级证据溯源）与 `properties_json`（未来加边权重、版本区间、路径代价零迁移）。
4. **检索索引与主数据物理可重建解耦**：`facts_fts` 只是派生索引；未来无论改分词器、加索引字段，还是在 `SearchReranker` 旁挂向量/图重排，均通过重建派生索引完成，零主表停机或损毁风险。
5. **前向事务迁移 + 自动备份护栏**：版本升级按 `migrations/v1_to_v2.rs` 顺序在单事务内执行，并在任何破坏性/多表重建迁移前自动落盘 `facts.db.bak-v<N>` 快照，失败自动回滚。
6. **跨引擎迁移出口**：因为 `crates/facts` 独立于 Harness 且自带确定性 OpenFact Pack JSONL 全量导出，未来从单机 SQLite 迁往 PostgreSQL / 图数据库 / OpenFact Cloud 只需导出全量包再导入目标后端，数据结构 1:1 承接。

---

## 4. 反假证伪门禁与认识论状态机（`epistemic.rs`）

以下规则全部由 **Rust 宿主确定性强制执行**，不依赖模型自觉：

1. **禁止自封 `Verified`（Anti-Self-Coronation）**：
   - Agent 在会话中直接调用 `fact_record` 时，若未提供经宿主验证存在的确定性证据（例如当前会话已通过 `M07` 的 `event_id`、或已存在的受控验证 `EvidenceRef`），宿主强制将 `verification_status` 限幅为 `Observed`（有实证定位引用）或 `Hypothesis`（无实证定位）。
   - 仅人类 CLI/审核确认、确定性验证器（`M07`）、或独立复现链可赋予 `Verified` / `IndependentlyReproduced`。
2. **负向发现强制边界门禁（Anti-False-Disproof Gate）**：
   - 若 `outcome_class == OutcomeClass::EnvError` 或 `Inconclusive`，**拒绝**写入 `FactKind::NegativeFinding`（返回结构化提示：环境/传输故障不得记为目标逻辑否定）。
   - 写入 `NegativeFinding` 时：
     - `closure_proof` 缺省强制为 `ClosureProofKind::BoundedSample`；
     - `tested_scope` 与 `untested_gap` 必填，且 **`untested_gap` 永不截断**；
     - 即使声称 `ExhaustiveDomain` / `StructuralAbsence`，也必须附带至少一条 `EvidenceRef`，否则自动降级为 `BoundedSample`。
3. **独立复现判定（Anti-Echo-Chamber，OpenFact Q23）**：
   - 为已有事实追加 `relation = Supports` 证据时，只有当新证据的 `upstream_lineage_key` 与现有所有证据**互不相同**，且不属于同一 `session_id` / 同一 `source_bundle_id` 时，才计为**独立复现**，满足 `>= 2` 个独立有效证据源后方可晋升 `IndependentlyReproduced`。复制转发、赞同次数均不计入独立复现。
4. **冲突并存与反例处理（OpenFact Q26/Q32）**：
   - 收到针对已有事实的 `fact_challenge`（带 `relation = Refutes` 证据）时：
     - 不直接抹除旧事实，自动写入 `RelationKind::Contradicts` 边（或关联反例 `EvidenceRef`），将目标事实的 `dispute_state` 置为 `Contested`，记录 `CurationEvent`，并在检索返回时醒目标注争议双方证据。
     - 仅当反例经确定性验证或人工裁定覆盖完全相同 Scope 时，才将旧事实标记为 `Refuted` 或由新修订 `Superseded`。
5. **不变量反偷渡提示与校验（Prose-Smuggling Guard）**：
   - `FactKind::Invariant` 的工具描述明确限定仅记录外部对象的直接可观测属性，禁止写入“放弃搜索 X / 只测 Y”等策略指令；并支持随时 `Retract`（撤回）或 `Supersede`（替代），彻底消除 `CarrierBrief` 只进不出的痛点。

### 4.1 后来者修改、挑战与颠覆事实的 5 条路径与跨 Vault 防火墙

核心纪律：**永不静默覆盖删历史，也绝不允许单个新 Agent 凭口头结论推翻已验证事实；一切演进按证据等级与 Vault 权限分流，并完整写入 `curation_log`。**

| 场景 | 触发动作 | 宿主确定性处理与状态跃迁 |
| :--- | :--- | :--- |
| **1. 提出反例颠覆旧事实** | `fact_revise(action="challenge")`（必填 `Refutes` 证据定位与反例 Scope） | ① 普通 Agent（无确定性验证证据）挑战 `Verified`/`IndependentlyReproduced` 事实：禁止直接改 `Refuted`，改为标记 `DisputeState::Contested` + 建立 `Contradicts` 边，双证据并存展示；② 携带更强确定性验证证据（如 `M07` 复现通过）且覆盖同 Scope，或经人类研究者显式裁定：正式跃迁为 `Refuted`（`DisputeState → Resolved`），原来源 `contradicted_rejects + 1`，旧记录永久留档防踩坑；③ 若反例仅因版本/条件变化导致，则收紧旧事实 `version_range` 并以 `Supersedes`/`Qualifies` 关联新版本事实。 |
| **2. 补充修正 / 版本替代** | `update_claim` / `supersede` | 局部补全递增 `revision`（`vN → vN+1`）并记录 diff；结构性替代新建事实 B 并挂 `Supersedes` 边，旧事实转 `Superseded` 退出默认主结果但可追溯。 |
| **3. 撤回误写/假边界** | `retract`（必填 `reason`） | 移入 `LifecycleState::Archived`，立即退出默认检索，审计链保留撤回理由。 |
| **4. 独立复现加固** | `add_evidence(Supports)` | 仅当新证据 `upstream_lineage_key` 与现有全部来源独立且 `>= 2` 独立来源时，自动晋升 `IndependentlyReproduced`。 |
| **5. 实战效果反馈** | `fact_feedback`（`helpful_yield \| breakthrough \| scope_drift \| misdirection`） | 仅更新使用计数与来源评分卡，不越权修改真伪；连续收到 `misdirection` 自动标入待审队列提示复核。 |

**跨 Vault 与外部包防越权规则**：
- 若当前会话对通用域（如 `domain/browser`）仅有读权限、写权限仅在 `engagement/<target>`，Agent 对通用域事实发起的 `challenge` 绝不直接改动通用域，而是在 `engagement/<target>` 创建跨 Vault 反例挑战并进入 `Staged` 审核箱，经研究者 `fact review` / `fact promote` 确认后才回写通用域；
- 外部 `.ofpack.tar.gz` 导入冲突时绝不静默覆盖本机已验证记录，一律标为 `Contested` 并保留 `source_bundle_id`。

---

## 5. 采集、收割与检索闭环

### 5.1 三条写入与收割渠道

1. **渠道 A：会话内 Agent 精简工具直写**（受第 4 节宿主门禁约束，默认写入当前会话 `write_vault` 且 `visibility = private`）。
2. **渠道 B：阶段/会话末 `harvest`（`qioqio-harness fact harvest`）**：
   - **从 `M14` `blackboard.db`（只读 URI 模式 `mode=ro`，零写锁阻塞）**：
     - 活跃且经 `verify_evidence_event` 核验的 `EvidenceRecord` → 候选 `Observation` / `Mechanism`（带 `M07` 验证证据者可直达 `Verified`，其余落入 `lifecycle = Staged`）；
     - 未退役的 `ProtocolInvariant` → 候选 `Invariant`（落入 `Staged` 审核或按策略入库）；
     - `CarrierBrief.disproved_boundaries` → 自动映射为 `NegativeFinding`（强制保留 `tested_scope` 与 `untested_gap`、`closure_proof = BoundedSample`）；
     - `frontier/reachability/*` 活跃边与 `frontier/alias_overlay/*` → 映射为 `RelationEdge` 与 `EntityAlias`；
     - `frontier/meta/council_scoreboard` → 同步增量归因至 `contributor_stats`。
   - **从会话 `events.jsonl`**：提取带验证通过标记的结论事件与证据定位指针。
3. **渠道 C：人工与存量知识导入（`fact add` / `fact import-legacy`）**：
   - 支持直接导入旧 `tsec_runner.py` 产出的 `$QIOQIO_LIVE_KB_DIR/experience_cards.jsonl`、自定义 JSONL、以及带 YAML Frontmatter 的本地 Markdown 研究笔记。

### 5.2 KV-Cache 安全的检索、四态返回与可解释 `ScoreBreakdown`

1. **会话启动轻量提示（`before_agent`，零 KV-Cache 抖动）**：
   - 仅在会话启动（非回合中）根据当前 `read_vaults` 与目标工作区/配置中的已知 `subject`/`component` 做一次只读统计；
   - 若命中记录，追加不超过 `~400 tokens` 的极简导航行（例如：`[FactCloud] read_vaults=[global, domain/browser]: 14 verified (9 invariants, 5 mechanisms), 4 bounded negative findings, 2 contested matching scope hints. Use fact_search / fact_graph on demand.`）。
   - 若不可信仓库模式触发，**绝不加载目标仓库目录内任何事实文件**，仅访问用户 `$QIOQIO_HOME/facts/` 授权 Vault。
2. **四态查询封套（OpenFact §6 硬约束）**：
   ```rust
   pub enum QueryStatus {
       Found,                       // 检索完成且命中结果
       NoMatch,                     // 检索完成，当前授权 Vault 无匹配（不代表事实不存在）
       PartialIndex { note: String }, // 部分索引/Vault 不可用或被过滤，结果不完整
       Unavailable { error: String }, // 存储/索引故障，绝不伪装为 NoMatch
   }
   ```
3. **可解释加性+乘性 `ScoreBreakdown`（明确标注为“检索排序分”，绝非“客观真概率”）**：
   - **加性分项（Additive）**：
     - `lexical_bm25`：FTS5 BM25 归一化相关性（首要权重，OpenFact Q25）
     - `surface_anchor_match`：`surface` / `sub_anchors` / `aliases` 精确或前缀命中加成
     - `scope_match`：`subject` / `component` / `version_range` 匹配加成
     - `evidence_tier_bonus`：`IndependentlyReproduced` > `Verified` > `Observed` > `Hypothesis`
     - `reuse_yield_bonus`：历史跨会话复用正向反馈（`positive_yield_cnt`）适度加成（设上限防马太效应）
   - **乘性系数（Multiplicative）**：
     - `scope_drift_factor`：目标版本/环境与事实 `Scope` 存在已知偏差时乘以衰减系数（如 `0.65`），同时强制附带显式警示 `[SCOPE DRIFT: fact verified for <X>, current target <Y>]`
     - `dispute_factor`：`Contested` 事实不隐藏，但在排序与展示上强制带争议标记
     - `lifecycle_factor`：`Active = 1.0`、`LowPriority = 0.75`（`Archived` / `Staged` / `Refuted` 默认不入主结果，需显式参数查询）
4. **正负向分栏输出与非权威护栏**：
   - `fact_search` 返回结构将 `verified_and_active`（正向不变量/观察/机理/约束）、`hypotheses`（未验证假设）、`bounded_negative_findings`（受限负向结论，完整展示 `closure_proof`、`tested_scope`、`untested_gap`）与 `contested_warnings` 分栏呈现；
   - 明确附带非权威提示：负向记录仅反映历史有限覆盖范围，**不得自动停止当前审计或研究**。

---

## 6. Vault 隔离、安全边界与双形态 OpenFact Pack 导出/分享规范

### 6.1 Vault 与可见性治理

- 默认路径：`$QIOQIO_HOME/facts/facts.db`（由 `QioqioHome::facts_dir()` 解析，支持 `QIOQIO_FACTS_DIR` 与 Profile 覆写）。
- 推荐逻辑 Vault 命名约定（纯字符串命名空间，内核不做领域硬编码）：
  - `global`：跨领域通用事实
  - `domain/<name>`：长期垂直域积累（如 `domain/os-internals`、`domain/browser`、`domain/smart-contract`、`domain/compiler`、`domain/ml-infra`）
  - `engagement/<project>`：具体项目/客户/靶场隔离池（写隔离，防止 NDA 或单次项目细节污染通用域）
- **晋升工作流（`fact promote`）**：从 `engagement/<project>` 挑选可复用通用事实，过脱敏与去项目化审核后晋升到 `domain/<name>` 或 `global`，同时记录 `CurationEvent(Promote)` 保留溯源链。
- **不可信仓库防线**：复用并对齐 `memory_history::is_untrusted_mode`；当会话运行于 `--untrusted-repo` / 只读根文件系统 / 审计只读场景时，硬禁止从 `workdir` 自动发现或挂载任何事实库文件。

### 6.2 双形态 OpenFact Pack 规范（导出、导入与上传分享预留）

同时支持两种 100% 同构形态：
- **目录形态**（`--format dir`）：直接输出目录，所有 JSONL 按 `(id)` 字典序确定性排列，**零无意义 Diff，天然适配 Git 仓库托管、分支协作与 Pull Request 审查分享**。
- **单文件归档形态**（`--format archive`，默认后缀 `.ofpack.tar.gz`）：将同构目录打成确定性 tar（固定 mtime/uid/gid/排序）+ gzip，便于直接上传网盘、对象存储、论坛或未来的 OpenFact Hub。

目录/归档结构：
```text
<pack-root>/
├── manifest.json          # schema_version, bundle_id, export_mode(full|delta), since_rev/ts,
│                          # vaults, visibility_ceiling, record_counts, sha256_checksums,
│                          # redaction_report, publisher_meta
├── facts.jsonl            # 按 id 排序的 FactRecord（每行 1 条，规范 JSON）
├── evidence_refs.jsonl    # 按 (fact_id, id) 排序的轻量 EvidenceRef
├── relation_edges.jsonl   # 按 id 排序的 RelationEdge
├── entity_aliases.jsonl   # 按 id 排序的 EntityAlias
├── curation_log.jsonl     # 按 (recorded_at, id) 排序的修订审计记录
└── SUMMARY.md             # 自动生成的人类可读概览（可选，不参与机器校验）
```

### 6.3 导出强制脱敏门禁与冲突安全导入

1. **安全导出默认策略**：
   - 默认仅导出 `visibility == Shareable` 且 `lifecycle != Staged` 的记录；导出 `Internal` 或 `Private` 必须显式传 `--include-internal` / `--include-private` 并输出醒目安全警告。
   - **强制脱敏流水线**：导出前所有文本字段（`title`, `claim`, `excerpt`, `locator`, `tested_scope`, `untested_gap`, `note`）自动经过：
     - `M10` `Redactor`（密钥、Token、私钥、凭证模式）；
     - 本机路径泛化（`/home/<user>/...`、`C:\Users\<user>\...`、本机私网/内网主机名按可配置规则替换）；
     - 所有脱敏计数写入 `manifest.json -> redaction_report`，并支持 `--dry-run` 预览审核后再上传。
2. **全量与增量导出（OpenFact Q35）**：
   - 全量快照：`qioqio-harness fact export --vault domain/browser --out ./browser-pack`
   - 增量事件包：`qioqio-harness fact export --vault domain/browser --since 2026-12-01T00:00:00Z --out ./delta.ofpack.tar.gz`（含该时间点以来的新增、修订、争议、证伪、撤回与归档记录）。
3. **冲突安全导入（`fact import`）**：
   - 校验 `manifest.json` 的全部文件 SHA-256，校验失败立即中止（fail-closed）；
   - 同 `id` 同 `content_sha256`：幂等跳过；
   - 同 `id` 更高 `revision`：按修订链追加，保留本地已有独立证据；
   - 不同 `id` 但 `(surface, dimension, scope_subject, scope_component)` 重叠且结论方向矛盾（例如一方 `Invariant`/`Mechanism` 与另一方 `NegativeFinding` 或相反主张）：**绝不覆盖本地事实**，导入后自动建立 `RelationKind::Contradicts` 边并将双方置为 `DisputeState::Contested`；
   - 所有导入记录自动打上 `source_bundle_id`，且默认不允许直接覆盖本机 `IndependentlyReproduced` 状态，防止外部包投毒。
4. **未来上传分享预留（`sync.rs`）**：
   ```rust
   #[async_trait]
   pub trait RemoteSync: Send + Sync {
       async fn push_pack(&self, pack_path: &Path, target: &RemoteTarget) -> FactResult<PushReceipt>;
       async fn pull_pack(&self, target: &RemoteTarget, since: Option<&str>, out_dir: &Path) -> FactResult<PullReceipt>;
   }
   ```
   v1 保持零外网强依赖，Phase 3 可直接挂载 Git Remote / S3 / OpenFact Cloud HTTP API 实现 `fact push` / `fact pull` 而无需改动任何本地表结构或包格式。

---

## 7. 精简 LLM 工具契约、MCP 与 CLI 接口

> **防 Schema 膨胀原则**：暴露给 LLM 的写入工具只保留 5–7 个扁平字段，所有复杂元数据（`origin`、`surface_root`、`closure_proof` 默认值、`visibility` 默认 `private`、`content_sha256`、`revision`）均由 Rust 宿主自动推导与补全。

### 7.1 `M15` Agent 工具集（共 6 个精简工具）

| 工具名 | 方向 | 精简核心参数 | 宿主确定性兜底行为 |
| :--- | :--- | :--- | :--- |
| `fact_search` | 只读 | `query`, `subject?`, `component?`, `version?`, `kind?`, `aspect?`, `include_staged?`, `limit?` | 限定当前 `read_vaults`；返回四态 `QueryStatus`、`ScoreBreakdown`、Scope 漂移提醒与正负向分栏。 |
| `fact_get` | 只读 | `fact_id`, `include_history?`, `include_evidence?` | 返回完整事实、全部 `EvidenceRef`、未截断 `untested_gap`、关联 `RelationEdge` 与修订历史。 |
| `fact_graph` | 只读 | `anchor` (`fact_id` 或 `surface`), `depth?` (默认 2, 上限 4), `relation_kinds?` | 返回以目标为起点的前置条件、可达通道、冲突与替代关系子图（适合追踪多步依赖链）。 |
| `fact_record` | 受门禁写 | `kind`, `title`, `claim`, `surface?`, `aspect?`, `subject?`, `component?`, `version_range?`, `tested_scope?`, `untested_gap?`, `evidence_locator?`, `evidence_summary?`, `wait_condition?`, `excerpt?`, `tags?` | 自动填充 `write_vault`、`visibility=private`、`origin`；无确定性验证证据时最高落为 `Observed`/`Hypothesis`；`NegativeFinding` 强制校验 `tested_scope`/`untested_gap` 与 `closure_proof=BoundedSample`。 |
| `fact_revise` | 受门禁写 | `fact_id`, `action` (`update_claim \| add_evidence \| challenge \| retract \| supersede \| link_edge`), `reason`, `new_claim?`, `evidence_locator?`, `evidence_summary?`, `target_id?`, `relation_kind?` | 走修订/反例/独立复现判定逻辑，写入 `curation_log`；`challenge` 触发 `Contested` 而不删旧记录。 |
| `fact_feedback` | 轻量归因 | `fact_id`, `outcome` (`helpful_yield \| breakthrough \| scope_drift \| misdirection`), `note?` | 仅更新使用计数与来源 `contributor_stats`，不直接篡改事实真伪状态；`misdirection` 自动记入待审线索。 |

### 7.2 `qioqio-harness fact` CLI 与 `fact-mcp`

```bash
# 本地检索与检视
qioqio-harness fact search "AlpcViewSection" --subject windows --version 24H2 --json
qioqio-harness fact get <fact_id> --history --evidence
qioqio-harness fact graph <fact_id_or_surface> --depth 3

# 人工录入、审核与晋升
qioqio-harness fact add --vault domain/browser --kind invariant --title "..." --claim "..." --surface "chromium::v8::maglev"
qioqio-harness fact review                          # 查看 Staged 待复核候选并交互确认/驳回
qioqio-harness fact verify <fact_id> --evidence "..." --reason "..."
qioqio-harness fact promote <fact_id> --to-vault domain/browser --visibility shareable

# 从 M14 / 会话 / 旧经验卡收割
qioqio-harness fact harvest --from-m14 <blackboard.db> [--events <events.jsonl>] --vault engagement/exp1
qioqio-harness fact import-legacy --experience-cards <experience_cards.jsonl> --vault domain/security

# 脱敏导出与冲突安全导入
qioqio-harness fact export --vault domain/browser --format dir --out ./packs/browser --dry-run
qioqio-harness fact export --vault domain/browser --format archive --since 2026-12-01T00:00:00Z --out ./browser-delta.ofpack.tar.gz
qioqio-harness fact import ./browser-delta.ofpack.tar.gz --target-vault imported/community

# 统计与健康检查
qioqio-harness fact stats [--scorecard] [--vault <v>] [--json]

# 外部 Agent 共用的本地 stdio MCP 服务（复用 rmcp，与 bb-mcp 同构）
qioqio-harness fact-mcp [--facts-dir <dir>] [--read-vaults global,domain/browser] [--write-vault engagement/ext] [--read-only]
```

---

## 8. 通用内核 + 多领域外层预设示例（零内核硬编码）

为证明内核的完全领域无关性，同时让你的 4 个近期核心场景开箱即用，外层通过 **Profile Overlay / `SKILL.md` 约定**提供推荐 Vault、寻址格式与 `scope.attributes` 键（内核不校验这些业务键名）：

| 研究领域 | 推荐 `vault` | 推荐 `surface` 语法示例 | 推荐 `scope.attributes` 键 | 典型事实与关系边示例 |
| :--- | :--- | :--- | :--- | :--- |
| **系统组件挖掘** | `domain/os-internals` | `win::ntoskrnl::AlpcViewSection` / `linux::net::nf_tables` | `os_build`, `arch`, `mitigations`, `privilege_level` | `Invariant`(对象引用计数规则)、`Constraint`(KCFG/SMAP)、`NegativeFinding`(已测 ioctl 子集 + `untested_gap`)、`Requires` 边 |
| **浏览器漏洞利用** | `domain/browser` | `chromium::v8::maglev::GraphBuilder` / `chromium::mojo::Port` | `milestone`, `commit`, `engine_flags`, `sandbox_tier` | `Mechanism`(堆布局/越界读原语)、`Constraint`(V8 Sandbox/MiraclePtr)、`Enables` 边串联利用链前置 |
| **通用代码审计** | `domain/code-audit` | `repo::pkg/auth/jwt.go::Verify` | `repo`, `commit`, `language`, `framework` | `Invariant`(鉴权中间件执行顺序)、`NegativeFinding`(已审计入口 + 未覆盖异步路径 `untested_gap`) |
| **智能合约审计** | `domain/smart-contract` | `sol::Vault.sol::deposit` / `evm::erc4626` | `chain`, `compiler`, `standard`, `upgradeability` | `Invariant`(账本守恒式)、`Mechanism`(重入/精度舍入条件)、`Constraint`(只读重入保护) |
| **非安全：软件/编译器/科研（通用验证）** | `domain/compiler` / `domain/distributed-db` / `domain/ml-eval` | `rustc::mir::borrowck` / `postgres::wal::checkpoint` | `version`, `hardware`, `dataset`, `config_hash` | `Observation`(特定配置下尾延迟退化)、`Hypothesis`(待测优化猜想)、`NegativeFinding`(已测工作负载 + 盲区)、`DerivedFrom` 边 |

---

## 9. Workspace 集成清单与分阶段实施里程碑

### 9.1 需要改动/新增的仓库接触点

| 位置 | 变更内容 | 兼容性与护栏 |
| :--- | :--- | :--- |
| `Cargo.toml` | 新增 `crates/facts` 成员（`version.workspace = true`）、`qioqio-facts` 依赖与 `tar`（用于确定性 `.ofpack.tar.gz`） | 必须通过 `python3 scripts/version.py check` |
| `crates/facts/` | 新增纯 Rust 核心库（~6–8 个 150–450 行模块 + 独立测试模块） | 严格遵循 `unsafe_code = "forbid"`、零领域硬编码、单文件规模规范 |
| `crates/profiles/` | `KNOWN_PLUGIN_IDS` 增加 `"m15_fact_cloud"`；`PluginConfigs` 增加 `M15FactCloudConfig`（`facts_dir`, `read_vaults`, `write_vault`, `inject_session_hint`, `max_hint_chars`, `allow_agent_writes`, `auto_harvest_on_stop`）；`QioqioHome::facts_dir()` | **`minimal.toml` 与 `cyber-tsecbench.toml` 默认不启用 `M15`**，保持 5-Lock 契约 100% 零扰动 |
| `crates/plugins/src/m15_fact_cloud/` | 新增薄插件 `FactCloudPlugin` + 6 个精简工具 + `before_agent` 轻量提示 + `M10 Redactor` 桥接 | 与 `M04`/`M14` 互不冲突；无硬编码领域关键词 |
| `crates/adapters/src/fact_mcp.rs` | 新增 `FactMcpServer`（`rmcp` stdio MCP） | 遵循与 `blackboard_mcp.rs` 相同的输入校验与 fail-closed 规范 |
| `crates/cli/` | 新增 `fact` 与 `fact-mcp` 子命令、`wiring/plugin_configs.rs` & `assembly.rs` 接线 | 新增端到端测试，验证 `web_research_tsecbench_lock` 零回归 |
| `crates/desktop/` | `domain/modules_catalog.rs` 注册 `M15`（`m15_fact_cloud`、中英文标题/简介、Vault/开关配置项）及图标映射 | 跑 `./crates/desktop/scripts/run-ui-tests.sh --all` 验证 |

### 9.2 分阶段实施计划（Milestones）

- **Milestone 1 — `crates/facts` 核心引擎与存储闭环**
  - 完成 `model.rs`、`surface.rs`、`epistemic.rs`、SQLite WAL + FTS5 DDL、`write`/`query`/`graph`/`scorecard`、`ScoreBreakdown` 与完整单元测试（含反假证伪、独立复现、并发读写、四态查询、冲突转 `Disputed`）。
- **Milestone 2 — 双形态 OpenFact Pack 导出/导入与脱敏流水线**
  - 完成 `pack/`（确定性目录模式 + `.ofpack.tar.gz`、默认 `shareable`-only + 脱敏回调 + 路径清洗 + `redaction_report`、`--since` 增量导出、SHA-256 校验、冲突安全导入、预留 `RemoteSync` trait）与往返一致性测试。
- **Milestone 3 — `M15` 插件、Profiles 与 `harvest` 收割桥接**
  - 完成 `qioqio-profiles` 注册、`crates/plugins/src/m15_fact_cloud/`（`before_agent` 轻量目录提示 + 6 个精简工具 + 不可信仓库防御）、`M14` `blackboard.db`/`events.jsonl` 与旧 `experience_cards.jsonl` 收割导入器。
- **Milestone 4 — CLI (`fact` / `fact-mcp`) + Desktop 模块开关 + 端到端验收**
  - 接入 `qioqio-harness fact ...`、`qioqio-harness fact-mcp`、`crates/cli/src/wiring/` 与 Desktop `Settings → Modules` 注册；新增跨会话真实复用 E2E 测试，覆盖 OpenFact §7.4 全部验收矩阵。
- **Phase 2（后续迭代，不在 v1 阻塞路径）**
  - 事实云可视化工作台（原生 GPUI 或轻量本地浏览页：状态分栏、结构聚类树、前置关系图谱、候选审批队列、来源评分卡与一键导出预览）；
  - 可选 `RemoteSync` 实现（Git Remote / HTTP OpenFact Hub 推送与增量订阅拉取）；
  - 可选外置重排器插件（实现 `SearchReranker` trait）。

---

## 10. 验收矩阵与校验命令（Acceptance Gates）

### 10.1 功能与安全验收场景（对齐 OpenFact §7.4 + 反假证伪要求）

| 场景 | 预期结果（必须有自动化测试覆盖） |
| :--- | :--- |
| Agent A 写入带 Scope 与 Evidence 的观察/机理 | 持久化落库；无确定性验证证据时宿主强制为 `Observed`/`Hypothesis`，不自封 `Verified` |
| Agent B 在另一获授权会话检索 | `before_agent` 收到轻量目录提示；`fact_search` 命中并带 `ScoreBreakdown`、证据引用与前置图 |
| 未验证假设被检索 | 独立分栏展示为 `Hypothesis`，绝不伪装为 `Verified` |
| Agent 写 `NegativeFinding` 漏填盲区或因超时触发 | `EnvError` 被硬拒；缺 `tested_scope`/`untested_gap` 被硬拒；合法写入默认 `BoundedSample` 且 `untested_gap` 零截断 |
| 新反例或外部导入冲突出现 | 不覆盖原事实，自动建立 `Contradicts` 边并标为 `Contested`，双方证据并存 |
| 独立会话复现 vs 同会话重复引用 | 仅无共同上游衍生键的独立复现才晋升 `IndependentlyReproduced`；同源复制不晋升 |
| 版本/平台 Scope 不匹配 | 检索结果触发 `scope_drift_factor` 降权并附带显式 `[SCOPE DRIFT]` 提示 |
| 无结果 / 索引不全 / 存储故障 | 严格区分 `NoMatch`、`PartialIndex`、`Unavailable`，不混淆 |
| 不可信仓库与 Vault 隔离 | `--untrusted-repo` 不加载目标仓库内事实库；未授权 Vault 不泄露任何记录 |
| 脱敏导出与增量往返 | 默认仅导出 `Shareable`；私钥/Token/本机路径被脱敏并写入 `redaction_report`；目录与 `.ofpack.tar.gz` 导出-导入往返完全一致 |
| 现有回归锁保护 | `cyber-tsecbench.toml` 5-Lock 契约、`minimal.toml` 基线、`version.py check` 全部零回归 |

### 10.2 交付校验命令

```bash
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --locked -p qioqio-facts
cargo test --locked -p qioqio-plugins m15_fact_cloud
cargo test --locked -p qioqio-cli --test web_research_tsecbench_lock
python3 scripts/version.py check
./crates/desktop/scripts/run-ui-tests.sh --all
```

---

## 11. 真实感事实样例库（Concrete Examples）

> 说明：以下全部为**说明性示例**，用于直观展示存储结构、反假证伪边界、关系边图谱、通用领域适配以及 AI 检索时实际看到的返回形态，不代表实际未公开漏洞。

### 样例 1：系统组件挖掘 — 组件硬不变量（`Invariant` · `Verified`）

```json
{
  "id": "019b2e10-8a11-7000-8000-000000000001",
  "vault": "domain/os-internals",
  "visibility": "private",
  "kind": "invariant",
  "title": "ALPC Section View 映射引用计数在 Port 断开前不释放底层 Section 对象",
  "claim": "在目标版本内核中，通过 NtAlpcCreateSectionView 映射的视图只要仍挂接于未关闭的 ALPC 通信端口视图链表，即使客户端进程解除用户态映射，内核态 _ALPC_COMPLETION_LIST / Section 对象引用计数仍保持 >= 1，直到显式调用 NtAlpcDeleteSectionView 或端口句柄彻底 rundown。",
  "surface": "win::ntoskrnl::AlpcpCreateView",
  "surface_root": "win",
  "dimension": "state_and_identity",
  "sub_anchors": ["NtAlpcCreateSectionView", "NtAlpcDeleteSectionView", "_KALPC_VIEW", "AlpcpPortRundown"],
  "scope": {
    "subject": "windows-kernel",
    "component": "ntoskrnl/alpc",
    "version_range": "Win11 23H2..24H2 (22631..26100.2033)",
    "environment": "x64",
    "preconditions": ["已建立有效 ALPC 连接端口对"],
    "attributes": { "arch": "x64", "privilege_level": "medium_il_to_kernel" }
  },
  "testability": "testable_now",
  "verification_status": "verified",
  "dispute_state": "none",
  "lifecycle": "active",
  "tags": ["alpc", "refcount", "object-lifetime", "ntoskrnl"],
  "origin": { "origin_key": "human:hunter", "role": "researcher" },
  "evidence_refs": [
    {
      "relation": "supports",
      "evidence_kind": "static_citation",
      "locator": "pdb://ntoskrnl.exe/sha256:9f3a.../AlpcpCreateView+0x14c",
      "summary": "反汇编确认 ObReferenceObjectByPointer 在挂入 ViewListHead 前递增，且仅在 AlpcpDeleteView 路径配对递减。"
    },
    {
      "relation": "supports",
      "evidence_kind": "runtime_trace",
      "locator": "event://sess-2026-12-08/ev-4821",
      "summary": "WinDbg 内核断点在 UnmapViewOfFile 后 !object 显示 PointerCount 仍维持 2。"
    }
  ]
}
```

### 样例 2：浏览器漏洞利用 — 独立复现机理 + 前置依赖图（`Mechanism` · `IndependentlyReproduced`）

```json
{
  "id": "019b2e10-8a11-7000-8000-000000000002",
  "vault": "domain/browser",
  "visibility": "shareable",
  "kind": "mechanism",
  "title": "Maglev 冗余 CheckMaps 消除在跨原型链 Transition 后残留旧 Map 假设",
  "claim": "当函数在 Maglev 编译期观测到单一稳态 FastProperties Map，且中间经过未标记写副作用的内置辅助调用触发原型链属性重配置时，CheckMaps 消除会导致后续字段加载沿用旧偏移，在受控对象布局下可稳定构造成相邻 JSArray length 字段改写（需配合 V8 Sandbox 内地址原语进一步升级）。",
  "excerpt": "// 精简机理骨架（非完整利用载荷）\nfunction trigger(o, cb) {\n  let v = o.a;       // 记录初始 Map M1\n  cb();              // 触发未建模的 Map transition M1 -> M2\n  return o.b;        // 消除第二次 CheckMaps 后按 M1 偏移读取\n}",
  "surface": "chromium::v8::maglev::KnownNodeAspects",
  "surface_root": "chromium",
  "dimension": "computation_and_transform",
  "sub_anchors": ["MaglevGraphBuilder::BuildCheckMaps", "ClearUnstableNodeAspects"],
  "scope": {
    "subject": "chromium-v8",
    "component": "v8/compiler/maglev",
    "version_range": "M130..M132 (fixed in commit a81c92f)",
    "environment": "x64 Linux/Windows, --maglev enabled (default)",
    "preconditions": ["目标构建开启 Maglev 且未含修复提交 a81c92f"],
    "attributes": { "sandbox_tier": "v8_sandbox_enabled", "engine_flags": "default" }
  },
  "wait_condition": "若需突破 V8 Sandbox 到进程任意读写，仍需额外关联 sandbox-escape 约束绕过原语",
  "testability": "testable_now",
  "verification_status": "independently_reproduced",
  "dispute_state": "none",
  "lifecycle": "active",
  "skill_refs": ["v8-maglev-ir-debugging"],
  "tags": ["v8", "maglev", "checkmaps", "type-confusion", "oob"],
  "evidence_refs": [
    {
      "relation": "supports",
      "evidence_kind": "deterministic_check",
      "locator": "event://sess-2026-11-19/m07-d8-asan-pass",
      "upstream_lineage_key": "run:d8-m131-repro-01",
      "summary": "d8 --trace-maglev-graph-building 复现越界读写，M07 断言退出码与崩溃签名一致。"
    },
    {
      "relation": "supports",
      "evidence_kind": "reproduction_run",
      "locator": "event://sess-2026-12-03/clean-room-m132",
      "upstream_lineage_key": "run:independent-m132-win-02",
      "summary": "另一独立会话在 Windows M132 release 构建按最小骨架独立复现（不同上游谱系，触发晋升 IndependentlyReproduced）。"
    }
  ],
  "relation_edges": [
    { "relation_kind": "enables", "fidelity": "direct", "to_id": "fact:v8-caged-heap-rw-primitive", "note": "通过相邻 JSArray length 改写获得沙箱内任意读写" },
    { "relation_kind": "requires", "fidelity": "direct", "to_id": "fact:v8-sandbox-constraint-m132", "note": "受 V8 Sandbox 边界约束，无法直接越出 4GB cage" }
  ]
}
```

### 样例 3：智能合约 / 代码审计 — 反假证伪受限负向结论（`NegativeFinding` · `BoundedSample`）

```json
{
  "id": "019b2e10-8a11-7000-8000-000000000003",
  "vault": "engagement/defi-vault-2026q4",
  "visibility": "private",
  "kind": "negative_finding",
  "title": "Vault.deposit 同步单资产路径未复现经典首存通胀攻击",
  "claim": "在标准 ERC-20（无转账手续费、无回调钩子）单次 deposit→redeem 同步序列中，因合约启用了 1e6 虚拟 shares 偏移（_decimalsOffset() == 6），直接向金库转入 1e21 wei 捐赠资产未能使后续 1 wei 存款者的 shares 归零。",
  "surface": "sol::src/Vault.sol::deposit",
  "surface_root": "sol",
  "dimension": "computation_and_transform",
  "sub_anchors": ["_decimalsOffset", "previewDeposit", "totalAssets"],
  "scope": {
    "subject": "acme-yield-vault",
    "component": "core/Vault.sol",
    "version_range": "commit 4d8e12a",
    "environment": "solc 0.8.24, Foundry fuzz 10k runs",
    "preconditions": ["underlying 为标准无钩子 ERC-20"],
    "attributes": { "chain": "ethereum", "standard": "erc4626", "solc": "0.8.24" }
  },
  "testability": "testable_now",
  "verification_status": "verified",
  "dispute_state": "none",
  "lifecycle": "active",
  "closure_proof": "bounded_sample",
  "tested_scope": "仅覆盖单策略同步 deposit/mint/redeem + 标准无回调 ERC-20 + 捐赠额 <= 1e21 wei（Foundry 10k fuzz）",
  "untested_gap": "尚未覆盖：1) 跨策略 rebalance 回调期间的只读重入 totalAssets() 瞬态偏差；2) ERC-777 / fee-on-transfer 代币接入；3) 极端小精度(6 decimals)资产叠加策略亏损后的舍入边界",
  "tags": ["erc4626", "inflation", "rounding", "negative-bounded"]
}
```

### 样例 4：冲突反例与争议并存（`Contested` + `Contradicts` 边）

当后续独立审计发现「在 `rebalance()` 回调窗口期确实存在 `totalAssets()` 瞬态失真」时，AI 调用 `fact_revise(action="challenge")` 或新增竞争事实并关联 `Contradicts`：
- 旧事实（样例 3）**不被删除**，其 `tested_scope` 与 `untested_gap` 清晰证明了旧测试为何没命中；
- 新事实（`kind="mechanism"`, `surface="sol::src/Vault.sol::rebalance"`）通过 `RelationKind::Contradicts`（或 `Qualifies`）与样例 3 互连，并写入 `curation_log`，后续任何会话查 `Vault.sol` 时都会同时看到正反证据与适用边界差异。

### 样例 5：非安全通用研发场景 — 数据库存储引擎性能观察（证明 100% 领域无关）

```json
{
  "id": "019b2e10-8a11-7000-8000-000000000005",
  "vault": "domain/distributed-db",
  "visibility": "shareable",
  "kind": "observation",
  "title": "PostgreSQL 16 在 NVMe + full_page_writes=on 下 checkpoint 初期触发 P99 写延迟尖峰",
  "claim": "在 64GB shared_buffers、checkpoint_completion_target=0.9、高随机更新负载下，若未调大 max_wal_size，checkpoint 切换后首 30 秒因大量全页写（FPW）产生 4.2× 写放大，导致 P99 事务延迟从 4ms 升至 38ms；将 max_wal_size 从 4GB 提至 32GB 后 P99 回落至 6.5ms。",
  "surface": "postgres::wal::checkpoint",
  "surface_root": "postgres",
  "dimension": "runtime_and_trace",
  "sub_anchors": ["CreateCheckPoint", "full_page_writes", "max_wal_size"],
  "scope": {
    "subject": "postgresql",
    "component": "storage/wal",
    "version_range": "16.2..16.4",
    "environment": "Linux 6.8, ext4, NVMe Gen4, 64GB RAM",
    "preconditions": ["随机 UPDATE 占比 > 70%", "full_page_writes = on"],
    "attributes": { "workload": "pgbench-tpcb-like", "fs": "ext4" }
  },
  "testability": "testable_now",
  "verification_status": "verified",
  "dispute_state": "none",
  "lifecycle": "active",
  "tags": ["postgres", "wal", "fpw", "tail-latency"]
}
```

### 样例 6：实战效果 — 新会话中 AI 调用 `fact_search` 实际看到什么？

假设 AI 在一个新会话中正在研究 **Chromium M134** 的 Maglev，它先在启动时收到 1 行轻量目录提示，随后按需调用 `fact_search(query="maglev CheckMaps", subject="chromium-v8", version="M134")`：

```json
{
  "status": "found",
  "searched_vaults": ["global", "domain/browser"],
  "verified_and_active": [
    {
      "fact_id": "019b2e10-8a11-7000-8000-000000000002",
      "kind": "mechanism",
      "verification_status": "independently_reproduced",
      "dispute_state": "none",
      "title": "Maglev 冗余 CheckMaps 消除在跨原型链 Transition 后残留旧 Map 假设",
      "surface": "chromium::v8::maglev::KnownNodeAspects",
      "scope_warning": "[SCOPE DRIFT] 事实适用范围 'M130..M132 (fixed in commit a81c92f)' 与当前目标 'M134' 不匹配——请仅作变体/同类模式线索，勿直接假设存在。",
      "wait_condition": "若需突破 V8 Sandbox 到进程任意读写，仍需额外关联 sandbox-escape 约束绕过原语",
      "evidence_count": 2,
      "independent_lineages": 2,
      "related_edges_preview": ["enables -> fact:v8-caged-heap-rw-primitive", "requires -> fact:v8-sandbox-constraint-m132"],
      "score_breakdown": {
        "note": "retrieval_rank_only_not_truth_probability",
        "final_score": 1.18,
        "additive": { "lexical_bm25": 0.92, "surface_anchor_match": 0.35, "scope_match": 0.20, "evidence_tier_bonus": 0.25, "reuse_yield_bonus": 0.10 },
        "multiplicative": { "scope_drift_factor": 0.65, "lifecycle_factor": 1.0 }
      }
    }
  ],
  "hypotheses": [],
  "bounded_negative_findings": [
    {
      "fact_id": "019b2e10-8a11-7000-8000-000000000099",
      "closure_proof": "bounded_sample",
      "title": "Maglev Array.prototype.map 路径在 M133 默认配置下未观测到同类消除缺陷",
      "tested_scope": "仅覆盖内置 Array.prototype.map 无自定义 Symbol.species 场景",
      "untested_gap": "未覆盖自定义 Symbol.species、Proxy 原型链与 TurboMaglev 联合内联路径",
      "guardrail": "NON-AUTHORITY: 受限历史负向记录，不得据此停止当前目标审计。"
    }
  ]
}
```

