use crate::i18n::{Locale, TextKey, tr};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SettingScope {
    #[default]
    Session,
    User,
    Project,
}

impl SettingScope {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "session" | "local" | "会话" => Some(Self::Session),
            "user" | "global" | "用户" | "全局" => Some(Self::User),
            "project" | "workspace" | "repo" | "项目" => Some(Self::Project),
            _ => None,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::User => "user",
            Self::Project => "project",
        }
    }

    pub fn label(self, locale: Locale) -> &'static str {
        match self {
            Self::Session => tr(locale, TextKey::ScopeSession),
            Self::User => tr(locale, TextKey::ScopeUser),
            Self::Project => tr(locale, TextKey::ScopeProject),
        }
    }

    pub fn step(self, forward: bool) -> Self {
        match (self, forward) {
            (Self::Session, true) | (Self::Project, false) => Self::User,
            (Self::User, true) | (Self::Session, false) => Self::Project,
            (Self::Project, true) | (Self::User, false) => Self::Session,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KvCacheImpact {
    Live,
    ResetPrefix,
}

impl KvCacheImpact {
    pub fn badge(self, locale: Locale) -> &'static str {
        match self {
            Self::Live => tr(locale, TextKey::KvBadgeLive),
            Self::ResetPrefix => tr(locale, TextKey::KvBadgeResetPrefix),
        }
    }

    pub fn short_badge(self) -> &'static str {
        match self {
            Self::Live => "🟢 Live",
            Self::ResetPrefix => "🟡 Reset Prefix",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DurabilityBadge {
    Substrate,
    Capability,
    Scaffold,
}

impl DurabilityBadge {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Substrate => "[Substrate]",
            Self::Capability => "[Capability]",
            Self::Scaffold => "[Scaffold]",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingsSection {
    General,
    Plugins,
    InfraAndRoles,
}

impl SettingsSection {
    pub fn title(self, locale: Locale) -> &'static str {
        match self {
            Self::General => tr(locale, TextKey::SettingsSecGeneral),
            Self::Plugins => tr(locale, TextKey::SettingsSecPlugins),
            Self::InfraAndRoles => tr(locale, TextKey::SettingsSecInfra),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingEntryMeta {
    pub id: &'static str,
    pub aliases: &'static [&'static str],
    pub section: SettingsSection,
    pub title_en: &'static str,
    pub title_zh: &'static str,
    pub desc_en: &'static str,
    pub desc_zh: &'static str,
    pub kv_impact: KvCacheImpact,
    pub durability: Option<DurabilityBadge>,
}

impl SettingEntryMeta {
    pub fn title(&self, locale: Locale) -> &'static str {
        match locale {
            Locale::EnUs => self.title_en,
            Locale::ZhCn => self.title_zh,
        }
    }

    pub fn desc(&self, locale: Locale) -> &'static str {
        match locale {
            Locale::EnUs => self.desc_en,
            Locale::ZhCn => self.desc_zh,
        }
    }
}

pub const SETTINGS_CATALOG: &[SettingEntryMeta] = &[
    // 1. General & Interactive
    SettingEntryMeta {
        id: "language",
        aliases: &["lang", "locale", "ui.language"],
        section: SettingsSection::General,
        title_en: "Language",
        title_zh: "界面语言",
        desc_en: "Hot-switch English / Simplified Chinese UI language",
        desc_zh: "毫秒级热切换中英双语界面文案",
        kv_impact: KvCacheImpact::Live,
        durability: None,
    },
    SettingEntryMeta {
        id: "default_ui",
        aliases: &["ui", "ui.default_ui"],
        section: SettingsSection::General,
        title_en: "Default UI Mode",
        title_zh: "默认交互界面",
        desc_en: "Default chat frontend (auto | tui | plain)",
        desc_zh: "默认交互模式 (auto | tui | plain)",
        kv_impact: KvCacheImpact::Live,
        durability: None,
    },
    SettingEntryMeta {
        id: "hitl_enabled",
        aliases: &["hitl", "require_hitl_for_high_risk", "m10.require_hitl_for_high_risk"],
        section: SettingsSection::General,
        title_en: "HITL Approval Gate",
        title_zh: "人工审批门控 (HITL)",
        desc_en: "Require operator approval for high-risk tool actions",
        desc_zh: "高风险工具调用前暂停并请求人工审批",
        kv_impact: KvCacheImpact::Live,
        durability: None,
    },
    SettingEntryMeta {
        id: "bell_on_idle",
        aliases: &["bell", "ux.bell_on_idle"],
        section: SettingsSection::General,
        title_en: "Bell on Idle / HITL",
        title_zh: "空闲与审批响铃通知",
        desc_en: "Ring terminal bell & OSC 9 when long turns finish or pause",
        desc_zh: "长任务完成或等待审批时发送终端响铃与通知",
        kv_impact: KvCacheImpact::Live,
        durability: None,
    },
    SettingEntryMeta {
        id: "hud_enabled",
        aliases: &["hud", "ux.hud_enabled"],
        section: SettingsSection::General,
        title_en: "Swarm HUD",
        title_zh: "多 Agent 泳道 HUD",
        desc_en: "Show compact role lanes, blackboard & budget HUD",
        desc_zh: "显示紧凑的多角色泳道态势与预算条",
        kv_impact: KvCacheImpact::Live,
        durability: None,
    },
    SettingEntryMeta {
        id: "reasoning_effort",
        aliases: &["effort", "model.reasoning_effort"],
        section: SettingsSection::General,
        title_en: "Reasoning Effort",
        title_zh: "推理深度档位",
        desc_en: "Adjust model thinking depth (low | medium | high | max)",
        desc_zh: "调节模型思考推理深度 (low | medium | high | max)",
        kv_impact: KvCacheImpact::Live,
        durability: None,
    },
    SettingEntryMeta {
        id: "max_steps",
        aliases: &["safety.budget.max_steps", "budget.max_steps"],
        section: SettingsSection::General,
        title_en: "Budget: Max Steps",
        title_zh: "预算上限：最大步数",
        desc_en: "Maximum model/tool loop steps per turn (>= 1)",
        desc_zh: "单轮最大执行步数上限 (>= 1)",
        kv_impact: KvCacheImpact::Live,
        durability: None,
    },
    SettingEntryMeta {
        id: "max_tokens",
        aliases: &["safety.budget.max_tokens", "budget.max_tokens"],
        section: SettingsSection::General,
        title_en: "Budget: Max Tokens",
        title_zh: "预算上限：最大 Token",
        desc_en: "Maximum cumulative token budget per session (>= 1)",
        desc_zh: "单次会话累计 Token 上限 (>= 1)",
        kv_impact: KvCacheImpact::Live,
        durability: None,
    },
    SettingEntryMeta {
        id: "max_wall_secs",
        aliases: &["safety.budget.max_wall_secs", "budget.max_wall_secs", "timeout_secs"],
        section: SettingsSection::General,
        title_en: "Budget: Max Wall Seconds",
        title_zh: "预算上限：最长耗时(秒)",
        desc_en: "Wall-clock timeout budget in seconds (>= 1)",
        desc_zh: "挂钟超时预算上限（秒，>= 1）",
        kv_impact: KvCacheImpact::Live,
        durability: None,
    },
    // 2. Harness Hot-Plug Modules (M01-M12)
    SettingEntryMeta {
        id: "m01_exact_search",
        aliases: &["m01"],
        section: SettingsSection::Plugins,
        title_en: "M01 Exact Search",
        title_zh: "M01 精确代码检索",
        desc_en: "Ripgrep & ast-grep exact code search substrate",
        desc_zh: "提供 audited_rg 与 ast-grep 结构化代码检索",
        kv_impact: KvCacheImpact::ResetPrefix,
        durability: Some(DurabilityBadge::Substrate),
    },
    SettingEntryMeta {
        id: "m01.enable_ast_grep",
        aliases: &["ast_grep", "enable_ast_grep"],
        section: SettingsSection::Plugins,
        title_en: "M01 · ast-grep Tool",
        title_zh: "M01 · ast-grep 语法检索",
        desc_en: "Expose ast_grep / ast_grep_wrapper structural search tools",
        desc_zh: "开启或关闭 ast_grep 语法树检索工具注册",
        kv_impact: KvCacheImpact::ResetPrefix,
        durability: Some(DurabilityBadge::Substrate),
    },
    SettingEntryMeta {
        id: "m02_progressive_skills",
        aliases: &["m02"],
        section: SettingsSection::Plugins,
        title_en: "M02 Progressive Skills",
        title_zh: "M02 渐进式技能披露",
        desc_en: "Index and lazily load SKILL.md & AGENTS.md playbooks",
        desc_zh: "索引并按需渐进加载 SKILL.md 与 AGENTS.md",
        kv_impact: KvCacheImpact::ResetPrefix,
        durability: Some(DurabilityBadge::Substrate),
    },
    SettingEntryMeta {
        id: "m02.max_inline_skill_bytes",
        aliases: &["max_inline_skill_bytes"],
        section: SettingsSection::Plugins,
        title_en: "M02 · Max Inline Skill Bytes",
        title_zh: "M02 · 内联技能字节上限",
        desc_en: "Cap inline skill/AGENTS.md payload bytes",
        desc_zh: "限制内联加载的技能文档字节上限",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Substrate),
    },
    SettingEntryMeta {
        id: "m03_deferred_tools",
        aliases: &["m03"],
        section: SettingsSection::Plugins,
        title_en: "M03 Deferred Tools & CodeMode",
        title_zh: "M03 延迟工具与 CodeMode",
        desc_en: "Defer cold tools behind tool_search & batched CodeMode",
        desc_zh: "通过 tool_search 按需解锁工具并支持 CodeMode 批处理",
        kv_impact: KvCacheImpact::ResetPrefix,
        durability: Some(DurabilityBadge::Substrate),
    },
    SettingEntryMeta {
        id: "m03.enable_codemode",
        aliases: &["codemode", "enable_codemode"],
        section: SettingsSection::Plugins,
        title_en: "M03 · CodeMode Batching",
        title_zh: "M03 · CodeMode 批执行",
        desc_en: "Register code_mode / code_mode_batch sandboxed batch tools",
        desc_zh: "开启或关闭 code_mode 批量工具脚本执行能力",
        kv_impact: KvCacheImpact::ResetPrefix,
        durability: Some(DurabilityBadge::Substrate),
    },
    SettingEntryMeta {
        id: "m03.defer_by_default",
        aliases: &["defer_by_default"],
        section: SettingsSection::Plugins,
        title_en: "M03 · Defer By Default",
        title_zh: "M03 · 默认延迟加载工具",
        desc_en: "Keep non-core tool schemas deferred until searched",
        desc_zh: "默认隐藏非核心工具定义，按需通过搜索解锁",
        kv_impact: KvCacheImpact::ResetPrefix,
        durability: Some(DurabilityBadge::Substrate),
    },
    SettingEntryMeta {
        id: "m04_state_blackboard",
        aliases: &["m04"],
        section: SettingsSection::Plugins,
        title_en: "M04 State Blackboard",
        title_zh: "M04 结构化状态黑板",
        desc_en: "Persistent multi-agent facts, findings & intent leases",
        desc_zh: "多 Agent 共享事实、发现与意图锁租约黑板",
        kv_impact: KvCacheImpact::ResetPrefix,
        durability: Some(DurabilityBadge::Substrate),
    },
    SettingEntryMeta {
        id: "m04.top_k",
        aliases: &["m04_top_k"],
        section: SettingsSection::Plugins,
        title_en: "M04 · Projection Top-K",
        title_zh: "M04 · 黑板投影条数",
        desc_en: "Number of blackboard entries projected into prompt context",
        desc_zh: "每轮自动投影到上下文的黑板条目数量上限",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Substrate),
    },
    SettingEntryMeta {
        id: "m05_context_hygiene",
        aliases: &["m05"],
        section: SettingsSection::Plugins,
        title_en: "M05 Context Hygiene",
        title_zh: "M05 上下文洁净与压缩",
        desc_en: "L1 large tool output spilling and L2 pinned compaction",
        desc_zh: "大输出自动溢写至文件与保留约束的 L2 上下文压缩",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Capability),
    },
    SettingEntryMeta {
        id: "m05.pin_safety_rules",
        aliases: &["pin_safety_rules"],
        section: SettingsSection::Plugins,
        title_en: "M05 · Pin Safety Rules",
        title_zh: "M05 · 固定安全约束",
        desc_en: "Preserve [PINNED] safety rules across L2 compactions",
        desc_zh: "在上下文压缩时始终保留 [PINNED] 安全规则",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Capability),
    },
    SettingEntryMeta {
        id: "m06_sandbox_isolation",
        aliases: &["m06"],
        section: SettingsSection::Plugins,
        title_en: "M06 Sandbox Isolation",
        title_zh: "M06 沙箱生命周期管理",
        desc_en: "Provision isolated worktrees/containers and conflict checks",
        desc_zh: "自动管理工作树/容器沙箱生命周期与写冲突检测",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Substrate),
    },
    SettingEntryMeta {
        id: "m06.auto_provision",
        aliases: &["auto_provision"],
        section: SettingsSection::Plugins,
        title_en: "M06 · Auto Provision",
        title_zh: "M06 · 自动分配沙箱",
        desc_en: "Provision sandbox handle automatically before first turn",
        desc_zh: "首轮运行前自动初始化沙箱隔离句柄",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Substrate),
    },
    SettingEntryMeta {
        id: "m07_deterministic_verifier",
        aliases: &["m07"],
        section: SettingsSection::Plugins,
        title_en: "M07 Deterministic Verifier",
        title_zh: "M07 确定性验证门控",
        desc_en: "Enforce build/test checklist before turn completion",
        desc_zh: "结束前执行确定性构建与测试门控清单",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Capability),
    },
    SettingEntryMeta {
        id: "m07.fail_on_missing_verifier",
        aliases: &["fail_on_missing_verifier"],
        section: SettingsSection::Plugins,
        title_en: "M07 · Fail On Missing Verifier",
        title_zh: "M07 · 缺失验证器即阻断",
        desc_en: "Fail closed if no verification commands ran after writes",
        desc_zh: "发生代码写入但未运行验证命令时严格阻断",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Capability),
    },
    SettingEntryMeta {
        id: "m08_clean_critic",
        aliases: &["m08", "m08_blind_review", "blind_review"],
        section: SettingsSection::Plugins,
        title_en: "M08 Clean Critic (Blind Review)",
        title_zh: "M08 洁净盲审与引文核验",
        desc_en: "Independent blind critic review & citation verification",
        desc_zh: "开启或关闭独立盲审评审员与引文行号核验",
        kv_impact: KvCacheImpact::ResetPrefix,
        durability: Some(DurabilityBadge::Capability),
    },
    SettingEntryMeta {
        id: "m08.verify_citations",
        aliases: &["verify_citations"],
        section: SettingsSection::Plugins,
        title_en: "M08 · Verify Citations",
        title_zh: "M08 · 核验代码引文",
        desc_en: "Verify file/line/symbol citations on stop",
        desc_zh: "在停止校验阶段核验回复中的文件行号与符号",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Capability),
    },
    SettingEntryMeta {
        id: "m08.anonymize_author",
        aliases: &["anonymize_author"],
        section: SettingsSection::Plugins,
        title_en: "M08 · Anonymize Author",
        title_zh: "M08 · 盲审匿名化作者",
        desc_en: "Strip author model identity before critic review",
        desc_zh: "送审前剥离作者模型身份标识以保证盲审客观性",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Capability),
    },
    SettingEntryMeta {
        id: "m09_model_router",
        aliases: &["m09"],
        section: SettingsSection::Plugins,
        title_en: "M09 Model Router",
        title_zh: "M09 模型路由与三明治",
        desc_en: "Stage-aware routing & Reasoning Sandwich effort allocation",
        desc_zh: "按规划/执行/校验阶段自动路由模型与推理深度",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Substrate),
    },
    SettingEntryMeta {
        id: "m09.enable_reasoning_sandwich",
        aliases: &["enable_reasoning_sandwich", "reasoning_sandwich"],
        section: SettingsSection::Plugins,
        title_en: "M09 · Reasoning Sandwich",
        title_zh: "M09 · 推理三明治策略",
        desc_en: "Use high/medium/high effort across plan/execute/verify",
        desc_zh: "在规划/执行/验证三阶段启用高-中-高推理深度策略",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Substrate),
    },
    SettingEntryMeta {
        id: "m10_safety_guard",
        aliases: &["m10"],
        section: SettingsSection::Plugins,
        title_en: "M10 Safety Guard",
        title_zh: "M10 安全护栏与脱敏",
        desc_en: "Path/command guards, secret redaction, HITL & ask_user",
        desc_zh: "路径命令拦截、密钥脱敏、HITL 审批与 ask_user",
        kv_impact: KvCacheImpact::ResetPrefix,
        durability: Some(DurabilityBadge::Substrate),
    },
    SettingEntryMeta {
        id: "m10.enable_ask_user",
        aliases: &["enable_ask_user"],
        section: SettingsSection::Plugins,
        title_en: "M10 · ask_user Tool",
        title_zh: "M10 · ask_user 提问工具",
        desc_en: "Expose ask_user tool for interactive clarification",
        desc_zh: "允许 Agent 通过 ask_user 工具向用户发起澄清提问",
        kv_impact: KvCacheImpact::ResetPrefix,
        durability: Some(DurabilityBadge::Substrate),
    },
    SettingEntryMeta {
        id: "m10.redact_secrets_in_output",
        aliases: &["redact_secrets_in_output"],
        section: SettingsSection::Plugins,
        title_en: "M10 · Secret Redaction",
        title_zh: "M10 · 输出密钥自动脱敏",
        desc_en: "Redact API keys and tokens from tool/model outputs & logs",
        desc_zh: "自动脱敏工具输出、模型响应与事件日志中的密钥",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Substrate),
    },
    SettingEntryMeta {
        id: "m11_multi_agent_orchestrator",
        aliases: &["m11"],
        section: SettingsSection::Plugins,
        title_en: "M11 Multi-Agent Orchestrator",
        title_zh: "M11 多 Agent 协同编排",
        desc_en: "Swarm topology orchestration & hybrid ACP/native delegation",
        desc_zh: "多角色拓扑编排与 Native/ACP 混合委托",
        kv_impact: KvCacheImpact::ResetPrefix,
        durability: Some(DurabilityBadge::Capability),
    },
    SettingEntryMeta {
        id: "m11.default_topology",
        aliases: &["topology", "default_topology", "scenario.topology"],
        section: SettingsSection::Plugins,
        title_en: "M11 · Swarm Topology",
        title_zh: "M11 · 协作拓扑模式",
        desc_en: "single | orchestrator_worker | blackboard_swarm | group_debate",
        desc_zh: "切换单兵/主从/黑板蜂群/群体辩论协作拓扑",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Capability),
    },
    SettingEntryMeta {
        id: "m12_temporary_scaffolds",
        aliases: &["m12", "scaffolds"],
        section: SettingsSection::Plugins,
        title_en: "M12 Temporary Scaffolds",
        title_zh: "M12 90天临时脚手架",
        desc_en: "90-day loop detection, reflection & pre-completion checklist",
        desc_zh: "90天循环检测、反思注入与完成前自检脚手架",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Scaffold),
    },
    SettingEntryMeta {
        id: "m12.loop_detection_enabled",
        aliases: &["loop_detection", "loop_detection_enabled"],
        section: SettingsSection::Plugins,
        title_en: "M12 · Loop Detection",
        title_zh: "M12 · 死循环检测",
        desc_en: "Detect repeated failing tool call loops",
        desc_zh: "检测连续重复失败的工具调用死循环",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Scaffold),
    },
    SettingEntryMeta {
        id: "m12.reflector_enabled",
        aliases: &["reflector", "reflector_enabled"],
        section: SettingsSection::Plugins,
        title_en: "M12 · Error Reflector",
        title_zh: "M12 · 报错反思提示",
        desc_en: "Inject reflection prompts after tool errors",
        desc_zh: "工具报错后自动注入反思引导提示",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Scaffold),
    },
    SettingEntryMeta {
        id: "m13_output_compressor",
        aliases: &["m13", "output_compressor", "compressor"],
        section: SettingsSection::Plugins,
        title_en: "M13 Output Compressor",
        title_zh: "M13 输出脱水与时钟",
        desc_en: "Semantic tool output dehydrator, lossless spill, dedup & Slot-Clock",
        desc_zh: "工具输出语义脱水、无损溢写、指纹去重与 KV 安全时钟",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Capability),
    },
    SettingEntryMeta {
        id: "m13.enable_dehydrator",
        aliases: &["dehydrator", "m13_dehydrator"],
        section: SettingsSection::Plugins,
        title_en: "M13 · Output Dehydrator",
        title_zh: "M13 · 命令输出脱水器",
        desc_en: "Compress verbose bash_pty & mux_session outputs losslessly",
        desc_zh: "无损压缩 bash_pty 与 mux_session 的冗长输出",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Capability),
    },
    SettingEntryMeta {
        id: "m13.terse_worker_mode",
        aliases: &["terse_worker_mode", "terse_worker", "terse"],
        section: SettingsSection::Plugins,
        title_en: "M13 · Terse Worker Mode",
        title_zh: "M13 · 精简 Worker 模式",
        desc_en: "Keep intermediate worker narration terse & fact-dense",
        desc_zh: "约束中间思考与输出仅保留简洁事实与工具调用",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Capability),
    },
    SettingEntryMeta {
        id: "m13.slot_clock_enabled",
        aliases: &["slot_clock", "slot_clock_enabled"],
        section: SettingsSection::Plugins,
        title_en: "M13 · Slot-Clock Budget",
        title_zh: "M13 · Slot-Clock 时钟感知",
        desc_en: "Inject KV-safe elapsed/remaining wall clock & salvage warning",
        desc_zh: "注入 KV-Cache 安全的剩余耗时感知与止损抢收提醒",
        kv_impact: KvCacheImpact::Live,
        durability: Some(DurabilityBadge::Capability),
    },
    // 3. Pluggable Infrastructure & Role Executors
    SettingEntryMeta {
        id: "sandbox_backend",
        aliases: &["sandbox", "sandbox.kind"],
        section: SettingsSection::InfraAndRoles,
        title_en: "Sandbox Backend",
        title_zh: "沙箱后端",
        desc_en: "Execution isolation backend (local | git_worktree | docker)",
        desc_zh: "命令与文件隔离后端 (local | git_worktree | docker)",
        kv_impact: KvCacheImpact::Live,
        durability: None,
    },
    SettingEntryMeta {
        id: "network_mode",
        aliases: &["safety.network_mode"],
        section: SettingsSection::InfraAndRoles,
        title_en: "Network Mode",
        title_zh: "网络访问模式",
        desc_en: "Proxy egress policy (offline | scoped_whitelist)",
        desc_zh: "网络出站代理模式 (offline 离线 | scoped_whitelist 白名单)",
        kv_impact: KvCacheImpact::Live,
        durability: None,
    },
    SettingEntryMeta {
        id: "blackboard_backend",
        aliases: &["blackboard", "m04.backend"],
        section: SettingsSection::InfraAndRoles,
        title_en: "Blackboard Backend",
        title_zh: "黑板存储后端",
        desc_en: "Blackboard persistence (jsonl_git | sqlite_wal | in_memory)",
        desc_zh: "状态黑板持久化后端 (jsonl_git | sqlite_wal | in_memory)",
        kv_impact: KvCacheImpact::Live,
        durability: None,
    },
    SettingEntryMeta {
        id: "worker_executor",
        aliases: &["roles.worker.executor", "worker"],
        section: SettingsSection::InfraAndRoles,
        title_en: "Worker Executor",
        title_zh: "Worker 角色执行器",
        desc_en: "Switch worker between native and acp:* (pi_agent/claude_code/codex)",
        desc_zh: "切换 Worker 执行器：native 或 acp:* (pi_agent/claude_code/codex)",
        kv_impact: KvCacheImpact::Live,
        durability: None,
    },
    SettingEntryMeta {
        id: "planner_executor",
        aliases: &["roles.planner.executor", "planner"],
        section: SettingsSection::InfraAndRoles,
        title_en: "Planner Executor",
        title_zh: "Planner 角色执行器",
        desc_en: "Switch planner between native and acp:* presets",
        desc_zh: "切换 Planner 执行器：native 或 acp:* 外部代理",
        kv_impact: KvCacheImpact::Live,
        durability: None,
    },
    SettingEntryMeta {
        id: "reviewer_executor",
        aliases: &["roles.reviewer.executor", "reviewer"],
        section: SettingsSection::InfraAndRoles,
        title_en: "Reviewer Executor",
        title_zh: "Reviewer 角色执行器",
        desc_en: "Switch reviewer between native and acp:* presets",
        desc_zh: "切换 Reviewer 执行器：native 或 acp:* 外部代理",
        kv_impact: KvCacheImpact::Live,
        durability: None,
    },
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsChange {
    pub key: String,
    pub title_en: String,
    pub title_zh: String,
    pub old_value: String,
    pub new_value: String,
    pub kv_impact: KvCacheImpact,
    pub scope: SettingScope,
    pub warning: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingSettingsDiff {
    pub instruction: String,
    pub changes: Vec<SettingsChange>,
}

#[derive(Clone, Debug, Default)]
pub struct ApplyCandidateResult {
    pub reset_prefix: bool,
    pub sync_budget: bool,
    pub rebuild_plugins: bool,
    pub rebuild_sandbox: bool,
    pub rebuild_blackboard: bool,
    pub rebuild_executors: bool,
    pub warnings: Vec<String>,
}

pub fn catalog_meta(key: &str) -> Option<&'static SettingEntryMeta> {
    SETTINGS_CATALOG.iter().find(|m| m.id == key)
}

pub fn resolve_setting_key(raw: &str) -> Option<&'static str> {
    let norm = raw.trim().trim_start_matches('/').to_ascii_lowercase();
    for meta in SETTINGS_CATALOG {
        if meta.id == norm || meta.aliases.iter().any(|a| *a == norm) {
            return Some(meta.id);
        }
    }
    None
}

pub fn resolve_plugin_id(raw: &str) -> Option<&'static str> {
    let norm = raw.trim().trim_start_matches('/').to_ascii_lowercase();
    match norm.as_str() {
        "m01" | "m01_exact_search" => Some("m01_exact_search"),
        "m02" | "m02_progressive_skills" => Some("m02_progressive_skills"),
        "m03" | "m03_deferred_tools" => Some("m03_deferred_tools"),
        "m04" | "m04_state_blackboard" => Some("m04_state_blackboard"),
        "m05" | "m05_context_hygiene" => Some("m05_context_hygiene"),
        "m06" | "m06_sandbox_isolation" => Some("m06_sandbox_isolation"),
        "m07" | "m07_deterministic_verifier" => Some("m07_deterministic_verifier"),
        "m08" | "m08_clean_critic" | "m08_blind_review" | "blind_review" => Some("m08_clean_critic"),
        "m09" | "m09_model_router" => Some("m09_model_router"),
        "m10" | "m10_safety_guard" => Some("m10_safety_guard"),
        "m11" | "m11_multi_agent_orchestrator" => Some("m11_multi_agent_orchestrator"),
        "m12" | "m12_temporary_scaffolds" | "scaffolds" => Some("m12_temporary_scaffolds"),
        "m13" | "m13_output_compressor" | "compressor" => Some("m13_output_compressor"),
        _ => None,
    }
}

pub fn plugin_durability(plugin_id: &str) -> DurabilityBadge {
    match plugin_id {
        "m05_context_hygiene"
        | "m07_deterministic_verifier"
        | "m08_clean_critic"
        | "m11_multi_agent_orchestrator"
        | "m13_output_compressor" => DurabilityBadge::Capability,
        "m12_temporary_scaffolds" => DurabilityBadge::Scaffold,
        _ => DurabilityBadge::Substrate,
    }
}
