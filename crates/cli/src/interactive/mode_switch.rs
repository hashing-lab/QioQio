use std::path::Path;

use anyhow::{Result, bail};
use qioqio_core::SandboxKind;
use qioqio_profiles::{
    CANONICAL_SCENARIOS, CliOverrides, NetworkPolicy, ProfileConfig, RecommendInput,
    TaskRecommender, TopologyKind,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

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
    Scenario(String),
}

impl InteractionMode {
    pub fn cycle_next(&self) -> Self {
        match self {
            Self::Normal => Self::PlanMode,
            Self::PlanMode => Self::Scenario("software-dev".to_owned()),
            Self::Scenario(id) if id == "software-dev" => Self::Scenario("code-audit".to_owned()),
            Self::Scenario(id) if id == "code-audit" => Self::Scenario("pentest-ctf".to_owned()),
            Self::Scenario(id) if id == "pentest-ctf" => {
                Self::Scenario("general-collab-proposal".to_owned())
            }
            Self::Scenario(_) => Self::Normal,
        }
    }

    pub fn cli_token(&self) -> String {
        match self {
            Self::Normal => "normal".to_owned(),
            Self::PlanMode => "plan".to_owned(),
            Self::Scenario(id) => id.clone(),
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        match lower.as_str() {
            "normal" | "default" => Some(Self::Normal),
            "plan" | "plan-mode" | "plan_mode" => Some(Self::PlanMode),
            s if CANONICAL_SCENARIOS.contains(&s) => Some(Self::Scenario(s.to_owned())),
            _ => None,
        }
    }

    pub fn from_scenario_id(id: &str) -> Self {
        let trimmed = id.trim();
        if trimmed == "software-dev" || !CANONICAL_SCENARIOS.contains(&trimmed) {
            Self::Normal
        } else {
            Self::Scenario(trimmed.to_owned())
        }
    }

    pub fn scenario_id(&self) -> Option<&str> {
        match self {
            Self::Normal => Some("software-dev"),
            Self::PlanMode => None,
            Self::Scenario(id) => Some(id.as_str()),
        }
    }

    pub fn display_label(&self, locale: Locale) -> String {
        match self {
            Self::Normal => tr(locale, TextKey::ModeCapsuleNormal).to_owned(),
            Self::PlanMode => tr(locale, TextKey::ModeCapsulePlan).to_owned(),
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
    matches!(profile.scenario.id.as_str(), "code-audit" | "pentest-ctf")
        || profile.sandbox.read_only_rootfs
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
    if CANONICAL_SCENARIOS.contains(&candidate) {
        Some(candidate.to_owned())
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
    if !CANONICAL_SCENARIOS.contains(&scenario_id) {
        bail!("unknown scenario preset '{scenario_id}'");
    }
    ensure_qioqio_git_excluded(workdir);
    let proj_path = workdir.join(".qioqio").join("profile.toml");
    update_toml_file(&proj_path, |tbl| {
        set_toml_subtable_value(
            tbl,
            "ux",
            "default_scenario",
            toml::Value::String(scenario_id.to_owned()),
        );
    })?;
    Ok(())
}

fn builtin_scenario_preset(scenario_id: &str) -> ProfileConfig {
    let mut p = ProfileConfig {
        profile_name: scenario_id.to_owned(),
        ..ProfileConfig::default()
    };
    p.scenario.id = scenario_id.to_owned();
    match scenario_id {
        "code-audit" => {
            p.scenario.topology = TopologyKind::BlackboardSwarm;
            p.scenario.default_role = "reviewer".to_owned();
            p.scenario.verification_required = true;
            p.sandbox.kind = SandboxKind::Local;
            p.sandbox.read_only_rootfs = true;
            p.sandbox.writable_paths.clear();
            p.safety.hitl_required_actions = vec!["file_write".to_owned(), "shell_exec".to_owned()];
        }
        "pentest-ctf" => {
            p.scenario.topology = TopologyKind::BlackboardSwarm;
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
        }
        "general-collab-proposal" => {
            p.scenario.topology = TopologyKind::GroupDebate;
            p.scenario.default_role = "planner".to_owned();
            p.scenario.verification_required = false;
            p.sandbox.kind = SandboxKind::Local;
            p.sandbox.read_only_rootfs = false;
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
/// (`static_system_prefix`, model, etc.) or `target.plugins` (`ToolRegistry` tool list),
/// guaranteeing zero `PrefixStabilityGuard` mutations.
pub fn apply_scenario_overlay_preserving_prefix(target: &mut ProfileConfig, scenario_id: &str) {
    let preset = load_scenario_preset_profile(scenario_id);
    target.profile_name = preset.profile_name;
    target.description = preset.description;
    target.scenario = preset.scenario;
    if !preset.roles.is_empty() {
        for (role_name, binding) in preset.roles {
            let entry = target.roles.entry(role_name).or_default();
            if binding.role_prompt.is_some() {
                entry.role_prompt = binding.role_prompt;
            }
            if binding.visible_tools.is_some() {
                entry.visible_tools = binding.visible_tools;
            }
            if binding.reasoning_effort.is_some() {
                entry.reasoning_effort = binding.reasoning_effort;
            }
        }
    }
    target.sandbox.read_only_rootfs = preset.sandbox.read_only_rootfs;
    target.sandbox.writable_paths = preset.sandbox.writable_paths;
    target.sandbox.denied_paths = preset.sandbox.denied_paths;
    target.sandbox.network_allowed = preset.sandbox.network_allowed;
    target.safety = preset.safety;
}

/// Formats the bottom-bar mode capsule spans cleanly for both compact (`80x24`) and wide (`120x32`) widths.
pub fn format_mode_capsule_spans(
    mode: &InteractionMode,
    locale: Locale,
    width: u16,
) -> Vec<Span<'static>> {
    let (bg, fg) = match mode {
        InteractionMode::Normal => (Color::DarkGray, Color::White),
        InteractionMode::PlanMode => (Color::Yellow, Color::Black),
        InteractionMode::Scenario(_) => (Color::Blue, Color::White),
    };
    let pill_text = if width < 100 {
        match mode {
            InteractionMode::Normal => format!(" [{}] ", tr(locale, TextKey::ModeCapsuleNormal)),
            InteractionMode::PlanMode => match locale {
                Locale::EnUs => " [Plan (RO)] ".to_owned(),
                Locale::ZhCn => " [规划只读] ".to_owned(),
            },
            InteractionMode::Scenario(id) => format!(" [{id}] "),
        }
    } else {
        match mode {
            InteractionMode::Normal => {
                format!(" [Mode: {} · Shift+Tab] ", tr(locale, TextKey::ModeCapsuleNormal))
            }
            InteractionMode::PlanMode => match locale {
                Locale::EnUs => " [Mode: Plan Mode (RO) · /approve | Shift+Tab] ".to_owned(),
                Locale::ZhCn => " [模式: Plan Mode 只读 · /approve | Shift+Tab] ".to_owned(),
            },
            InteractionMode::Scenario(id) => match locale {
                Locale::EnUs => format!(" [Mode: {id} · Shift+Tab] "),
                Locale::ZhCn => format!(" [模式: {id} · Shift+Tab] "),
            },
        }
    };
    vec![Span::styled(
        pill_text,
        Style::default().bg(bg).fg(fg).add_modifier(Modifier::BOLD),
    )]
}

/// Renders the non-blocking 1-line Turn-0.5 auto-configuration banner at the top of the TUI.
pub fn render_turn05_banner(
    frame: &mut Frame<'_>,
    area: Rect,
    banner: &Turn05Banner,
    locale: Locale,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let text = tr(locale, TextKey::Turn05BannerFmt).replace("{preset}", &banner.to_scenario);
    let line = Line::from(vec![
        Span::raw(" "),
        Span::styled(
            text,
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
    ]);
    let widget = Paragraph::new(line).style(Style::default().bg(Color::DarkGray).fg(Color::Yellow));
    frame.render_widget(widget, area);
}
