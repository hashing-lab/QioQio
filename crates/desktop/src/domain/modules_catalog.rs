use serde::{Deserialize, Serialize};

use crate::i18n::{Locale, tr};

/// Configuration scope for hot-pluggable Harness modules (`Global -> Project -> Session`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleScope {
    #[default]
    Global,
    Project,
    Session,
}

impl ModuleScope {
    pub const ALL: [Self; 3] = [Self::Global, Self::Project, Self::Session];

    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Global => 0,
            Self::Project => 1,
            Self::Session => 2,
        }
    }

    #[must_use]
    pub const fn from_index(idx: usize) -> Self {
        match idx {
            1 => Self::Project,
            2 => Self::Session,
            _ => Self::Global,
        }
    }

    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Global => tr(locale, "Global", "全局"),
            Self::Project => tr(locale, "Project", "项目"),
            Self::Session => tr(locale, "Session", "当前会话"),
        }
    }
}

/// Plugin durability tier matching `qioqio_core::Durability`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ModuleDurability {
    Substrate,
    Capability,
    Scaffold,
}

impl ModuleDurability {
    pub const ALL: [Self; 3] = [Self::Substrate, Self::Capability, Self::Scaffold];

    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Substrate => tr(locale, "Substrate", "基础基座"),
            Self::Capability => tr(locale, "Capability", "能力增强"),
            Self::Scaffold => tr(locale, "Scaffold", "临时脚手架"),
        }
    }

    #[must_use]
    pub const fn short_label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Substrate => tr(locale, "Substrate", "基础层"),
            Self::Capability => tr(locale, "Capability", "能力层"),
            Self::Scaffold => tr(locale, "Scaffold", "脚手架"),
        }
    }
}

/// Filter selector for the Modules Settings toolbar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ModuleFilter {
    #[default]
    All,
    Substrate,
    Capability,
    Scaffold,
}

impl ModuleFilter {
    pub const ALL: [Self; 4] = [
        Self::All,
        Self::Substrate,
        Self::Capability,
        Self::Scaffold,
    ];

    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::All => 0,
            Self::Substrate => 1,
            Self::Capability => 2,
            Self::Scaffold => 3,
        }
    }

    #[must_use]
    pub const fn from_index(idx: usize) -> Self {
        match idx {
            1 => Self::Substrate,
            2 => Self::Capability,
            3 => Self::Scaffold,
            _ => Self::All,
        }
    }

    #[must_use]
    pub const fn matches(self, durability: ModuleDurability) -> bool {
        match self {
            Self::All => true,
            Self::Substrate => matches!(durability, ModuleDurability::Substrate),
            Self::Capability => matches!(durability, ModuleDurability::Capability),
            Self::Scaffold => matches!(durability, ModuleDurability::Scaffold),
        }
    }

    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::All => tr(locale, "All", "全部"),
            Self::Substrate => tr(locale, "Substrate", "基础层"),
            Self::Capability => tr(locale, "Capability", "能力层"),
            Self::Scaffold => tr(locale, "Scaffold", "脚手架"),
        }
    }
}

/// KV-Cache prefix stability impact when toggling a module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleKvImpact {
    Live,
    ResetPrefix,
}

/// Curated one-click presets applicable to any scope (`Global` / `Project` / `Session`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModulePreset {
    Minimal,
    SoftwareDev,
    Full,
    SafetyOnly,
}

impl ModulePreset {
    pub const ALL: [Self; 4] = [
        Self::Minimal,
        Self::SoftwareDev,
        Self::Full,
        Self::SafetyOnly,
    ];

    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::SoftwareDev => "software-dev",
            Self::Full => "full",
            Self::SafetyOnly => "safety-only",
        }
    }

    #[must_use]
    pub const fn title_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Minimal => tr(locale, "Minimal Default (6)", "精简默认 (6)"),
            Self::SoftwareDev => tr(locale, "Software Dev (12)", "软件研发 (12)"),
            Self::Full => tr(locale, "Full Suite (13)", "全部启用 (13)"),
            Self::SafetyOnly => tr(locale, "Safety Core (2)", "最小安全 (2)"),
        }
    }

    #[must_use]
    pub const fn desc_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Minimal => tr(
                locale,
                "Desktop default baseline (skills, hygiene, sandbox, safety, subagents, compressor)",
                "桌面端默认基线（技能、洁净、沙箱、安全、子代理编排、压缩）",
            ),
            Self::SoftwareDev => tr(
                locale,
                "Search, blackboard, verifier, router, orchestrator & scaffolds (all except blind critic)",
                "覆盖代码检索、黑板、构建验证、模型路由、多智能体与脚手架（除盲审外全部开启）",
            ),
            Self::Full => tr(
                locale,
                "Enable all 13 M01–M13 modules including M08 Clean Critic blind review",
                "开启全部 13 个 M01–M13 模块，包含 M08 洁净盲审与引文核验",
            ),
            Self::SafetyOnly => tr(
                locale,
                "Leanest footprint: M06 Sandbox Isolation + M10 Safety Guard only",
                "极简模式：仅保留 M06 沙箱隔离与 M10 安全护栏",
            ),
        }
    }

    #[must_use]
    pub fn enables(self, module_id: &str) -> bool {
        match self {
            Self::Minimal => is_minimal_default_enabled(module_id),
            Self::SoftwareDev => module_id != "m08_clean_critic",
            Self::Full => true,
            Self::SafetyOnly => {
                matches!(module_id, "m06_sandbox_isolation" | "m10_safety_guard")
            }
        }
    }
}

/// Static descriptor for one standard hot-pluggable Harness module (`M01`–`M13`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModuleSpec {
    pub code: &'static str,
    pub id: &'static str,
    pub title_en: &'static str,
    pub title_zh: &'static str,
    pub desc_en: &'static str,
    pub desc_zh: &'static str,
    pub detail_en: &'static str,
    pub detail_zh: &'static str,
    pub durability: ModuleDurability,
    pub kv_impact: ModuleKvImpact,
    pub default_enabled: bool,
}

impl ModuleSpec {
    #[must_use]
    pub const fn title_for(self, locale: Locale) -> &'static str {
        match locale {
            Locale::EnUs => self.title_en,
            Locale::ZhCn => self.title_zh,
        }
    }

    #[must_use]
    pub const fn desc_for(self, locale: Locale) -> &'static str {
        match locale {
            Locale::EnUs => self.desc_en,
            Locale::ZhCn => self.desc_zh,
        }
    }

    #[must_use]
    pub const fn detail_for(self, locale: Locale) -> &'static str {
        match locale {
            Locale::EnUs => self.detail_en,
            Locale::ZhCn => self.detail_zh,
        }
    }

    #[must_use]
    pub fn matches_query(self, query_lower: &str) -> bool {
        if query_lower.is_empty() {
            return true;
        }
        self.code.to_ascii_lowercase().contains(query_lower)
            || self.id.to_ascii_lowercase().contains(query_lower)
            || self.title_en.to_ascii_lowercase().contains(query_lower)
            || self.title_zh.to_ascii_lowercase().contains(query_lower)
            || self.desc_en.to_ascii_lowercase().contains(query_lower)
            || self.desc_zh.to_ascii_lowercase().contains(query_lower)
    }
}

/// Authoritative catalog of all 13 hot-pluggable Harness modules (`M01`–`M13`).
/// Kept in 1:1 parity with `qioqio_profiles::KNOWN_PLUGIN_IDS` (verified by unit tests).
pub const HOT_PLUG_MODULES: &[ModuleSpec] = &[
    ModuleSpec {
        code: "M01",
        id: "m01_exact_search",
        title_en: "Exact Search",
        title_zh: "精确代码检索",
        desc_en: "Audited ripgrep & ast-grep structural code search tools",
        desc_zh: "提供 audited_rg 与 ast-grep 结构化代码检索工具",
        detail_en: "Registers workspace-scoped exact text & AST search tools respecting denied paths and output caps.",
        detail_zh: "注册受路径安全规则约束的精确全文与抽象语法树检索工具，避免盲目扫描。",
        durability: ModuleDurability::Substrate,
        kv_impact: ModuleKvImpact::ResetPrefix,
        default_enabled: false,
    },
    ModuleSpec {
        code: "M02",
        id: "m02_progressive_skills",
        title_en: "Progressive Skills",
        title_zh: "渐进式技能披露",
        desc_en: "Index and lazily load SKILL.md playbooks & AGENTS.md maps",
        desc_zh: "索引并按需渐进加载 SKILL.md 技能与 AGENTS.md 导航",
        detail_en: "Keeps prompts lean by exposing a compact skill catalog upfront and loading full skill bodies only on demand.",
        detail_zh: "首轮仅注入轻量技能索引，仅在触发具体任务时按需展开完整技能文档以节省上下文。",
        durability: ModuleDurability::Substrate,
        kv_impact: ModuleKvImpact::ResetPrefix,
        default_enabled: true,
    },
    ModuleSpec {
        code: "M03",
        id: "m03_deferred_tools",
        title_en: "Deferred Tools & CodeMode",
        title_zh: "延迟工具与批执行",
        desc_en: "Defer cold tool schemas behind tool_search & CodeMode batching",
        desc_zh: "通过 tool_search 按需解锁冷门工具并支持 CodeMode 批处理",
        detail_en: "Shrinks static tool definitions in the prompt prefix and unlocks cold tools dynamically via search.",
        detail_zh: "延后暴露低频工具 schema，减少每轮 token 消耗并支持多工具批量编排执行。",
        durability: ModuleDurability::Substrate,
        kv_impact: ModuleKvImpact::ResetPrefix,
        default_enabled: false,
    },
    ModuleSpec {
        code: "M04",
        id: "m04_state_blackboard",
        title_en: "State Blackboard",
        title_zh: "结构化状态黑板",
        desc_en: "Shared multi-agent facts, deliverables & intent lease locks",
        desc_zh: "多智能体共享事实账本、交付物追踪与意图租约锁",
        detail_en: "Persists verified facts, attempt gates, and exclusive resource leases backed by JSONL-Git or SQLite WAL.",
        detail_zh: "通过 JSONL-Git 或 SQLite WAL 持久记录跨回合事实、尝试记录与防冲突租约。",
        durability: ModuleDurability::Substrate,
        kv_impact: ModuleKvImpact::ResetPrefix,
        default_enabled: false,
    },
    ModuleSpec {
        code: "M05",
        id: "m05_context_hygiene",
        title_en: "Context Hygiene",
        title_zh: "上下文洁净与压缩",
        desc_en: "L1 large tool output spilling & L2 pinned-rule compaction",
        desc_zh: "大体积工具输出自动溢写落盘与保留约束的 L2 压缩",
        detail_en: "Spills oversized tool outputs to disk pointers and preserves [PINNED] constraints across context compactions.",
        detail_zh: "将超长输出自动转存为文件引用，并在上下文压缩时牢牢固定 [PINNED] 安全约束。",
        durability: ModuleDurability::Capability,
        kv_impact: ModuleKvImpact::Live,
        default_enabled: true,
    },
    ModuleSpec {
        code: "M06",
        id: "m06_sandbox_isolation",
        title_en: "Sandbox Isolation",
        title_zh: "沙箱生命周期管理",
        desc_en: "Provision isolated worktrees/containers and write-conflict checks",
        desc_zh: "自动管理工作树/容器隔离沙箱与并行写冲突检测",
        detail_en: "Manages sandbox provisioning, OS-level restrictions, and serialized merge queues for parallel edits.",
        detail_zh: "自动分配与回收隔离沙箱环境，并协调多线程/多工作树的串行合入队列。",
        durability: ModuleDurability::Substrate,
        kv_impact: ModuleKvImpact::Live,
        default_enabled: true,
    },
    ModuleSpec {
        code: "M07",
        id: "m07_deterministic_verifier",
        title_en: "Deterministic Verifier",
        title_zh: "确定性验证门控",
        desc_en: "Enforce build & test verification checklist before completion",
        desc_zh: "任务结束前执行确定性构建与测试门控校验清单",
        detail_en: "Runs configured build/test commands after file writes and blocks premature turn completion on failures.",
        detail_zh: "在发生代码修改后强制运行构建与测试命令，验证不通过时自动要求智能体修复。",
        durability: ModuleDurability::Substrate,
        kv_impact: ModuleKvImpact::Live,
        default_enabled: false,
    },
    ModuleSpec {
        code: "M08",
        id: "m08_clean_critic",
        title_en: "Clean Critic",
        title_zh: "洁净盲审与引文核验",
        desc_en: "Independent blind critic review & line/symbol citation checks",
        desc_zh: "独立匿名盲审评审员与代码文件/行号/符号引文核验",
        detail_en: "Strips author bias for independent review and validates cited file paths, line ranges, and symbols before finish.",
        detail_zh: "送审前剥离作者身份以消除确认偏差，并对回复中引用的代码路径、行号与符号进行实证校验。",
        durability: ModuleDurability::Capability,
        kv_impact: ModuleKvImpact::ResetPrefix,
        default_enabled: false,
    },
    ModuleSpec {
        code: "M09",
        id: "m09_model_router",
        title_en: "Model Router",
        title_zh: "模型路由与推理三明治",
        desc_en: "Stage-aware routing & high/medium/high Reasoning Sandwich",
        desc_zh: "按规划/执行/验证阶段自动调度模型与推理深度",
        detail_en: "Allocates higher reasoning effort to planning & verification while keeping routine execution fast and economical.",
        detail_zh: "在规划与最终验证阶段自动提升推理深度，在常规执行阶段保持高吞吐与低成本。",
        durability: ModuleDurability::Substrate,
        kv_impact: ModuleKvImpact::Live,
        default_enabled: false,
    },
    ModuleSpec {
        code: "M10",
        id: "m10_safety_guard",
        title_en: "Safety Guard",
        title_zh: "安全护栏与密钥脱敏",
        desc_en: "Path/command guards, secret redaction, HITL approval & ask_user",
        desc_zh: "敏感路径与高危命令拦截、输出脱敏、人工审批与提问",
        detail_en: "Blocks reads of .env/private keys, intercepts destructive commands for HITL approval, and redacts leaked secrets.",
        detail_zh: "阻断 .env 与私钥读取、对高危破坏性命令触发 HITL 人工审批，并对输出与日志中的密钥自动脱敏。",
        durability: ModuleDurability::Substrate,
        kv_impact: ModuleKvImpact::ResetPrefix,
        default_enabled: true,
    },
    ModuleSpec {
        code: "M11",
        id: "m11_multi_agent_orchestrator",
        title_en: "Multi-Agent Orchestrator",
        title_zh: "多智能体协同编排",
        desc_en: "Swarm topologies & hybrid Native/ACP subagent delegation",
        desc_zh: "支持主从/黑板蜂群/辩论拓扑与 Native/ACP 混合委派",
        detail_en: "Coordinates concurrent worker subagents across native and external ACP runtimes with blackboard synchronization.",
        detail_zh: "编排多个原生与外部 ACP 子智能体并行协作，并通过状态黑板汇总阶段成果。",
        durability: ModuleDurability::Capability,
        kv_impact: ModuleKvImpact::ResetPrefix,
        default_enabled: true,
    },
    ModuleSpec {
        code: "M12",
        id: "m12_temporary_scaffolds",
        title_en: "Temporary Scaffolds",
        title_zh: "90 天临时脚手架",
        desc_en: "Loop detection, error reflection & pre-completion self-check",
        desc_zh: "死循环检测、报错反思注入与完成前自检（可消融测试）",
        detail_en: "Time-boxed 90-day scaffold (expires 2027-02-24) designed for periodic Deletion Test ablation as models improve.",
        detail_zh: "带 90 天生命周期的临时脚手架（到期日 2027-02-24），随底层模型演进可一键关闭或消融评估。",
        durability: ModuleDurability::Scaffold,
        kv_impact: ModuleKvImpact::Live,
        default_enabled: false,
    },
    ModuleSpec {
        code: "M13",
        id: "m13_output_compressor",
        title_en: "Output Compressor",
        title_zh: "输出脱水与时钟感知",
        desc_en: "Lossless CLI output dehydrator, dedup & KV-safe Slot-Clock",
        desc_zh: "终端冗长输出语义脱水、指纹去重与 KV 安全剩余时钟",
        detail_en: "Compresses verbose bash/terminal logs without losing error signals and injects KV-cache-safe wall-clock budget hints.",
        detail_zh: "在保留错误信号的条件下大幅压缩冗长命令输出，并注入不破坏 KV 缓存的耗时预算提醒。",
        durability: ModuleDurability::Capability,
        kv_impact: ModuleKvImpact::Live,
        default_enabled: true,
    },
];

/// Returns `true` when `module_id` is enabled in the built-in CLI `minimal.toml` baseline.
#[must_use]
pub fn is_cli_minimal_baseline_enabled(module_id: &str) -> bool {
    matches!(
        module_id,
        "m02_progressive_skills"
            | "m05_context_hygiene"
            | "m06_sandbox_isolation"
            | "m10_safety_guard"
            | "m13_output_compressor"
    )
}

/// Returns `true` when `module_id` is enabled in Desktop's default baseline
/// (CLI `minimal` baseline plus `m11_multi_agent_orchestrator` for out-of-the-box subagents).
#[must_use]
pub fn is_minimal_default_enabled(module_id: &str) -> bool {
    is_cli_minimal_baseline_enabled(module_id) || module_id == "m11_multi_agent_orchestrator"
}

#[must_use]
pub fn is_known_module_id(module_id: &str) -> bool {
    qioqio_profiles::KNOWN_PLUGIN_IDS.contains(&module_id)
}

#[must_use]
pub fn find_module_spec(module_id: &str) -> Option<&'static ModuleSpec> {
    HOT_PLUG_MODULES.iter().find(|m| m.id == module_id)
}
