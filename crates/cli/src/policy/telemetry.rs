//! Shared runtime telemetry & context-distribution data models and pure
//! estimation / `<harness_hud ... />` formatting helpers.
//!
//! Provides a single source of truth (`HarnessTelemetrySnapshot`) consumed by:
//! - `/context` interactive inspector (`ui_core` + `ui_iocraft` + `plain`)
//! - Passive `<harness_hud ... />` dynamic tail note in `wrap_model_call`
//! - Read-only `harness_status` tool for active LLM self-introspection

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

use qioqio_core::{SessionId, ToolSpec};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use super::telemetry_collector::HarnessTelemetryCollector;

/// Default context window fallback when the profile sets no explicit override.
pub const DEFAULT_CONTEXT_WINDOW_TOKENS: u64 = 200_000;
/// Default autocompact trigger percentage of context window (half of the model's max window).
pub const DEFAULT_AUTOCOMPACT_TRIGGER_PCT: u8 = 50;
/// Safety reserve kept free alongside the active output ceiling when computing autocompact thresholds.
pub const AUTOCOMPACT_SAFETY_RESERVE_TOKENS: u64 = 8_192;

/// Estimates the default maximum context window (in tokens) for a model identifier.
///
/// DeepSeek and GLM model families default to 1,024,000 tokens (1M class) so the default
/// 50% half-window autocompact threshold lands at 512k tokens; explicit profile/CLI/env
/// `context_window` or `compaction_token_threshold` overrides take precedence.
pub fn default_context_window_for_model(model: &str) -> u64 {
    let lower = model.trim().to_ascii_lowercase();
    if lower.contains("deepseek") || lower.contains("glm") {
        1_024_000
    } else if lower.contains("gemini") || lower.contains("gpt-4.1") || lower.contains("minimax") {
        1_000_000
    } else if lower.contains("hy4") || lower.contains("hunyuan") {
        300_000
    } else if lower.contains("kimi") || lower.contains("moonshot") {
        256_000
    } else if lower.contains("claude")
        || lower.contains("gpt-5")
        || lower.contains("codex")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
    {
        200_000
    } else if lower.contains("gpt-4o")
        || lower.contains("gpt-4-turbo")
        || lower.contains("qwen")
    {
        128_000
    } else {
        DEFAULT_CONTEXT_WINDOW_TOKENS
    }
}

/// Resolves the effective context window (in tokens) from explicit profile config or known model IDs,
/// falling back to `DEFAULT_CONTEXT_WINDOW_TOKENS` (200k) for unknown/mock identifiers.
pub(crate) fn effective_context_window(
    profile: &qioqio_profiles::ProfileConfig,
    model_override: Option<&str>,
) -> u64 {
    if let Some(explicit) = profile.model.context_window.filter(|&w| w > 0) {
        return explicit;
    }
    let model = model_override
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| profile.model.default_model.trim());
    default_context_window_for_model(model)
}

/// Resolves the active output ceiling (in tokens) used for compaction headroom calculation.
pub(crate) fn effective_output_ceiling_tokens(
    profile: &qioqio_profiles::ProfileConfig,
    explicit_req_max_tokens: Option<u32>,
) -> (u32, &'static str) {
    if let Some(explicit) = qioqio_llm::normalize_manual_max_tokens(
        explicit_req_max_tokens.or(profile.model.max_tokens),
    ) {
        (explicit, "explicit")
    } else {
        (
            qioqio_llm::output_ceiling::probe_start_tier(profile.model.reasoning_effort, None),
            "adaptive",
        )
    }
}

/// Computes the unified token-budget compaction threshold using configurable scenario factors:
/// `min(context_window * trigger_pct / 100, context_window.saturating_sub(output_ceiling + safety_reserve_tokens))`
/// unless an explicit positive `configured` override is supplied.
pub(crate) fn autocompact_threshold_with_factors(
    window_tokens: u64,
    output_ceiling_tokens: u32,
    configured: Option<u64>,
    trigger_pct: u8,
    safety_reserve_tokens: u64,
) -> u64 {
    if let Some(explicit) = configured.filter(|&v| v > 0) {
        return explicit;
    }
    let eff_pct = u128::from(trigger_pct.clamp(10, 98));
    let pct_cap = (u128::from(window_tokens) * eff_pct / 100) as u64;
    let reserve = u64::from(output_ceiling_tokens).saturating_add(safety_reserve_tokens);
    let headroom_cap = window_tokens.saturating_sub(reserve);
    if headroom_cap > 0 {
        pct_cap.min(headroom_cap).max(1)
    } else {
        pct_cap.max(1)
    }
}

/// Computes the unified token-budget compaction threshold using configurable scenario factors:
/// `min(context_window * trigger_pct / 100, context_window.saturating_sub(output_ceiling + safety_reserve_tokens), max_tokens_cap)`
/// unless an explicit positive `configured` override is supplied.
pub(crate) fn autocompact_threshold_with_cap(
    window_tokens: u64,
    output_ceiling_tokens: u32,
    configured: Option<u64>,
    trigger_pct: u8,
    safety_reserve_tokens: u64,
    max_tokens_cap: Option<u64>,
) -> u64 {
    if let Some(explicit) = configured.filter(|&v| v > 0) {
        return explicit;
    }
    let base = autocompact_threshold_with_factors(
        window_tokens,
        output_ceiling_tokens,
        None,
        trigger_pct,
        safety_reserve_tokens,
    );
    if let Some(cap) = max_tokens_cap.filter(|&v| v > 0) {
        base.min(cap).max(1)
    } else {
        base
    }
}

/// Single shared `EngineConfig` builder across headless `run`, interactive CLI, and daemon/Desktop
/// sessions, unifying 80% token-budget autocompact derivation whenever `m05_context_hygiene` is enabled.
pub(crate) fn effective_engine_config_for_profile(
    profile: &qioqio_profiles::ProfileConfig,
    model_override: Option<&str>,
) -> qioqio_core::EngineConfig {
    let m05 = &profile.plugins.config.m05_context_hygiene;
    let m05_enabled = profile
        .plugins
        .effective_enabled()
        .iter()
        .any(|id| id == "m05_context_hygiene");
    let compaction_token_threshold = if let Some(explicit) =
        profile.model.compaction_token_threshold.filter(|&v| v > 0)
    {
        Some(explicit)
    } else if m05_enabled {
        let window = effective_context_window(profile, model_override);
        let (output_ceiling, _) = effective_output_ceiling_tokens(profile, None);
        Some(autocompact_threshold_with_cap(
            window,
            output_ceiling,
            None,
            m05.compaction_trigger_pct,
            m05.compaction_safety_reserve_tokens,
            m05.compaction_max_tokens,
        ))
    } else {
        None
    };
    qioqio_core::EngineConfig {
        compaction_message_threshold: m05.compaction_message_threshold.filter(|&v| v > 0),
        compaction_token_threshold,
        compaction_keep_recent: m05.compaction_keep_recent,
        compaction_target_tokens: m05.compaction_target_tokens,
    }
}

/// Builds `EngineConfig` for native subagents, decoupling subagent auto-compaction ceilings
/// (`m11_multi_agent_orchestrator.subagent_compaction_max_tokens`) from the parent session's
/// window-percentage policy so interactive main chats can stay at 50% of the model window while
/// long-chain security/research subagents compact cleanly at e.g. 128k tokens.
pub(crate) fn effective_subagent_engine_config_for_profile(
    profile: &qioqio_profiles::ProfileConfig,
    model_override: Option<&str>,
) -> qioqio_core::EngineConfig {
    let m05 = &profile.plugins.config.m05_context_hygiene;
    let m11 = &profile.plugins.config.m11_multi_agent_orchestrator;
    let m05_enabled = profile
        .plugins
        .effective_enabled()
        .iter()
        .any(|id| id == "m05_context_hygiene");
    let subagent_cap = match (
        m05.compaction_max_tokens.filter(|&v| v > 0),
        m11.subagent_compaction_max_tokens.filter(|&v| v > 0),
    ) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    let compaction_token_threshold = if let Some(explicit) =
        profile.model.compaction_token_threshold.filter(|&v| v > 0)
    {
        Some(subagent_cap.map_or(explicit, |cap| explicit.min(cap)))
    } else if m05_enabled {
        let window = effective_context_window(profile, model_override);
        let (output_ceiling, _) = effective_output_ceiling_tokens(profile, None);
        Some(autocompact_threshold_with_cap(
            window,
            output_ceiling,
            None,
            m05.compaction_trigger_pct,
            m05.compaction_safety_reserve_tokens,
            subagent_cap,
        ))
    } else {
        None
    };
    qioqio_core::EngineConfig {
        compaction_message_threshold: m05.compaction_message_threshold.filter(|&v| v > 0),
        compaction_token_threshold,
        compaction_keep_recent: m05.compaction_keep_recent,
        compaction_target_tokens: m05.compaction_target_tokens,
    }
}
/// Context occupancy percentage above which `<harness_hud>` appends a warning.
pub const HUD_HIGH_WATERMARK_PCT: f64 = 75.0;

/// Canonical list of all M01-M18 harness plugin IDs in order.
pub const KNOWN_MODULE_IDS: &[&str] = &[
    "m01_exact_search",
    "m02_progressive_skills",
    "m03_deferred_tools",
    "m04_state_blackboard",
    "m05_context_hygiene",
    "m06_sandbox_isolation",
    "m07_deterministic_verifier",
    "m08_clean_critic",
    "m09_model_router",
    "m10_safety_guard",
    "m11_multi_agent_orchestrator",
    "m12_temporary_scaffolds",
    "m13_output_compressor",
    "m14_frontier_ledger",
    "m15_fact_cloud",
    "m16_asset_space",
    "m17_radix_control",
    "m18_pyrit_redteam",
];

/// Shared active-tool-mask map written by `RuntimePolicyPlugin` and read by telemetry.
pub type SharedActiveMasks = Arc<RwLock<BTreeMap<(SessionId, String), Option<BTreeSet<String>>>>>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolTokenEntry {
    pub name: String,
    pub server: Option<String>,
    pub tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContextBreakdown {
    pub model_id: String,
    pub window_tokens: u64,
    pub used_tokens: u64,
    pub used_pct: f64,
    pub free_headroom_tokens: u64,
    pub output_ceiling_tokens: u32,
    pub output_ceiling_source: String,
    pub autocompact_trigger_pct: u8,
    pub autocompact_trigger_tokens: u64,
    pub headroom_to_autocompact_tokens: u64,
    pub compaction_message_count: usize,
    pub compaction_message_threshold: Option<usize>,
    pub compaction_target_tokens: usize,
    pub system_rules_tokens: u64,
    pub static_system_prefix_tokens: u64,
    pub project_rules_tokens: u64,
    pub prefix_cache_stable: bool,
    pub prefix_guard_epochs: Vec<u64>,
    pub tools_mcp_tokens: u64,
    pub builtin_tools_tokens: u64,
    pub mcp_tools_tokens: u64,
    pub top_tools: Vec<ToolTokenEntry>,
    pub skills_blackboard_tokens: u64,
    pub skill_index_tokens: u64,
    pub loaded_skills_tokens: u64,
    pub blackboard_projection_tokens: u64,
    pub messages_io_tokens: u64,
    pub user_assistant_tokens: u64,
    pub tool_io_tokens: u64,
    #[serde(default)]
    pub spill_saved_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontierHudProgress {
    pub covered: usize,
    pub total: usize,
    pub uncovered_high_priority: usize,
    pub reopen_candidates: usize,
    #[serde(default)]
    pub expandable_scoped_tried: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wave_phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_priority_target: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModulesStatus {
    pub scenario: String,
    pub available_scenarios: Vec<String>,
    pub enabled: Vec<String>,
    pub disabled: Vec<String>,
    pub active_short_ids: Vec<String>,
    pub sandbox_mode: String,
    pub sandbox_backend: String,
    pub blackboard_facts_count: usize,
    pub blackboard_findings_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontier_progress: Option<FrontierHudProgress>,
    pub topology: String,
    pub plan_mode: bool,
    pub work_mode: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolTelemetryEntry {
    pub name: String,
    pub read_only: bool,
    pub deferred: bool,
    pub visible: bool,
    pub estimated_tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerTelemetry {
    pub name: String,
    pub status: String,
    pub tool_count: usize,
    pub estimated_tokens: u64,
    pub tools: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolsMcpStatus {
    pub visible_tool_count: usize,
    pub total_registered_count: usize,
    pub builtin_tools: Vec<ToolTelemetryEntry>,
    pub mcp_servers: Vec<McpServerTelemetry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillTelemetryEntry {
    pub name: String,
    pub description: String,
    pub estimated_tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillsStatus {
    pub loaded_count: usize,
    pub available_count: usize,
    pub loaded: Vec<SkillTelemetryEntry>,
    pub available: Vec<SkillTelemetryEntry>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HarnessTelemetrySnapshot {
    pub context: ContextBreakdown,
    pub modules: ModulesStatus,
    pub tools_and_mcp: ToolsMcpStatus,
    pub skills: SkillsStatus,
}

/// Conservative UTF-8-aware token estimator matching `qioqio_llm::output_ceiling`.
pub fn estimate_text_tokens(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }
    let units: u64 = text.chars().map(|c| if c.is_ascii() { 1 } else { 4 }).sum();
    units.div_ceil(4)
}

/// Estimates token occupancy of one JSON tool specification sent to the model.
pub fn estimate_tool_spec_tokens(spec: &ToolSpec) -> u64 {
    let mut units: u64 = 8;
    units += spec.name.chars().map(|c| if c.is_ascii() { 1 } else { 4 }).sum::<u64>();
    units += spec.description.chars().map(|c| if c.is_ascii() { 1 } else { 4 }).sum::<u64>();
    let schema = Value::Object(
        spec.parameters_schema
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    );
    if let Ok(s) = serde_json::to_string(&schema) {
        units += s.chars().map(|c| if c.is_ascii() { 1 } else { 4 }).sum::<u64>();
    }
    units.div_ceil(4)
}

/// Detects the MCP server name for a tool spec if it comes from an external MCP server.
pub fn detect_mcp_server_name(spec: &ToolSpec) -> Option<String> {
    for tag in &spec.tags {
        if let Some(srv) = tag.strip_prefix("mcp:")
            && !srv.trim().is_empty()
        {
            return Some(srv.trim().to_owned());
        }
    }
    if let Some(rest) = spec.name.strip_prefix("mcp__")
        && let Some((srv, _tool)) = rest.split_once("__")
        && !srv.trim().is_empty()
    {
        return Some(srv.trim().to_owned());
    }
    None
}

/// Maps a full plugin ID (`m02_progressive_skills`) to its compact HUD tag (`m02`).
pub fn short_module_id(plugin_id: &str) -> String {
    plugin_id
        .split('_')
        .next()
        .unwrap_or(plugin_id)
        .to_ascii_lowercase()
}

/// Formats a token count compactly for `<harness_hud>` (`42810` -> `"42.8k"`, `200000` -> `"200k"`).
pub fn format_compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        let m = tokens as f64 / 1_000_000.0;
        if (m.fract()).abs() < 0.05 {
            format!("{}M", m.round() as u64)
        } else {
            format!("{m:.1}M")
        }
    } else if tokens >= 100_000 {
        format!("{}k", (tokens + 500) / 1_000)
    } else if tokens >= 1_000 {
        let k = tokens as f64 / 1_000.0;
        if (k - k.round()).abs() < 0.05 {
            format!("{}k", k.round() as u64)
        } else {
            format!("{k:.1}k")
        }
    } else {
        tokens.to_string()
    }
}

/// Formats the compact single-line passive `<harness_hud ... />` tail note,
/// appending a short headroom warning whenever context usage exceeds 75%.
pub fn format_harness_hud_tag(snap: &HarnessTelemetrySnapshot) -> String {
    let ctx = &snap.context;
    let mods = &snap.modules;
    let used_str = format_compact_tokens(ctx.used_tokens);
    let win_str = format_compact_tokens(ctx.window_tokens);
    let compact_str = format_compact_tokens(ctx.autocompact_trigger_tokens);
    let pct_round = ctx.used_pct.round() as u64;
    let out_str = format_compact_tokens(u64::from(ctx.output_ceiling_tokens));
    let active_mods = mods.active_short_ids.join(",");
    let mode_str = if mods.plan_mode {
        "plan"
    } else if mods.work_mode.trim().is_empty() {
        "act"
    } else {
        mods.work_mode.as_str()
    };
    let scenario_str = if mods.scenario.trim().is_empty() {
        "minimal"
    } else {
        mods.scenario.as_str()
    };
    let avail_attr = if scenario_str == "minimal" && !mods.available_scenarios.is_empty() {
        format!(
            " available_scenarios=\"{}\"",
            mods.available_scenarios.join(",")
        )
    } else {
        String::new()
    };
    let frontier_attr = mods
        .frontier_progress
        .as_ref()
        .filter(|fp| fp.total > 0)
        .map(|fp| {
            let mut s = format!(" frontier=\"{}/{}\"", fp.covered, fp.total);
            if let Some(phase) = fp.wave_phase.as_deref() {
                s.push_str(&format!(" frontier_phase=\"{phase}\""));
            }
            if let Some(next) = fp.next_priority_target.as_deref() {
                let clean = next.replace('"', "'");
                s.push_str(&format!(" frontier_next=\"{clean}\""));
            }
            s
        })
        .unwrap_or_default();
    let mut out = format!(
        "<harness_hud scenario=\"{scenario_str}\"{avail_attr} mode=\"{mode_str}\" ctx=\"{used_str}/{win_str}({pct_round}%)\" autocompact_at=\"{compact_str}({}%)\" out_ceiling=\"{out_str}\" sandbox=\"{}\" active_modules=\"{active_mods}\"{frontier_attr} tools=\"{}\" mcp_servers=\"{}\" skills=\"{}_loaded/{}_available\" />",
        ctx.autocompact_trigger_pct,
        mods.sandbox_mode,
        snap.tools_and_mcp.visible_tool_count,
        snap.tools_and_mcp.mcp_servers.len(),
        snap.skills.loaded_count,
        snap.skills.available_count,
    );
    if scenario_str == "minimal" {
        out.push_str("\n[Minimal triage mode: answer simple questions directly. Use switch_scenario for software development, local code and configuration review, collaborative design, or the full development toolset.]");
    }
    if mode_str == "plan" {
        out.push_str("\n[Plan mode: read-only planning active — file edits and side-effect execution tools are blocked; inspect/search and outline a plan.]");
    }
    if ctx.used_pct > HUD_HIGH_WATERMARK_PCT {
        out.push_str(&format!(
            "\n[Context warning: {:.1}% of window used (autocompact at {}%). Prefer targeted searches/line slices, keep tool outputs concise, and commit progress incrementally.]",
            ctx.used_pct, ctx.autocompact_trigger_pct
        ));
    }
    out
}
