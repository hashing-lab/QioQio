use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use qioqio_desktop::domain::{FileChangeStatus, SessionStatus, TimelineItem};
use qioqio_desktop::infra::git::inspect_workspace_git;
use qioqio_desktop::infra::logging::TracingRingBuffer;
use qioqio_desktop::state::DesktopStore;
use qioqio_desktop::state::live_turn::{LiveTurnEvent, LiveTurnRequest, spawn_live_harness_turn};

fn init_temp_git_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(args)
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?} failed");
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@qioqio.local"]);
    run(&["config", "user.name", "QioQio Test"]);
    std::fs::write(
        dir.path().join("app.rs"),
        "pub fn greet() -> &'static str {\n    \"hello\"\n}\n",
    )
    .unwrap();
    run(&["add", "app.rs"]);
    run(&["commit", "-m", "initial commit"]);
    dir
}

fn find_workspace_harness_bin() -> Option<PathBuf> {
    let mut exe = std::env::current_exe().ok()?;
    // target/debug/deps/<test-bin> -> target/debug/qioqio-harness
    exe.pop();
    if exe.ends_with("deps") {
        exe.pop();
    }
    let bin = exe.join("qioqio-harness");
    bin.is_file().then_some(bin)
}

#[test]
fn real_local_project_shell_git_diff_and_live_harness_subprocess_e2e() {
    let repo = init_temp_git_repo();
    let cfg_dir = tempfile::tempdir().expect("cfg tempdir");
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio rt"),
    );

    let mut store = DesktopStore::bootstrap(
        rt.clone(),
        cfg_dir.path().join("desktop.toml"),
        cfg_dir.path().join("desktop.db"),
        true,
        TracingRingBuffer::new(),
    );

    // 1. Open real local Git project -> detects `main` branch + initializes live shell
    store.add_project_from_path(repo.path());
    let proj = store.active_project().expect("active project");
    assert_eq!(proj.default_branch, "main");
    let active_tid = store.active_thread_id.clone().expect("active thread");
    assert!(store.active_diffs().is_empty(), "clean repo starts with 0 diffs");

    // 2. Execute real shell command in EmbeddedTerminal that modifies app.rs
    let term = &mut store.terminals[store.active_terminal_idx];
    assert!(
        term.plain_text_snapshot().contains("live shell"),
        "terminal should enter live shell mode for real directory"
    );
    let mut shell_rx = term
        .spawn_real_command(
            &rt,
            "printf 'pub fn version() -> u32 { 8 }\\n' >> app.rs && echo SHELL_EDIT_OK",
        )
        .expect("real shell stream");
    rt.block_on(async {
        while let Some(bytes) = shell_rx.recv().await {
            term.feed_bytes(&bytes);
        }
    });
    assert!(term.plain_text_snapshot().contains("SHELL_EDIT_OK"));

    // Verify live Git inspection immediately sees the shell modification
    let snap1 = inspect_workspace_git(repo.path());
    store.apply_git_snapshot(&active_tid, snap1);
    assert_eq!(store.active_diffs().len(), 1);
    assert_eq!(store.active_diffs()[0].path, "app.rs");
    assert_eq!(store.active_diffs()[0].status, FileChangeStatus::Modified);
    assert_eq!(store.active_diffs()[0].added, 1);

    // 3. Spawn real `qioqio-harness chat --print --output-format stream-json` subprocess
    let Some(harness_bin) = find_workspace_harness_bin() else {
        // When `qioqio-cli` has not been built yet in an isolated test run, skip subprocess check.
        return;
    };

    let mock_script_path = cfg_dir.path().join("live_e2e_mock.json");
    std::fs::write(
        &mock_script_path,
        r#"{
  "schema_version": 1,
  "turns": [
    {
      "role": "worker",
      "action": "response",
      "response": {
        "model": "gpt-5-codex",
        "content": "",
        "reasoning_content": "Creating generated.rs in the active workspace.",
        "tool_calls": [
          {
            "call_id": "call_write_1",
            "name": "write",
            "arguments": {
              "path": "generated.rs",
              "content": "pub fn answer() -> u32 {\n    42\n}\n"
            }
          }
        ],
        "usage": { "input_tokens": 120, "output_tokens": 35, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 10 },
        "finish_reason": "tool_calls"
      }
    },
    {
      "role": "worker",
      "action": "response",
      "response": {
        "model": "gpt-5-codex",
        "content": "Created `generated.rs` with `answer() -> 42`.",
        "reasoning_content": null,
        "tool_calls": [],
        "usage": { "input_tokens": 180, "output_tokens": 22, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
        "finish_reason": "stop"
      }
    }
  ]
}"#,
    )
    .unwrap();

    let (tid, turn_id, prompt) = store
        .submit_composer_text("Create generated.rs returning 42")
        .expect("composer turn");
    let (_handle, mut rx) = spawn_live_harness_turn(
        &rt,
        LiveTurnRequest {
            harness_bin,
            workdir: repo.path().to_path_buf(),
            thread_id: tid.clone(),
            turn_id: turn_id.clone(),
            prompt,
            provider: None,
            model_id: None,
            effort: None,
            executor: None,
            session_dir: None,
            mock_script: Some(mock_script_path),
            adaptive_plugins: false,
            extra_env: Vec::new(),
        },
    );

    let mut saw_complete = false;
    rt.block_on(async {
        while let Some(ev) = rx.recv().await {
            if matches!(ev, LiveTurnEvent::TurnComplete { .. }) {
                saw_complete = true;
            }
            if let LiveTurnEvent::TurnError { ref message, .. } = ev {
                panic!("live qioqio-harness subprocess failed: {message}");
            }
            store.apply_live_turn_event(ev);
        }
    });

    assert!(saw_complete, "expected TurnComplete from live qioqio-harness");
    assert_eq!(
        store.active_thread().expect("thread").status,
        SessionStatus::Completed
    );

    // Verify AssistantTurn captured real markdown from the subprocess NDJSON stream
    let has_markdown = store.active_timeline().iter().any(|item| {
        matches!(
            item,
            TimelineItem::AssistantTurn { id, markdown, is_streaming: false, .. }
            if *id == turn_id && markdown.contains("generated.rs")
        )
    });
    assert!(
        has_markdown,
        "expected AssistantTurn markdown from live harness stream"
    );

    // Verify file was genuinely written to disk by `qioqio-harness` and appears in live Git diff!
    assert!(repo.path().join("generated.rs").is_file());
    let snap2 = inspect_workspace_git(repo.path());
    store.apply_git_snapshot(&tid, snap2);
    assert!(
        store.active_diffs().iter().any(|f| f.path == "app.rs"),
        "expected modified app.rs in live diff"
    );
    assert!(
        store
            .active_diffs()
            .iter()
            .any(|f| f.path == "generated.rs" && f.status == FileChangeStatus::Added),
        "expected newly written generated.rs in live diff"
    );
}
