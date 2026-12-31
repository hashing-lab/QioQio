use anyhow::{Result, bail};
use qioqio_profiles::{CANONICAL_SCENARIOS, normalize_scenario_name};

use crate::i18n::{TextKey, tr};
use crate::interactive::controller::{ActiveTurn, ActorState, ControllerEvent, RunUiState};
use crate::interactive::file_picker::extract_and_expand_at_references;
use crate::interactive::mode_switch::{
    InteractionMode, Turn05Banner, Turn05RollbackSnapshot,
    apply_scenario_overlay_preserving_prefix, evaluate_turn05, persist_project_default_scenario,
};
use crate::interactive::plan_lease::{
    PlanApproveOutcome, approve_core_plan, inspect_core_plan_status,
};
use crate::interactive::slash::SlashOutcome;
use crate::interactive::turn_exec::resolve_effective_default_role;

impl ActorState {
    pub(super) fn sync_shared_mode(&self) {
        if let Ok(mut guard) = self.shared_mode.write() {
            *guard = self.interaction_mode.clone();
        }
        if let Err(err) = self.persist_cli_runtime() {
            self.emit(ControllerEvent::ErrorNotice(err.to_string()));
        }
    }

    pub(super) fn persist_cli_runtime(&self) -> Result<()> {
        if let Some(settings) = &self.cli_settings {
            settings.save_runtime(
                &self.profile.scenario.id,
                self.scenario_switch.is_user_locked(),
                &self.interaction_mode,
                &self.pre_plan_mode,
            )?;
            let paths =
                qioqio_tools::explicit_read_grants::list_session_external_read_paths(&self.session_id);
            let allow_all =
                qioqio_tools::explicit_read_grants::is_session_external_reads_all_granted(
                    &self.session_id,
                );
            if !paths.is_empty() || allow_all {
                settings.save_external_read_grants(paths, allow_all)?;
            }
        }
        Ok(())
    }

    pub(super) fn grant_prompt_reads(
        &self,
        references: &[crate::interactive::file_picker::ResolvedAtReference],
    ) -> Result<()> {
        if references.is_empty() {
            return Ok(());
        }
        let paths = references.iter().map(|reference| reference.canonical_path.clone());
        if let Some(settings) = &self.cli_settings {
            settings.save_read_grants(paths.clone())?;
        }
        qioqio_tools::explicit_read_grants::grant_session_read_paths(&self.session_id, paths);
        Ok(())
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
        self.scenario_switch.sync_live_plugins(&self.profile);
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
        self.telemetry.set_plan_mode(true);
        self.telemetry.set_work_mode("plan");
        self.sync_shared_mode();
        self.emit_mode_changed();
    }

    pub(super) fn exit_plan_mode_to_previous(&mut self) {
        self.plan_plugin.set_active(false);
        self.telemetry.set_plan_mode(false);
        if self.interaction_mode == InteractionMode::PlanMode {
            self.interaction_mode = self.pre_plan_mode.clone();
        }
        self.telemetry
            .set_work_mode(self.interaction_mode.to_work_mode().as_str());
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
            InteractionMode::Auto => {
                self.plan_plugin.set_active(false);
                self.telemetry.set_plan_mode(false);
                self.telemetry.set_work_mode("auto");
                self.interaction_mode = InteractionMode::Auto;
                self.pre_plan_mode = InteractionMode::Auto;
                self.sync_shared_mode();
                self.emit_mode_changed();
                Ok(tr(self.locale, TextKey::ModeSwitchedFmt)
                    .replace("{mode}", &self.interaction_mode.display_label(self.locale))
                    .replace("{scenario}", &self.profile.scenario.id))
            }
            InteractionMode::FullAccess => {
                self.plan_plugin.set_active(false);
                self.telemetry.set_plan_mode(false);
                self.telemetry.set_work_mode("full_access");
                self.interaction_mode = InteractionMode::FullAccess;
                self.pre_plan_mode = InteractionMode::FullAccess;
                self.sync_shared_mode();
                self.emit_mode_changed();
                Ok(tr(self.locale, TextKey::ModeSwitchedFmt)
                    .replace("{mode}", &self.interaction_mode.display_label(self.locale))
                    .replace("{scenario}", &self.profile.scenario.id))
            }
            InteractionMode::Normal => {
                self.plan_plugin.set_active(false);
                self.telemetry.set_plan_mode(false);
                self.telemetry.set_work_mode("act");
                self.interaction_mode = InteractionMode::Normal;
                self.pre_plan_mode = InteractionMode::Normal;
                self.sync_shared_mode();
                self.emit_mode_changed();
                Ok(tr(self.locale, TextKey::ModeSwitchedFmt)
                    .replace("{mode}", &self.interaction_mode.display_label(self.locale))
                    .replace("{scenario}", &self.profile.scenario.id))
            }
            InteractionMode::Scenario(target_id) => {
                let normalized = normalize_scenario_name(target_id);
                if !CANONICAL_SCENARIOS.contains(&normalized.as_str()) {
                    bail!(
                        "{} '{target_id}' ({})",
                        tr(self.locale, TextKey::ModeUnknownPrefix),
                        tr(self.locale, TextKey::ModeUsage)
                    );
                }
                self.scenario_switch.switch_by_user(&normalized, &self.session_id)
                    .await.map_err(anyhow::Error::msg)?;
                self.plan_plugin.set_active(false);
                self.telemetry.set_plan_mode(false);
                self.telemetry.set_work_mode("act");
                self.apply_scenario_without_prefix_reset(&normalized).await?;
                self.interaction_mode = InteractionMode::Scenario(normalized.clone());
                self.pre_plan_mode = self.interaction_mode.clone();
                self.sync_shared_mode();
                if persist_project
                    && let Err(err) = persist_project_default_scenario(&self.workdir, &normalized)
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

    pub(super) fn handle_scenario_switch_event(
        &mut self,
        ev: crate::policy::ScenarioSwitchEvent,
    ) {
        self.profile = self.scenario_switch.current_profile();
        self.metrics.profile_id = self.profile.scenario.id.clone();
        self.sync_untrusted_repo();
        self.scenario_switch.sync_live_plugins(&self.profile);
        self.sync_metrics_snapshot();
        if ev.plan_mode_active && self.interaction_mode != InteractionMode::PlanMode {
            self.pre_plan_mode = self.interaction_mode.clone();
            self.interaction_mode = InteractionMode::PlanMode;
        } else if !ev.plan_mode_active && self.interaction_mode == InteractionMode::PlanMode {
            self.interaction_mode = self.pre_plan_mode.clone();
        }
        self.sync_shared_mode();
        self.emit(ControllerEvent::MetricsUpdated(self.metrics.clone()));
        self.emit(ControllerEvent::ScenarioSwitched {
            from: ev.from,
            to: ev.to,
            reason: ev.reason,
            by_user: ev.by_user,
            plan_active: ev.plan_mode_active,
        });
    }

    pub(super) async fn execute_scenario_slash(
        &mut self,
        raw_arg: Option<&str>,
    ) -> Result<SlashOutcome> {
        let Some(arg) = raw_arg.map(str::trim).filter(|s| !s.is_empty()) else {
            let current = self.scenario_switch.current_scenario();
            let lock_lbl = if self.scenario_switch.is_user_locked() {
                "locked"
            } else {
                "auto"
            };
            return Ok(SlashOutcome::Output(format!(
                "Scenario: {current} ({lock_lbl}) · available: {}",
                CANONICAL_SCENARIOS.join(", ")
            )));
        };
        let target_lower = arg.to_ascii_lowercase();
        let target = normalize_scenario_name(&target_lower);
        if !CANONICAL_SCENARIOS.contains(&target.as_str()) {
            bail!(
                "Unknown scenario '{arg}'. Available: {}",
                CANONICAL_SCENARIOS.join(", ")
            );
        }
        let outcome = self
            .scenario_switch
            .switch_by_user(&target, &self.session_id)
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
        self.mode_manually_selected = true;
        self.profile = self.scenario_switch.current_profile();
        self.metrics.profile_id = self.profile.scenario.id.clone();
        self.sync_untrusted_repo();
        self.scenario_switch.sync_live_plugins(&self.profile);
        self.sync_metrics_snapshot();
        self.persist_cli_runtime()?;
        if let Err(err) = persist_project_default_scenario(&self.workdir, &outcome.to) {
            tracing::warn!(error = %err, "failed to persist default_scenario to .qioqio/profile.toml");
        }
        self.emit_settings_synced();
        if outcome.switched {
            Ok(SlashOutcome::Output(format!(
                "⚡ Scenario → {} (locked by user; modules: {})",
                outcome.to,
                outcome.active_modules.join(",")
            )))
        } else {
            Ok(SlashOutcome::Output(format!(
                "Scenario already set to {} (locked by user).",
                outcome.to
            )))
        }
    }

    pub(super) async fn prepare_turn05_before_spawn(&mut self, raw_prompt: &str) {
        if self.turn_index != 0
            || self.explicit_profile
            || self.turn05_attempted
            || self.mode_manually_selected
            || self.interaction_mode == InteractionMode::PlanMode
            || self.profile.scenario.id == "minimal"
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
        let _ = snap.previous_untrusted_repo;
        self.sync_untrusted_repo();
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
                let at_exp = extract_and_expand_at_references(&self.workdir, raw_prompt);
                self.grant_prompt_reads(&at_exp.references)?;
                let with_files = at_exp.expanded_prompt;
                let effective_prompt = if self.pending_bang_outputs.is_empty() {
                    with_files
                } else {
                    let prefix = std::mem::take(&mut self.pending_bang_outputs).join("\n\n");
                    format!("{prefix}\n\n{with_files}")
                };
                self.capture_turn_spawn_state(&effective_prompt).await;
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
