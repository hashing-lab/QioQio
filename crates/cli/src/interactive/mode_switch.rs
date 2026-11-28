use std::path::Path;
use std::sync::atomic::Ordering;

use anyhow::{Result, bail};
use qioqio_core::SandboxKind;
use qioqio_profiles::{
    CANONICAL_SCENARIOS, CliOverrides, ProfileConfig, RecommendInput, TaskRecommender,
    TopologyKind,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::auth::store::{set_toml_subtable_value, update_toml_file};
use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::controller::{ActiveTurn, ActorState, ControllerEvent, RunUiState};
use crate::interactive::file_picker::expand_at_file_references;
use crate::interactive::history::SessionMetrics;
use crate::interactive::plan_lease::{
    PlanApproveOutcome, approve_core_plan, inspect_core_plan_status,
};
use crate::interactive::slash::SlashOutcome;
use crate::interactive::turn_exec::resolve_effective_default_role;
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
            p.sandbox.read_only_rootfs = true;
            p.sandbox.writable_paths = vec![".".to_owned()];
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

impl ActorState {
    pub(super) fn sync_shared_mode(&self) {
        if let Ok(mut guard) = self.shared_mode.write() {
            *guard = self.interaction_mode.clone();
        }
    }

    pub(super) fn emit_mode_changed(&self) {
        self.emit(ControllerEvent::ModeChanged {
            mode: self.interaction_mode.clone(),
            scenario_id: self.profile.scenario.id.clone(),
            plan_active: self.plan_plugin.is_active(),
        });
    }

    pub(super) async fn apply_scenario_without_prefix_reset(
        &mut self,
        scenario_id: &str,
    ) -> Result<()> {
        apply_scenario_overlay_preserving_prefix(&mut self.profile, scenario_id);
        let _ = self
            .base_ctx
            .session
            .set_budget_limits(self.profile.safety.budget.to_budget_limits())
            .await;
        self.effective_default_role =
            resolve_effective_default_role(&self.profile, self.mock_script.as_ref());
        self.metrics.profile_id = self.profile.scenario.id.clone();
        self.metrics.role = self.effective_default_role.clone();
        self.sync_untrusted_repo();
        self.sync_metrics_snapshot();
        self.rebuild_runtime_handles(false, false, false, true, false)
            .await?;
        Ok(())
    }

    pub(super) fn enter_plan_mode(&mut self) {
        if self.interaction_mode != InteractionMode::PlanMode {
            self.pre_plan_mode = self.interaction_mode.clone();
        }
        self.interaction_mode = InteractionMode::PlanMode;
        self.plan_plugin.set_active(true);
        self.sync_shared_mode();
        self.emit_mode_changed();
    }

    pub(super) fn exit_plan_mode_to_previous(&mut self) {
        self.plan_plugin.set_active(false);
        if self.interaction_mode == InteractionMode::PlanMode {
            self.interaction_mode = self.pre_plan_mode.clone();
        }
        self.sync_shared_mode();
        self.emit_mode_changed();
    }

    pub(super) async fn switch_interaction_mode(
        &mut self,
        next_mode: InteractionMode,
        persist_project: bool,
        has_active_turn: bool,
    ) -> Result<String> {
        if has_active_turn {
            bail!("{}", tr(self.locale, TextKey::SettingsActiveTurnRejected));
        }
        self.mode_manually_selected = true;
        self.turn05_snapshot = None;
        self.emit(ControllerEvent::Turn05AutoSwitched(None));

        match &next_mode {
            InteractionMode::PlanMode => {
                self.enter_plan_mode();
                Ok(tr(self.locale, TextKey::PlanModeEnabled).to_owned())
            }
            InteractionMode::Normal => {
                self.plan_plugin.set_active(false);
                self.apply_scenario_without_prefix_reset("software-dev")
                    .await?;
                self.interaction_mode = InteractionMode::Normal;
                self.pre_plan_mode = InteractionMode::Normal;
                self.sync_shared_mode();
                if persist_project
                    && let Err(err) = persist_project_default_scenario(&self.workdir, "software-dev")
                {
                    tracing::warn!(error = %err, "failed to persist default_scenario to .qioqio/profile.toml");
                }
                self.emit(ControllerEvent::MetricsUpdated(self.metrics.clone()));
                self.emit_settings_synced();
                self.emit_mode_changed();
                Ok(tr(self.locale, TextKey::ModeSwitchedFmt)
                    .replace("{mode}", &self.interaction_mode.display_label(self.locale))
                    .replace("{scenario}", &self.profile.scenario.id))
            }
            InteractionMode::Scenario(target_id) => {
                if !CANONICAL_SCENARIOS.contains(&target_id.as_str()) {
                    bail!(
                        "{} '{target_id}' ({})",
                        tr(self.locale, TextKey::ModeUnknownPrefix),
                        tr(self.locale, TextKey::ModeUsage)
                    );
                }
                self.plan_plugin.set_active(false);
                self.apply_scenario_without_prefix_reset(target_id).await?;
                self.interaction_mode = InteractionMode::Scenario(target_id.clone());
                self.pre_plan_mode = self.interaction_mode.clone();
                self.sync_shared_mode();
                if persist_project
                    && let Err(err) = persist_project_default_scenario(&self.workdir, target_id)
                {
                    tracing::warn!(error = %err, "failed to persist default_scenario to .qioqio/profile.toml");
                }
                self.emit(ControllerEvent::MetricsUpdated(self.metrics.clone()));
                self.emit_settings_synced();
                self.emit_mode_changed();
                Ok(tr(self.locale, TextKey::ModeSwitchedFmt)
                    .replace("{mode}", &self.interaction_mode.display_label(self.locale))
                    .replace("{scenario}", &self.profile.scenario.id))
            }
        }
    }

    pub(super) async fn prepare_turn05_before_spawn(&mut self, raw_prompt: &str) {
        if self.turn_index != 0
            || self.explicit_profile
            || self.turn05_attempted
            || self.mode_manually_selected
            || self.interaction_mode == InteractionMode::PlanMode
        {
            return;
        }
        self.turn05_attempted = true;

        let current_scenario = self.profile.scenario.id.clone();
        let Some(decision) = evaluate_turn05(raw_prompt, &current_scenario) else {
            return;
        };

        let snapshot = Turn05RollbackSnapshot {
            previous_profile: self.profile.clone(),
            previous_effective_role: self.effective_default_role.clone(),
            previous_default_model: self.default_model.clone(),
            previous_metrics: self.metrics.clone(),
            previous_mode: self.interaction_mode.clone(),
            previous_pre_plan_mode: self.pre_plan_mode.clone(),
            previous_untrusted_repo: self.untrusted_repo,
        };

        if let Err(err) = self
            .apply_scenario_without_prefix_reset(&decision.to_scenario)
            .await
        {
            tracing::warn!(error = %err, "Turn-0.5 scenario switch failed; keeping current profile");
            return;
        }

        let prev_mode = snapshot.previous_mode.clone();
        self.interaction_mode = InteractionMode::from_scenario_id(&decision.to_scenario);
        self.pre_plan_mode = self.interaction_mode.clone();
        self.sync_shared_mode();
        self.turn05_snapshot = Some(snapshot);

        self.emit(ControllerEvent::MetricsUpdated(self.metrics.clone()));
        self.emit_settings_synced();
        self.emit_mode_changed();
        self.emit(ControllerEvent::Turn05AutoSwitched(Some(Turn05Banner {
            from_scenario: decision.from_scenario,
            to_scenario: decision.to_scenario,
            previous_mode: prev_mode,
        })));
    }

    pub(super) async fn execute_turn05_undo(
        &mut self,
        has_active_turn: bool,
    ) -> Result<SlashOutcome> {
        if has_active_turn {
            bail!("{}", tr(self.locale, TextKey::Turn05UndoActiveTurnRejected));
        }
        let Some(snap) = self.turn05_snapshot.take() else {
            return Ok(SlashOutcome::Output(
                tr(self.locale, TextKey::Turn05NothingToUndo).to_owned(),
            ));
        };

        self.profile = snap.previous_profile;
        self.effective_default_role = snap.previous_effective_role;
        self.default_model = snap.previous_default_model;
        self.metrics.profile_id = self.profile.scenario.id.clone();
        self.metrics.role = self.effective_default_role.clone();
        if self.metrics.head_event_id.is_none() {
            self.metrics = snap.previous_metrics;
        }
        self.interaction_mode = snap.previous_mode;
        self.pre_plan_mode = snap.previous_pre_plan_mode;
        self.untrusted_repo = snap.previous_untrusted_repo;
        self.shared_untrusted
            .store(self.untrusted_repo, Ordering::Relaxed);
        let _ = self
            .base_ctx
            .session
            .set_budget_limits(self.profile.safety.budget.to_budget_limits())
            .await;
        self.sync_shared_mode();
        self.sync_metrics_snapshot();
        // NEVER reset PrefixStabilityGuard on Ctrl+Z undo: static_system_prefix and ToolRegistry are unchanged.
        self.rebuild_runtime_handles(false, false, false, true, false)
            .await?;

        self.emit(ControllerEvent::Turn05AutoSwitched(None));
        self.emit(ControllerEvent::MetricsUpdated(self.metrics.clone()));
        self.emit_settings_synced();
        self.emit_mode_changed();

        let msg = tr(self.locale, TextKey::Turn05UndoneFmt)
            .replace("{scenario}", &self.profile.scenario.id)
            .replace("{mode}", &self.interaction_mode.display_label(self.locale));
        Ok(SlashOutcome::Output(msg))
    }

    pub(super) async fn execute_mode_slash(
        &mut self,
        arg: Option<&str>,
        has_active_turn: bool,
    ) -> Result<SlashOutcome> {
        let trimmed = arg.map(str::trim).unwrap_or("");
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("status") {
            let msg = tr(self.locale, TextKey::ModeActiveFmt)
                .replace("{mode}", &self.interaction_mode.display_label(self.locale))
                .replace("{scenario}", &self.profile.scenario.id);
            return Ok(SlashOutcome::Output(msg));
        }
        if trimmed.eq_ignore_ascii_case("next") {
            let next = self.interaction_mode.cycle_next();
            let msg = self
                .switch_interaction_mode(next, true, has_active_turn)
                .await?;
            return Ok(SlashOutcome::Output(msg));
        }
        let Some(target) = InteractionMode::parse(trimmed) else {
            bail!(
                "{} '{trimmed}' ({})",
                tr(self.locale, TextKey::ModeUnknownPrefix),
                tr(self.locale, TextKey::ModeUsage)
            );
        };
        let msg = self
            .switch_interaction_mode(target, true, has_active_turn)
            .await?;
        Ok(SlashOutcome::Output(msg))
    }

    pub(super) async fn execute_plan_slash(
        &mut self,
        arg: Option<&str>,
        active_turn: &mut Option<ActiveTurn>,
    ) -> Result<SlashOutcome> {
        let trimmed = arg.map(str::trim).filter(|s| !s.is_empty());
        match trimmed.map(str::to_ascii_lowercase).as_deref() {
            Some("status") => {
                let state_lbl = if self.plan_plugin.is_active() {
                    "ON (read-only)"
                } else {
                    "OFF"
                };
                let plan_status = inspect_core_plan_status(self.base_ctx.blackboard.as_ref()).await;
                let msg = tr(self.locale, TextKey::PlanModeStatusFmt)
                    .replace("{state}", state_lbl)
                    .replace("{plan_status}", plan_status);
                Ok(SlashOutcome::Output(msg))
            }
            Some("on") => {
                if active_turn.is_some() {
                    bail!("{}", tr(self.locale, TextKey::PlanActiveTurnRejected));
                }
                self.enter_plan_mode();
                Ok(SlashOutcome::Output(
                    tr(self.locale, TextKey::PlanModeEnabled).to_owned(),
                ))
            }
            Some("off") => {
                if active_turn.is_some() {
                    bail!("{}", tr(self.locale, TextKey::PlanActiveTurnRejected));
                }
                self.exit_plan_mode_to_previous();
                Ok(SlashOutcome::Output(
                    tr(self.locale, TextKey::PlanModeDisabled).to_owned(),
                ))
            }
            None => {
                if active_turn.is_some() {
                    bail!("{}", tr(self.locale, TextKey::PlanActiveTurnRejected));
                }
                if self.plan_plugin.is_active() {
                    self.exit_plan_mode_to_previous();
                    Ok(SlashOutcome::Output(
                        tr(self.locale, TextKey::PlanModeDisabled).to_owned(),
                    ))
                } else {
                    self.enter_plan_mode();
                    Ok(SlashOutcome::Output(
                        tr(self.locale, TextKey::PlanModeEnabled).to_owned(),
                    ))
                }
            }
            Some(_) => {
                if active_turn.is_some() {
                    bail!("{}", tr(self.locale, TextKey::PlanActiveTurnRejected));
                }
                let raw_prompt = trimmed.unwrap_or_default();
                self.enter_plan_mode();
                let with_files = expand_at_file_references(&self.workdir, raw_prompt);
                let effective_prompt = if self.pending_bang_outputs.is_empty() {
                    with_files
                } else {
                    let prefix = std::mem::take(&mut self.pending_bang_outputs).join("\n\n");
                    format!("{prefix}\n\n{with_files}")
                };
                self.emit(ControllerEvent::StatusChanged(RunUiState::Running));
                *active_turn = Some(self.spawn_turn(effective_prompt));
                Ok(SlashOutcome::Output(
                    tr(self.locale, TextKey::PlanModeEnabled).to_owned(),
                ))
            }
        }
    }

    pub(super) async fn execute_approve_slash(
        &mut self,
        has_active_turn: bool,
    ) -> Result<SlashOutcome> {
        if has_active_turn {
            bail!("{}", tr(self.locale, TextKey::PlanActiveTurnRejected));
        }
        let outcome = approve_core_plan(
            self.base_ctx.blackboard.as_ref(),
            self.base_ctx.session.as_ref(),
        )
        .await?;
        self.exit_plan_mode_to_previous();
        self.refresh_hud_from_blackboard().await;
        self.emit_hud_updated();

        let msg = match outcome {
            PlanApproveOutcome::Approved { version } => tr(self.locale, TextKey::PlanApprovedFmt)
                .replace("{version}", &version.to_string()),
            PlanApproveOutcome::AlreadyApproved { version } => {
                tr(self.locale, TextKey::PlanApproveAlreadyFmt)
                    .replace("{version}", &version.to_string())
            }
            PlanApproveOutcome::NoPlanFound => {
                tr(self.locale, TextKey::PlanApproveNoPlanNote).to_owned()
            }
        };
        Ok(SlashOutcome::Output(msg))
    }
}
