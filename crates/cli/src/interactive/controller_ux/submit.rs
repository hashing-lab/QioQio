use super::*;
use crate::interactive::stream_session::SessionObservation;

impl ActorState {
    pub(crate) async fn handle_submit_input(
        &mut self,
        active_turn: &mut Option<ActiveTurn>,
        obs_rx: &mut mpsc::UnboundedReceiver<SessionObservation>,
        proxy_reg_rx: &mut ProxyObserverRx,
        raw: String,
    ) -> bool {
        if raw.trim().is_empty() {
            if self.allow_resume_continue && active_turn.is_none() {
                self.allow_resume_continue = false;
                self.capture_turn_spawn_state("").await;
                self.emit(ControllerEvent::StatusChanged(RunUiState::Running));
                *active_turn = Some(self.spawn_turn(String::new()));
            }
            return false;
        }
        if let Some(bang) = parse_bang_command(&raw) {
            match bang {
                Err(()) => self.emit(ControllerEvent::ErrorNotice(
                    tr(self.locale, TextKey::BangEmptyRejected).to_owned(),
                )),
                Ok(_cmd) if active_turn.is_some() => self.emit(ControllerEvent::ErrorNotice(
                    tr(self.locale, TextKey::SettingsActiveTurnRejected).to_owned(),
                )),
                Ok(cmd) => self.handle_bang_input(cmd, proxy_reg_rx).await,
            }
            return false;
        }
        if self.handle_memory_hash_input(&raw) {
            return false;
        }
        match parse_slash_command_localized(&raw, self.locale) {
            Err(msg) => {
                self.emit(ControllerEvent::ErrorNotice(msg));
                false
            }
            Ok(Some(cmd)) => {
                let slash_res = match cmd {
                    SlashCommand::Plan(arg) => {
                        self.execute_plan_slash(arg.as_deref(), active_turn).await
                    }
                    other => self.run_slash(other, active_turn.is_some()).await,
                };
                match slash_res {
                Ok(SlashOutcome::Exit) => {
                    crate::interactive::controller_runtime::cancel_and_drain(
                        active_turn,
                        self,
                        obs_rx,
                    )
                    .await;
                    true
                }
                Ok(SlashOutcome::Output(text)) => {
                    self.drain_observed(obs_rx).await;
                    self.emit(ControllerEvent::MetricsUpdated(self.metrics.clone()));
                    self.emit(ControllerEvent::SystemNotice(text));
                    false
                }
                Ok(SlashOutcome::ContextInspector(data)) => {
                    self.drain_observed(obs_rx).await;
                    self.emit(ControllerEvent::ContextInspectorReady(data));
                    false
                }
                Ok(SlashOutcome::DiffReport(report)) => {
                    self.drain_observed(obs_rx).await;
                    self.emit(ControllerEvent::DiffReportReady(report));
                    false
                }
                Ok(SlashOutcome::SubmitPrompt { banner, prompt }) => {
                    self.drain_observed(obs_rx).await;
                    if active_turn.is_some() {
                        self.emit(ControllerEvent::ErrorNotice(
                            "A turn is already running; wait or cancel before dispatching prompt."
                                .to_owned(),
                        ));
                    } else {
                        self.emit(ControllerEvent::SystemNotice(banner));
                        self.capture_turn_spawn_state(&prompt).await;
                        self.emit(ControllerEvent::StatusChanged(RunUiState::Running));
                        *active_turn = Some(self.spawn_turn(prompt));
                    }
                    false
                }
                Ok(SlashOutcome::Osc52Copy { seq, notice }) => {
                    self.emit(ControllerEvent::Osc52Sequence(seq));
                    self.emit(ControllerEvent::SystemNotice(notice));
                    false
                }
                Ok(SlashOutcome::ConfirmNlDiff(diff)) => {
                    self.emit(ControllerEvent::NlDiffConfirmRequested(diff));
                    false
                }
                Ok(SlashOutcome::ConfirmDistill(pending)) => {
                    self.emit(ControllerEvent::DistillConfirmRequested(pending));
                    false
                }
                Ok(SlashOutcome::ConfirmCurate(plan)) => {
                    self.emit(ControllerEvent::CurateConfirmRequested(plan));
                    false
                }
                Ok(SlashOutcome::ConfirmSkillPatch(pending)) => {
                    self.emit(ControllerEvent::SkillPatchConfirmRequested(pending));
                    false
                }
                Ok(SlashOutcome::ClearView) => {
                    self.emit(ControllerEvent::HistoryReplaced(Vec::new()));
                    self.emit(ControllerEvent::SystemNotice(
                        tr(self.locale, TextKey::ViewCleared).to_owned(),
                    ));
                    false
                }
                Ok(SlashOutcome::ToggleMouse) => {
                    self.emit(ControllerEvent::SystemNotice(
                        "Mouse capture toggle requested.".to_owned(),
                    ));
                    false
                }
                Ok(SlashOutcome::OpenSetup) => {
                    self.emit(ControllerEvent::SystemNotice(
                        tr(self.locale, TextKey::SetupBanner).to_owned(),
                    ));
                    false
                }
                Ok(SlashOutcome::OpenRewind { .. })
                | Ok(SlashOutcome::OpenSessionPicker(_))
                | Ok(SlashOutcome::OpenHistorySearch { .. }) => false,
                Ok(SlashOutcome::HistorySynced {
                    notice,
                    entries,
                    metrics,
                }) => {
                    self.emit(ControllerEvent::HistoryReplaced(entries));
                    self.emit(ControllerEvent::MetricsUpdated(metrics));
                    self.emit(ControllerEvent::SystemNotice(notice));
                    false
                }
                Err(err) => {
                    self.emit(ControllerEvent::ErrorNotice(err.to_string()));
                    false
                }
            }
            }
            Ok(None) => {
                if self
                    .try_handle_at_agent_steering(&raw, active_turn.is_some())
                    .await
                {
                    return false;
                }
                if active_turn.is_some() {
                    let expanded = extract_and_expand_at_references(&self.workdir, &raw);
                    if let Err(err) = self.grant_prompt_reads(&expanded.references) {
                        self.emit(ControllerEvent::ErrorNotice(err.to_string()));
                        return false;
                    }
                    if let Err(err) = self
                        .base_ctx
                        .session
                        .push_steering(SteeringMessage::new(raw, "user"))
                        .await
                    {
                        self.emit(ControllerEvent::ErrorNotice(err.to_string()));
                    }
                } else {
                    // New user input supersedes any pending self-heal retry.
                    if self.heal.take().is_some() {
                        self.emit(ControllerEvent::SystemNotice(
                            tr(self.locale, TextKey::SelfHealCancelled).to_owned(),
                        ));
                    }
                    self.prepare_turn05_before_spawn(&raw).await;
                    let at_exp = extract_and_expand_at_references(&self.workdir, &raw);
                    if let Err(err) = self.grant_prompt_reads(&at_exp.references) {
                        self.emit(ControllerEvent::ErrorNotice(err.to_string()));
                        return false;
                    }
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
                }
                false
            }
        }
    }
}
