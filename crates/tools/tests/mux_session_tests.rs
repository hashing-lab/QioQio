use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use qioqio_core::{AgentId, CoreError, SessionId, Tool, ToolContext, ToolRegistry};
use qioqio_tools::{
    INTERACTIVE_TERMINAL_RULE, MuxBackendKind, MuxConfig, MuxSessionManager, MuxSessionTool,
    detect_tmux, register_atomic_tools, register_session_tools, validate_session_id,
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

    // register_atomic_tools must remain exactly 7 tools; register_session_tools adds mux_session.
    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    assert_eq!(reg.len(), 7);
    register_session_tools(&mut reg, Arc::clone(&mgr), None).unwrap();
    assert_eq!(reg.len(), 8);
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
