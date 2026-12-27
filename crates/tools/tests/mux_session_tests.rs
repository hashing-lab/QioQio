use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use qioqio_core::{AgentId, CoreError, SessionId, Tool, ToolContext, ToolRegistry};
use qioqio_tools::{
    AutoDetachConfig, BashPtyTool, INTERACTIVE_TERMINAL_RULE, MuxBackendKind, MuxConfig,
    MuxSessionManager, MuxSessionTool, detect_tmux, register_atomic_tools, register_session_tools,
    validate_session_id,
};
use serde_json::json;
use tempfile::tempdir;
use tokio::sync::watch;

fn test_ctx(root: &Path) -> ToolContext {
    ToolContext::new(SessionId::new(), AgentId::new(), root.to_path_buf())
}

async fn wait_for_pane_contains(
    mgr: &MuxSessionManager,
    id: &str,
    needle: &str,
    timeout: Duration,
) -> String {
    let deadline = Instant::now() + timeout;
    loop {
        let pane = mgr.capture_pane(id, Some(200)).await.unwrap();
        if pane.contains(needle) {
            return pane;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for '{needle}' in pane output:\n{pane}");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[test]
fn interactive_terminal_rule_and_session_id_validation() {
    for kw in [
        "gdb",
        "r2",
        "anvil",
        "psql",
        "lldb",
        "mux_session",
        "listeners",
        "tunnels",
        "wait_for",
    ] {
        assert!(
            INTERACTIVE_TERMINAL_RULE.contains(kw),
            "INTERACTIVE_TERMINAL_RULE missing '{kw}'"
        );
    }

    assert!(validate_session_id("dbg_1.main-session").is_ok());
    for bad in ["", "a:b", "a/b", "a%b", "a b", &"x".repeat(65)] {
        assert!(
            validate_session_id(bad).is_err(),
            "expected invalid session_id '{bad}' to fail"
        );
    }
}

#[tokio::test]
async fn builtin_mux_full_lifecycle() {
    let ws = tempdir().unwrap();
    let cfg = MuxConfig {
        force_builtin: true,
        ..MuxConfig::default()
    };
    let mgr = MuxSessionManager::new(cfg, ws.path()).unwrap();
    assert_eq!(mgr.backend_kind(), MuxBackendKind::Builtin);
    assert!(mgr.socket_path().is_none());

    let env = BTreeMap::from([("MUX_TEST_VAR".to_owned(), "hello_mux_env".to_owned())]);
    let info = mgr.new_session("s1", "sh", ws.path(), &env).await.unwrap();
    assert_eq!(info.id, "s1");
    assert_eq!(info.backend, MuxBackendKind::Builtin);
    assert!(info.alive);

    // Duplicate session ID must fail
    assert!(mgr.new_session("s1", "sh", ws.path(), &env).await.is_err());

    let listed = mgr.list_sessions().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "s1");
    assert!(listed[0].alive);

    mgr.send_keys("s1", "echo BUILTIN_OK_$MUX_TEST_VAR", true)
        .await
        .unwrap();
    let pane = wait_for_pane_contains(&mgr, "s1", "BUILTIN_OK_hello_mux_env", Duration::from_secs(3))
        .await;
    assert!(pane.contains("BUILTIN_OK_hello_mux_env"));

    // Start a second session and verify cleanup_all clears both
    mgr.new_session("s2", "cat", ws.path(), &BTreeMap::new())
        .await
        .unwrap();
    assert_eq!(mgr.list_sessions().await.unwrap().len(), 2);

    mgr.kill_session("s1").await.unwrap();
    assert_eq!(mgr.list_sessions().await.unwrap().len(), 1);
    assert!(mgr.kill_session("s1").await.is_err());

    mgr.cleanup_all().await.unwrap();
    assert!(mgr.list_sessions().await.unwrap().is_empty());
}

#[tokio::test]
async fn builtin_mux_scrollback_tail_lines_and_bounded_buffer() {
    let ws = tempdir().unwrap();
    let cfg = MuxConfig {
        force_builtin: true,
        max_buffer_bytes: 2048,
        ..MuxConfig::default()
    };
    let mgr = MuxSessionManager::new(cfg, ws.path()).unwrap();
    mgr.new_session(
        "scroll",
        "sh -c 'i=1; while [ $i -le 30 ]; do echo LINE_$i; i=$((i+1)); done; sleep 1'",
        ws.path(),
        &BTreeMap::new(),
    )
    .await
    .unwrap();

    let full = wait_for_pane_contains(&mgr, "scroll", "LINE_30", Duration::from_secs(3)).await;
    assert!(full.contains("LINE_30"));

    let tail = mgr.capture_pane("scroll", Some(3)).await.unwrap();
    let tail_count = tail.lines().count();
    assert!(tail_count <= 3, "expected <= 3 lines, got {tail_count}: {tail}");
    assert!(tail.contains("LINE_30"));

    mgr.cleanup_all().await.unwrap();
}

#[tokio::test]
async fn mux_session_tool_and_registry_backwards_compatibility() {
    let ws = tempdir().unwrap();
    let cfg = MuxConfig {
        force_builtin: true,
        ..MuxConfig::default()
    };
    let mgr = Arc::new(MuxSessionManager::new(cfg, ws.path()).unwrap());

    // register_atomic_tools registers 8 atomic tools; register_session_tools adds mux_session.
    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    assert_eq!(reg.len(), 8);
    register_session_tools(&mut reg, Arc::clone(&mgr), None).unwrap();
    assert_eq!(reg.len(), 9);
    let entry = reg.get_registered("mux_session").unwrap();
    assert!(!entry.spec.read_only);
    assert!(!entry.tool.is_concurrency_safe());

    let tool = MuxSessionTool::new(Arc::clone(&mgr));
    let ctx = test_ctx(ws.path());

    // Invalid session_id rejected
    assert!(
        tool.execute(
            json!({"action": "new_session", "session_id": "bad:id", "command": "sh"}),
            &ctx
        )
        .await
        .is_err()
    );

    // Path traversal in cwd rejected
    assert!(
        tool.execute(
            json!({"action": "new_session", "session_id": "ok", "command": "sh", "cwd": ".."}),
            &ctx
        )
        .await
        .is_err()
    );

    // Read-only context rejects mutating actions but allows list_sessions
    let ro_ctx = ctx.clone().with_read_only(true);
    let ro_err = tool
        .execute(
            json!({"action": "new_session", "session_id": "ro1", "command": "sh"}),
            &ro_ctx,
        )
        .await
        .unwrap_err();
    assert!(matches!(ro_err, CoreError::SafetyViolation(_)));

    let list_out = tool
        .execute(json!({"action": "list_sessions"}), &ro_ctx)
        .await
        .unwrap();
    assert!(!list_out.is_error);
    assert_eq!(list_out.metadata["count"], json!(0));

    // Cancelled context rejected
    let (tx, rx) = watch::channel(true);
    let _keep = tx;
    let cancelled = tool
        .execute(
            json!({"action": "list_sessions"}),
            &ctx.clone().with_cancel(rx),
        )
        .await
        .unwrap_err();
    assert!(matches!(cancelled, CoreError::Cancelled));

    // Tool-driven round-trip
    let created = tool
        .execute(
            json!({"action": "new_session", "session_id": "t1", "command": "sh", "wait_ms": 50}),
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(created.metadata["session_id"], json!("t1"));
    tool.execute(
        json!({"action": "send_keys", "session_id": "t1", "keys": "echo TOOL_MUX_OK", "enter": true, "wait_ms": 150}),
        &ctx,
    )
    .await
    .unwrap();
    let cap = tool
        .execute(
            json!({"action": "capture_pane", "session_id": "t1", "tail_lines": 50}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(cap.content.contains("TOOL_MUX_OK"), "got: {}", cap.content);
    tool.execute(json!({"action": "kill_session", "session_id": "t1"}), &ctx)
        .await
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn tmux_isolated_socket_mock_cli_and_sun_path_guard() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempdir().unwrap();
    // Deep workspace path > 100 bytes to exercise Unix sun_path fallback.
    let deep_ws = tmp
        .path()
        .join("very_long_workspace_segment_aaaaaaa")
        .join("another_very_long_workspace_segment_bbbbbbb")
        .join("deep_project_root_ccccccc");
    fs::create_dir_all(&deep_ws).unwrap();

    let log_file = tmp.path().join("tmux_invocations.log");
    let fake_tmux = tmp.path().join("tmux");
    let script = format!(
        r#"#!/usr/bin/env sh
echo "$*" >> "{log}"
sub=""
skip_next=0
for arg in "$@"; do
  if [ "$skip_next" = "1" ]; then
    skip_next=0
    continue
  fi
  case "$arg" in
    -f|-S) skip_next=1 ;;
    *) sub="$arg"; break ;;
  esac
done
case "$sub" in
  list-sessions)
    printf 'mock1\t0\tsh\n'
    ;;
  capture-pane)
    printf 'MOCK_PANE_LINE_1\nMOCK_PANE_LINE_2\n'
    ;;
  *)
    exit 0
    ;;
esac
"#,
        log = log_file.display()
    );
    fs::write(&fake_tmux, script).unwrap();
    fs::set_permissions(&fake_tmux, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(detect_tmux(&fake_tmux));

    let sock_path: PathBuf;
    {
        let cfg = MuxConfig {
            prefer_tmux: true,
            force_builtin: false,
            tmux_binary: fake_tmux,
            ..MuxConfig::default()
        };
        let mgr = MuxSessionManager::new(cfg, &deep_ws).unwrap();
        assert_eq!(mgr.backend_kind(), MuxBackendKind::Tmux);
        let sock = mgr.socket_path().expect("socket path should be set");
        sock_path = sock.to_path_buf();
        assert!(
            sock.as_os_str().len() <= 96,
            "socket path exceeds sun_path guard: {} ({} bytes)",
            sock.display(),
            sock.as_os_str().len()
        );

        mgr.new_session("mock1", "gdb ./app", &deep_ws, &BTreeMap::new())
            .await
            .unwrap();
        mgr.send_keys("mock1", "info registers", true)
            .await
            .unwrap();
        let pane = mgr.capture_pane("mock1", Some(10)).await.unwrap();
        assert!(pane.contains("MOCK_PANE_LINE_2"));
        let list = mgr.list_sessions().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "mock1");
        assert!(list[0].alive);
        mgr.kill_session("mock1").await.unwrap();
    }

    assert!(
        !sock_path.exists(),
        "scoped tmux socket should be cleaned up"
    );
    let logged = fs::read_to_string(&log_file).unwrap();
    for line in logged.lines() {
        assert!(
            line.contains("-f /dev/null -S "),
            "every tmux call must isolate config and socket: {line}"
        );
    }
    assert!(logged.contains("new-session -d -s mock1"));
    assert!(logged.contains("send-keys -l -t mock1 -- info registers"));
    assert!(logged.contains("capture-pane -p -J -t mock1 -S -10"));
    assert!(logged.contains("kill-server"));
}

#[cfg(unix)]
#[tokio::test]
async fn real_tmux_smoke_test_when_installed() {
    if !detect_tmux(Path::new("tmux")) {
        return;
    }

    let ws = tempdir().unwrap();
    let cfg = MuxConfig {
        prefer_tmux: true,
        force_builtin: false,
        ..MuxConfig::default()
    };
    let mgr = MuxSessionManager::new(cfg, ws.path()).unwrap();
    assert_eq!(mgr.backend_kind(), MuxBackendKind::Tmux);
    let sock = mgr.socket_path().unwrap().to_path_buf();

    mgr.new_session(
        "real1",
        "sh",
        ws.path(),
        &BTreeMap::from([("TMUX_SMOKE".to_owned(), "ok".to_owned())]),
    )
    .await
    .unwrap();
    mgr.send_keys("real1", "echo REAL_TMUX_$TMUX_SMOKE", true)
        .await
        .unwrap();
    let pane = wait_for_pane_contains(&mgr, "real1", "REAL_TMUX_ok", Duration::from_secs(3)).await;
    assert!(pane.contains("REAL_TMUX_ok"));

    let list = mgr.list_sessions().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, "real1");

    mgr.kill_session("real1").await.unwrap();
    assert!(mgr.list_sessions().await.unwrap().is_empty());
    assert!(!sock.exists(), "socket should be removed after last session kill");
}

#[cfg(unix)]
#[tokio::test]
async fn bash_pty_soft_timeout_auto_detaches_and_pushes_background_status() {
    let ws = tempdir().unwrap();
    // Use Auto backend (resolves to Tmux when installed on Linux) to prove bg_* builtin sessions
    // work seamlessly through MuxSessionManager regardless of primary backend.
    let mgr = Arc::new(MuxSessionManager::new(MuxConfig::default(), ws.path()).unwrap());
    let detach_cfg = AutoDetachConfig {
        sync_detach_ms: 250,
        max_background_jobs: 2,
        background_job_max_wall_secs: 60,
    };
    let bash = BashPtyTool::new()
        .with_unsandboxed_fallback(true)
        .with_mux_detach(Arc::clone(&mgr), detach_cfg);
    let mux_tool = MuxSessionTool::new(Arc::clone(&mgr));
    let ctx = test_ctx(ws.path());

    // 1. Fast command finishes synchronously with zero leaked bg_* sessions.
    let fast = bash
        .execute(json!({"command": "printf 'fast_sync_ok'"}), &ctx)
        .await
        .unwrap();
    assert!(!fast.is_error);
    assert!(fast.content.contains("fast_sync_ok"), "got: {}", fast.content);
    assert_eq!(fast.metadata["exit_code"], json!(0));
    assert!(!fast.metadata.contains_key("auto_detached"));
    assert!(mgr.background_status_projection().await.is_none());

    // 2. Slow command exceeds sync_detach_ms=250 -> auto-detaches into bg_* without killing child.
    let start = Instant::now();
    let detached = bash
        .execute(
            json!({"command": "echo BG_START; sleep 0.6; echo BG_DONE", "timeout_ms": 10000}),
            &ctx,
        )
        .await
        .unwrap();
    let detach_elapsed = start.elapsed();
    assert!(!detached.is_error);
    assert_eq!(detached.metadata["auto_detached"], json!(true));
    assert_eq!(detached.metadata["explicit_background"], json!(false));
    assert!(
        detach_elapsed < Duration::from_secs(2),
        "auto-detach should return near sync_detach_ms, took {detach_elapsed:?}"
    );
    let sid = detached.metadata["mux_session_id"]
        .as_str()
        .expect("mux_session_id metadata")
        .to_owned();
    assert!(sid.starts_with("bg_"), "unexpected session id: {sid}");
    assert!(detached.content.contains("AUTO-DETACHED"));

    // Status projection shows RUNNING while child is still sleeping.
    let proj_running = mgr
        .background_status_projection()
        .await
        .expect("running bg projection");
    assert!(proj_running.contains(&sid), "got: {proj_running}");
    assert!(proj_running.contains("RUNNING"), "got: {proj_running}");

    // Listed via mux_session tool even when primary backend is Tmux.
    let listed = mux_tool
        .execute(json!({"action": "list_sessions"}), &ctx)
        .await
        .unwrap();
    assert!(listed.content.contains(&sid), "list output: {}", listed.content);

    // Wait for completion via mux_session(capture_pane).
    let pane = wait_for_pane_contains(&mgr, &sid, "BG_DONE", Duration::from_secs(4)).await;
    assert!(pane.contains("BG_START"));
    assert!(pane.contains("BG_DONE"));

    // Give process a brief beat to exit and be reaped, then check one-shot DONE announcement.
    let mut saw_done = false;
    for _ in 0..20 {
        if let Some(proj) = mgr.background_status_projection().await
            && proj.contains("DONE exit=0")
        {
            saw_done = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(saw_done, "expected one-shot DONE exit=0 background announcement");
    // Second call must NOT repeat the already-announced DONE job.
    assert!(
        mgr.background_status_projection().await.is_none(),
        "DONE announcement must be one-shot"
    );

    // 3. Explicit background=true detaches immediately and enforces max_background_jobs=2.
    let bg1 = bash
        .execute(json!({"command": "sleep 30", "background": true}), &ctx)
        .await
        .unwrap();
    assert_eq!(bg1.metadata["explicit_background"], json!(true));
    let bg2 = bash
        .execute(json!({"command": "sleep 30", "background": true}), &ctx)
        .await
        .unwrap();
    assert_eq!(bg2.metadata["explicit_background"], json!(true));
    let bg3_err = bash
        .execute(json!({"command": "sleep 30", "background": true}), &ctx)
        .await
        .unwrap_err();
    assert!(
        bg3_err.to_string().contains("background job limit reached"),
        "expected limit error, got: {bg3_err}"
    );

    // Cleanup tears down all bg_* sessions cleanly.
    mgr.cleanup_all().await.unwrap();
    assert!(mgr.list_sessions().await.unwrap().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn background_jobs_are_isolated_per_owner_session_and_do_not_steal_done() {
    let ws = tempfile::TempDir::new().unwrap();
    let mgr = Arc::new(MuxSessionManager::new(MuxConfig::default(), ws.path()).unwrap());
    let detach_cfg = AutoDetachConfig {
        sync_detach_ms: 150,
        max_background_jobs: 1,
        background_job_max_wall_secs: 30,
    };
    let bash = BashPtyTool::new()
        .with_unsandboxed_fallback(true)
        .with_mux_detach(Arc::clone(&mgr), detach_cfg);

    let ctx_a = ToolContext::new(SessionId::new(), AgentId::from_string("worker-a"), ws.path().to_path_buf());
    let ctx_b = ToolContext::new(SessionId::new(), AgentId::from_string("worker-b"), ws.path().to_path_buf());

    // Worker A launches a short background job (fills A's max_background_jobs=1 quota).
    let out_a = bash
        .execute(
            json!({"command": "echo WORKER_A_START; sleep 0.35; echo WORKER_A_DONE", "background": true}),
            &ctx_a,
        )
        .await
        .unwrap();
    let sid_a = out_a.metadata["mux_session_id"].as_str().unwrap().to_owned();

    // Worker B must NOT be blocked by Worker A's quota (independent per-session limit = 1)
    // and must NOT see Worker A's job in its [Background Jobs] projection.
    assert!(
        mgr.background_status_projection_for_session(Some(ctx_b.session_id.as_str()))
            .await
            .is_none(),
        "Worker B must not see Worker A's running background job"
    );
    let out_b = bash
        .execute(json!({"command": "sleep 30", "background": true}), &ctx_b)
        .await
        .expect("Worker B must have its own max_background_jobs=1 quota");
    let sid_b = out_b.metadata["mux_session_id"].as_str().unwrap().to_owned();

    // Each worker only sees its own background job.
    let proj_a = mgr
        .background_status_projection_for_session(Some(ctx_a.session_id.as_str()))
        .await
        .expect("Worker A should see its job");
    assert!(
        proj_a.contains(&format!("- {sid_a} ")) && !proj_a.contains(&format!("- {sid_b} ")),
        "proj_a={proj_a}"
    );

    let proj_b = mgr
        .background_status_projection_for_session(Some(ctx_b.session_id.as_str()))
        .await
        .expect("Worker B should see its job");
    assert!(
        proj_b.contains(&format!("- {sid_b} ")) && !proj_b.contains(&format!("- {sid_a} ")),
        "proj_b={proj_b}"
    );

    // Wait for Worker A's job to finish, then poll Worker B FIRST to verify Worker B
    // CANNOT steal Worker A's one-shot DONE notification.
    // Note: Worker B's unchanged RUNNING job may now be dedup-suppressed (`None`) within the
    // heartbeat interval; either way it must never see Worker A's DONE notification.
    let _ = wait_for_pane_contains(&mgr, &sid_a, "WORKER_A_DONE", Duration::from_secs(4)).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    if let Some(proj_b_after) = mgr
        .background_status_projection_for_session(Some(ctx_b.session_id.as_str()))
        .await
    {
        assert!(!proj_b_after.contains(&sid_a), "Worker B leaked Worker A DONE: {proj_b_after}");
    }

    let mut saw_a_done = false;
    for _ in 0..20 {
        if let Some(proj) = mgr
            .background_status_projection_for_session(Some(ctx_a.session_id.as_str()))
            .await
            && proj.contains(&sid_a)
            && proj.contains("DONE exit=0")
        {
            assert!(!proj.contains(&sid_b), "Worker A leaked Worker B job: {proj}");
            saw_a_done = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(saw_a_done, "Worker A must still receive its own one-shot DONE notification");

    mgr.cleanup_all().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn test_background_running_projection_dedups_until_tail_change_or_done() {
    let ws = tempfile::TempDir::new().unwrap();
    let mgr = Arc::new(MuxSessionManager::new(MuxConfig::default(), ws.path()).unwrap());
    let detach_cfg = AutoDetachConfig {
        sync_detach_ms: 150,
        max_background_jobs: 2,
        background_job_max_wall_secs: 30,
    };
    let bash = BashPtyTool::new()
        .with_unsandboxed_fallback(true)
        .with_mux_detach(Arc::clone(&mgr), detach_cfg);
    let ctx = ToolContext::new(
        SessionId::new(),
        AgentId::from_string("worker-dedup"),
        ws.path().to_path_buf(),
    );

    let out = bash
        .execute(
            json!({
                "command": "echo DEDUP_PHASE_1; sleep 0.4; echo DEDUP_PHASE_2; sleep 0.25; echo DEDUP_DONE",
                "background": true
            }),
            &ctx,
        )
        .await
        .unwrap();
    let sid = out.metadata["mux_session_id"].as_str().unwrap().to_owned();

    let p1 = wait_for_pane_contains(&mgr, &sid, "DEDUP_PHASE_1", Duration::from_secs(4)).await;
    assert!(p1.contains("DEDUP_PHASE_1"), "phase 1 output never appeared: {p1}");

    // First projection emits RUNNING with phase 1 tail.
    let first = mgr
        .background_status_projection_for_session(Some(ctx.session_id.as_str()))
        .await
        .expect("first RUNNING projection must emit");
    assert!(first.contains(&sid) && first.contains("RUNNING"), "first={first}");

    // Immediate re-poll with unchanged tail must be suppressed (None) to protect KV cache.
    let second = mgr
        .background_status_projection_for_session(Some(ctx.session_id.as_str()))
        .await;
    assert!(
        second.is_none(),
        "unchanged RUNNING job must not re-emit inside heartbeat window, got: {second:?}"
    );

    // Wait for phase 2 tail change and verify re-emission before completion or immediate DONE.
    let p2 = wait_for_pane_contains(&mgr, &sid, "DEDUP_PHASE_2", Duration::from_secs(4)).await;
    assert!(p2.contains("DEDUP_PHASE_2"), "phase 2 output never appeared: {p2}");
    let mut saw_update = false;
    let mut saw_done = false;
    for _ in 0..40 {
        if let Some(proj) = mgr
            .background_status_projection_for_session(Some(ctx.session_id.as_str()))
            .await
        {
            if proj.contains("DEDUP_PHASE_2") || proj.contains("DEDUP_DONE") {
                saw_update = true;
            }
            if proj.contains("DONE exit=0") {
                saw_done = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(saw_update, "tail change must trigger a new projection");
    assert!(saw_done, "job completion must emit one-shot DONE immediately");

    // After one-shot DONE, subsequent poll is empty.
    assert!(
        mgr.background_status_projection_for_session(Some(ctx.session_id.as_str()))
            .await
            .is_none()
    );

    mgr.cleanup_all().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn bash_pty_short_timeout_respects_hard_timeout_without_detaching() {
    let ws = tempdir().unwrap();
    let mgr = Arc::new(
        MuxSessionManager::new(
            MuxConfig {
                force_builtin: true,
                ..MuxConfig::default()
            },
            ws.path(),
        )
        .unwrap(),
    );
    let bash = BashPtyTool::new()
        .with_unsandboxed_fallback(true)
        .with_mux_detach(
            Arc::clone(&mgr),
            AutoDetachConfig {
                sync_detach_ms: 500,
                max_background_jobs: 2,
                background_job_max_wall_secs: 30,
            },
        );
    let ctx = test_ctx(ws.path());

    let out = bash
        .execute(json!({"command": "sleep 5", "timeout_ms": 150}), &ctx)
        .await
        .unwrap();
    assert_eq!(out.metadata["timed_out"], json!(true));
    assert_eq!(out.metadata["exit_code"], json!(124));
    assert!(!out.metadata.contains_key("auto_detached"));
    assert!(
        mgr.list_sessions().await.unwrap().is_empty(),
        "short hard-timeout command must not leak a detached bg_* session"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn mux_session_tool_enforces_owner_session_isolation() {
    let ws = tempdir().unwrap();
    let mgr = Arc::new(
        MuxSessionManager::new(
            MuxConfig {
                force_builtin: true,
                ..MuxConfig::default()
            },
            ws.path(),
        )
        .unwrap(),
    );
    let bash = BashPtyTool::new()
        .with_unsandboxed_fallback(true)
        .with_mux_detach(
            Arc::clone(&mgr),
            AutoDetachConfig {
                sync_detach_ms: 200,
                max_background_jobs: 2,
                background_job_max_wall_secs: 30,
            },
        );
    let mux_tool = MuxSessionTool::new(Arc::clone(&mgr));

    let ctx_a = ToolContext::new(SessionId::new(), AgentId::from_string("owner-a"), ws.path().to_path_buf());
    let ctx_b = ToolContext::new(SessionId::new(), AgentId::from_string("owner-b"), ws.path().to_path_buf());

    mux_tool
        .execute(
            json!({"action": "new_session", "session_id": "priv_a", "command": "sh"}),
            &ctx_a,
        )
        .await
        .unwrap();
    let bg_a = bash
        .execute(json!({"command": "sleep 30", "background": true}), &ctx_a)
        .await
        .unwrap();
    let sid_a = bg_a.metadata["mux_session_id"].as_str().unwrap().to_owned();

    // Owner B cannot list, read, write, wait on, or kill Owner A's sessions.
    let list_b = mux_tool
        .execute(json!({"action": "list_sessions"}), &ctx_b)
        .await
        .unwrap();
    assert_eq!(list_b.metadata["count"], json!(0));
    assert!(!list_b.content.contains("priv_a"));
    assert!(!list_b.content.contains(&sid_a));

    for target in ["priv_a", sid_a.as_str()] {
        assert!(
            mux_tool
                .execute(json!({"action": "capture_pane", "session_id": target}), &ctx_b)
                .await
                .is_err(),
            "ctx_b must not capture_pane {target}"
        );
        assert!(
            mux_tool
                .execute(
                    json!({"action": "send_keys", "session_id": target, "keys": "echo pwn"}),
                    &ctx_b,
                )
                .await
                .is_err(),
            "ctx_b must not send_keys to {target}"
        );
        assert!(
            mux_tool
                .execute(
                    json!({"action": "wait_for", "session_id": target, "pattern": ".*", "timeout_ms": 500}),
                    &ctx_b,
                )
                .await
                .is_err(),
            "ctx_b must not wait_for {target}"
        );
        assert!(
            mux_tool
                .execute(json!({"action": "kill_session", "session_id": target}), &ctx_b)
                .await
                .is_err(),
            "ctx_b must not kill_session {target}"
        );
    }

    // Owner A still sees and can kill both sessions cleanly.
    let list_a = mux_tool
        .execute(json!({"action": "list_sessions"}), &ctx_a)
        .await
        .unwrap();
    assert_eq!(list_a.metadata["count"], json!(2));
    mux_tool
        .execute(json!({"action": "kill_session", "session_id": "priv_a"}), &ctx_a)
        .await
        .unwrap();
    mux_tool
        .execute(json!({"action": "kill_session", "session_id": sid_a}), &ctx_a)
        .await
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn env_sanitization_strips_secrets_blocks_control_overrides_and_preserves_tsec_and_debug_vars()
{
    let ws = tempdir().unwrap();
    let mgr = Arc::new(
        MuxSessionManager::new(
            MuxConfig {
                force_builtin: true,
                ..MuxConfig::default()
            },
            ws.path(),
        )
        .unwrap(),
    );
    let bash = BashPtyTool::new()
        .with_unsandboxed_fallback(true)
        .with_mux_detach(
            Arc::clone(&mgr),
            AutoDetachConfig {
                sync_detach_ms: 2_000,
                max_background_jobs: 2,
                background_job_max_wall_secs: 30,
            },
        );
    let mux_tool = MuxSessionTool::new(Arc::clone(&mgr));

    let mut ctx = test_ctx(ws.path());
    ctx.env
        .insert("TSEC_LOCAL_SUBMIT_NONCE".to_owned(), "nonce_ok_123".to_owned());
    ctx.env
        .insert("QIOQIO_LLM_KEY".to_owned(), "sk-secret-must-strip".to_owned());
    ctx.env
        .insert("BIGMODEL_API_KEY".to_owned(), "zhipu-secret-must-strip".to_owned());

    // Control env overrides are rejected on both bash_pty and mux_session.
    for (k, v) in [("QIOQIO_LLM_MODEL", "evil"), ("TSEC_TOKEN", "evil")] {
        assert!(
            bash.execute(json!({"command": "true", "env": {k: v}}), &ctx)
                .await
                .is_err(),
            "bash_pty must reject control env override {k}"
        );
        assert!(
            mux_tool
                .execute(
                    json!({"action": "new_session", "session_id": "bad_env", "command": "sh", "env": {k: v}}),
                    &ctx,
                )
                .await
                .is_err(),
            "mux_session must reject control env override {k}"
        );
    }

    // Legitimate debugging/proxy overrides remain allowed; TSEC submit nonce survives while API keys are stripped.
    let out = bash
        .execute(
            json!({
                "command": "printf 'NONCE=%s|KEY=%s|BIG=%s|PROXY=%s|DBG=%s' \"$TSEC_LOCAL_SUBMIT_NONCE\" \"$QIOQIO_LLM_KEY\" \"$BIGMODEL_API_KEY\" \"$HTTP_PROXY\" \"$APP_DEBUG\"",
                "env": {
                    "HTTP_PROXY": "http://127.0.0.1:8080",
                    "LD_PRELOAD": "",
                    "APP_DEBUG": "1"
                }
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(
        out.content
            .contains("NONCE=nonce_ok_123|KEY=|BIG=|PROXY=http://127.0.0.1:8080|DBG=1"),
        "unexpected sanitized env output: {}",
        out.content
    );
}

#[cfg(unix)]
#[tokio::test]
async fn carriage_return_progress_and_large_banner_preserve_tail_on_detach() {
    let ws = tempdir().unwrap();
    let mgr = Arc::new(
        MuxSessionManager::new(
            MuxConfig {
                force_builtin: true,
                ..MuxConfig::default()
            },
            ws.path(),
        )
        .unwrap(),
    );
    let bash = BashPtyTool::new()
        .with_unsandboxed_fallback(true)
        .with_mux_detach(
            Arc::clone(&mgr),
            AutoDetachConfig {
                sync_detach_ms: 250,
                max_background_jobs: 2,
                background_job_max_wall_secs: 30,
            },
        );
    let ctx = test_ctx(ws.path());

    // Emit > 9 KiB banner followed by carriage-return progress frames, then stay alive past detach.
    let detached = bash
        .execute(
            json!({
                "command": "printf '%09500d\\n' 0; printf 'progress 1%%\\rprogress 99%%'; sleep 1.2",
                "timeout_ms": 10000
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(detached.metadata["auto_detached"], json!(true));
    assert!(
        detached.content.contains("progress 99%"),
        "detach initial_output must preserve tail past 8 KiB banner, got tail: {:?}",
        &detached.content[detached.content.len().saturating_sub(200)..]
    );

    let proj = mgr
        .background_status_projection_for_session(Some(ctx.session_id.as_str()))
        .await
        .expect("running bg projection");
    assert!(
        proj.contains("last=\"progress 99%\""),
        "last_non_empty_line must reflect latest \\r progress frame, got: {proj}"
    );

    mgr.cleanup_all().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn wait_for_fast_fails_when_builtin_session_exits_early() {
    let ws = tempdir().unwrap();
    let mgr = Arc::new(
        MuxSessionManager::new(
            MuxConfig {
                force_builtin: true,
                ..MuxConfig::default()
            },
            ws.path(),
        )
        .unwrap(),
    );
    let mux_tool = MuxSessionTool::new(Arc::clone(&mgr));
    let ctx = test_ctx(ws.path());

    // 1. Pattern never appears and child exits quickly -> wait_for fails fast (< 2s) instead of waiting 10s.
    mux_tool
        .execute(
            json!({"action": "new_session", "session_id": "early_exit", "command": "sh -c 'echo EARLY_LINE; exit 7'"}),
            &ctx,
        )
        .await
        .unwrap();
    let start = Instant::now();
    let err = mux_tool
        .execute(
            json!({"action": "wait_for", "session_id": "early_exit", "pattern": "NEVER_MATCHES", "timeout_ms": 10000}),
            &ctx,
        )
        .await
        .unwrap_err();
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "wait_for should fail fast when session exits, took {elapsed:?}"
    );
    assert!(
        err.to_string().contains("exited") && err.to_string().contains("7"),
        "expected exit code diagnostic, got: {err}"
    );

    // 2. Pattern printed right before exit must still match successfully!
    mux_tool
        .execute(
            json!({"action": "new_session", "session_id": "fast_hit", "command": "sh -c 'echo FAST_HIT_OK; exit 0'"}),
            &ctx,
        )
        .await
        .unwrap();
    let hit = mux_tool
        .execute(
            json!({"action": "wait_for", "session_id": "fast_hit", "pattern": "FAST_HIT_OK", "timeout_ms": 5000}),
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(hit.metadata["matched"], json!(true));
    assert!(hit.content.contains("FAST_HIT_OK"), "got: {}", hit.content);

    mgr.cleanup_all().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn list_background_jobs_snapshot_inspect_and_kill_lifecycle() {
    let ws = tempdir().unwrap();
    let mgr = Arc::new(
        MuxSessionManager::new(
            MuxConfig {
                force_builtin: true,
                ..MuxConfig::default()
            },
            ws.path(),
        )
        .unwrap(),
    );
    let bash = BashPtyTool::new()
        .with_unsandboxed_fallback(true)
        .with_mux_detach(
            Arc::clone(&mgr),
            AutoDetachConfig {
                sync_detach_ms: 200,
                max_background_jobs: 4,
                background_job_max_wall_secs: 30,
            },
        );
    let ctx = test_ctx(ws.path());

    let res = bash
        .execute(
            json!({
                "command": "echo BG_BOOT_OK; sleep 15",
                "background": true
            }),
            &ctx,
        )
        .await
        .unwrap();
    let job_id = res.metadata["mux_session_id"]
        .as_str()
        .expect("mux_session_id")
        .to_owned();

    let jobs = mgr
        .list_background_jobs_for_session(Some(ctx.session_id.as_str()))
        .await;
    let job = jobs.iter().find(|j| j.id == job_id).expect("listed job");
    assert!(job.alive);
    assert!(job.is_auto_background);
    assert!(job.command.contains("BG_BOOT_OK"));

    let pane = mgr
        .capture_pane_for_session(&job_id, Some(100), Some(ctx.session_id.as_str()))
        .await
        .expect("capture pane");
    assert!(pane.contains("BG_BOOT_OK"), "pane={pane}");

    mgr.kill_session_for_session(&job_id, Some(ctx.session_id.as_str()))
        .await
        .expect("kill session");
    let after = mgr
        .list_background_jobs_for_session(Some(ctx.session_id.as_str()))
        .await;
    assert!(
        after.iter().all(|j| j.id != job_id || !j.alive),
        "killed background job must no longer report alive"
    );

    mgr.cleanup_all().await.unwrap();
}

#[tokio::test]
async fn mux_send_keys_with_wait_ms_captures_inline_and_replaces_dead_tmux_session() {
    let ws = tempdir().unwrap();
    let mgr = Arc::new(
        MuxSessionManager::new(
            MuxConfig {
                prefer_tmux: true,
                force_builtin: false,
                ..MuxConfig::default()
            },
            ws.path(),
        )
        .unwrap(),
    );
    let tool = MuxSessionTool::new(Arc::clone(&mgr));
    let ctx = test_ctx(ws.path());

    // 1) send_keys with wait_ms > 0 returns captured pane output in a single round-trip.
    let created = tool
        .execute(
            json!({"action": "new_session", "session_id": "inline1", "command": "sh", "wait_ms": 80}),
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(created.metadata["session_id"], json!("inline1"));

    let sent = tool
        .execute(
            json!({
                "action": "send_keys",
                "session_id": "inline1",
                "keys": "echo INLINE_CAPTURE_OK",
                "enter": true,
                "wait_ms": 200,
                "tail_lines": 20
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(sent.metadata["captured"], json!(true));
    assert!(
        sent.content.contains("INLINE_CAPTURE_OK"),
        "expected inline captured output, got: {}",
        sent.content
    );
    tool.execute(json!({"action": "kill_session", "session_id": "inline1"}), &ctx)
        .await
        .unwrap();

    // 2) On real tmux, recreating a session whose pane already exited auto-reaps instead of Conflict.
    if mgr.backend_kind() == MuxBackendKind::Tmux {
        let _ = tool
            .execute(
                json!({
                    "action": "new_session",
                    "session_id": "dead_reuse",
                    "command": "echo FAST_CRASH_REASON; exit 7",
                    "wait_ms": 300,
                    "tail_lines": 10
                }),
                &ctx,
            )
            .await
            .unwrap();
        let cap = tool
            .execute(
                json!({"action": "capture_pane", "session_id": "dead_reuse", "tail_lines": 10}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(
            cap.content.contains("FAST_CRASH_REASON"),
            "dead pane capture must preserve crash reason above dead footer: {}",
            cap.content
        );
        // Recreate under the exact same session_id without calling kill_session first.
        let recreated = tool
            .execute(
                json!({
                    "action": "new_session",
                    "session_id": "dead_reuse",
                    "command": "sh",
                    "wait_ms": 100
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(recreated.metadata["session_id"], json!("dead_reuse"));
    }

    mgr.cleanup_all().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn wait_for_respects_configured_max_wait_for_ms_and_returns_live_pane_tail_on_timeout() {
    // 1) Pure SSOT outer-timeout derivation leaves headroom below caller timeout.
    assert_eq!(
        MuxConfig::default()
            .with_outer_tool_timeout_ms(60_000)
            .max_wait_for_ms,
        55_000
    );
    assert_eq!(
        MuxConfig::default()
            .with_outer_tool_timeout_ms(30_000)
            .max_wait_for_ms,
        27_000
    );
    assert_eq!(
        MuxConfig::default()
            .with_outer_tool_timeout_ms(180_000)
            .max_wait_for_ms,
        60_000
    );

    // 2) Custom `max_wait_for_ms` flows into ToolSpec schema and clamps long `wait_for` requests
    //    while returning the live pane tail cleanly instead of failing blind.
    let ws = tempdir().unwrap();
    let mgr = Arc::new(
        MuxSessionManager::new(
            MuxConfig {
                force_builtin: true,
                max_wait_for_ms: 250,
                ..MuxConfig::default()
            },
            ws.path(),
        )
        .unwrap(),
    );
    let tool = MuxSessionTool::new(Arc::clone(&mgr));
    let spec = tool.spec();
    assert_eq!(
        spec.parameters_schema["properties"]["timeout_ms"]["maximum"],
        json!(250)
    );

    let ctx = test_ctx(ws.path());
    tool.execute(
        json!({
            "action": "new_session",
            "session_id": "slow_job",
            "command": "sh -c 'echo LIVE_PROGRESS_LINE; sleep 10'",
            "wait_ms": 100
        }),
        &ctx,
    )
    .await
    .unwrap();

    let start = Instant::now();
    let out = tool
        .execute(
            json!({
                "action": "wait_for",
                "session_id": "slow_job",
                "pattern": "NEVER_MATCHES_MARKER",
                "timeout_ms": 60_000
            }),
            &ctx,
        )
        .await
        .unwrap();
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "wait_for must clamp to configured max_wait_for_ms (250ms), took {elapsed:?}"
    );
    assert!(!out.is_error, "unmatched wait_for on live pane must not fail blind");
    assert_eq!(out.metadata["matched"], json!(false));
    assert_eq!(out.metadata["timed_out"], json!(true));
    assert_eq!(out.metadata["timeout_ms"], json!(250));
    assert!(
        out.content.contains("LIVE_PROGRESS_LINE"),
        "timed-out wait_for must include current pane tail, got: {}",
        out.content
    );
    assert!(
        out.content.contains("clamped from requested 60000ms"),
        "timed-out wait_for must disclose timeout clamping, got: {}",
        out.content
    );

    mgr.cleanup_all().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn capture_pane_empty_output_returns_process_liveness_status_hint() {
    let ws = tempdir().unwrap();
    let mgr = Arc::new(
        MuxSessionManager::new(
            MuxConfig {
                force_builtin: true,
                ..MuxConfig::default()
            },
            ws.path(),
        )
        .unwrap(),
    );
    let tool = MuxSessionTool::new(Arc::clone(&mgr));
    let ctx = test_ctx(ws.path());

    tool.execute(
        json!({
            "action": "new_session",
            "session_id": "silent_worker",
            "command": "sh -c 'sleep 10'",
            "wait_ms": 80
        }),
        &ctx,
    )
    .await
    .unwrap();

    let cap = tool
        .execute(
            json!({
                "action": "capture_pane",
                "session_id": "silent_worker",
                "tail_lines": 20
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!cap.is_error);
    assert_eq!(cap.metadata["pane_empty"], json!(true));
    assert_eq!(cap.metadata["alive"], json!(true));
    assert!(
        cap.content.contains("alive=true") && cap.content.contains("sleep 10"),
        "empty pane capture must include process liveness and command preview, got: {}",
        cap.content
    );

    // Raw manager API still returns empty text so wait_for/delta internals remain unchanged.
    let raw = mgr
        .capture_pane_for_session("silent_worker", Some(20), Some(ctx.session_id.as_ref()))
        .await
        .unwrap();
    assert!(raw.trim().is_empty(), "raw capture_pane must remain empty, got: {raw:?}");

    mgr.cleanup_all().await.unwrap();
}
