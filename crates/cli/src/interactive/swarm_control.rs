use std::collections::BTreeSet;
use std::sync::Arc;

use anyhow::{Result, bail};

use crate::i18n::{TextKey, tr};
use crate::interactive::backend_hook::{BackendHookContext, TeamPreset};
use crate::interactive::controller::{
    ActorState, ControllerEvent, RunUiState, TranscriptEntry, TranscriptKind,
};
use crate::interactive::hud::lane_base_role;
use crate::interactive::mode_switch::InteractionMode;
use crate::interactive::slash::SlashOutcome;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AtDirective {
    AgentSteering { agent_id: String, message: String },
    SingleSegmentUnknown { token: String },
    NotAgent,
}

pub(crate) fn parse_at_agent_directive(
    raw: &str,
    known_agents: &BTreeSet<String>,
) -> AtDirective {
    let trimmed = raw.trim_start();
    let Some(after) = trimmed.strip_prefix('@') else {
        return AtDirective::NotAgent;
    };
    let (raw_token, rest) = match after.find(char::is_whitespace) {
        Some(idx) => (&after[..idx], after[idx..].trim()),
        None => (after, ""),
    };
    if raw_token.contains('/') || raw_token.contains('\\') {
        return AtDirective::NotAgent;
    }
    let token = raw_token.trim_end_matches([':', ',']);
    if token.is_empty() {
        return AtDirective::NotAgent;
    }
    let norm = token.to_ascii_lowercase();
    if known_agents.contains(&norm) {
        return AtDirective::AgentSteering {
            agent_id: norm,
            message: rest.to_owned(),
        };
    }
    if !token.contains('.') {
        return AtDirective::SingleSegmentUnknown {
            token: token.to_owned(),
        };
    }
    AtDirective::NotAgent
}

pub(crate) fn capitalize_role(role: &str) -> String {
    let mut chars = role.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => "Agent".to_owned(),
    }
}

fn format_available_targets(known: &BTreeSet<String>) -> String {
    let mut list = vec!["main".to_owned()];
    list.extend(known.iter().cloned());
    list.join(", ")
}

impl ActorState {
    pub(super) fn known_agent_ids(&self) -> BTreeSet<String> {
        let mut agents = BTreeSet::new();
        let mut insert_norm = |raw: &str| {
            let norm = lane_base_role(raw);
            if !norm.is_empty() && norm != "main" {
                agents.insert(norm);
            }
        };
        for lane in &self.hud.lanes {
            insert_norm(&lane.role_label);
        }
        for role in self.profile.roles.keys() {
            insert_norm(role);
        }
        for role in &self.active_team_roles {
            insert_norm(role);
        }
        for key in self.hud.agent_streams.keys() {
            insert_norm(key);
        }
        insert_norm(&self.effective_default_role);
        insert_norm(&self.profile.scenario.default_role);
        agents
    }

    pub(super) fn backend_hook_context(&self) -> BackendHookContext {
        BackendHookContext {
            workdir: self.workdir.clone(),
            session_dir: self.session_dir.clone(),
            session_id: self.session_id.clone(),
            scenario_id: self.profile.scenario.id.clone(),
            active_role: self.effective_default_role.clone(),
            locale: self.locale,
            untrusted_repo: self.untrusted_repo,
            active_agents: self.known_agent_ids().into_iter().collect(),
            blackboard: Arc::clone(&self.base_ctx.blackboard),
            session: Arc::clone(&self.base_ctx.session),
        }
    }

    pub(super) async fn try_handle_at_agent_steering(
        &mut self,
        raw: &str,
        has_active_turn: bool,
    ) -> bool {
        let known = self.known_agent_ids();
        match parse_at_agent_directive(raw, &known) {
            AtDirective::AgentSteering { agent_id, message } => {
                if message.trim().is_empty() {
                    self.emit(ControllerEvent::ErrorNotice(
                        tr(self.locale, TextKey::SteerEmptyMessageErrFmt)
                            .replace("{target}", &agent_id),
                    ));
                    if !has_active_turn {
                        self.emit(ControllerEvent::StatusChanged(RunUiState::Idle));
                    }
                    return true;
                }
                let ctx = self.backend_hook_context();
                match self
                    .backend_hook
                    .steer_agent(&agent_id, &message, &ctx)
                    .await
                {
                    Ok(res) => {
                        let canonical = res.target_id.unwrap_or(agent_id);
                        self.hud
                            .push_agent_line(&canonical, format!("@user -> @{canonical}: {message}"));
                        self.emit(ControllerEvent::TranscriptAdded(TranscriptEntry {
                            event_id: None,
                            timestamp: String::new(),
                            agent_id: canonical.clone(),
                            kind: TranscriptKind::Steering {
                                source: format!("user->{canonical}"),
                            },
                            content: format!("@{canonical} {message}"),
                        }));
                        self.refresh_hud_from_blackboard().await;
                        self.emit_hud_updated();
                        self.emit(ControllerEvent::SystemNotice(res.message));
                    }
                    Err(err) => {
                        self.emit(ControllerEvent::ErrorNotice(err));
                    }
                }
                if !has_active_turn {
                    self.emit(ControllerEvent::StatusChanged(RunUiState::Idle));
                }
                true
            }
            AtDirective::SingleSegmentUnknown { token } => {
                if self.workdir.join(&token).is_file() {
                    return false;
                }
                let available = format_available_targets(&known);
                self.emit(ControllerEvent::ErrorNotice(
                    tr(self.locale, TextKey::SteerUnknownTargetErrFmt)
                        .replace("{target}", &token)
                        .replace("{available}", &available),
                ));
                if !has_active_turn {
                    self.emit(ControllerEvent::StatusChanged(RunUiState::Idle));
                }
                true
            }
            AtDirective::NotAgent => false,
        }
    }

    pub(super) fn handle_focus_hud_command(&mut self, target: Option<String>) {
        let Some(raw) = target.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            self.hud.set_focus(None);
            self.emit_hud_updated();
            return;
        };
        if raw.eq_ignore_ascii_case("main") {
            self.hud.set_focus(None);
            self.emit_hud_updated();
            return;
        }
        let norm = lane_base_role(raw);
        if self.known_agent_ids().contains(&norm) {
            self.hud.set_focus(Some(&norm));
        } else {
            self.hud.set_focus(None);
        }
        self.emit_hud_updated();
    }

    pub(super) async fn execute_focus_slash(
        &mut self,
        target: Option<&str>,
    ) -> Result<SlashOutcome> {
        let Some(raw) = target.map(str::trim) else {
            let current = self.hud.focused_name().to_owned();
            let mut msg = tr(self.locale, TextKey::FocusCurrentFmt)
                .replace("{target}", &current)
                .replace("{lanes}", &self.hud.format_lanes_line(self.locale));
            if self.hud.focused_lane.is_some() {
                let stream = self.hud.focused_stream_lines();
                if !stream.is_empty() {
                    let start = stream.len().saturating_sub(5);
                    for line in &stream[start..] {
                        msg.push_str("\n  ");
                        msg.push_str(line);
                    }
                }
            }
            return Ok(SlashOutcome::Output(msg));
        };
        if raw.is_empty() {
            bail!("{}", tr(self.locale, TextKey::FocusUsage));
        }
        if raw.eq_ignore_ascii_case("main") {
            self.hud.set_focus(None);
            self.emit_hud_updated();
            return Ok(SlashOutcome::Output(
                tr(self.locale, TextKey::FocusSwitchedFmt).replace("{target}", "main"),
            ));
        }
        let norm = lane_base_role(raw);
        let known = self.known_agent_ids();
        if !known.contains(&norm) {
            let available = format_available_targets(&known);
            bail!(
                "{}",
                tr(self.locale, TextKey::FocusUnknownAgentErrFmt)
                    .replace("{target}", raw)
                    .replace("{available}", &available)
            );
        }
        self.hud.set_focus(Some(&norm));
        self.emit_hud_updated();
        let mut msg = tr(self.locale, TextKey::FocusSwitchedFmt).replace("{target}", &norm);
        let stream = self.hud.focused_stream_lines();
        if !stream.is_empty() {
            let start = stream.len().saturating_sub(5);
            for line in &stream[start..] {
                msg.push_str("\n  ");
                msg.push_str(line);
            }
        }
        Ok(SlashOutcome::Output(msg))
    }

    pub(super) async fn execute_kill_slash(&mut self, agent_id: &str) -> Result<SlashOutcome> {
        let trimmed = agent_id.trim();
        if trimmed.is_empty() {
            bail!("{}", tr(self.locale, TextKey::KillUsage));
        }
        if trimmed.eq_ignore_ascii_case("main") {
            bail!("{}", tr(self.locale, TextKey::KillMainRejectedErr));
        }
        let ctx = self.backend_hook_context();
        let res = self
            .backend_hook
            .kill_agent(trimmed, &ctx)
            .await
            .map_err(anyhow::Error::msg)?;
        let canonical = res.target_id.as_deref().unwrap_or(trimmed);
        let norm = lane_base_role(canonical);
        for lane in &mut self.hud.lanes {
            if lane_base_role(&lane.role_label) == norm {
                lane.status = "aborted".to_owned();
            }
        }
        self.hud
            .push_agent_line(canonical, format!("[aborted] {}", res.message));
        self.refresh_hud_from_blackboard().await;
        self.emit_hud_updated();
        Ok(SlashOutcome::Output(res.message))
    }

    pub(super) async fn execute_team_slash(
        &mut self,
        raw: Option<&str>,
        has_active_turn: bool,
    ) -> Result<SlashOutcome> {
        let Some(preset_str) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(SlashOutcome::Output(
                tr(self.locale, TextKey::TeamUsage).to_owned(),
            ));
        };
        let Some(preset) = TeamPreset::parse(preset_str) else {
            bail!("{}", tr(self.locale, TextKey::TeamUsage));
        };
        if has_active_turn {
            bail!("{}", tr(self.locale, TextKey::SettingsActiveTurnRejected));
        }
        let ctx = self.backend_hook_context();
        let outcome = self
            .backend_hook
            .switch_team(preset, &ctx)
            .await
            .map_err(anyhow::Error::msg)?;

        self.apply_scenario_without_prefix_reset(&outcome.scenario_id)
            .await?;
        self.active_team_roles = outcome.roles.clone();
        self.hud.raw_lanes_override = None;
        self.hud.lanes.clear();
        for role in &outcome.roles {
            self.hud.set_lane(&capitalize_role(role), "ready");
        }
        if let Some(focused) = &self.hud.focused_lane
            && !self.known_agent_ids().contains(&lane_base_role(focused))
        {
            self.hud.focused_lane = None;
        }
        self.mode_manually_selected = true;
        self.turn05_snapshot = None;
        self.emit(ControllerEvent::Turn05AutoSwitched(None));
        if self.interaction_mode != InteractionMode::PlanMode {
            self.interaction_mode = InteractionMode::from_scenario_id(&outcome.scenario_id);
            self.pre_plan_mode = self.interaction_mode.clone();
            self.sync_shared_mode();
        } else {
            self.pre_plan_mode = InteractionMode::from_scenario_id(&outcome.scenario_id);
        }
        self.refresh_hud_from_blackboard().await;
        self.emit(ControllerEvent::MetricsUpdated(self.metrics.clone()));
        self.emit_settings_synced();
        self.emit_mode_changed();
        self.emit_hud_updated();
        Ok(SlashOutcome::Output(outcome.message))
    }

    pub(super) async fn execute_retest_slash(
        &mut self,
        target: Option<&str>,
    ) -> Result<SlashOutcome> {
        let ctx = self.backend_hook_context();
        let res = self
            .backend_hook
            .retest(target, &ctx)
            .await
            .map_err(anyhow::Error::msg)?;
        let stream_target = target
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.effective_default_role);
        self.hud.push_agent_line(stream_target, res.message.clone());
        self.refresh_hud_from_blackboard().await;
        self.emit_hud_updated();
        Ok(SlashOutcome::Output(res.message))
    }

    pub(super) async fn execute_graph_slash(&mut self) -> Result<SlashOutcome> {
        let ctx = self.backend_hook_context();
        let graph = self
            .backend_hook
            .render_graph(&ctx)
            .await
            .map_err(anyhow::Error::msg)?;
        Ok(SlashOutcome::Output(graph))
    }

    pub(super) async fn execute_detach_slash(&mut self) -> Result<SlashOutcome> {
        let ctx = self.backend_hook_context();
        let res = self
            .backend_hook
            .detach(&ctx)
            .await
            .map_err(anyhow::Error::msg)?;
        self.refresh_hud_from_blackboard().await;
        self.emit_hud_updated();
        Ok(SlashOutcome::Output(res.message))
    }
}
