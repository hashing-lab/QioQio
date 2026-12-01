use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::json;

use super::tests::{TempDirGuard, collect_until_idle, load_local_test_profile, write_mock_script};
use crate::i18n::Locale;
use crate::interactive::backend_hook::{
    BackendActionResult, BackendHookContext, ControllerBackendHook, OfflineDefaultBackendHook,
    TeamPreset, TeamSwitchOutcome,
};
use crate::interactive::controller::{
    ControllerConfig, ControllerEvent, ControllerSpawnOptions, InteractiveSessionController,
    RunUiState,
};
use crate::interactive::plain::PlainLineReader;
use crate::interactive::slash::{SlashCommand, execute_slash_command};
use crate::interactive::swarm_control::{AtDirective, parse_at_agent_directive};

pub(super) struct ScriptedReader(pub(super) VecDeque<rustyline::Result<String>>);

impl PlainLineReader for ScriptedReader {
    fn read_line(&mut self, _prompt: &str) -> rustyline::Result<String> {
        self.0
            .pop_front()
            .unwrap_or(Err(rustyline::error::ReadlineError::Eof))
    }
    fn add_history(&mut self, _line: &str) {}
    fn clear_screen(&mut self) {}
}

#[derive(Default)]
pub(super) struct RecordingBackendHook {
    pub(super) calls: Arc<Mutex<Vec<String>>>,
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
        OfflineDefaultBackendHook
            .steer_agent(agent_id, msg, ctx)
            .await
            .map(|mut r| {
                r.message = format!("[custom-hook] {}", r.message);
                r
            })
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
        OfflineDefaultBackendHook
            .kill_agent(agent_id, ctx)
            .await
            .map(|mut r| {
                r.message = format!("[custom-hook] {}", r.message);
                r
            })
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
        OfflineDefaultBackendHook
            .switch_team(preset, ctx)
            .await
            .map(|mut o| {
                o.message = format!("[custom-hook] {}", o.message);
                o
            })
    }

    async fn retest(
        &self,
        target_id: Option<&str>,
        ctx: &BackendHookContext,
    ) -> Result<BackendActionResult, String> {
        self.calls
            .lock()
            .expect("lock")
            .push(format!("retest:{}", target_id.unwrap_or("*")));
        OfflineDefaultBackendHook
            .retest(target_id, ctx)
            .await
            .map(|mut r| {
                r.message = format!("[custom-hook] {}", r.message);
                r
            })
    }

    async fn render_graph(&self, ctx: &BackendHookContext) -> Result<String, String> {
        self.calls.lock().expect("lock").push("graph".to_owned());
        let base = OfflineDefaultBackendHook.render_graph(ctx).await?;
        Ok(format!("[custom-hook]\n{base}"))
    }

    async fn detach(&self, ctx: &BackendHookContext) -> Result<BackendActionResult, String> {
        self.calls.lock().expect("lock").push("detach".to_owned());
        OfflineDefaultBackendHook
            .detach(ctx)
            .await
            .map(|mut r| {
                r.message = format!("[custom-hook] {}", r.message);
                r
            })
    }
}

pub(super) fn mock_echo_turn(text: &str) -> serde_json::Value {
    json!({
        "role": "worker",
        "action": "response",
        "response": {
            "model": "mock-model",
            "content": text,
            "tool_calls": [],
            "usage": { "input_tokens": 50, "output_tokens": 10, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
            "finish_reason": "stop"
        }
    })
}

#[test]
fn parse_at_agent_directive_disambiguates_agents_files_and_unknowns() {
    let known: BTreeSet<String> = ["worker", "reviewer"]
        .into_iter()
        .map(str::to_owned)
        .collect();

    assert_eq!(
        parse_at_agent_directive("@worker check auth", &known),
        AtDirective::AgentSteering {
            agent_id: "worker".to_owned(),
            message: "check auth".to_owned(),
        }
    );
    assert_eq!(
        parse_at_agent_directive("  @Reviewer: inspect diff", &known),
        AtDirective::AgentSteering {
            agent_id: "reviewer".to_owned(),
            message: "inspect diff".to_owned(),
        }
    );
    assert_eq!(
        parse_at_agent_directive("@src/lib.rs explain", &known),
        AtDirective::NotAgent
    );
    assert_eq!(
        parse_at_agent_directive("@./worker read file", &known),
        AtDirective::NotAgent
    );
    assert_eq!(
        parse_at_agent_directive("please read @src/lib.rs", &known),
        AtDirective::NotAgent
    );
    assert_eq!(
        parse_at_agent_directive("@missing/file.rs explain", &known),
        AtDirective::NotAgent
    );
    assert_eq!(
        parse_at_agent_directive("@Cargo.toml check", &known),
        AtDirective::NotAgent
    );
    assert_eq!(
        parse_at_agent_directive("@ghost check this", &known),
        AtDirective::SingleSegmentUnknown {
            token: "ghost".to_owned(),
        }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn at_agent_steering_beats_same_named_file_and_file_paths_still_expand_without_plain_hang() {
    let ws = TempDirGuard::new("r6_at_disambig");
    std::fs::create_dir_all(ws.path().join("src")).expect("mkdir src");
    std::fs::write(ws.path().join("worker"), "SAME_NAME_FILE_SHOULD_NOT_ATTACH_FOR_AGENT\n")
        .expect("write worker file");
    std::fs::write(ws.path().join("src/lib.rs"), "pub fn lib_marker() {}\n")
        .expect("write src/lib.rs");

    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                mock_echo_turn("turn1_file_ok"),
                mock_echo_turn("turn2_rel_ok"),
                mock_echo_turn("turn3_missing_ok")
            ]
        }),
    );

    let hook = Arc::new(RecordingBackendHook::default());
    let mut profile = load_local_test_profile(&[]);
    profile
        .plugins
        .config
        .m07_deterministic_verifier
        .stop_verify_commands
        .clear();

    let (ctrl, mut ev_rx, _hitl_rx) = InteractiveSessionController::spawn_with_options(
        ControllerConfig {
            profile,
            workdir: ws.path().to_path_buf(),
            session_dir: Some(ws.path().join("sess")),
            resume: None,
            initial_prompt: None,
            mock_script: Some(mock),
            run_stop_without_writes: false,
            locale: Locale::EnUs,
            qioqio_home: Some(ws.path().join("qhome")),
        },
        ControllerSpawnOptions {
            backend_hook: hook.clone(),
            ..ControllerSpawnOptions::default()
        },
    )
    .await
    .expect("spawn");

    // Populate team so architect/worker/reviewer are active
    let _ = execute_slash_command(SlashCommand::Team(Some("dev-squad".to_owned())), &ctrl)
        .await
        .expect("team dev-squad");
    while ev_rx.try_recv().is_ok() {}

    // 1. Same-named workspace file `worker` exists, yet `@worker ...` MUST steer agent `worker` (NOT attach file)
    ctrl.submit_input("@worker tighten token validation")
        .await
        .expect("submit @worker");
    let steer_evs = collect_until_idle(&mut ev_rx, 5).await;
    assert!(steer_evs.iter().any(|e| matches!(
        e,
        ControllerEvent::StatusChanged(RunUiState::Idle)
    )));
    assert!(steer_evs.iter().any(|e| matches!(
        e,
        ControllerEvent::SystemNotice(msg) if msg.contains("[custom-hook]") && msg.contains("@worker")
    )));
    let queued = ctrl.session().drain_steering().await.expect("drain_steering");
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].source, "user->worker");
    assert!(queued[0].content.contains("tighten token validation"));

    // 2. Empty steering body for known agent -> ErrorNotice + Idle, no steer_agent call
    let before_calls = hook.calls.lock().expect("lock").len();
    ctrl.submit_input("@worker").await.expect("submit empty @worker");
    let empty_evs = collect_until_idle(&mut ev_rx, 5).await;
    assert!(empty_evs.iter().any(|e| matches!(e, ControllerEvent::ErrorNotice(_))));
    assert_eq!(hook.calls.lock().expect("lock").len(), before_calls);

    // 3. Unknown single-segment `@ghost` -> ErrorNotice + Idle, no steer_agent call, no crash
    ctrl.submit_input("@ghost check status")
        .await
        .expect("submit @ghost");
    let ghost_evs = collect_until_idle(&mut ev_rx, 5).await;
    assert!(ghost_evs.iter().any(|e| matches!(
        e,
        ControllerEvent::ErrorNotice(msg) if msg.contains("@ghost")
    )));
    assert_eq!(hook.calls.lock().expect("lock").len(), before_calls);

    // 4. `@src/lib.rs` expands `[Attached Workspace Files]` into turn UserInput
    ctrl.submit_input("inspect @src/lib.rs please")
        .await
        .expect("submit @src/lib.rs");
    let turn1_evs = collect_until_idle(&mut ev_rx, 10).await;
    assert!(turn1_evs.iter().any(|e| matches!(
        e,
        ControllerEvent::TranscriptAdded(t) if t.content.contains("pub fn lib_marker")
    )));

    // 5. `@./worker` disambiguates to file attachment rather than agent `worker`
    ctrl.submit_input("@./worker read this file")
        .await
        .expect("submit @./worker");
    let turn2_evs = collect_until_idle(&mut ev_rx, 10).await;
    assert!(turn2_evs.iter().any(|e| matches!(
        e,
        ControllerEvent::TranscriptAdded(t)
            if t.content.contains("SAME_NAME_FILE_SHOULD_NOT_ATTACH_FOR_AGENT")
    )));

    // 6. `@missing/file.rs` falls through gracefully without calling steer_agent or crashing
    ctrl.submit_input("@missing/file.rs explain")
        .await
        .expect("submit @missing/file.rs");
    let _ = collect_until_idle(&mut ev_rx, 10).await;
    assert_eq!(
        hook.calls.lock().expect("lock").as_slice(),
        &[
            "team:dev-squad".to_owned(),
            "steer:worker:tighten token validation".to_owned(),
        ]
    );

    ctrl.shutdown().await.expect("shutdown");
}
