//! End-to-end tests for the built-in `todo` & `update_plan` tools:
//! 1. Default `minimal` scenario exposes both `todo` and `update_plan` without needing M04 enabled.
//! 2. `todo` reads pre-existing `<session_dir>/todos.json`, writes/updates/clears items atomically,
//!    syncs Blackboard `core:task_plan`, and works in read-only Plan Mode.
//! 3. Interactive controller live-syncs `todo` tool results to CLI HUD `TodoProgressUpdated` / `UiViewSnapshot`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use qioqio_cli::commands::{RunArgs, WorkModeArg};
use qioqio_cli::interactive::controller::{
    ControllerConfig, ControllerSpawnOptions, InteractiveSessionController,
};
use qioqio_cli::interactive::todos::{TodoItem, TodoList, TodoStatus};
use qioqio_cli::ui_core::{TurnPhase, UiAction, UiController, UiEvent};
use qioqio_cli::wiring::exec_run;
use qioqio_profiles::{CliOverrides, ProfileConfig, UserAuxConfig};
use serde_json::{Value, json};
use tokio::sync::mpsc;

const TIMEOUT: Duration = Duration::from_secs(30);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_todo_tool_{prefix}_{}_{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn load_scenario_profile(name: &str) -> ProfileConfig {
    let profiles_dir = qioqio_cli::wiring::resolve_profiles_dir(None);
    let overlays = [PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/overlay_local_dev.toml")];
    qioqio_cli::wiring::load_effective_profile(
        &profiles_dir,
        None,
        Some(name),
        &overlays,
        Some(&CliOverrides::default()),
    )
    .expect("load scenario profile")
}

fn write_json(path: &Path, val: &Value) {
    std::fs::write(path, serde_json::to_string_pretty(val).unwrap()).unwrap();
}

async fn drain_until_idle(rx: &mut mpsc::UnboundedReceiver<UiEvent>) -> Vec<UiEvent> {
    let mut out = Vec::new();
    let mut active = false;
    loop {
        let ev = tokio::time::timeout(TIMEOUT, rx.recv())
            .await
            .expect("timed out waiting for turn idle")
            .expect("ui event channel closed");
        let is_idle = matches!(&ev, UiEvent::TurnPhase(TurnPhase::Idle));
        active |= matches!(&ev, UiEvent::TurnPhase(p) if !matches!(p, TurnPhase::Idle));
        out.push(ev);
        if active && is_idle {
            break;
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn minimal_profile_exposes_todo_tool_syncs_todos_json_and_allows_plan_mode() {
    let ws = TempDir::new("plan_mode");
    let session_dir = ws.path().join("sess");
    std::fs::create_dir_all(&session_dir).unwrap();

    // Seed a user-created todo (as if from CLI `/todos` or Desktop Summary Panel)
    TodoList {
        items: vec![TodoItem {
            id: Some("user-seed-1".to_owned()),
            text: "Review release notes".to_owned(),
            status: TodoStatus::Pending,
            detail: String::new(),
            source: Some("user".to_owned()),
        }],
    }
    .save(&session_dir)
    .unwrap();

    let mock_path = ws.path().join("mock_todo.json");
    write_json(
        &mock_path,
        &json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            {
                                "call_id": "tc-read-1",
                                "name": "todo",
                                "arguments": { "action": "read" }
                            }
                        ],
                        "usage": {"input_tokens": 80, "output_tokens": 15, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            {
                                "call_id": "tc-write-1",
                                "name": "todo",
                                "arguments": {
                                    "action": "write",
                                    "todos": [
                                        { "id": "user-seed-1", "content": "Review release notes", "status": "completed" },
                                        { "id": "agent-2", "content": "Run full regression suite", "status": "in_progress", "detail": "cargo test" },
                                        { "id": "agent-3", "content": "Publish summary", "status": "pending" }
                                    ]
                                }
                            }
                        ],
                        "usage": {"input_tokens": 120, "output_tokens": 35, "cached_tokens": 40, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Updated todos in Plan Mode cleanly.",
                        "tool_calls": [],
                        "usage": {"input_tokens": 150, "output_tokens": 18, "cached_tokens": 80, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let run_args = RunArgs {
        profile: "minimal".to_owned(),
        model_profile: None,
        profile_overlays: Vec::new(),
        profiles_dir: None,
        prompt: "Track our release steps in the todo checklist".to_owned(),
        positional_prompt: None,
        steering: Vec::new(),
        follow_ups: Vec::new(),
        workdir: ws.path().to_path_buf(),
        mock_script: Some(mock_path),
        disable_scaffolds: false,
        session_dir: Some(session_dir.clone()),
        resume: None,
        resume_at: None,
        model: None,
        provider: None,
        context_window: None,
        compaction_trigger_pct: None,
        compaction_token_threshold: None,
        sandbox: Some("local".to_owned()),
        no_sandbox: false,
        topology: None,
        max_steps: None,
        max_tokens: None,
        max_wall_secs: None,
        set_overrides: Vec::new(),
        unset_overrides: Vec::new(),
        json: false,
        stream_json: false,
        progress: false,
        no_progress: true,
        untrusted_repo: false,
        add_dirs: Vec::new(),
        mcp_configs: Vec::new(),
        work_mode: WorkModeArg::Plan,
        web_research: false,
        no_web_research: false,
    };

    let outcome = exec_run(run_args).await.expect("exec_run in minimal Plan mode");
    assert!(outcome.final_output.contains("Updated todos in Plan Mode cleanly."));

    // Verify `todo` and `update_plan` were both visible to the model in `minimal`
    let raw = std::fs::read_to_string(session_dir.join("events.jsonl")).unwrap();
    let events: Vec<Value> = raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let req = events
        .iter()
        .find(|e| e.pointer("/payload/type").and_then(Value::as_str) == Some("model_request"))
        .expect("model_request");
    let visible: Vec<&str> = req
        .pointer("/payload/visible_tools")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(visible.contains(&"todo"), "minimal must expose todo: {visible:?}");
    assert!(
        visible.contains(&"update_plan"),
        "minimal must expose update_plan: {visible:?}"
    );

    // Verify `todo(read)` saw the pre-existing user todo
    let read_res = events
        .iter()
        .find(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                && e.pointer("/payload/call_id").and_then(Value::as_str) == Some("tc-read-1")
        })
        .expect("read tool_result");
    assert_eq!(
        read_res.pointer("/payload/output/is_error").and_then(Value::as_bool),
        Some(false)
    );
    let read_body: Value = serde_json::from_str(
        read_res
            .pointer("/payload/output/content")
            .and_then(Value::as_str)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(read_body["todos"][0]["title"], json!("Review release notes"));
    assert_eq!(read_body["todos"][0]["source"], json!("user"));

    // Verify `todos.json` on disk reflects the updated list and preserved user source
    let saved = TodoList::load(&session_dir);
    assert_eq!(saved.items.len(), 3);
    assert_eq!(saved.items[0].status, TodoStatus::Done);
    assert_eq!(saved.items[0].source.as_deref(), Some("user"));
    assert_eq!(saved.items[1].status, TodoStatus::InProgress);
    assert_eq!(saved.items[2].status, TodoStatus::Pending);
    assert_eq!(saved.progress(), Some((1, 3)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interactive_controller_syncs_todo_tool_updates_to_hud_progress() {
    let ws = TempDir::new("hud_sync");
    let session_dir = ws.path().join("sess-hud");
    let mock_path = ws.path().join("mock_hud_todo.json");
    write_json(
        &mock_path,
        &json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            {
                                "call_id": "tc-hud-1",
                                "name": "todo",
                                "arguments": {
                                    "todos": [
                                        { "content": "Inspect code", "status": "completed" },
                                        { "content": "Patch handler", "status": "in_progress" }
                                    ]
                                }
                            }
                        ],
                        "usage": {"input_tokens": 50, "output_tokens": 20, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Checklist synced.",
                        "tool_calls": [],
                        "usage": {"input_tokens": 90, "output_tokens": 10, "cached_tokens": 30, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn_with_options(
        ControllerConfig {
            profile: load_scenario_profile("minimal"),
            workdir: ws.path().to_path_buf(),
            session_dir: Some(session_dir.clone()),
            resume: None,
            initial_prompt: None,
            mock_script: Some(mock_path),
            run_stop_without_writes: false,
            locale: qioqio_cli::i18n::Locale::EnUs,
            qioqio_home: Some(ws.path().join("home")),
        },
        ControllerSpawnOptions {
            user_aux: Some(UserAuxConfig::default()),
            explicit_profile: false,
            ..ControllerSpawnOptions::default()
        },
    )
    .await
    .expect("spawn minimal session");

    let mut ui = UiController::spawn(ctrl.clone(), event_rx, hitl_rx)
        .await
        .expect("spawn ui controller");

    ui.action_tx
        .send(UiAction::SubmitInput {
            raw_text: "Create todos".to_owned(),
        })
        .unwrap();
    let _events = drain_until_idle(&mut ui.event_rx).await;

    let saw_todo_progress = ui.snapshot_rx.borrow().todo_progress;
    assert_eq!(
        saw_todo_progress,
        Some((1, 2)),
        "HUD todo progress must update live from todo tool"
    );

    let _ = ctrl.shutdown().await;
}
