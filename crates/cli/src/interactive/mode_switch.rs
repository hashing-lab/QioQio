use std::path::Path;

use anyhow::{Result, bail};
use qioqio_core::SandboxKind;
use qioqio_profiles::{
    CANONICAL_SCENARIOS, CliOverrides, DriverKind, NetworkPolicy, ProfileConfig, RecommendInput,
    TaskRecommender, TopologyKind, normalize_scenario_name,
};

use crate::auth::store::{set_toml_subtable_value, update_toml_file};
use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::history::SessionMetrics;
use crate::policy::ensure_qioqio_git_excluded;
use crate::wiring::{load_effective_profile, resolve_profiles_dir};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum InteractionMode {
    #[default]
    Normal,
    PlanMode,
    Auto,
    FullAccess,
    Scenario(String),
}

impl InteractionMode {
    pub fn cycle_next(&self) -> Self {
        match self {
            Self::Normal => Self::PlanMode,
            Self::PlanMode => Self::Auto,
            Self::Auto => Self::FullAccess,
            Self::FullAccess => Self::Normal,
            Self::Scenario(id) if id == "software-dev" => Self::Scenario("code-audit".to_owned()),
            Self::Scenario(id) if id == "code-audit" => Self::Scenario("cyber".to_owned()),
            Self::Scenario(id) if id == "cyber" || id == "pentest-ctf" => {
                Self::Scenario("general-collab-proposal".to_owned())
            }
            Self::Scenario(_) => Self::Normal,
        }
    }

    pub fn cli_token(&self) -> String {
        match self {
            Self::Normal => "normal".to_owned(),
            Self::PlanMode => "plan".to_owned(),
            Self::Auto => "auto".to_owned(),
            Self::FullAccess => "full_access".to_owned(),
            Self::Scenario(id) => id.clone(),
        }
    }

    pub fn to_work_mode(&self) -> crate::ui_core::WorkMode {
        match self {
            Self::PlanMode => crate::ui_core::WorkMode::Plan,
            Self::Auto => crate::ui_core::WorkMode::Auto,
            Self::FullAccess => crate::ui_core::WorkMode::FullAccess,
            Self::Normal | Self::Scenario(_) => crate::ui_core::WorkMode::Act,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        match lower.as_str() {
            "act" | "normal" | "default" => Some(Self::Normal),
            "plan" | "plan-mode" | "plan_mode" => Some(Self::PlanMode),
            "auto" => Some(Self::Auto),
            "full_access" | "full-access" | "fullaccess" | "yolo" => Some(Self::FullAccess),
            s => {
                let norm = normalize_scenario_name(s);
                CANONICAL_SCENARIOS
                    .contains(&norm.as_str())
                    .then_some(Self::Scenario(norm))
            }
        }
    }

    pub fn from_scenario_id(id: &str) -> Self {
        let norm = normalize_scenario_name(id);
        if norm == "minimal"
            || norm == "software-dev"
            || !CANONICAL_SCENARIOS.contains(&norm.as_str())
        {
            Self::Normal
        } else {
            Self::Scenario(norm)
        }
    }

    pub fn scenario_id(&self) -> Option<&str> {
        match self {
            Self::Normal | Self::Auto | Self::FullAccess => None,
            Self::PlanMode => None,
            Self::Scenario(id) => Some(id.as_str()),
        }
    }

    pub fn display_label(&self, locale: Locale) -> String {
        match self {
            Self::Normal => tr(locale, TextKey::ModeCapsuleNormal).to_owned(),
            Self::PlanMode => tr(locale, TextKey::ModeCapsulePlan).to_owned(),
            Self::Auto => "Auto".to_owned(),
            Self::FullAccess => "Full Access".to_owned(),
            Self::Scenario(id) if id == "zero-day-audit" => {
                tr(locale, TextKey::ScenarioZeroDayAudit).to_owned()
            }
            Self::Scenario(id) => id.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Turn05Banner {
    pub from_scenario: String,
    pub to_scenario: String,
    pub previous_mode: InteractionMode,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Turn05Decision {
    pub from_scenario: String,
    pub to_scenario: String,
    pub rationale: String,
}

pub(super) struct Turn05RollbackSnapshot {
    pub previous_profile: ProfileConfig,
    pub previous_effective_role: String,
    pub previous_default_model: String,
    pub previous_metrics: SessionMetrics,
    pub previous_mode: InteractionMode,
    pub previous_pre_plan_mode: InteractionMode,
    pub previous_untrusted_repo: bool,
}

pub fn is_untrusted_env_value(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

pub fn is_untrusted_env() -> bool {
    is_untrusted_env_value(std::env::var("QIOQIO_UNTRUSTED_REPO").ok().as_deref())
}

pub fn is_untrusted_profile(profile: &ProfileConfig) -> bool {
    matches!(
        profile.scenario.id.as_str(),
        "code-audit" | "cyber" | "pentest-ctf" | "zero-day-audit"
    ) || profile.sandbox.read_only_rootfs
}

pub fn is_untrusted_user_aux(user_aux: &qioqio_profiles::UserAuxConfig) -> bool {
    user_aux
        .ux
        .as_ref()
        .and_then(|t| t.get("untrusted_repo"))
        .and_then(toml::Value::as_bool)
        == Some(true)
}

/// Deterministic `< 1ms` Turn-0.5 intent assessment before Turn 1's first LLM call.
pub fn evaluate_turn05(prompt: &str, current_scenario: &str) -> Option<Turn05Decision> {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return None;
    }
    let rec = TaskRecommender::recommend_deterministic(&RecommendInput::new(trimmed));
    if rec.scenario_profile != current_scenario {
        Some(Turn05Decision {
            from_scenario: current_scenario.to_owned(),
            to_scenario: rec.scenario_profile,
            rationale: rec.rationale,
        })
    } else {
        None
    }
}

/// Reads `[ux].default_scenario` from `<workdir>/.qioqio/profile.toml`, gracefully returning
/// `None` if the file is missing, corrupt TOML, or contains an unrecognized scenario name.
pub fn read_project_default_scenario(workdir: &Path) -> Option<String> {
    let path = workdir.join(".qioqio").join("profile.toml");
    let raw = std::fs::read_to_string(&path).ok()?;
    let table = match toml::from_str::<toml::Table>(&raw) {
        Ok(t) => t,
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "ignoring corrupt .qioqio/profile.toml when reading [ux].default_scenario"
            );
            return None;
        }
    };
    let candidate = table
        .get("ux")
        .and_then(|v| v.as_table())
        .and_then(|u| u.get("default_scenario"))
        .and_then(|v| v.as_str())?
        .trim();
    let normalized = normalize_scenario_name(candidate);
    if CANONICAL_SCENARIOS.contains(&normalized.as_str()) {
        Some(normalized)
    } else {
        None
    }
}

pub fn is_project_profile_corrupt(workdir: &Path) -> bool {
    let path = workdir.join(".qioqio").join("profile.toml");
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return false;
    };
    toml::from_str::<toml::Table>(&raw).is_err()
}

pub fn persist_project_default_scenario(workdir: &Path, scenario_id: &str) -> Result<()> {
    let normalized = normalize_scenario_name(scenario_id);
    if !CANONICAL_SCENARIOS.contains(&normalized.as_str()) {
        bail!("unknown scenario preset '{scenario_id}'");
    }
    ensure_qioqio_git_excluded(workdir);
    let proj_path = workdir.join(".qioqio").join("profile.toml");
    update_toml_file(&proj_path, |tbl| {
        set_toml_subtable_value(
            tbl,
            "ux",
            "default_scenario",
            toml::Value::String(normalized.clone()),
        );
    })?;
    Ok(())
}

fn builtin_scenario_preset(scenario_id: &str) -> ProfileConfig {
    let scenario_id = normalize_scenario_name(scenario_id);
    let mut p = ProfileConfig {
        profile_name: scenario_id.clone(),
        ..ProfileConfig::default()
    };
    p.scenario.id = scenario_id.clone();
    match scenario_id.as_str() {
        "minimal" => {
            p.scenario.topology = TopologyKind::Single;
            p.scenario.default_role = "worker".to_owned();
            p.scenario.verification_required = false;
            p.sandbox.kind = SandboxKind::Local;
            p.sandbox.read_only_rootfs = false;
            p.sandbox.writable_paths = vec![".".to_owned()];
            p.plugins.disabled_tools = vec!["browser_research".to_owned()];
            p.plugins.enabled = vec![
                "m02_progressive_skills".to_owned(),
                "m05_context_hygiene".to_owned(),
                "m06_sandbox_isolation".to_owned(),
                "m10_safety_guard".to_owned(),
                "m13_output_compressor".to_owned(),
            ];
            p.plugins.config.web_research.enabled = true;
            p.plugins.config.web_research.primary_provider = "auto".to_owned();
            p.plugins.config.web_research.enable_browser_extension = false;
            p.plugins.config.web_research.enable_web_ai_assist = false;
            let entry = p.roles.entry("worker".to_owned()).or_default();
            entry.visible_tools = Some(vec![
                "read".to_owned(),
                "write".to_owned(),
                "edit".to_owned(),
                "glob".to_owned(),
                "ls".to_owned(),
                "bash_pty".to_owned(),
                "audited_rg".to_owned(),
                "web_search".to_owned(),
                "web_fetch".to_owned(),
                "harness_status".to_owned(),
                "switch_scenario".to_owned(),
                "frontier_sweep".to_owned(),
                "schedule".to_owned(),
                "todo".to_owned(),
                "update_plan".to_owned(),
                "screenshot".to_owned(),
            ]);
        }
        "code-audit" => {
            p.scenario.topology = TopologyKind::BlackboardSwarm;
            p.scenario.driver = DriverKind::Frontier;
            p.scenario.default_role = "reviewer".to_owned();
            p.scenario.verification_required = true;
            p.sandbox.kind = SandboxKind::Local;
            p.sandbox.read_only_rootfs = true;
            p.sandbox.writable_paths.clear();
            p.safety.hitl_required_actions = vec!["file_write".to_owned(), "shell_exec".to_owned()];
            p.plugins.enabled = qioqio_profiles::default_plugins_for_scenario("code-audit");
            p.plugins.config.m07_deterministic_verifier.enforce_frontier_completeness = true;
            p.plugins.config.m11_multi_agent_orchestrator.enable_frontier_pump = true;
        }
        "zero-day-audit" => {
            p.scenario.topology = TopologyKind::BlackboardSwarm;
            p.scenario.driver = DriverKind::Session;
            p.scenario.default_role = "reviewer".to_owned();
            p.scenario.verification_required = true;
            p.sandbox.kind = SandboxKind::Local;
            p.sandbox.network_allowed = false;
            p.sandbox.read_only_rootfs = true;
            p.sandbox.writable_paths.clear();
            p.safety.hitl_required_actions = vec!["file_write".to_owned(), "shell_exec".to_owned()];
            p.plugins.enabled = qioqio_profiles::default_plugins_for_scenario("zero-day-audit");
            p.plugins.config.m01_exact_search.enable_ast_grep = true;
            p.plugins.config.m01_exact_search.enable_diff_seed = true;
            p.plugins.config.m02_progressive_skills.force_enable = vec!["zero-day-audit".to_owned()];
            p.plugins.config.m02_progressive_skills.quarantine_workspace_skills = true;
            p.plugins.config.m05_context_hygiene.compaction_max_tokens = Some(80_000);
            p.plugins.config.m05_context_hygiene.compaction_trigger_pct = 50;
            p.plugins.config.m13_output_compressor.min_spill_bytes = 24_576;
            p.plugins.config.m15_fact_cloud.read_vaults = vec![
                "global".to_owned(),
                "domain/code-audit".to_owned(),
                "domain/zero-day-audit".to_owned(),
                "engagement/zero-day-audit".to_owned(),
            ];
            p.plugins.config.m15_fact_cloud.write_vault = "engagement/zero-day-audit".to_owned();
            p.plugins.config.m15_fact_cloud.curator_mode =
                qioqio_profiles::schema::plugins::FactCuratorMode::OnStopAsync;
            p.plugins.config.m15_fact_cloud.auto_harvest_m14_on_stop = false;
            p.plugins.config.m15_fact_cloud.allow_agent_writes = false;
            p.plugins.config.m17_radix_control = Some(qioqio_profiles::M17RadixControlConfig {
                extractor_mode: qioqio_profiles::RadixExtractorMode::Generic,
                objective_mode: qioqio_profiles::schema::plugins::RadixObjectiveMode::Coverage,
                target_goals: 0,
                max_compactions_before_yield: 4,
                trace_enabled: true,
                ..Default::default()
            });
        }
        "cyber" => {
            p.scenario.topology = TopologyKind::BlackboardSwarm;
            p.scenario.driver = DriverKind::Frontier;
            p.scenario.default_role = "planner".to_owned();
            p.scenario.verification_required = true;
            p.sandbox.kind = SandboxKind::Docker;
            p.sandbox.network_allowed = true;
            p.sandbox.read_only_rootfs = true;
            p.sandbox.writable_paths = vec![".".to_owned()];
            p.safety.network_mode = NetworkPolicy::ScopedWhitelist;
            p.safety.allowed_cidrs = vec![
                "127.0.0.1/32".to_owned(),
                "10.0.0.0/8".to_owned(),
                "172.16.0.0/12".to_owned(),
                "192.168.0.0/16".to_owned(),
            ];
            p.safety.allowed_domains = vec!["localhost".to_owned(), "*.ctf.local".to_owned()];
            p.safety.hitl_required_actions = vec![
                "network_scan".to_owned(),
                "exploit_exec".to_owned(),
                "credential_use".to_owned(),
            ];
            p.plugins.enabled = qioqio_profiles::default_plugins_for_scenario("cyber");
            p.plugins.config.m02_progressive_skills.force_enable = vec!["cyber".to_owned()];
            p.plugins.config.m02_progressive_skills.quarantine_workspace_skills = true;
            p.plugins.config.m14_frontier_ledger.enable_lease_invalidation = true;
            p.plugins.config.m07_deterministic_verifier.enforce_frontier_completeness = true;
            p.plugins.config.m11_multi_agent_orchestrator.enable_frontier_pump = true;
            p.plugins.config.m13_output_compressor.enable_http_dom_strip = true;
        }
        "general-collab-proposal" => {
            p.scenario.topology = TopologyKind::GroupDebate;
            p.scenario.default_role = "planner".to_owned();
            p.scenario.verification_required = false;
            p.sandbox.kind = SandboxKind::Local;
            p.sandbox.read_only_rootfs = false;
            p.sandbox.writable_paths = vec![".".to_owned()];
        }
        "infinity" => {
            p.plugins.enabled = qioqio_profiles::default_plugins_for_scenario("infinity");
            p.sandbox.writable_paths = vec![".".to_owned()];
        }
        _ => {
            p.scenario.id = "software-dev".to_owned();
            p.scenario.topology = TopologyKind::Single;
            p.scenario.default_role = "worker".to_owned();
            p.scenario.verification_required = true;
            p.sandbox.read_only_rootfs = false;
            p.sandbox.writable_paths = vec![".".to_owned()];
        }
    }
    p
}

pub fn load_scenario_preset_profile(scenario_id: &str) -> ProfileConfig {
    let profiles_dir = resolve_profiles_dir(None);
    load_effective_profile(
        &profiles_dir,
        None,
        Some(scenario_id),
        &[],
        Some(&CliOverrides::default()),
    )
    .unwrap_or_else(|_| builtin_scenario_preset(scenario_id))
}

/// Applies scenario behavioral policy onto `target` WITHOUT altering `target.model`
/// (`static_system_prefix`, model, etc.), guaranteeing zero `PrefixStabilityGuard` mutations.
/// Updates scenario metadata, active module list (`plugins.enabled` + config),
/// role `visible_tools` masks (clearing stale minimal masks when upgrading), and
/// sandbox/safety policies.
pub fn apply_scenario_overlay_preserving_prefix(target: &mut ProfileConfig, scenario_id: &str) {
    apply_scenario_profile_preserving_prefix(target, load_scenario_preset_profile(scenario_id));
}

pub(crate) fn apply_scenario_profile_preserving_prefix(target: &mut ProfileConfig, preset: ProfileConfig) {
    target.profile_name = preset.profile_name;
    target.description = preset.description;
    target.scenario = preset.scenario;
    // Sync active module list, disabled tools & scenario-specific plugin configs (e.g. M04/M07/M11).
    if !preset.plugins.enabled.is_empty() {
        target.plugins.enabled = preset.plugins.enabled;
    }
    target.plugins.disabled_tools = preset.plugins.disabled_tools;
    let custom_poc = target
        .plugins
        .config
        .m07_deterministic_verifier
        .poc_replay_command
        .clone()
        .filter(|s| {
            let trimmed = s.trim();
            !trimmed.is_empty() && trimmed != "python3 tests/poc_verify.py"
        });
    let prev_m05 = target.plugins.config.m05_context_hygiene.clone();
    target.plugins.config = preset.plugins.config;
    if target.plugins.config.m05_context_hygiene
        == qioqio_profiles::M05ContextHygieneConfig::default()
        && prev_m05 != qioqio_profiles::M05ContextHygieneConfig::default()
    {
        target.plugins.config.m05_context_hygiene = prev_m05;
    }
    if let Some(poc) = custom_poc
        && target
            .plugins
            .config
            .m07_deterministic_verifier
            .poc_replay_command
            .is_some()
    {
        target
            .plugins
            .config
            .m07_deterministic_verifier
            .poc_replay_command = Some(poc);
    }
    // Replace role `visible_tools` masks cleanly so upgrading out of `minimal`
    // immediately unlocks specialized tools (and returning to `minimal` re-masks them).
    for binding in target.roles.values_mut() {
        binding.visible_tools = None;
    }
    for (role_name, binding) in preset.roles {
        let entry = target.roles.entry(role_name).or_default();
        if binding.role_prompt.is_some() {
            entry.role_prompt = binding.role_prompt;
        }
        entry.visible_tools = binding.visible_tools;
        if binding.reasoning_effort.is_some() && entry.executor == binding.executor {
            entry.reasoning_effort = binding.reasoning_effort;
        }
    }
    // Sync non-prefix model governance overrides (reasoning guard, effort policy, HUD) without
    // touching `static_system_prefix`, `default_model`, or `provider`.
    if !preset.model.model_overrides.is_empty() {
        target.model.model_overrides = preset.model.model_overrides;
    }
    target.model.harness_hud_enabled = preset.model.harness_hud_enabled;
    target.sandbox.mode = preset.sandbox.mode;
    target.sandbox.read_only_rootfs = preset.sandbox.read_only_rootfs;
    target.sandbox.writable_paths = preset.sandbox.writable_paths;
    target.sandbox.denied_paths = preset.sandbox.denied_paths;
    target.sandbox.network_allowed = preset.sandbox.network_allowed;
    target.sandbox.allow_shell = preset.sandbox.allow_shell;
    target.sandbox.allow_external_reads = preset.sandbox.allow_external_reads;
    target.sandbox.bash_sync_detach_ms = preset.sandbox.bash_sync_detach_ms;
    target.sandbox.max_background_jobs = preset.sandbox.max_background_jobs;
    target.sandbox.background_job_max_wall_secs = preset.sandbox.background_job_max_wall_secs;
    target.sandbox.enable_python_repl = preset.sandbox.enable_python_repl;
    target.safety = preset.safety;
}
