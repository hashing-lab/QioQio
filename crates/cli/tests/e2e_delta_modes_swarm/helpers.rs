#![allow(dead_code)]

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use qioqio_cli::i18n::Locale;
use qioqio_cli::interactive::backend_hook::{
    BackendActionResult, BackendHookContext, ControllerBackendHook, OfflineDefaultBackendHook,
    TeamPreset, TeamSwitchOutcome,
};
use qioqio_cli::interactive::controller::{
    ControllerCommand, ControllerConfig, ControllerEvent, InteractiveSessionController,
    RunUiState, SessionMetrics,
};
use qioqio_cli::interactive::plain::PlainLineReader;
use qioqio_cli::interactive::slash::{SlashCommand, SlashOutcome, execute_slash_command};
use qioqio_cli::interactive::tui::TuiAction;
use qioqio_cli::interactive::tui_render;
use qioqio_cli::interactive::tui_state::ChatAppState;
use qioqio_cli::wiring::load_effective_profile;
use qioqio_core::{
    AgentRunOutcome, AgentStartContext, CoreResult, Durability, HarnessPlugin, HookDecision,
    LlmRequest, LlmResponse, ModelCallNext, ModelHookContext, PluginContext, PluginMetadata,
    StopContext, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
};
use qioqio_profiles::{CliOverrides, ProfileConfig};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc;

use crate::common::{self, MockScriptBuilder, TestDir};

pub fn load_local_dev_profile(dir: &TestDir) -> ProfileConfig {
    let overlay = common::write_local_dev_overlay(dir, "local_dev_overlay.toml");
    load_effective_profile(
        &common::profiles_dir(),
        None,
        Some("software-dev"),
        &[overlay],
        Some(&CliOverrides::default()),
    )
    .expect("load local software-dev profile")
}

pub fn isolated_controller_config(
    dir: &TestDir,
    profile: ProfileConfig,
    mock_script: Option<PathBuf>,
    locale: Locale,
) -> ControllerConfig {
    ControllerConfig {
        profile,
        workdir: dir.path().to_path_buf(),
        session_dir: Some(dir.child("sess")),
        resume: None,
        initial_prompt: None,
        mock_script,
        run_stop_without_writes: false,
        locale,
        qioqio_home: Some(dir.qioqio_home()),
    }
}

pub fn isolated_tui_state(dir: &TestDir, locale: Locale) -> ChatAppState {
    let mut state = ChatAppState::new(SessionMetrics {
        profile_id: "software-dev".to_owned(),
        role: "worker".to_owned(),
        model: "mock-model".to_owned(),
        ..SessionMetrics::default()
    });
    state.set_locale(locale);
    state.set_qioqio_home(dir.qioqio_home());
    state.set_workdir(dir.path().to_path_buf());
    state.set_session_dir(dir.child("sess"));
    state
}

pub fn drain_events_to_tui(
    event_rx: &mut mpsc::UnboundedReceiver<ControllerEvent>,
    state: &mut ChatAppState,
) -> Vec<ControllerEvent> {
    let mut out = Vec::new();
    while let Ok(ev) = event_rx.try_recv() {
        state.apply_controller_event(ev.clone());
        out.push(ev);
    }
    out
}

pub async fn collect_until_idle(
    event_rx: &mut mpsc::UnboundedReceiver<ControllerEvent>,
    timeout_secs: u64,
) -> Vec<ControllerEvent> {
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        let ev = tokio::time::timeout_at(deadline, event_rx.recv())
            .await
            .expect("timed out waiting for Idle")
            .expect("controller event channel closed");
        let is_idle = matches!(ev, ControllerEvent::StatusChanged(RunUiState::Idle));
        events.push(ev);
        if is_idle {
            break;
        }
    }
    events
}

pub async fn collect_until_idle_into_tui(
    event_rx: &mut mpsc::UnboundedReceiver<ControllerEvent>,
    state: &mut ChatAppState,
    timeout_secs: u64,
) -> Vec<ControllerEvent> {
    let events = collect_until_idle(event_rx, timeout_secs).await;
    for ev in &events {
        state.apply_controller_event(ev.clone());
    }
    events
}

pub async fn dispatch_tui_action(
    action: TuiAction,
    state: &mut ChatAppState,
    ctrl: &InteractiveSessionController,
    event_rx: &mut mpsc::UnboundedReceiver<ControllerEvent>,
) {
    match action {
        TuiAction::SwitchMode(mode) => {
            match execute_slash_command(SlashCommand::Mode(Some(mode.cli_token())), ctrl).await {
                Ok(SlashOutcome::Output(out)) => state.push_system_notice(out),
                Err(err) => state.push_error_notice(err.to_string()),
                _ => {}
            }
            tokio::task::yield_now().await;
            drain_events_to_tui(event_rx, state);
        }
        TuiAction::UndoTurn05 => {
            match execute_slash_command(SlashCommand::Undo, ctrl).await {
                Ok(SlashOutcome::Output(out)) => state.push_system_notice(out),
                Err(err) => state.push_error_notice(err.to_string()),
                _ => {}
            }
            tokio::task::yield_now().await;
            drain_events_to_tui(event_rx, state);
        }
        TuiAction::FocusHud(target) => {
            ctrl.send(ControllerCommand::FocusHud(target))
                .expect("send FocusHud");
            tokio::time::sleep(Duration::from_millis(20)).await;
            drain_events_to_tui(event_rx, state);
        }
        TuiAction::SubmitInput(text) => {
            if let Ok(Some(cmd)) =
                qioqio_cli::interactive::slash::parse_slash_command_localized(&text, state.locale)
            {
                match execute_slash_command(cmd, ctrl).await {
                    Ok(SlashOutcome::Output(out)) => state.push_system_notice(out),
                    Ok(SlashOutcome::HistorySynced {
                        notice,
                        entries,
                        metrics,
                    }) => {
                        state.replace_history(entries);
                        state.metrics = metrics;
                        state.push_system_notice(notice);
                    }
                    Err(err) => state.push_error_notice(err.to_string()),
                    _ => {}
                }
                tokio::task::yield_now().await;
                drain_events_to_tui(event_rx, state);
            } else {
                ctrl.submit_input(text).await.expect("submit input");
                let _ = collect_until_idle_into_tui(event_rx, state, 10).await;
            }
        }
        _ => {}
    }
}

pub fn render_tui_frame(state: &mut ChatAppState, cols: u16, rows: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(cols, rows)).expect("TestBackend");
    terminal
        .draw(|f| tui_render::render(f, state))
        .expect("render frame");
    common::tui_buffer_text(terminal.backend())
}

pub struct ScriptedPlainReader(VecDeque<rustyline::Result<String>>);

impl ScriptedPlainReader {
    pub fn from_lines(lines: &[&str]) -> Self {
        Self(lines.iter().map(|s| Ok((*s).to_owned())).collect())
    }
}

impl PlainLineReader for ScriptedPlainReader {
    fn read_line(&mut self, _prompt: &str) -> rustyline::Result<String> {
        self.0
            .pop_front()
            .unwrap_or(Err(rustyline::error::ReadlineError::Eof))
    }

    fn add_history(&mut self, _line: &str) {}
    fn clear_screen(&mut self) {}
}

#[derive(Clone, Default)]
pub struct RecordingBackendHook {
    pub calls: Arc<Mutex<Vec<String>>>,
}

impl RecordingBackendHook {
    pub fn snapshot(&self) -> Vec<String> {
        self.calls.lock().expect("lock calls").clone()
    }
}

#[async_trait]
impl ControllerBackendHook for RecordingBackendHook {
    async fn steer_agent(
        &self,
        agent_id: &str,
        msg: &str,
        ctx: &BackendHookContext,
    ) -> Result<BackendActionResult, String> {
        self.calls
            .lock()
            .expect("lock")
            .push(format!("steer:{agent_id}:{msg}"));
        OfflineDefaultBackendHook.steer_agent(agent_id, msg, ctx).await
    }

    async fn kill_agent(
        &self,
        agent_id: &str,
        ctx: &BackendHookContext,
    ) -> Result<BackendActionResult, String> {
        self.calls
            .lock()
            .expect("lock")
            .push(format!("kill:{agent_id}"));
        OfflineDefaultBackendHook.kill_agent(agent_id, ctx).await
    }

    async fn switch_team(
        &self,
        preset: TeamPreset,
        ctx: &BackendHookContext,
    ) -> Result<TeamSwitchOutcome, String> {
        self.calls
            .lock()
            .expect("lock")
            .push(format!("team:{}", preset.as_str()));
        OfflineDefaultBackendHook.switch_team(preset, ctx).await
    }

    async fn retest(
        &self,
        target_id: Option<&str>,
        ctx: &BackendHookContext,
    ) -> Result<BackendActionResult, String> {
        self.calls
            .lock()
            .expect("lock")
            .push(format!("retest:{}", target_id.unwrap_or("")));
        OfflineDefaultBackendHook.retest(target_id, ctx).await
    }

    async fn render_graph(&self, ctx: &BackendHookContext) -> Result<String, String> {
        self.calls.lock().expect("lock").push("graph".to_owned());
        OfflineDefaultBackendHook.render_graph(ctx).await
    }

    async fn detach(&self, ctx: &BackendHookContext) -> Result<BackendActionResult, String> {
        self.calls.lock().expect("lock").push("detach".to_owned());
        OfflineDefaultBackendHook.detach(ctx).await
    }
}

pub struct RecordingLeasePlugin {
    meta: PluginMetadata,
    pub hits: Arc<Mutex<Vec<&'static str>>>,
    pub before_agent_count: Arc<AtomicUsize>,
}

impl RecordingLeasePlugin {
    pub fn new(hits: Arc<Mutex<Vec<&'static str>>>, before_agent_count: Arc<AtomicUsize>) -> Self {
        Self {
            meta: PluginMetadata {
                id: "e2e_recording_lease".to_owned(),
                name: "e2e_recording_lease".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Opaque-box test tail hook lease".to_owned(),
            },
            hits,
            before_agent_count,
        }
    }
}

#[async_trait]
impl HarnessPlugin for RecordingLeasePlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn before_agent(
        &self,
        _ctx: &PluginContext,
        _start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        self.before_agent_count.fetch_add(1, Ordering::Relaxed);
        self.hits.lock().expect("lock").push("before_agent");
        Ok(HookDecision::Continue)
    }

    async fn before_model(
        &self,
        _ctx: &PluginContext,
        _model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        self.hits.lock().expect("lock").push("before_model");
        Ok(HookDecision::Continue)
    }

    async fn wrap_model_call<'a>(
        &self,
        _ctx: &PluginContext,
        req: LlmRequest,
        next: ModelCallNext<'a>,
    ) -> CoreResult<LlmResponse> {
        self.hits.lock().expect("lock").push("wrap_model_call");
        next.call(req).await
    }

    async fn after_model(
        &self,
        _ctx: &PluginContext,
        _resp: &mut LlmResponse,
    ) -> CoreResult<HookDecision> {
        self.hits.lock().expect("lock").push("after_model");
        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        _ctx: &PluginContext,
        _tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        self.hits.lock().expect("lock").push("wrap_tool_call");
        next.call(call).await
    }

    async fn on_stop(&self, _ctx: &PluginContext, _stop_ctx: &StopContext) -> CoreResult<HookDecision> {
        self.hits.lock().expect("lock").push("on_stop");
        Ok(HookDecision::Continue)
    }

    async fn after_agent(
        &self,
        _ctx: &PluginContext,
        _outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        self.hits.lock().expect("lock").push("after_agent");
        Ok(())
    }
}

pub async fn seed_prior_session(
    dir: &TestDir,
    sess_name: &str,
    prompt: &str,
    reply: &str,
) -> PathBuf {
    let profile = load_local_dev_profile(dir);
    let mock = MockScriptBuilder::new()
        .push_text("worker", reply)
        .write_to(dir, &format!("seed_mock_{sess_name}.json"));
    let sess_dir = dir.qioqio_home().join("sessions").join(sess_name);
    let mut cfg = isolated_controller_config(dir, profile, Some(mock), Locale::EnUs);
    cfg.session_dir = Some(sess_dir.clone());
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn seed session");
    ctrl.submit_input(prompt).await.expect("submit seed prompt");
    let _ = collect_until_idle(&mut ev_rx, 10).await;
    ctrl.shutdown().await.expect("shutdown seed session");
    sess_dir
}

pub fn write_sample_login_har(dir: &TestDir, rel: &str, cookie_val: &str, bearer_val: &str) -> PathBuf {
    let har = serde_json::json!({
        "log": {
            "version": "1.2",
            "entries": [{
                "request": {
                    "method": "POST",
                    "url": "https://api.example.test/v1/auth/login",
                    "headers": [
                        { "name": "Cookie", "value": format!("session_id={cookie_val}") },
                        { "name": "Authorization", "value": format!("Bearer {bearer_val}") },
                        { "name": "X-CSRF-Token", "value": "csrf_tok_987654321" }
                    ]
                }
            }]
        }
    });
    dir.write_file(rel, &serde_json::to_string_pretty(&har).expect("serialize har"))
}

pub fn count_hook_blocks(events: &[serde_json::Value], plugin_id: &str) -> usize {
    events
        .iter()
        .filter(|ev| {
            ev.pointer("/payload/type").and_then(serde_json::Value::as_str) == Some("hook_decision")
                && ev.pointer("/payload/plugin_id").and_then(serde_json::Value::as_str)
                    == Some(plugin_id)
                && ev.pointer("/payload/decision").and_then(serde_json::Value::as_str)
                    == Some("block")
        })
        .count()
}

pub fn default_controller_log_exists(ctrl: &InteractiveSessionController) -> bool {
    Path::new(ctrl.log_path()).is_file()
}
