#![allow(dead_code)]

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qioqio_core::{
    AgentId, EventEnvelope, EventId, EventLog, EventPayload, ExecutorKind, JsonlTreeEventLog,
};
use qioqio_profiles::{CliOverrides, ProfileConfig};
use rustyline::error::ReadlineError;
use tokio::sync::mpsc;

use qioqio_cli::auth::scanner::ScannerEnv;
use qioqio_cli::i18n::Locale;
use qioqio_cli::interactive::controller::{
    ControllerConfig, ControllerEvent, InteractiveSessionController, RunUiState,
};
use qioqio_cli::interactive::doctor::{ToolProbeResult, ToolProbeRunner, ToolProbeSpec};
use qioqio_cli::interactive::plain::PlainLineReader;
use qioqio_cli::wiring::{load_effective_profile, resolve_profiles_dir};

use crate::common::{HarnessCmd, TestDir, cli_fixture_path, profiles_dir};


pub type SharedLines = Arc<Mutex<Vec<String>>>;

pub struct ScriptedPlainReader {
    responses: VecDeque<rustyline::Result<String>>,
    prompts: SharedLines,
    history: SharedLines,
}

impl ScriptedPlainReader {
    pub fn new(responses: Vec<rustyline::Result<String>>) -> (Self, SharedLines, SharedLines) {
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let history = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                responses: responses.into(),
                prompts: Arc::clone(&prompts),
                history: Arc::clone(&history),
            },
            prompts,
            history,
        )
    }
}

impl PlainLineReader for ScriptedPlainReader {
    fn read_line(&mut self, prompt: &str) -> rustyline::Result<String> {
        self.prompts
            .lock()
            .expect("lock prompts")
            .push(prompt.to_owned());
        self.responses.pop_front().unwrap_or(Err(ReadlineError::Eof))
    }

    fn add_history(&mut self, line: &str) {
        self.history
            .lock()
            .expect("lock history")
            .push(line.to_owned());
    }

    fn clear_screen(&mut self) {}
}

pub struct MockProbeRunner {
    pub entries: BTreeMap<&'static str, ToolProbeResult>,
}

impl ToolProbeRunner for MockProbeRunner {
    fn probe(&self, spec: &ToolProbeSpec, _env: &ScannerEnv) -> Option<ToolProbeResult> {
        self.entries.get(spec.bin).cloned()
    }
}

pub fn load_local_dev_profile(scenario: &str) -> ProfileConfig {
    let dir = resolve_profiles_dir(Some(&profiles_dir()));
    let overlay = cli_fixture_path("overlay_local_dev.toml");
    load_effective_profile(
        &dir,
        None,
        Some(scenario),
        &[overlay],
        Some(&CliOverrides::default()),
    )
    .expect("load local dev profile")
}

pub fn controller_cfg(
    dir: &TestDir,
    sess: PathBuf,
    profile: ProfileConfig,
    mock: Option<PathBuf>,
    locale: Locale,
) -> ControllerConfig {
    ControllerConfig {
        profile,
        workdir: dir.path().to_path_buf(),
        session_dir: Some(sess),
        resume: None,
        initial_prompt: None,
        mock_script: mock,
        run_stop_without_writes: true,
        locale,
        qioqio_home: Some(dir.qioqio_home()),
    }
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
            .expect("controller event channel closed unexpectedly");
        let is_idle = matches!(ev, ControllerEvent::StatusChanged(RunUiState::Idle));
        events.push(ev);
        if is_idle {
            break;
        }
    }
    events
}

pub async fn seed_session_events(dir: &Path, entries: Vec<EventPayload>) {
    std::fs::create_dir_all(dir).expect("create session dir");
    let log = JsonlTreeEventLog::open(dir.join("events.jsonl")).expect("open event log");
    let mut parent: Option<EventId> = None;
    for payload in entries {
        let env = EventEnvelope::new(
            parent.clone(),
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            payload,
        );
        parent = Some(env.id.clone());
        log.append(env).await.expect("append event");
    }
}

pub fn chat_plain_cmd(dir: &TestDir, sess: &Path, profile: &str, mock_script: &Path) -> HarnessCmd {
    HarnessCmd::new(dir)
        .args(["chat", "--ui", "plain", "--profile", profile, "--profile-overlay"])
        .arg(cli_fixture_path("overlay_local_dev.toml"))
        .arg("--workdir")
        .arg(dir.path())
        .arg("--session-dir")
        .arg(sess)
        .arg("--mock-script")
        .arg(mock_script)
}

pub fn write_fake_contract_bins(dir: &TestDir, include_tmux: bool) -> PathBuf {
    for (name, ver) in [
        ("heimdall-rs", "heimdall-rs 0.9.1"),
        ("bifrost", "bifrost 0.4.2"),
        ("forge", "forge 0.3.0"),
        ("cast", "cast 0.3.0"),
        ("anvil", "anvil 0.3.0"),
        ("slither", "0.10.3"),
        ("aderyn", "aderyn 0.1.9"),
    ] {
        dir.write_fake_bin(name, &format!("#!/bin/sh\necho '{ver}'\n"));
    }
    if include_tmux {
        dir.write_fake_bin("tmux", "#!/bin/sh\necho 'tmux 3.4'\n");
    }
    dir.child(".fake_bin")
}

pub fn run_async<F: std::future::Future>(fut: F) -> F::Output {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()
        .expect("build tokio runtime")
        .block_on(fut)
}

pub fn first_model_request_message_count(events: &[serde_json::Value]) -> usize {
    events
        .iter()
        .find_map(|ev| {
            let p = ev.get("payload")?;
            if p.get("type")?.as_str()? == "model_request" {
                p.get("message_count")?.as_u64().map(|n| n as usize)
            } else {
                None
            }
        })
        .expect("expected model_request event with message_count")
}

pub fn assert_zero_model_requests(sess: &Path) {
    let log_path = sess.join("events.jsonl");
    if log_path.exists() {
        let events = crate::common::read_events_jsonl(&log_path);
        assert_eq!(crate::common::count_payload_type(&events, "model_request"), 0);
        assert_eq!(crate::common::count_payload_type(&events, "model_response"), 0);
    }
}

pub fn dummy_ctrl_spawn_check(ctrl: &InteractiveSessionController) {
    assert!(!ctrl.session_id().as_str().is_empty());
}
