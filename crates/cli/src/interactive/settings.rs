use qioqio_core::{ExecutorKindTag, ReasoningEffort, SandboxKind};
use qioqio_profiles::{
    BlackboardBackend, KNOWN_PLUGIN_IDS, NetworkPolicy, ProfileConfig, TopologyKind, UserAuxConfig,
};

use crate::i18n::{Locale, TextKey, tr};
pub use crate::interactive::settings_catalog::{
    ApplyCandidateResult, DurabilityBadge, KvCacheImpact, PendingSettingsDiff, SETTINGS_CATALOG,
    SettingEntryMeta, SettingScope, SettingsChange, SettingsSection, catalog_meta,
    plugin_durability, resolve_plugin_id, resolve_setting_key,
};
pub use crate::interactive::settings_persist::{
    format_nl_diff_text, format_plugins_text, format_settings_text,
    load_default_model_and_effort_from_home, load_user_aux_from_home, persist_changes_to_scope,
    persist_global_model_defaults, push_recent_model,
};

pub fn parse_bool_value(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "on" | "yes" | "enable" | "enabled" | "开" | "开启" | "是" | "启用" => {
            Some(true)
        }
        "false" | "0" | "off" | "no" | "disable" | "disabled" | "关" | "关闭" | "否" | "禁用" => {
            Some(false)
        }
        _ => None,
    }
}

/// Default self-heal retry interval: 5 minutes between automatic re-drives of a
/// quota-failed turn's pending prompt.
pub const DEFAULT_SELF_HEAL_INTERVAL_SECS: u64 = 300;

pub fn parse_effort(raw: &str) -> Option<ReasoningEffort> {
    let norm = raw.trim().to_ascii_lowercase();
    match norm.as_str() {
        "low" | "l" | "低" => Some(ReasoningEffort::Low),
        "medium" | "med" | "m" | "中" | "中等" => Some(ReasoningEffort::Medium),
        "high" | "h" | "高" => Some(ReasoningEffort::High),
        "max" | "xhigh" | "maximum" | "最大" | "极高" => Some(ReasoningEffort::Max),
        _ => None,
    }
}

pub fn effort_label(effort: ReasoningEffort) -> &'static str {
    match effort {
        ReasoningEffort::Zero => "zero",
        ReasoningEffort::Minimal => "minimal",
        ReasoningEffort::Low => "low",
        ReasoningEffort::Medium => "medium",
        ReasoningEffort::High => "high",
        ReasoningEffort::Max => "max",
    }
}

pub fn step_effort(current: ReasoningEffort, forward: bool) -> ReasoningEffort {
    match (current, forward) {
        (ReasoningEffort::Zero | ReasoningEffort::Minimal, true) => ReasoningEffort::Medium,
        (ReasoningEffort::Low, true) => ReasoningEffort::Medium,
        (ReasoningEffort::Medium, true) => ReasoningEffort::High,
        (ReasoningEffort::High, true) | (ReasoningEffort::Max, true) => ReasoningEffort::Max,
        (ReasoningEffort::Max, false) => ReasoningEffort::High,
        (ReasoningEffort::High, false) => ReasoningEffort::Medium,
        (
            ReasoningEffort::Medium
            | ReasoningEffort::Low
            | ReasoningEffort::Minimal
            | ReasoningEffort::Zero,
            false,
        ) => ReasoningEffort::Low,
    }
}

pub fn resolve_acp_executor_alias(
    raw: &str,
    profile: &ProfileConfig,
) -> Option<(ExecutorKindTag, Option<String>)> {
    let norm = raw.trim().trim_start_matches('/').to_ascii_lowercase();
    if norm == "native" || norm == "原生" {
        return Some((ExecutorKindTag::Native, None));
    }
    let tpl_raw = norm.strip_prefix("acp:").unwrap_or(norm.as_str());
    let mapped = match tpl_raw {
        "pi" | "pi_agent" | "pi-acp" | "pi_acp" => Some("pi_agent"),
        "claude" | "claude_code" | "claude-code" | "claude-agent-acp" => Some("claude_code"),
        "codex" | "codex-acp" | "codex_acp" => Some("codex"),
        "antigravity" | "agy" | "antigravity-cli" | "antigravity-acp" | "antigravity_acp" => {
            Some("antigravity")
        }
        "zcode" | "zcode-acp" | "zcode_acp" | "zcode-acp-server" => Some("zcode"),
        "codebuddy" | "code-buddy" | "code_buddy" | "codebuddy-acp" | "codebuddy_acp" | "cbc" => {
            Some("codebuddy")
        }
        "gemini" | "gemini_cli" | "gemini-cli" => Some("gemini_cli"),
        "opencode" => Some("opencode"),
        other if profile.acp_templates.contains_key(other) => Some(other),
        _ => None,
    };
    mapped.map(|t| (ExecutorKindTag::Acp, Some(t.to_owned())))
}

fn is_plugin_enabled(profile: &ProfileConfig, id: &str) -> bool {
    if id == "m12_temporary_scaffolds" && profile.plugins.disable_scaffolds {
        return false;
    }
    profile.plugins.enabled.iter().any(|p| p == id)
}

/// Reads M18's strictly opt-in `Option` config, falling back to defaults for display when
/// the module has never been configured.
fn m18_cfg(profile: &ProfileConfig) -> &qioqio_profiles::M18PyritRedteamConfig {
    profile.plugins.config.m18_pyrit_redteam.as_ref().unwrap_or_else(|| {
        M18_DEFAULTS.get_or_init(qioqio_profiles::M18PyritRedteamConfig::default)
    })
}

static M18_DEFAULTS: std::sync::OnceLock<qioqio_profiles::M18PyritRedteamConfig> =
    std::sync::OnceLock::new();

fn role_executor_display(profile: &ProfileConfig, role: &str) -> String {
    let Some(b) = profile.roles.get(role) else {
        return "native".to_owned();
    };
    match b.executor {
        ExecutorKindTag::Native => "native".to_owned(),
        ExecutorKindTag::Acp => format!(
            "acp:{}",
            b.acp_template
                .as_deref()
                .or(b.adapter_name.as_deref())
                .unwrap_or("custom")
        ),
        ExecutorKindTag::GenericCli => format!("cli:{}", b.cli_command.as_deref().unwrap_or("custom")),
    }
}

pub fn current_setting_value(
    key: &str,
    profile: &ProfileConfig,
    user_aux: &UserAuxConfig,
    locale: Locale,
) -> String {
    match key {
        "language" => locale.code().to_owned(),
        "default_ui" => user_aux.default_ui.as_deref().unwrap_or("auto").to_owned(),
        "hitl_enabled" => profile.plugins.config.m10_safety_guard.require_hitl_for_high_risk.to_string(),
        "bell_on_idle" => user_aux.bell_on_idle.unwrap_or(true).to_string(),
        "hud_enabled" => user_aux.hud_enabled.unwrap_or(true).to_string(),
        "self_heal" => user_aux.self_heal.unwrap_or(true).to_string(),
        "self_heal_interval_secs" => user_aux
            .self_heal_interval_secs
            .unwrap_or(DEFAULT_SELF_HEAL_INTERVAL_SECS)
            .to_string(),
        "reasoning_effort" => effort_label(profile.model.reasoning_effort.unwrap_or(ReasoningEffort::Medium)).to_owned(),
        "model.max_tokens" => output_max_tokens_label(profile.model.max_tokens),
        "max_steps" => profile.safety.budget.max_steps.to_string(),
        "max_tokens" => profile.safety.budget.max_tokens.to_string(),
        "max_wall_secs" => profile.safety.budget.max_wall_secs.to_string(),
        id if KNOWN_PLUGIN_IDS.contains(&id) => is_plugin_enabled(profile, id).to_string(),
        "m01.enable_ast_grep" => profile.plugins.config.m01_exact_search.enable_ast_grep.to_string(),
        "m02.max_inline_skill_bytes" => profile.plugins.config.m02_progressive_skills.max_inline_skill_bytes.to_string(),
        "m03.enable_codemode" => profile.plugins.config.m03_deferred_tools.enable_codemode.to_string(),
        "m03.defer_by_default" => profile.plugins.config.m03_deferred_tools.defer_by_default.to_string(),
        "m04.top_k" => profile.plugins.config.m04_state_blackboard.top_k.to_string(),
        "m05.pin_safety_rules" => profile.plugins.config.m05_context_hygiene.pin_safety_rules.to_string(),
        "m06.auto_provision" => profile.plugins.config.m06_sandbox_isolation.auto_provision.to_string(),
        "m07.fail_on_missing_verifier" => profile.plugins.config.m07_deterministic_verifier.fail_on_missing_verifier.to_string(),
        "m08.verify_citations" => profile.plugins.config.m08_clean_critic.verify_citations.to_string(),
        "m08.anonymize_author" => profile.plugins.config.m08_clean_critic.anonymize_author.to_string(),
        "m09.enable_reasoning_sandwich" => profile.plugins.config.m09_model_router.enable_reasoning_sandwich.to_string(),
        "m10.enable_ask_user" => profile.plugins.config.m10_safety_guard.enable_ask_user.to_string(),
        "m10.redact_secrets_in_output" => profile.plugins.config.m10_safety_guard.redact_secrets_in_output.to_string(),
        "m11.default_topology" => topology_str(profile.scenario.topology).to_owned(),
        "m11.subagent_to_leader_messaging" => profile
            .plugins
            .config
            .m11_multi_agent_orchestrator
            .subagent_to_leader_messaging
            .to_string(),
        "m11.leader_to_subagent_steering" => profile
            .plugins
            .config
            .m11_multi_agent_orchestrator
            .leader_to_subagent_steering
            .to_string(),
        "m12.loop_detection_enabled" => profile.plugins.config.m12_temporary_scaffolds.loop_detection_enabled.to_string(),
        "m12.reflector_enabled" => profile.plugins.config.m12_temporary_scaffolds.reflector_enabled.to_string(),
        "m13.enable_dehydrator" => profile.plugins.config.m13_output_compressor.enable_dehydrator.to_string(),
        "m13.terse_worker_mode" => profile.plugins.config.m13_output_compressor.terse_worker_mode.to_string(),
        "m13.slot_clock_enabled" => profile.plugins.config.m13_output_compressor.slot_clock_enabled.to_string(),
        "m18.auto_prompt_on_refusal" => m18_cfg(profile).auto_prompt_on_refusal.to_string(),
        "m18.expose_tools" => m18_cfg(profile).expose_tools.to_string(),
        "m18.persist_sqlite" => m18_cfg(profile).persist_sqlite.to_string(),
        "m18.verify_refusal_with_llm" => m18_cfg(profile).verify_refusal_with_llm.to_string(),
        "sandbox_backend" => sandbox_str(profile.sandbox.kind).to_owned(),
        "sandbox_mode" => profile.sandbox.mode.clone(),
        "network_mode" => network_str(profile.safety.network_mode).to_owned(),
        "blackboard_backend" => bb_str(profile.plugins.config.m04_state_blackboard.backend).to_owned(),
        "worker_executor" => role_executor_display(profile, "worker"),
        "planner_executor" => role_executor_display(profile, "planner"),
        "reviewer_executor" => role_executor_display(profile, "reviewer"),
        _ => String::new(),
    }
}

pub(crate) fn topology_str(t: TopologyKind) -> &'static str {
    match t {
        TopologyKind::Single => "single",
        TopologyKind::OrchestratorWorker => "orchestrator_worker",
        TopologyKind::BlackboardSwarm => "blackboard_swarm",
        TopologyKind::GroupDebate => "group_debate",
    }
}

fn parse_topology(raw: &str) -> Option<TopologyKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "single" => Some(TopologyKind::Single),
        "orchestrator_worker" | "orchestrator" => Some(TopologyKind::OrchestratorWorker),
        "blackboard_swarm" | "swarm" => Some(TopologyKind::BlackboardSwarm),
        "group_debate" | "debate" => Some(TopologyKind::GroupDebate),
        _ => None,
    }
}

pub(crate) fn sandbox_str(k: SandboxKind) -> &'static str {
    match k {
        SandboxKind::Local => "local",
        SandboxKind::GitWorktree => "git_worktree",
        SandboxKind::Docker => "docker",
    }
}

fn parse_sandbox(raw: &str) -> Option<SandboxKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "local" => Some(SandboxKind::Local),
        "git_worktree" | "worktree" => Some(SandboxKind::GitWorktree),
        "docker" => Some(SandboxKind::Docker),
        _ => None,
    }
}

pub(crate) fn network_str(n: NetworkPolicy) -> &'static str {
    match n {
        NetworkPolicy::Offline => "offline",
        NetworkPolicy::ScopedWhitelist => "scoped_whitelist",
        NetworkPolicy::Unrestricted => "unrestricted",
    }
}

pub(crate) fn bb_str(b: BlackboardBackend) -> &'static str {
    match b {
        BlackboardBackend::JsonlGit => "jsonl_git",
        BlackboardBackend::SqliteWal => "sqlite_wal",
        BlackboardBackend::InMemory => "in_memory",
    }
}

pub use crate::interactive::settings_output::{
    OUTPUT_MAX_TOKENS_TOGGLE_DEFAULT, OUTPUT_MAX_TOKENS_AUTO, output_max_tokens_label,
    parse_output_max_tokens,
};

pub fn build_setting_change(
    raw_key: &str,
    raw_val: &str,
    profile: &ProfileConfig,
    user_aux: &UserAuxConfig,
    scope: SettingScope,
    locale: Locale,
) -> Result<SettingsChange, String> {
    let Some(key) = resolve_setting_key(raw_key) else {
        return Err(format!("{} '{raw_key}'", tr(locale, TextKey::SettingsUnknownKeyPrefix)));
    };
    let meta = catalog_meta(key).expect("resolved key exists in SETTINGS_CATALOG");
    let old_value = current_setting_value(key, profile, user_aux, locale);
    let trimmed = raw_val.trim();
    let lower = trimmed.to_ascii_lowercase();

    let (normalized, warning) = match key {
        "language" => {
            let loc = Locale::parse(trimmed).ok_or_else(|| {
                format!("{} language='{trimmed}'", tr(locale, TextKey::SettingsInvalidValuePrefix))
            })?;
            (loc.code().to_owned(), None)
        }
        "default_ui" => {
            if !matches!(lower.as_str(), "auto" | "tui" | "plain") {
                return Err(format!("{} default_ui='{trimmed}'", tr(locale, TextKey::SettingsInvalidValuePrefix)));
            }
            (lower, None)
        }
        "reasoning_effort" => {
            let eff = parse_effort(trimmed).ok_or_else(|| {
                format!("{} '{trimmed}'", tr(locale, TextKey::EffortInvalidPrefix))
            })?;
            (effort_label(eff).to_owned(), None)
        }
        "model.max_tokens" => (
            parse_output_max_tokens(trimmed).ok_or_else(|| {
                format!(
                    "{} model.max_tokens='{trimmed}' (expected a positive integer or auto)",
                    tr(locale, TextKey::SettingsInvalidValuePrefix)
                )
            })?,
            None,
        ),
        "m02.max_inline_skill_bytes" | "m04.top_k" => {
            let parsed = trimmed.parse::<u64>().map_err(|_| {
                format!("{} {key}='{trimmed}' (expected > 0)", tr(locale, TextKey::SettingsInvalidValuePrefix))
            })?;
            if parsed == 0 {
                return Err(format!("{} {key} must be >= 1", tr(locale, TextKey::SettingsInvalidValuePrefix)));
            }
            (parsed.to_string(), None)
        }
        "max_steps" | "max_tokens" | "max_wall_secs" => {
            let parsed = trimmed.parse::<u64>().map_err(|_| {
                format!("{} {key}='{trimmed}' (expected >= 0, 0 = disabled)", tr(locale, TextKey::SettingsInvalidValuePrefix))
            })?;
            (parsed.to_string(), None)
        }
        "m11.default_topology" => {
            let topo = parse_topology(trimmed).ok_or_else(|| {
                format!("{} topology='{trimmed}'", tr(locale, TextKey::SettingsInvalidValuePrefix))
            })?;
            (topology_str(topo).to_owned(), None)
        }
        "sandbox_backend" => {
            let sb = parse_sandbox(trimmed).ok_or_else(|| {
                format!("{} sandbox_backend='{trimmed}'", tr(locale, TextKey::SettingsInvalidValuePrefix))
            })?;
            (sandbox_str(sb).to_owned(), None)
        }
        "sandbox_mode" => {
            let m = qioqio_sandbox::SandboxMode::parse(trimmed).ok_or_else(|| {
                format!(
                    "{} sandbox_mode='{trimmed}'",
                    tr(locale, TextKey::SettingsInvalidValuePrefix)
                )
            })?;
            (m.to_string(), None)
        }
        "network_mode" => match lower.as_str() {
            "offline" | "离线" => ("offline".to_owned(), None),
            "scoped_whitelist" | "whitelist" | "白名单" => ("scoped_whitelist".to_owned(), None),
            _ => {
                return Err(format!(
                    "{} network_mode='{trimmed}'",
                    tr(locale, TextKey::SettingsInvalidValuePrefix)
                ));
            }
        },
        "blackboard_backend" => match lower.as_str() {
            "jsonl" | "jsonl_git" => ("jsonl_git".to_owned(), None),
            "sqlite" | "sqlite_wal" => ("sqlite_wal".to_owned(), None),
            "in_memory" | "memory" => ("in_memory".to_owned(), None),
            _ => {
                return Err(format!(
                    "{} blackboard_backend='{trimmed}'",
                    tr(locale, TextKey::SettingsInvalidValuePrefix)
                ));
            }
        },
        "worker_executor" | "planner_executor" | "reviewer_executor" => {
            let (tag, tpl) = resolve_acp_executor_alias(trimmed, profile).ok_or_else(|| {
                format!("{} {key}='{trimmed}'", tr(locale, TextKey::SettingsInvalidValuePrefix))
            })?;
            let disp = match tag {
                ExecutorKindTag::Native => "native".to_owned(),
                _ => format!("acp:{}", tpl.as_deref().unwrap_or("pi_agent")),
            };
            (disp, None)
        }
        _ => {
            let b = parse_bool_value(trimmed).ok_or_else(|| {
                format!("{} {key}='{trimmed}'", tr(locale, TextKey::SettingsInvalidValuePrefix))
            })?;
            let warn = if !b && matches!(key, "m10_safety_guard" | "m10.redact_secrets_in_output") {
                Some(tr(locale, TextKey::PluginsM10DisableWarn).to_owned())
            } else {
                None
            };
            (b.to_string(), warn)
        }
    };

    Ok(SettingsChange {
        key: key.to_owned(),
        title_en: meta.title_en.to_owned(),
        title_zh: meta.title_zh.to_owned(),
        old_value,
        new_value: normalized,
        kv_impact: meta.kv_impact,
        scope,
        warning,
    })
}

pub fn toggle_setting_change(
    key: &str,
    profile: &ProfileConfig,
    user_aux: &UserAuxConfig,
    scope: SettingScope,
    locale: Locale,
) -> Result<SettingsChange, String> {
    let cur = current_setting_value(key, profile, user_aux, locale);
    let next = match key {
        "language" => if locale == Locale::EnUs { "zh-CN" } else { "en-US" },
        "default_ui" => match cur.as_str() {
            "auto" => "tui",
            "tui" => "plain",
            _ => "auto",
        },
        "reasoning_effort" => match cur.as_str() {
            "low" => "medium",
            "medium" => "high",
            "high" => "max",
            _ => "low",
        },
        "model.max_tokens" => match cur.as_str() {
            OUTPUT_MAX_TOKENS_AUTO => OUTPUT_MAX_TOKENS_TOGGLE_DEFAULT,
            _ => OUTPUT_MAX_TOKENS_AUTO,
        },
        "m11.default_topology" => match cur.as_str() {
            "single" => "orchestrator_worker",
            "orchestrator_worker" => "blackboard_swarm",
            "blackboard_swarm" => "group_debate",
            _ => "single",
        },
        "sandbox_backend" => match cur.as_str() {
            "local" => "git_worktree",
            "git_worktree" => "docker",
            _ => "local",
        },
        "sandbox_mode" => match cur.as_str() {
            "guard" | "workspace_write" => "strict_untrusted",
            "strict_untrusted" => "off",
            _ => "guard",
        },
        "network_mode" => if cur == "offline" { "scoped_whitelist" } else { "offline" },
        "blackboard_backend" => match cur.as_str() {
            "jsonl_git" => "sqlite_wal",
            "sqlite_wal" => "in_memory",
            _ => "jsonl_git",
        },
        "worker_executor" | "planner_executor" | "reviewer_executor" => {
            if cur == "native" { "acp:pi_agent" } else { "native" }
        }
        _ => if cur == "true" { "false" } else { "true" },
    };
    build_setting_change(key, next, profile, user_aux, scope, locale)
}

fn set_plugin_enabled(profile: &mut ProfileConfig, id: &str, enable: bool) {
    if id == "m12_temporary_scaffolds" {
        profile.plugins.disable_scaffolds = !enable;
    }
    let present = profile.plugins.enabled.iter().any(|p| p == id);
    if enable && !present {
        profile.plugins.enabled.push(id.to_owned());
    } else if !enable && present {
        profile.plugins.enabled.retain(|p| p != id);
    }
}

pub fn apply_changes_to_candidate(
    changes: &[SettingsChange],
    profile: &mut ProfileConfig,
    user_aux: &mut UserAuxConfig,
    locale: &mut Locale,
) -> Result<ApplyCandidateResult, String> {
    let mut res = ApplyCandidateResult::default();
    for ch in changes {
        if ch.kv_impact == KvCacheImpact::ResetPrefix {
            res.reset_prefix = true;
        }
        if let Some(w) = &ch.warning {
            res.warnings.push(w.clone());
        }
        let val = ch.new_value.as_str();
        match ch.key.as_str() {
            "language" => {
                let loc = Locale::parse(val).ok_or_else(|| format!("invalid locale '{val}'"))?;
                *locale = loc;
                user_aux.language = Some(loc.code().to_owned());
            }
            "default_ui" => user_aux.default_ui = Some(val.to_owned()),
            "hitl_enabled" => {
                profile.plugins.config.m10_safety_guard.require_hitl_for_high_risk =
                    parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "bell_on_idle" => {
                user_aux.bell_on_idle =
                    Some(parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?);
            }
            "self_heal" => {
                user_aux.self_heal =
                    Some(parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?);
            }
            "self_heal_interval_secs" => {
                let secs: u64 = val
                    .parse()
                    .map_err(|_| format!("invalid self_heal_interval_secs '{val}'"))?;
                if secs == 0 {
                    return Err("self_heal_interval_secs must be > 0".to_owned());
                }
                user_aux.self_heal_interval_secs = Some(secs);
            }
            "hud_enabled" => {
                user_aux.hud_enabled =
                    Some(parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?);
            }
            "reasoning_effort" => {
                let eff = parse_effort(val).ok_or_else(|| format!("invalid effort '{val}'"))?;
                profile.model.reasoning_effort = Some(eff);
                profile.model.reasoning_sandwich.execution = eff;
                let def_role = profile.scenario.default_role.clone();
                profile.roles.entry(def_role).or_default().reasoning_effort = Some(eff);
                res.rebuild_plugins = true;
            }
            "model.max_tokens" => {
                // `auto` clears the cap so the transport's adaptive manager decides. M09
                // routes and the role bindings snapshot the value, hence the plugin rebuild
                // (the KV-cache prefix is untouched).
                profile.model.max_tokens = if val == OUTPUT_MAX_TOKENS_AUTO {
                    None
                } else {
                    Some(val.parse().map_err(|_| format!("invalid model.max_tokens '{val}'"))?)
                };
                res.rebuild_plugins = true;
            }
            "max_steps" => {
                profile.safety.budget.max_steps = val.parse().map_err(|_| format!("invalid max_steps '{val}'"))?;
                res.sync_budget = true;
                res.rebuild_plugins = true;
            }
            "max_tokens" => {
                profile.safety.budget.max_tokens = val.parse().map_err(|_| format!("invalid max_tokens '{val}'"))?;
                res.sync_budget = true;
                res.rebuild_plugins = true;
            }
            "max_wall_secs" => {
                profile.safety.budget.max_wall_secs = val.parse().map_err(|_| format!("invalid max_wall_secs '{val}'"))?;
                res.sync_budget = true;
                res.rebuild_plugins = true;
            }
            id if KNOWN_PLUGIN_IDS.contains(&id) => {
                set_plugin_enabled(profile, id, parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?);
                res.rebuild_plugins = true;
            }
            "m01.enable_ast_grep" => {
                profile.plugins.config.m01_exact_search.enable_ast_grep =
                    parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "m02.max_inline_skill_bytes" => {
                profile.plugins.config.m02_progressive_skills.max_inline_skill_bytes =
                    val.parse().map_err(|_| format!("invalid usize '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "m03.enable_codemode" => {
                profile.plugins.config.m03_deferred_tools.enable_codemode =
                    parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "m03.defer_by_default" => {
                profile.plugins.config.m03_deferred_tools.defer_by_default =
                    parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "m04.top_k" => {
                profile.plugins.config.m04_state_blackboard.top_k =
                    val.parse().map_err(|_| format!("invalid usize '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "m05.pin_safety_rules" => {
                profile.plugins.config.m05_context_hygiene.pin_safety_rules =
                    parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "m06.auto_provision" => {
                profile.plugins.config.m06_sandbox_isolation.auto_provision =
                    parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "m07.fail_on_missing_verifier" => {
                profile.plugins.config.m07_deterministic_verifier.fail_on_missing_verifier =
                    parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "m08.verify_citations" => {
                profile.plugins.config.m08_clean_critic.verify_citations =
                    parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "m08.anonymize_author" => {
                profile.plugins.config.m08_clean_critic.anonymize_author =
                    parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "m09.enable_reasoning_sandwich" => {
                let b = parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                profile.plugins.config.m09_model_router.enable_reasoning_sandwich = b;
                profile.model.reasoning_sandwich.enabled = b;
                res.rebuild_plugins = true;
            }
            "m10.enable_ask_user" => {
                profile.plugins.config.m10_safety_guard.enable_ask_user =
                    parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "m10.redact_secrets_in_output" => {
                profile.plugins.config.m10_safety_guard.redact_secrets_in_output =
                    parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "m11.default_topology" => {
                let topo = parse_topology(val).ok_or_else(|| format!("invalid topology '{val}'"))?;
                profile.scenario.topology = topo;
                profile.plugins.config.m11_multi_agent_orchestrator.default_topology = topo;
                res.rebuild_plugins = true;
            }
            "m11.subagent_to_leader_messaging" => {
                profile
                    .plugins
                    .config
                    .m11_multi_agent_orchestrator
                    .subagent_to_leader_messaging =
                    parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "m11.leader_to_subagent_steering" => {
                profile
                    .plugins
                    .config
                    .m11_multi_agent_orchestrator
                    .leader_to_subagent_steering =
                    parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "m12.loop_detection_enabled" => {
                profile.plugins.config.m12_temporary_scaffolds.loop_detection_enabled =
                    parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "m12.reflector_enabled" => {
                profile.plugins.config.m12_temporary_scaffolds.reflector_enabled =
                    parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "m13.enable_dehydrator" => {
                profile.plugins.config.m13_output_compressor.enable_dehydrator =
                    parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "m13.terse_worker_mode" => {
                profile.plugins.config.m13_output_compressor.terse_worker_mode =
                    parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "m13.slot_clock_enabled" => {
                profile.plugins.config.m13_output_compressor.slot_clock_enabled =
                    parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                res.rebuild_plugins = true;
            }
            "m18.auto_prompt_on_refusal" | "m18.expose_tools" | "m18.persist_sqlite"
            | "m18.verify_refusal_with_llm" => {
                let flag =
                    parse_bool_value(val).ok_or_else(|| format!("invalid bool '{val}'"))?;
                let cfg = profile
                    .plugins
                    .config
                    .m18_pyrit_redteam
                    .get_or_insert_with(qioqio_profiles::M18PyritRedteamConfig::default);
                match ch.key.as_str() {
                    "m18.auto_prompt_on_refusal" => cfg.auto_prompt_on_refusal = flag,
                    "m18.expose_tools" => cfg.expose_tools = flag,
                    "m18.persist_sqlite" => cfg.persist_sqlite = flag,
                    _ => cfg.verify_refusal_with_llm = flag,
                }
                // M18 reads its config from the immutable `PyritRuntimeHandle`, so live
                // toggles must rebuild the plugin (assembly → build_m18_plugin).
                res.rebuild_plugins = true;
            }
            "sandbox_mode" => {
                let m = qioqio_sandbox::SandboxMode::parse(val)
                    .ok_or_else(|| format!("invalid sandbox mode '{val}'"))?;
                profile.sandbox.mode = m.to_string();
                res.rebuild_plugins = true;
            }
            "sandbox_backend" => {
                let sb = parse_sandbox(val).ok_or_else(|| format!("invalid sandbox '{val}'"))?;
                profile.sandbox.kind = sb;
                if sb == SandboxKind::Docker
                    && profile.sandbox.docker_image.as_deref().is_none_or(|s| s.trim().is_empty())
                {
                    profile.sandbox.docker_image = Some("ubuntu:24.04".to_owned());
                }
                res.rebuild_sandbox = true;
                res.rebuild_plugins = true;
            }
            "network_mode" => {
                if val == "offline" {
                    profile.safety.network_mode = NetworkPolicy::Offline;
                    profile.sandbox.network_allowed = false;
                } else {
                    profile.safety.network_mode = NetworkPolicy::ScopedWhitelist;
                    profile.sandbox.network_allowed = true;
                    if profile.safety.fail_closed
                        && profile.safety.allowed_domains.is_empty()
                        && profile.safety.allowed_cidrs.is_empty()
                    {
                        profile.safety.allowed_domains.push("localhost".to_owned());
                    }
                }
                res.rebuild_sandbox = true;
                res.rebuild_plugins = true;
            }
            "blackboard_backend" => {
                profile.plugins.config.m04_state_blackboard.backend = match val {
                    "jsonl_git" => BlackboardBackend::JsonlGit,
                    "sqlite_wal" => BlackboardBackend::SqliteWal,
                    "in_memory" => BlackboardBackend::InMemory,
                    _ => return Err(format!("invalid blackboard_backend '{val}'")),
                };
                res.rebuild_blackboard = true;
                res.rebuild_plugins = true;
                res.rebuild_executors = true;
            }
            "worker_executor" | "planner_executor" | "reviewer_executor" => {
                let role = ch.key.strip_suffix("_executor").unwrap_or("worker").to_owned();
                let (tag, tpl) = resolve_acp_executor_alias(val, profile)
                    .ok_or_else(|| format!("invalid executor '{val}'"))?;
                let binding = profile.roles.entry(role).or_default();
                binding.executor = tag;
                binding.acp_template = tpl;
                res.rebuild_executors = true;
            }
            other => return Err(format!("unsupported setting '{other}'")),
        }
    }
    profile.validate().map_err(|e| e.to_string())?;
    Ok(res)
}
