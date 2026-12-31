//! Harness scenario metadata, normalization, timeline extraction, and localized display labels.

use crate::domain::{Thread, TimelineItem, ToolStatus};
use crate::i18n::{Locale, tr};

/// Default CLI scenario when no `--profile`, `.qioqio/profile.toml`, or `switch_scenario` is active.
pub const DEFAULT_DESKTOP_SCENARIO_ID: &str = "minimal";

/// Built-in canonical Harness scenarios in display order.
pub const CANONICAL_DESKTOP_SCENARIOS: &[&str] = qioqio_profiles::CANONICAL_SCENARIOS;

/// Normalizes a raw scenario identifier (trims whitespace, lowercases, maps legacy aliases).
/// Unknown custom slugs are preserved in normalized lowercase so custom profiles still display truthfully.
#[must_use]
pub fn normalize_desktop_scenario_id(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return DEFAULT_DESKTOP_SCENARIO_ID.to_owned();
    }
    qioqio_profiles::canonical_scenario_alias(&trimmed).map_or(trimmed.clone(), str::to_owned)
}

/// Explicit two-tier Deep Research selector (orthogonal to `WorkMode` permission mode).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResearchTier {
    #[default]
    Off,
    Fast,
    Deep,
}

impl ResearchTier {
    pub const ALL: [Self; 3] = [Self::Off, Self::Fast, Self::Deep];

    #[must_use]
    pub fn from_scenario_id(scenario_id: Option<&str>) -> Self {
        let Some(raw) = scenario_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::Off;
        };
        match normalize_desktop_scenario_id(raw).as_str() {
            "research-fast" => Self::Fast,
            "deep-research" => Self::Deep,
            _ => Self::Off,
        }
    }

    #[must_use]
    pub const fn scenario_id(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::Fast => Some("research-fast"),
            Self::Deep => Some("deep-research"),
        }
    }

    #[must_use]
    pub const fn is_active(self) -> bool {
        !matches!(self, Self::Off)
    }

    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Off => tr(locale, "Standard Chat", "关闭"),
            Self::Fast => tr(locale, "Fast Research", "快速研究"),
            Self::Deep => tr(locale, "Deep Research", "深度研究"),
        }
    }

    #[must_use]
    pub const fn trigger_label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Off => tr(locale, "Research", "研究"),
            Self::Fast => tr(locale, "Fast Research", "快速研究"),
            Self::Deep => tr(locale, "Deep Research", "深度研究"),
        }
    }

    #[must_use]
    pub const fn description_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Off => tr(
                locale,
                "Default conversation mode without dedicated web research orchestration",
                "常规会话模式，不启用专用深度研究编排",
            ),
            Self::Fast => tr(
                locale,
                "1–3 min concurrent multi-source search · full cited answer inline",
                "1–3 分钟并发多源检索 · 对话流直接输出带引用的结构化解答",
            ),
            Self::Deep => tr(
                locale,
                "5–20 min multi-wave frontier sweep + M08 citation audit · auto-opened report",
                "5–20 分钟多波次冷上下文穷举与确定性引用核验 · 自动展开可修订报告",
            ),
        }
    }
}

/// Concise single-concept display label for the Summary Card & scenario switcher menu.
#[must_use]
pub fn scenario_display_label(id: &str, locale: Locale) -> String {
    let normalized = normalize_desktop_scenario_id(id);
    match normalized.as_str() {
        "minimal" => tr(locale, "Minimal", "精简").to_owned(),
        "software-dev" => tr(locale, "Software Dev", "研发").to_owned(),
        "code-audit" => tr(locale, "Code Audit", "代码审计").to_owned(),
        "commander" => tr(locale, "Commander", "指挥官").to_owned(),
        "zero-day-audit" => tr(locale, "Zero-Day Audit", "零日审计").to_owned(),
        "cyber" => tr(locale, "Cyber", "安全研究").to_owned(),
        "general-collab-proposal" => tr(locale, "Collab", "协同设计").to_owned(),
        "infinity" => tr(locale, "Infinity", "全量").to_owned(),
        "research-fast" => tr(locale, "Fast Research", "快速研究").to_owned(),
        "deep-research" => tr(locale, "Deep Research", "深度研究").to_owned(),
        _ => normalized,
    }
}

/// Compact badge label for the collapsed Summary Pill.
#[must_use]
pub fn scenario_short_badge(id: &str, locale: Locale) -> String {
    let normalized = normalize_desktop_scenario_id(id);
    match normalized.as_str() {
        "minimal" => tr(locale, "minimal", "精简").to_owned(),
        "software-dev" => tr(locale, "dev", "研发").to_owned(),
        "code-audit" => tr(locale, "audit", "审计").to_owned(),
        "commander" => tr(locale, "cmd", "指挥").to_owned(),
        "zero-day-audit" => tr(locale, "0day", "零日").to_owned(),
        "cyber" => tr(locale, "cyber", "安全").to_owned(),
        "general-collab-proposal" => tr(locale, "collab", "协作").to_owned(),
        "infinity" => "∞".to_owned(),
        "research-fast" => tr(locale, "fast", "快研").to_owned(),
        "deep-research" => tr(locale, "deep", "深研").to_owned(),
        _ => normalized,
    }
}

/// Concise localized description shown in tooltips for built-in scenarios.
#[must_use]
pub fn scenario_description(id: &str, locale: Locale) -> &'static str {
    match normalize_desktop_scenario_id(id).as_str() {
        "minimal" => tr(
            locale,
            "Minimal triage mode · auto-switches when specialized work begins",
            "精简分流模式 · 识别专业任务时自动热切换",
        ),
        "software-dev" => tr(
            locale,
            "Software development · full edit, test & verification workflow",
            "软件研发场景 · 启用完整编辑、测试与验证链路",
        ),
        "code-audit" => tr(
            locale,
            "Code security audit · deep inspection, Shell PoC verification & findings review",
            "代码审计场景 · 深度静态分析、漏洞排查与 Shell/PoC 验证",
        ),
        "commander" => tr(
            locale,
            "Commander orchestrator · multi-agent delegation, shared blackboard & fact cloud",
            "指挥官编排场景 · 多智能体委派、共享黑板与事实云协同",
        ),
        "zero-day-audit" => tr(
            locale,
            "Zero-Day Audit · autonomous surface coverage, 4-D vantage & clean-epoch continuity",
            "零日审计 · 自主攻击面覆盖遍历、四维视角与 Clean-Epoch 接力",
        ),
        "cyber" => tr(
            locale,
            "Security research & vulnerability verification · Shell, PoC execution & audit",
            "安全研究与漏洞验证 · 开放 Shell、工作区写入、外部读取与 PoC 复现",
        ),
        "general-collab-proposal" => tr(
            locale,
            "Collaborative proposal & architecture design",
            "协同设计场景 · 方案评审与架构推演",
        ),
        "infinity" => tr(locale, "All development and design modules", "全部研发与设计模块"),
        "research-fast" => tr(
            locale,
            "Fast Research · concurrent multi-source search with direct cited answer (1–3 min)",
            "快速研究 · 并发多源检索，对话流直接输出带引用的结构化解答（1–3 分钟）",
        ),
        "deep-research" => tr(
            locale,
            "Deep Research · multi-wave frontier sweep, conflict tracking & M08 citation audit (5–20 min)",
            "深度研究 · 多波次穷举、冲突证据溯源与确定性引用核验，生成长篇报告（5–20 分钟）",
        ),
        _ => tr(locale, "Custom Harness scenario profile", "自定义 Harness 场景配置"),
    }
}

/// Returns true when a tool-call title represents `switch_scenario` (native or MCP-prefixed).
#[must_use]
pub fn is_switch_scenario_tool_title(title: &str) -> bool {
    let lower = title.trim().to_ascii_lowercase();
    let token = lower.split_whitespace().last().unwrap_or(lower.as_str());
    token == "switch_scenario"
        || token.ends_with("_switch_scenario")
        || token.ends_with("/switch_scenario")
        || token.ends_with(".switch_scenario")
}

/// Parses a `switch_scenario` tool output payload (`{"to": "..."}` or `{"scenario": "..."}`),
/// including MCP `CallToolResult` wrappers (`structuredContent` or `content[0].text`).
#[must_use]
pub fn extract_switch_scenario_from_output(output: &str) -> Option<String> {
    let val: serde_json::Value = serde_json::from_str(output.trim()).ok()?;
    let extract_direct = |obj: &serde_json::Value| -> Option<String> {
        let raw = obj
            .get("to")
            .or_else(|| obj.get("scenario"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        Some(normalize_desktop_scenario_id(raw))
    };
    if let Some(sc) = extract_direct(&val) {
        return Some(sc);
    }
    if let Some(structured) = val.get("structuredContent")
        && let Some(sc) = extract_direct(structured)
    {
        return Some(sc);
    }
    if let Some(items) = val.get("content").and_then(serde_json::Value::as_array) {
        for item in items {
            if let Some(text) = item.get("text").and_then(serde_json::Value::as_str)
                && let Ok(inner) = serde_json::from_str::<serde_json::Value>(text.trim())
                && let Some(sc) = extract_direct(&inner)
            {
                return Some(sc);
            }
        }
    }
    None
}

/// Extracts the most recent successful `switch_scenario` result from a thread's timeline.
#[must_use]
pub fn extract_timeline_scenario_id(timeline: &[TimelineItem]) -> Option<String> {
    for item in timeline.iter().rev() {
        let TimelineItem::AssistantTurn { work_log, .. } = item else {
            continue;
        };
        for entry in work_log.iter().rev() {
            if is_switch_scenario_tool_title(&entry.title)
                && entry.status == ToolStatus::Success
                && let Some(sc) = extract_switch_scenario_from_output(&entry.detail_output)
            {
                return Some(sc);
            }
        }
    }
    None
}

/// Resolves the active scenario for a thread with deterministic precedence:
/// 1. Explicit/runtime persisted `thread.scenario_id`
/// 2. Latest successful `switch_scenario` tool entry in `timeline`
/// 3. Project `<root>/.qioqio/profile.toml` default scenario
/// 4. CLI default (`"minimal"`)
#[must_use]
pub fn resolve_thread_scenario_id(
    thread: &Thread,
    timeline: &[TimelineItem],
    project_default: Option<&str>,
) -> String {
    if let Some(sc) = thread
        .scenario_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return normalize_desktop_scenario_id(sc);
    }
    if let Some(sc) = extract_timeline_scenario_id(timeline) {
        return sc;
    }
    if let Some(sc) = project_default.map(str::trim).filter(|s| !s.is_empty()) {
        return normalize_desktop_scenario_id(sc);
    }
    DEFAULT_DESKTOP_SCENARIO_ID.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{
        ReasoningEffort, SessionStatus, ToolKind, WorkLogEntry, WorkMode, WorkspaceStrategy,
    };

    fn test_thread(scenario_id: Option<&str>) -> Thread {
        Thread {
            id: "thr-sc".into(),
            project_id: "proj-1".into(),
            title: "Test".into(),
            pinned: false,
            status: SessionStatus::Idle,
            work_mode: WorkMode::Act,
            workspace_strategy: WorkspaceStrategy::Local,
            model_id: "claude-sonnet-4-5".into(),
            agent_backend: crate::infra::service::AgentBackend::Native,
            reasoning_effort: ReasoningEffort::Medium,
            context_used_tokens: 0,
            context_limit_tokens: 200_000,
            last_input_tokens: None,
            last_turn_input_tokens: None,
            active_context_tokens_est: None,
            pending_compaction_request_id: None,
            diff_added: 0,
            diff_removed: 0,
            updated_at: "now".into(),
            created_at_ms: 0,
            last_activity_ms: 0,
            pinned_at_ms: 0,
            archived: false,
            archived_at_ms: 0,
            unread: false,
            module_overrides: Default::default(),
            module_option_overrides: Default::default(),
            scenario_id: scenario_id.map(str::to_owned),
            room_config: None,
            synced_event_head_id: None,
            resume_pending: false,
            title_source: crate::domain::ThreadTitleSource::AutoGenerated,
        }
    }

    fn switch_turn(to_json: &str, status: ToolStatus) -> TimelineItem {
        TimelineItem::AssistantTurn {
            id: "turn-1".into(),
            model_id: "claude-sonnet-4-5".into(),
            agent_backend: Some(crate::infra::service::AgentBackend::Native),
            participant: None,
            task_worktree_id: None,
            is_streaming: false,
            thinking: None,
            work_log: vec![WorkLogEntry {
                id: "call-1".into(),
                kind: ToolKind::Bash,
                title: "switch_scenario".into(),
                target: String::new(),
                status,
                duration_ms: 12,
                summary: String::new(),
                detail_output: to_json.into(),
                expanded: false,
                diff_stats: None,
                delegated_agent: None,
            }],
            work_log_collapsed: true,
            markdown: String::new(),
            segments: Vec::new(),
            duration_ms: 100,
            tokens_in: 0,
            tokens_out: 0,
            cached_tokens: 0,
            cost_usd: 0.0,
        }
    }

    #[test]
    fn normalizes_aliases_and_preserves_custom_slugs() {
        assert_eq!(normalize_desktop_scenario_id(""), "minimal");
        assert_eq!(normalize_desktop_scenario_id("pentest-ctf"), "cyber");
        assert_eq!(normalize_desktop_scenario_id("CTF"), "cyber");
        assert_eq!(normalize_desktop_scenario_id(" Software-Dev "), "software-dev");
        assert_eq!(normalize_desktop_scenario_id("zero-day"), "zero-day-audit");
        assert_eq!(normalize_desktop_scenario_id("0day-audit"), "zero-day-audit");
        assert_eq!(normalize_desktop_scenario_id("my-custom-flow"), "my-custom-flow");
    }

    #[test]
    fn resolves_scenario_with_strict_precedence() {
        let timeline = vec![switch_turn(r#"{"switched":true,"from":"minimal","to":"code-audit"}"#, ToolStatus::Success)];
        let failed_timeline = vec![switch_turn(r#"{"to":"cyber"}"#, ToolStatus::Failed)];

        // 1. Explicit thread.scenario_id wins over timeline and project default
        let explicit = test_thread(Some("pentest-ctf"));
        assert_eq!(
            resolve_thread_scenario_id(&explicit, &timeline, Some("software-dev")),
            "cyber"
        );

        // 2. Timeline switch_scenario wins over project default when thread.scenario_id is None
        let implicit = test_thread(None);
        assert_eq!(
            resolve_thread_scenario_id(&implicit, &timeline, Some("software-dev")),
            "code-audit"
        );

        // 3. Failed switch_scenario is ignored; falls back to project default
        assert_eq!(
            resolve_thread_scenario_id(&implicit, &failed_timeline, Some("software-dev")),
            "software-dev"
        );

        // 4. Empty everywhere falls back to "minimal"
        assert_eq!(resolve_thread_scenario_id(&implicit, &[], None), "minimal");
    }

    #[test]
    fn localized_labels_and_badges_cover_all_canonical_scenarios() {
        assert_eq!(scenario_display_label("minimal", Locale::ZhCn), "精简");
        assert_eq!(scenario_display_label("software-dev", Locale::ZhCn), "研发");
        assert_eq!(scenario_display_label("code-audit", Locale::EnUs), "Code Audit");
        assert_eq!(scenario_display_label("zero-day-audit", Locale::EnUs), "Zero-Day Audit");
        assert_eq!(scenario_display_label("zero-day-audit", Locale::ZhCn), "零日审计");
        assert_eq!(scenario_short_badge("zero-day-audit", Locale::EnUs), "0day");
        assert_eq!(scenario_short_badge("zero-day-audit", Locale::ZhCn), "零日");
        assert!(CANONICAL_DESKTOP_SCENARIOS.contains(&"zero-day-audit"));
        assert!(!scenario_description("zero-day-audit", Locale::EnUs).contains("Custom Harness"));
        assert!(!scenario_description("zero-day-audit", Locale::ZhCn).contains("自定义"));
        assert_eq!(scenario_short_badge("cyber", Locale::EnUs), "cyber");
        assert_eq!(scenario_short_badge("general-collab-proposal", Locale::ZhCn), "协作");
        assert_eq!(scenario_display_label("research-fast", Locale::ZhCn), "快速研究");
        assert_eq!(scenario_display_label("research-fast", Locale::EnUs), "Fast Research");
        assert_eq!(scenario_display_label("deep-research", Locale::ZhCn), "深度研究");
        assert_eq!(scenario_display_label("deep-research", Locale::EnUs), "Deep Research");
        assert!(CANONICAL_DESKTOP_SCENARIOS.contains(&"research-fast"));
        assert!(CANONICAL_DESKTOP_SCENARIOS.contains(&"deep-research"));
        assert_eq!(ResearchTier::from_scenario_id(Some("research-fast")), ResearchTier::Fast);
        assert_eq!(ResearchTier::from_scenario_id(Some("fast-research")), ResearchTier::Fast);
        assert_eq!(ResearchTier::from_scenario_id(Some("deep-research")), ResearchTier::Deep);
        assert_eq!(ResearchTier::from_scenario_id(Some("minimal")), ResearchTier::Off);
        assert_eq!(ResearchTier::from_scenario_id(None), ResearchTier::Off);
    }

    #[test]
    fn recognizes_mcp_prefixed_switch_scenario_titles_and_wrapped_outputs() {
        assert!(is_switch_scenario_tool_title("switch_scenario"));
        assert!(is_switch_scenario_tool_title("mcp_qioqio-harness_switch_scenario"));
        assert!(is_switch_scenario_tool_title("Run mcp_qioqio-harness_switch_scenario"));
        assert!(is_switch_scenario_tool_title("mcp__qioqio-harness__switch_scenario"));
        assert!(!is_switch_scenario_tool_title("run_command"));

        assert_eq!(
            extract_switch_scenario_from_output(
                r#"{"structuredContent":{"switched":true,"from":"minimal","to":"code-audit"}}"#
            ),
            Some("code-audit".to_owned())
        );
        assert_eq!(
            extract_switch_scenario_from_output(
                r#"{"content":[{"type":"text","text":"{\"to\":\"software-dev\"}"}]}"#
            ),
            Some("software-dev".to_owned())
        );
    }
}
