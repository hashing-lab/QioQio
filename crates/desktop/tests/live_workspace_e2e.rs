use std::fs;
use std::path::{Path, PathBuf};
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

fn newest_rs_mtime(dir: &Path) -> Option<std::time::SystemTime> {
    let mut latest = None;
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(sub) = newest_rs_mtime(&path) {
                latest = Some(latest.map_or(sub, |cur: std::time::SystemTime| cur.max(sub)));
            }
        } else if path.extension().is_some_and(|ext| ext == "rs")
            && let Ok(meta) = entry.metadata()
            && let Ok(modified) = meta.modified()
        {
            latest = Some(latest.map_or(modified, |cur: std::time::SystemTime| cur.max(modified)));
        }
    }
    latest
}

fn warn_if_harness_stale(bin: &Path) {
    let Ok(bin_meta) = fs::metadata(bin) else {
        return;
    };
    let Ok(bin_mtime) = bin_meta.modified() else {
        return;
    };
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let src_mtime = ["crates/cli/src", "crates/daemon/src", "crates/core/src"]
        .into_iter()
        .filter_map(|rel| newest_rs_mtime(&root.join(rel)))
        .max();
    if let Some(src_t) = src_mtime
        && src_t > bin_mtime
    {
        eprintln!(
            "[live_workspace_e2e] WARNING: {} is older than workspace sources; rebuild with `cargo build --locked -p qioqio-cli --bin qioqio-harness`",
            bin.display()
        );
    }
}

fn find_workspace_harness_bin() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("QIOQIO_HARNESS_BIN") {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1).take(6) {
            let candidate = dir.join("qioqio-harness");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let workspace_target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for profile in ["debug", "release"] {
        let candidate = workspace_target.join(profile).join("qioqio-harness");
        if candidate.is_file() {
            let mtime = fs::metadata(&candidate)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(t, _)| mtime > *t) {
                best = Some((mtime, candidate));
            }
        }
    }
    best.map(|(_, p)| p)
}

fn require_workspace_harness_bin() -> Option<PathBuf> {
    if let Some(bin) = find_workspace_harness_bin() {
        let canonical = fs::canonicalize(&bin).unwrap_or(bin);
        warn_if_harness_stale(&canonical);
        eprintln!(
            "[live_workspace_e2e] using qioqio-harness binary: {}",
            canonical.display()
        );
        return Some(canonical);
    }
    let strict = std::env::var_os("CI").is_some()
        || std::env::var("QIOQIO_REQUIRE_REAL_HARNESS_E2E")
            .ok()
            .is_some_and(|v| v != "0" && !v.is_empty());
    assert!(
        !strict,
        "qioqio-harness binary is REQUIRED in CI / formal verification (QIOQIO_REQUIRE_REAL_HARNESS_E2E=1); build `cargo build --locked -p qioqio-cli --bin qioqio-harness` or set QIOQIO_HARNESS_BIN"
    );
    eprintln!("[live_workspace_e2e] SKIPPED (dev-only): qioqio-harness binary not built yet");
    None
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
        term.plain_text_snapshot().trim().is_empty(),
        "terminal should start clean without a synthetic banner"
    );
    assert_eq!(
        std::path::Path::new(&term.cwd).canonicalize().ok(),
        repo.path().canonicalize().ok(),
        "terminal cwd should match opened real repository"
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
    let Some(harness_bin) = require_workspace_harness_bin() else {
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
            client_msg_id: None,
            prompt,
            provider: None,
            model_id: None,
            effort: None,
            executor: None,
            scenario_id: None,
            session_dir: None,
            profile_overlays: Vec::new(),
            mock_script: Some(mock_script_path),
            adaptive_plugins: false,
            extra_env: Vec::new(),
            remote_ssh: None,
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
