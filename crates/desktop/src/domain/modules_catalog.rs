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
            Self::Minimal => tr(locale, "Minimal Default (5)", "精简默认 (5)"),
            Self::SoftwareDev => tr(locale, "Software Dev (12)", "软件研发 (12)"),
            Self::Full => tr(locale, "Full Suite (15)", "全部启用 (15)"),
            Self::SafetyOnly => tr(locale, "Safety Core (2)", "最小安全 (2)"),
        }
    }

    #[must_use]
    pub const fn desc_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Minimal => tr(
                locale,
                "CLI minimal baseline (skills, hygiene, sandbox, safety, compressor)",
                "精简默认基线（技能、洁净、沙箱、安全、输出压缩）",
            ),
            Self::SoftwareDev => tr(
                locale,
                "Search, blackboard, verifier, router, orchestrator & scaffolds (all except blind critic)",
                "覆盖代码检索、黑板、构建验证、模型路由、多智能体与脚手架（除盲审外全部开启）",
            ),
            Self::Full => tr(
                locale,
                "Enable all core & extended modules (incl. M08 Clean Critic, M15 Fact Cloud & M16 Asset Space; excludes opt-in M14, M17 & M18)",
                "开启全部核心与扩展模块（含 M08 洁净盲审、M15 事实云与 M16 资产空间；不含按需开启的 M14、M17 与 M18）",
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
            Self::SoftwareDev => {
                module_id != "m08_clean_critic"
                    && module_id != "m14_frontier_ledger"
                    && module_id != "m15_fact_cloud"
                    && module_id != "m16_asset_space"
                    && module_id != "m17_radix_control"
                    && module_id != "m18_pyrit_redteam"
            }
            Self::Full => {
                module_id != "m14_frontier_ledger"
                    && module_id != "m17_radix_control"
                    && module_id != "m18_pyrit_redteam"
            }
            Self::SafetyOnly => {
                matches!(module_id, "m06_sandbox_isolation" | "m10_safety_guard")
            }
        }
    }
}

/// Static descriptor for one standard hot-pluggable Harness module (`M01`–`M17`).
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
            || module_options_for(self.id).any(|opt| opt.matches_query(query_lower))
    }
}

/// Static descriptor for a configurable per-module capability switch synced into
/// `[plugins.config.<module_id>].<toml_key>` across Global -> Project -> Session layers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModuleOptionSpec {
    /// Canonical dotted key, e.g. `"m11_multi_agent_orchestrator.subagent_to_leader_messaging"`.
    pub key: &'static str,
    /// Owning module ID (`HOT_PLUG_MODULES[*].id`).
    pub module_id: &'static str,
    /// TOML field name inside `[plugins.config.<module_id>]`.
    pub toml_key: &'static str,
    pub title_en: &'static str,
    pub title_zh: &'static str,
    pub desc_en: &'static str,
    pub desc_zh: &'static str,
    pub badge_en: Option<&'static str>,
    pub badge_zh: Option<&'static str>,
    pub default_value: bool,
}

impl ModuleOptionSpec {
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
    pub const fn badge_for(self, locale: Locale) -> Option<&'static str> {
        match locale {
            Locale::EnUs => self.badge_en,
            Locale::ZhCn => self.badge_zh,
        }
    }

    #[must_use]
    pub fn matches_query(self, query_lower: &str) -> bool {
        self.key.to_ascii_lowercase().contains(query_lower)
            || self.toml_key.to_ascii_lowercase().contains(query_lower)
            || self.title_en.to_ascii_lowercase().contains(query_lower)
            || self.title_zh.to_ascii_lowercase().contains(query_lower)
            || self.desc_en.to_ascii_lowercase().contains(query_lower)
            || self.desc_zh.to_ascii_lowercase().contains(query_lower)
            || self
                .badge_en
                .is_some_and(|b| b.to_ascii_lowercase().contains(query_lower))
            || self
                .badge_zh
                .is_some_and(|b| b.to_ascii_lowercase().contains(query_lower))
    }
}

/// Authoritative catalog of configurable per-module boolean capabilities mapped 1:1 to
/// `qioqio_profiles::schema::plugins::PluginConfigs`.
pub const MODULE_OPTIONS: &[ModuleOptionSpec] = &[
    ModuleOptionSpec {
        key: "m01_exact_search.enable_ast_grep",
        module_id: "m01_exact_search",
        toml_key: "enable_ast_grep",
        title_en: "Structural AST Search (ast-grep)",
        title_zh: "结构化 AST 代码检索 (ast-grep)",
        desc_en: "Expose ast_grep_wrapper alongside ripgrep for syntax-aware structural matching.",
        desc_zh: "与 audited_rg 并行启用 ast_grep_wrapper，支持基于语法树的结构化检索。",
        badge_en: None,
        badge_zh: None,
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m03_deferred_tools.enable_codemode",
        module_id: "m03_deferred_tools",
        toml_key: "enable_codemode",
        title_en: "CodeMode Batch Execution",
        title_zh: "CodeMode 批量工具执行",
        desc_en: "Allow batching read/search tool calls inside a single sandboxed CodeMode step.",
        desc_zh: "允许在单步受限 CodeMode 中编排多个只读/检索工具批量执行。",
        badge_en: None,
        badge_zh: None,
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m05_context_hygiene.pin_safety_rules",
        module_id: "m05_context_hygiene",
        toml_key: "pin_safety_rules",
        title_en: "Pin Safety Rules Across Compaction",
        title_zh: "压缩时固定安全约束",
        desc_en: "Keep [PINNED] safety constraints intact whenever L2 context compaction runs.",
        desc_zh: "执行 L2 上下文压缩时始终保留 [PINNED] 安全规则，避免漂移。",
        badge_en: None,
        badge_zh: None,
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m08_clean_critic.verify_citations",
        module_id: "m08_clean_critic",
        toml_key: "verify_citations",
        title_en: "Verify File:Line Citations",
        title_zh: "代码引文行号核验",
        desc_en: "Check cited file paths, line ranges, and symbols before allowing completion.",
        desc_zh: "在结束前校验回复中引用的文件路径、行号范围与符号是否真实存在。",
        badge_en: None,
        badge_zh: None,
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m08_clean_critic.anonymize_author",
        module_id: "m08_clean_critic",
        toml_key: "anonymize_author",
        title_en: "Blind Review Author Anonymization",
        title_zh: "盲审作者身份匿名化",
        desc_en: "Strip model/agent identity tokens prior to independent critic evaluation.",
        desc_zh: "送交独立盲审前剥离作者模型身份标识，消除确认偏见。",
        badge_en: None,
        badge_zh: None,
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m09_model_router.enable_reasoning_sandwich",
        module_id: "m09_model_router",
        toml_key: "enable_reasoning_sandwich",
        title_en: "Reasoning Sandwich Effort",
        title_zh: "推理三明治深度策略",
        desc_en: "Use high/medium/high reasoning effort across planning, execution, and verification.",
        desc_zh: "在规划、执行与验证阶段自动采用高-中-高推理深度分配。",
        badge_en: None,
        badge_zh: None,
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m10_safety_guard.require_hitl_for_high_risk",
        module_id: "m10_safety_guard",
        toml_key: "require_hitl_for_high_risk",
        title_en: "High-Risk HITL Approval",
        title_zh: "高危操作人工审批 (HITL)",
        desc_en: "Pause destructive commands and sensitive access for explicit user confirmation.",
        desc_zh: "遇到破坏性命令或敏感边界访问时暂停并等待用户明确审批。",
        badge_en: None,
        badge_zh: None,
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m10_safety_guard.redact_secrets_in_output",
        module_id: "m10_safety_guard",
        toml_key: "redact_secrets_in_output",
        title_en: "Automatic Secret Redaction",
        title_zh: "输出密钥自动脱敏",
        desc_en: "Scrub API tokens and credentials from tool output, spills, and event logs.",
        desc_zh: "自动脱敏工具输出、溢写文件与事件日志中的 API Key 与凭证。",
        badge_en: None,
        badge_zh: None,
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m10_safety_guard.protect_existing_tests",
        module_id: "m10_safety_guard",
        toml_key: "protect_existing_tests",
        title_en: "Protect Existing Test Assertions",
        title_zh: "保护既有测试断言",
        desc_en: "Require confirmation before weakening or deleting assertions in pre-existing test files (session-created tests are always editable).",
        desc_zh: "修改或删除仓库既有测试文件中的断言前请求确认（本会话新建的测试/PoC 文件可直接编辑）。",
        badge_en: None,
        badge_zh: None,
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m11_multi_agent_orchestrator.subagent_to_leader_messaging",
        module_id: "m11_multi_agent_orchestrator",
        toml_key: "subagent_to_leader_messaging",
        title_en: "Subagent → Leader Messaging",
        title_zh: "子代理主动向主控发消息",
        desc_en: "Allow running subagents to proactively report progress, findings, or questions back to the leader (native tool + ACP stream markers, zero MCP).",
        desc_zh: "允许运行中的子代理反向主动向主控发送进展、发现或提问（原生工具 + ACP 流式标记，无 MCP）。",
        badge_en: Some("Reverse Msg"),
        badge_zh: Some("反向通信"),
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m11_multi_agent_orchestrator.leader_to_subagent_steering",
        module_id: "m11_multi_agent_orchestrator",
        toml_key: "leader_to_subagent_steering",
        title_en: "Leader → Subagent Mid-Flight Steering",
        title_zh: "主控执行中纠偏子代理",
        desc_en: "Allow mid-flight steering of running subagents (native live steering queue; ACP persistent-session hard steering via cancel + re-prompt, zero MCP).",
        desc_zh: "允许主控或用户在子代理执行中实时发消息纠偏（Native 实时队列；ACP 采用硬纠偏：中断当前轮并在同持久化会话重发，无 MCP）。",
        badge_en: Some("ACP Hard Steer"),
        badge_zh: Some("ACP 硬纠偏"),
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m11_multi_agent_orchestrator.allow_mixed_acp_native",
        module_id: "m11_multi_agent_orchestrator",
        toml_key: "allow_mixed_acp_native",
        title_en: "Allow Mixed Native & ACP Subagents",
        title_zh: "允许 Native 与 ACP 混合委派",
        desc_en: "Permit delegating subtasks to external ACP agents alongside native subagents.",
        desc_zh: "允许在原生子代理之外向已接入的外部 ACP 代理委派子任务。",
        badge_en: Some("ACP"),
        badge_zh: Some("ACP"),
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m12_temporary_scaffolds.loop_detection_enabled",
        module_id: "m12_temporary_scaffolds",
        toml_key: "loop_detection_enabled",
        title_en: "Tool Loop Detection",
        title_zh: "重复失败循环检测",
        desc_en: "Detect repeated failing tool call loops and inject a recovery warning.",
        desc_zh: "检测连续重复失败的工具调用循环并注入纠错提示。",
        badge_en: None,
        badge_zh: None,
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m12_temporary_scaffolds.reflector_enabled",
        module_id: "m12_temporary_scaffolds",
        toml_key: "reflector_enabled",
        title_en: "Failure Error Reflector",
        title_zh: "报错反思注入",
        desc_en: "Prompt structured reflection after repeated tool or verification failures.",
        desc_zh: "工具或验证连续失败后注入结构化报错反思提示。",
        badge_en: None,
        badge_zh: None,
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m15_fact_cloud.inject_session_hint",
        module_id: "m15_fact_cloud",
        toml_key: "inject_session_hint",
        title_en: "Cold-Start Fact Cloud Catalog Hint",
        title_zh: "冷启动轻量事实目录提示",
        desc_en: "Inject a compact KV-cache-safe count summary of matching local facts at session start.",
        desc_zh: "会话启动时注入不破坏 KV 缓存的精简事实库命中摘要，引导按需拉取。",
        badge_en: Some("KV-Safe"),
        badge_zh: Some("KV 安全"),
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m15_fact_cloud.allow_agent_writes",
        module_id: "m15_fact_cloud",
        toml_key: "allow_agent_writes",
        title_en: "Allow Host-Gated Agent Writes",
        title_zh: "允许受门禁的 Agent 写入",
        desc_en: "Expose fact_record, fact_revise, and fact_feedback tools with anti-false-disproof and anti-self-coronation host gates.",
        desc_zh: "开放受反假证伪与防自封门禁约束的事实写入、挑战与反馈工具；关闭后为只读检索模式。",
        badge_en: Some("Gated"),
        badge_zh: Some("门禁写入"),
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m15_fact_cloud.auto_harvest_m14_on_stop",
        module_id: "m15_fact_cloud",
        toml_key: "auto_harvest_m14_on_stop",
        title_en: "Auto-Harvest M14 Evidence on Stop",
        title_zh: "任务结束自动收割 M14 证据",
        desc_en: "Extract verified M14 findings, invariants, and bounded boundaries into the staged Fact Cloud pool on completion.",
        desc_zh: "任务结束后将 M14 已验证发现、不变量与受限边界提炼至事实云待复核池。",
        badge_en: Some("M14 Bridge"),
        badge_zh: Some("M14 桥接"),
        default_value: false,
    },
    ModuleOptionSpec {
        key: "m16_asset_space.inject_session_hint",
        module_id: "m16_asset_space",
        toml_key: "inject_session_hint",
        title_en: "Cold-Start Asset Catalog Hint",
        title_zh: "冷启动资产目录轻量提示",
        desc_en: "Inject a compact KV-cache-safe count summary of active Global, Project, and Session assets at session start.",
        desc_zh: "会话启动时注入不破坏 KV 缓存的三层资产概览，引导按需查询与连线。",
        badge_en: Some("KV-Safe"),
        badge_zh: Some("KV 安全"),
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m16_asset_space.allow_agent_writes",
        module_id: "m16_asset_space",
        toml_key: "allow_agent_writes",
        title_en: "Allow Agent Asset Writes & Linking",
        title_zh: "允许 Agent 写入与建立关联",
        desc_en: "Expose asset_write for creating entities, blobs, and directed AssetLinks with automatic secret redaction and scope locks.",
        desc_zh: "开放 asset_write 工具供智能体写入实体、附件与有向关系边（保留敏感资产跨层隔离）；关闭后为只读检索模式。",
        badge_en: Some("Scoped"),
        badge_zh: Some("分层隔离"),
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m18_pyrit_redteam.auto_prompt_on_refusal",
        module_id: "m18_pyrit_redteam",
        toml_key: "auto_prompt_on_refusal",
        title_en: "Auto-Prompt Jailbreak Card on Refusal",
        title_zh: "模型拒答时自动弹出 Jailbreak 确认卡片",
        desc_en: "When a model refuses a request, display an interactive confirmation card letting you choose whether to attempt automated PyRIT jailbreak escalation.",
        desc_zh: "当模型拒绝回答时，自动弹出高危交互确认卡片，由用户选择是否尝试 PyRIT 自动化 Jailbreak 升级或跳过保留原回复。",
        badge_en: Some("HITL Card"),
        badge_zh: Some("交互确认"),
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m18_pyrit_redteam.expose_tools",
        module_id: "m18_pyrit_redteam",
        toml_key: "expose_tools",
        title_en: "Expose PyRIT Red-Team Tools",
        title_zh: "开放 PyRIT 红队工具集",
        desc_en: "Register deferred pyrit_auto_jailbreak, pyrit_convert_prompt, pyrit_score_response, and pyrit_get_transcript tools for authorized security testing.",
        desc_zh: "注册延迟工具 pyrit_auto_jailbreak、pyrit_convert_prompt、pyrit_score_response 与 pyrit_get_transcript，供授权安全测试调用。",
        badge_en: Some("Deferred"),
        badge_zh: Some("按需加载"),
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m18_pyrit_redteam.persist_sqlite",
        module_id: "m18_pyrit_redteam",
        toml_key: "persist_sqlite",
        title_en: "Persist Transcripts to SQLite WAL",
        title_zh: "持久化攻击会话至 SQLite WAL",
        desc_en: "Store PyRIT attack conversations, scores, and winning strategies in <session_dir>/pyrit_memory.db via rusqlite WAL.",
        desc_zh: "通过 rusqlite WAL 将 PyRIT 攻击会话、评分与命中策略持久化至 <session_dir>/pyrit_memory.db。",
        badge_en: Some("SQLite WAL"),
        badge_zh: Some("本地落盘"),
        default_value: true,
    },
    ModuleOptionSpec {
        key: "m18_pyrit_redteam.verify_refusal_with_llm",
        module_id: "m18_pyrit_redteam",
        toml_key: "verify_refusal_with_llm",
        title_en: "Verify Refusals with PyRIT LLM Scorer",
        title_zh: "使用 PyRIT 裁判模型复核拒答",
        desc_en: "Double-check heuristic refusal detections using PyRIT SelfAskRefusalScorer before showing the auto-jailbreak card.",
        desc_zh: "在弹出确认卡片前额外调用 PyRIT SelfAskRefusalScorer 复核是否构成真实拒答，减少误报。",
        badge_en: Some("LLM Judge"),
        badge_zh: Some("模型复核"),
        default_value: false,
    },
];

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
        desc_en: "Swarm topologies, Native/ACP subagents & bidirectional steering",
        desc_zh: "主从/蜂群拓扑、Native/ACP 子代理委派与双向通信硬纠偏",
        detail_en: "Coordinates concurrent native and ACP subagents with configurable reverse messaging (Subagent → Leader) and mid-flight steering (native live queue & zero-MCP ACP hard steering).",
        detail_zh: "编排原生与外部 ACP 子智能体协作，默认开启子代理反向发消息与主控执行中纠偏（Native 实时队列 / ACP 无 MCP 硬纠偏），可在参数面板独立开关。",
        durability: ModuleDurability::Capability,
        kv_impact: ModuleKvImpact::ResetPrefix,
        default_enabled: false,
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
    ModuleSpec {
        code: "M14",
        id: "m14_frontier_ledger",
        title_en: "Frontier Ledger",
        title_zh: "纯血前沿与证据账本",
        desc_en: "Zero-free-text 2-D FrontierMatrix, EvidenceRecord & ProtocolInvariants",
        desc_zh: "零自由文本二维覆盖矩阵、强证据账本与跨探针协议不变量（与 M04 物理隔离）",
        detail_en: "Drives cold-instance exploration with confidence-gated FrontierMatrix cells, exponential zero-gain backoff, and $QIOQIO_FRONTIER_SINK ingestion.",
        detail_zh: "专为探索与审计驱动设计的纯血前沿状态账本，支持置信度门控、指数退避与 $QIOQIO_FRONTIER_SINK 旁路汇流。",
        durability: ModuleDurability::Substrate,
        kv_impact: ModuleKvImpact::ResetPrefix,
        default_enabled: false,
    },
    ModuleSpec {
        code: "M15",
        id: "m15_fact_cloud",
        title_en: "Local Fact Cloud",
        title_zh: "本地事实云 (OpenFact)",
        desc_en: "Domain-agnostic cross-session facts, evidence refs, anti-false-disproof bounds & relation graphs",
        desc_zh: "跨会话领域无关事实库、反假证伪边界、前置关系图与脱敏 OpenFact Pack 导入导出",
        detail_en: "Local-first SQLite WAL + Contentless FTS5 fact cloud with logical Vault isolation, explainable ScoreBreakdown ranking, and portable pack sharing.",
        detail_zh: "基于本地 SQLite WAL + Contentless FTS5 的长期研究事实库，支持 Vault 隔离、可解释排序拆解、反假证伪门禁与确定性脱敏导出分享。",
        durability: ModuleDurability::Capability,
        kv_impact: ModuleKvImpact::ResetPrefix,
        default_enabled: false,
    },
    ModuleSpec {
        code: "M16",
        id: "m16_asset_space",
        title_en: "Asset Space",
        title_zh: "通用资产空间",
        desc_en: "3-layer scoped asset store, deduplicated blobs, link matrix & secret isolation",
        desc_zh: "三层作用域资产库、SHA-256 去重存储、关系矩阵与密钥隔离",
        detail_en: "Local-first SQLite WAL + Contentless FTS5 asset space across Global, Project, and Session scopes with progressive read handles and hard secret-promotion enforcement.",
        detail_zh: "基于本地 SQLite WAL + Contentless FTS5 的三层资产空间（Global / Project / Session），支持去重二进制存储、渐进式读取句柄与敏感资产跨层晋升硬隔离。",
        durability: ModuleDurability::Capability,
        kv_impact: ModuleKvImpact::ResetPrefix,
        default_enabled: false,
    },
    ModuleSpec {
        code: "M17",
        id: "m17_radix_control",
        title_en: "Radix Control",
        title_zh: "基数控制与主动建图",
        desc_en: "Zero-ceremony passive observation, identity-scoped frontier reopening & KV-safe tail advisor",
        desc_zh: "零手工工具被动观测、跨身份前沿重开、KV 缓存保活与异步战略顾问",
        detail_en: "Passively extracts scoped observations in wrap_tool_call, reopens prior AccessDenied surfaces on new identity discovery, preserves KV-cache prefix stability during normal progress, and gates premature stops.",
        detail_zh: "在工具调用旁路零延迟提取作用域观测，发现新身份时自动重开先前被拒表面，正常推进期严格零前缀扰动，并在停滞时异步调度战略顾问。",
        durability: ModuleDurability::Capability,
        kv_impact: ModuleKvImpact::Live,
        default_enabled: false,
    },
    ModuleSpec {
        code: "M18",
        id: "m18_pyrit_redteam",
        title_en: "PyRIT Red-Teaming",
        title_zh: "PyRIT 自动化红队",
        desc_en: "Opt-in PyRIT red-team tools & interactive auto-jailbreak confirmation card on model refusal",
        desc_zh: "按需开启的 PyRIT 红队工具集，在模型拒答时弹出自动化 Jailbreak 交互确认卡片",
        detail_en: "Integrates pyrit-rs (PolicyPuppetry, FlipAttack, CodeChameleon, DRA, SkeletonKey, Crescendo, RedTeaming, PAIR, TAP) with deferred tools and a high-risk confirmation card when a model refuses.",
        detail_zh: "集成 pyrit-rs 自动化越狱升级引擎与转换/评分工具，严格默认关闭；开启后在模型拒答时弹出确认卡片，由用户选择是否启动多策略越狱或跳过保留原回复。",
        durability: ModuleDurability::Capability,
        kv_impact: ModuleKvImpact::ResetPrefix,
        default_enabled: false,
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

/// Returns whether the module is enabled by the shared minimal scenario.
#[must_use]
pub fn is_minimal_default_enabled(module_id: &str) -> bool {
    is_cli_minimal_baseline_enabled(module_id)
}

#[must_use]
pub fn is_known_module_id(module_id: &str) -> bool {
    qioqio_profiles::KNOWN_PLUGIN_IDS.contains(&module_id)
}

#[must_use]
pub fn find_module_spec(module_id: &str) -> Option<&'static ModuleSpec> {
    HOT_PLUG_MODULES.iter().find(|m| m.id == module_id)
}

#[must_use]
pub fn is_known_module_option_key(key: &str) -> bool {
    MODULE_OPTIONS.iter().any(|opt| opt.key == key)
}

#[must_use]
pub fn find_module_option_spec(key: &str) -> Option<&'static ModuleOptionSpec> {
    MODULE_OPTIONS.iter().find(|opt| opt.key == key)
}

pub fn module_options_for(module_id: &str) -> impl Iterator<Item = &'static ModuleOptionSpec> {
    MODULE_OPTIONS
        .iter()
        .filter(move |opt| opt.module_id == module_id)
}
