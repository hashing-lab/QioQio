//! Red-team regression suite: `mux_session` builtin (PTY) and tmux backends under output
//! floods, oversized input, process-tree kills and hostile arguments.
//!
//! Process-level assertions scan `/proc` (Linux only; other platforms skip those tests) and
//! are serialised through a global lock so sessions of different tests never mix. Every
//! boundary below is currently defended; known-open defects live in `redteam_confirmed_bugs.rs`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use qioqio_core::{AgentId, CoreError, SessionId, Tool, ToolContext, ToolOutput};
use qioqio_tools::{
    MuxBackendKind, MuxConfig, MuxSessionManager, MuxSessionTool, detect_tmux,
    validate_session_id,
};
use serde_json::json;

fn env() -> BTreeMap<String, String> {
    let mut e = BTreeMap::new();
    e.insert("PATH".to_owned(), std::env::var("PATH").unwrap_or_default());
    e.insert("TERM".to_owned(), "dumb".to_owned());
    e
}

fn builtin(buffer_bytes: usize, root: &Path) -> MuxSessionManager {
    MuxSessionManager::new(
        MuxConfig { force_builtin: true, max_buffer_bytes: buffer_bytes, ..MuxConfig::default() },
        root,
    )
    .unwrap()
}

fn ctx_at(root: &Path) -> ToolContext {
    ToolContext::new(SessionId::new(), AgentId::from_string("worker"), root.to_path_buf())
}

async fn wait_until(deadline_ms: u64, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_millis(deadline_ms);
    loop {
        if pred() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Async variant of [`wait_until`] for conditions that need an `await` (pane polls).
async fn wait_until_async<F, Fut>(deadline_ms: u64, mut pred: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + Duration::from_millis(deadline_ms);
    loop {
        if pred().await {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

// ---------------------------------------------------------------------------------------------
// /proc inspection (Linux)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Proc {
    pid: u32,
    state: char,
    ppid: u32,
    cmdline: String,
}

fn procs() -> Vec<Proc> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some((_, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        let mut fields = rest.split_whitespace();
        let state = fields.next().and_then(|s| s.chars().next()).unwrap_or('?');
        let ppid = fields.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        let cmdline = std::fs::read_to_string(entry.path().join("cmdline"))
            .map(|c| c.replace('\0', " "))
            .unwrap_or_default();
        out.push(Proc { pid, state, ppid, cmdline });
    }
    out
}

fn with_marker(marker: &str) -> Vec<Proc> {
    procs().into_iter().filter(|p| p.cmdline.contains(marker)).collect()
}

fn zombie_children() -> Vec<Proc> {
    let me = std::process::id();
    procs().into_iter().filter(|p| p.ppid == me && p.state == 'Z').collect()
}

/// Process-level tests must not overlap: they assert on the live process table.
async fn proc_lock() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(())).lock().await
}

fn nonce() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(1);
    N.fetch_add(1, Ordering::Relaxed)
}

const MARK_PREFIX: &str = "QIOQIO-REDTEAM-MUX-";

// ---------------------------------------------------------------------------------------------
// Pure validation
// ---------------------------------------------------------------------------------------------

#[test]
fn session_ids_are_strictly_validated() {
    assert!(validate_session_id("dbg_1.main-session").is_ok());
    assert!(validate_session_id(&"x".repeat(64)).is_ok());
    // Dots and dashes alone are accepted by the charset rule (tmux rejects such names itself).
    for odd_but_valid in ["..", "-", ".", "_", "0"] {
        assert!(validate_session_id(odd_but_valid).is_ok(), "{odd_but_valid:?}");
    }
    let long = "x".repeat(65);
    for bad in [
        "", long.as_str(), "a:b", "a/b", "a%b", "a b", "a\n", "a;b", "a*b", "$(x)", "`x`", "中文",
        "a\\b", "a'b", "a\"b", "a\tb", "a\u{200b}b", "a\u{feff}",
    ] {
        let err = validate_session_id(bad).err().unwrap_or_else(|| panic!("{bad:?} must be rejected"));
        assert!(err.to_string().contains("session_id"), "{bad:?}: {err}");
    }
    assert!(!detect_tmux(Path::new("")));
    assert!(!detect_tmux(Path::new("/definitely/not/here")));
}

// ---------------------------------------------------------------------------------------------
// Floods
// ---------------------------------------------------------------------------------------------

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn flood_output_keeps_the_builtin_capture_buffer_bounded_and_utf8_safe() {
    let _guard = proc_lock().await;
    let ws = tempfile::tempdir().unwrap();
    let marker = format!("{MARK_PREFIX}FLOOD-{}", nonce());
    let mgr = builtin(8192, ws.path());
    mgr.new_session("flood", &format!("yes {marker}"), ws.path(), &env()).await.unwrap();

    // Let the session produce far more than the buffer can hold.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let first = mgr.capture_pane("flood", Some(2000)).await.unwrap();
    assert!(first.len() <= 8192, "buffer is bounded by max_buffer_bytes: {}", first.len());
    assert!(first.contains(&marker), "the tail is the most recent output");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let second = mgr.capture_pane("flood", Some(2000)).await.unwrap();
    assert!(second.len() <= 8192, "no growth over time: {}", second.len());
    assert!(mgr.list_sessions().await.unwrap()[0].alive);
    // `tail_lines` never returns more lines than requested.
    let few = mgr.capture_pane("flood", Some(3)).await.unwrap();
    assert_eq!(few.lines().count(), 3, "{few}");

    // Binary garbage must be rendered lossily, never panic.
    mgr.new_session("noise", "head -c 8000000 /dev/urandom", ws.path(), &env()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let noise = mgr.capture_pane("noise", None).await.unwrap();
    // Invalid bytes become U+FFFD (3 bytes each), so the byte length is at most 3x the buffer,
    // while the character count never exceeds the ring size.
    assert!(noise.chars().count() <= 8192, "binary flood stays bounded: {}", noise.len());
    assert!(noise.len() <= 3 * 8192, "{}", noise.len());

    // Every session stays responsive and is torn down cleanly.
    mgr.cleanup_all().await.unwrap();
    assert!(wait_until(3000, || with_marker(&marker).is_empty()).await, "flooding process gone");
    assert!(zombie_children().is_empty(), "no zombies: {:?}", zombie_children());
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill_session_reaps_a_flooding_child_and_frees_the_id() {
    let _guard = proc_lock().await;
    let ws = tempfile::tempdir().unwrap();
    let marker = format!("{MARK_PREFIX}KILL-{}", nonce());
    let mgr = builtin(1 << 20, ws.path());
    mgr.new_session("fl", &format!("yes {marker}"), ws.path(), &env()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let victims: Vec<u32> = with_marker(&marker).iter().map(|p| p.pid).collect();
    assert!(!victims.is_empty(), "the flooding process is running");

    let started = Instant::now();
    mgr.kill_session("fl").await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(5), "kill is prompt");
    assert!(wait_until(3000, || victims.iter().all(|pid| !Path::new(&format!("/proc/{pid}")).exists())).await,
        "the killed child is reaped (no zombie, no orphan): {:?}", with_marker(&marker));
    assert!(zombie_children().is_empty(), "{:?}", zombie_children());

    // The id is free again and stale handles are rejected.
    let err = match mgr.send_keys("fl", "x", true).await {
        Err(e) => e,
        Ok(()) => panic!("unknown session must be rejected"),
    };
    assert!(matches!(err, qioqio_tools::ToolError::NotFound { .. }), "{err:?}");
    assert!(mgr.capture_pane("fl", None).await.is_err());
    assert!(mgr.kill_session("fl").await.is_err());
    assert!(mgr.list_sessions().await.unwrap().is_empty());
    mgr.new_session("fl", "true", ws.path(), &env()).await.unwrap();
    assert!(
        wait_until_async(3000, || async {
            mgr.list_sessions().await.is_ok_and(|l| l.iter().all(|s| !s.alive))
        })
        .await,
        "a finished command is reported as exited"
    );
    mgr.cleanup_all().await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cleanup_all_and_manager_drop_terminate_every_session_process() {
    let _guard = proc_lock().await;
    let ws = tempfile::tempdir().unwrap();
    let n = nonce();
    let markers: Vec<String> = (0..4).map(|i| format!("{MARK_PREFIX}ALL-{n}-{i}")).collect();
    let mgr = builtin(1 << 16, ws.path());
    for (i, marker) in markers.iter().enumerate() {
        let cmd = match i {
            0 => format!("yes {marker}"),
            1 => format!("echo {marker}; exec sleep 500"),
            2 => format!("while :; do echo {marker}; sleep 0.05; done"),
            _ => format!("while :; do sleep 1; done # {marker}"),
        };
        mgr.new_session(&format!("s{i}"), &cmd, ws.path(), &env()).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(mgr.list_sessions().await.unwrap().len(), 4);
    mgr.cleanup_all().await.unwrap();
    assert!(mgr.list_sessions().await.unwrap().is_empty());
    assert!(wait_until(3000, || markers.iter().all(|m| with_marker(m).is_empty())).await,
        "every session process is gone: {:?}", markers.iter().filter(|m| !with_marker(m).is_empty()).collect::<Vec<_>>());

    // Dropping the manager (engine shutdown) tears its sessions down as well.
    let markers2: Vec<String> = (0..3).map(|i| format!("{MARK_PREFIX}DROP-{n}-{i}")).collect();
    let mgr2 = builtin(1 << 16, ws.path());
    for (i, marker) in markers2.iter().enumerate() {
        mgr2.new_session(&format!("d{i}"), &format!("echo {marker}; exec sleep 500"), ws.path(), &env())
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
    drop(mgr2);
    assert!(wait_until(3000, || markers2.iter().all(|m| with_marker(m).is_empty())).await,
        "dropping the manager kills its sessions: {:?}", markers2.iter().filter(|m| !with_marker(m).is_empty()).collect::<Vec<_>>());
    assert!(zombie_children().is_empty(), "{:?}", zombie_children());
}

// ---------------------------------------------------------------------------------------------
// Input side
// ---------------------------------------------------------------------------------------------

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn send_keys_round_trips_unicode_and_control_keys_and_rejects_dead_sessions() {
    let _guard = proc_lock().await;
    let ws = tempfile::tempdir().unwrap();
    let marker = format!("{MARK_PREFIX}KEYS-{}", nonce());
    let mgr = builtin(1 << 16, ws.path());

    mgr.new_session("cat", "cat", ws.path(), &env()).await.unwrap();
    mgr.send_keys("cat", &format!("你好 👨‍👩‍👧‍👦 {marker}"), true).await.unwrap();
    assert!(
        wait_until_async(3000, || async {
            mgr.capture_pane("cat", Some(50)).await.is_ok_and(|p| p.matches(&marker).count() >= 2)
        })
        .await,
        "PTY echoes the input and `cat` prints it again"
    );
    // C-c interrupts the foreground process; the session ends with it.
    mgr.send_keys("cat", "C-c", false).await.unwrap();
    assert!(
        wait_until_async(3000, || async { mgr.list_sessions().await.is_ok_and(|l| l.iter().all(|s| !s.alive)) }).await,
        "SIGINT ends `cat` and therefore the session"
    );
    let err = match mgr.send_keys("cat", "x", true).await {
        Err(e) => e,
        Ok(()) => panic!("dead session must be rejected"),
    };
    assert!(err.to_string().contains("already exited"), "{err:?}");
    let tail = mgr.capture_pane("cat", Some(5)).await.unwrap();
    assert!(tail.contains(&marker), "scrollback stays readable after exit: {tail:?}");
    mgr.cleanup_all().await.unwrap();

    // Unknown / invalid ids.
    let long = "x".repeat(65);
    for bad in ["nope", "", "a:b", long.as_str()] {
        assert!(mgr.send_keys(bad, "x", true).await.is_err(), "{bad:?}");
        assert!(mgr.capture_pane(bad, None).await.is_err(), "{bad:?}");
        assert!(mgr.kill_session(bad).await.is_err(), "{bad:?}");
    }
    // Duplicate id and bad new_session arguments.
    mgr.new_session("dup", "exec sleep 500", ws.path(), &env()).await.unwrap();
    assert!(mgr.new_session("dup", "true", ws.path(), &env()).await.is_err());
    assert!(mgr.new_session("bad", "   ", ws.path(), &env()).await.is_err());
    assert!(mgr.new_session("bad", "true", Path::new("/definitely/not/here"), &env()).await.is_err());
    assert!(mgr.new_session("bad id", "true", ws.path(), &env()).await.is_err());
    // Hostile environment keys / values are quoted, never injected as shell syntax.
    let mut evil = env();
    evil.insert("X; touch /tmp/pwned".to_owned(), "1".to_owned());
    evil.insert("OK_VAR".to_owned(), "a'b\"$(touch /tmp/pwned2)`id`".to_owned());
    mgr.new_session("envq", &format!("echo {marker}-ENV; exec sleep 500"), ws.path(), &evil).await.unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(mgr.capture_pane("envq", Some(20)).await.unwrap().contains(&format!("{marker}-ENV")));
    assert!(!Path::new("/tmp/pwned").exists() && !Path::new("/tmp/pwned2").exists());
    mgr.cleanup_all().await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_send_keys_to_a_non_reading_session_must_not_wedge_the_session() {
    let _guard = proc_lock().await;
    let ws = tempfile::tempdir().unwrap();
    let mgr = builtin(1 << 16, ws.path());
    mgr.new_session("idle", "exec sleep 120", ws.path(), &env()).await.unwrap();

    // Nobody reads stdin on the other side: a payload far larger than the tty input queue
    // (~4 KiB in canonical mode) must complete or fail, but never block forever.
    let started = Instant::now();
    let outcome = tokio::time::timeout(Duration::from_secs(4), mgr.send_keys("idle", &"x".repeat(70_000), true)).await;
    assert!(
        outcome.is_ok(),
        "send_keys wedged on a 70 KiB payload for {:?}: the writer mutex stays held and every \
         later send_keys to the session queues behind it",
        started.elapsed()
    );
    assert!(started.elapsed() < Duration::from_secs(4));
    // The session is still usable afterwards.
    let after = tokio::time::timeout(Duration::from_secs(2), mgr.send_keys("idle", "", false)).await;
    assert!(after.is_ok(), "a follow-up send_keys must not queue behind the big one");
    assert!(mgr.list_sessions().await.unwrap()[0].alive);
    mgr.cleanup_all().await.unwrap();
}

// ---------------------------------------------------------------------------------------------
// Tool layer
// ---------------------------------------------------------------------------------------------

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tool_layer_blocks_read_only_context_escapes_cwd_and_clamps_arguments() {
    let _guard = proc_lock().await;
    let ws = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let mgr = Arc::new(builtin(1 << 16, ws.path()));
    let tool = MuxSessionTool::new(Arc::clone(&mgr));
    let ro = ctx_at(ws.path()).with_read_only(true);
    for args in [
        json!({"action": "new_session", "session_id": "a", "command": "true"}),
        json!({"action": "send_keys", "session_id": "a", "keys": "x"}),
        json!({"action": "kill_session", "session_id": "a"}),
    ] {
        let err = match tool.execute(args.clone(), &ro).await {
            Err(e) => e,
            Ok(out) => panic!("read-only context must refuse {args}: {out:?}"),
        };
        assert!(err.to_string().contains("read-only"), "{args}: {err}");
    }
    let ctx = ctx_at(ws.path());
    for bad in [
        json!({}),
        json!({"action": "explode"}),
        json!({"action": "new_session", "command": "true"}),
        json!({"action": "new_session", "session_id": "a", "command": "   "}),
        json!({"action": "new_session", "session_id": "a", "command": "true", "cwd": outside.path().to_string_lossy()}),
        json!({"action": "new_session", "session_id": "a", "command": "true", "cwd": "../"}),
        json!({"action": "capture_pane"}),
        json!({"action": "send_keys", "session_id": "a b", "keys": "x"}),
    ] {
        assert!(tool.execute(bad.clone(), &ctx).await.is_err(), "{bad} must be rejected");
    }
    assert!(mgr.list_sessions().await.unwrap().is_empty(), "rejected calls create nothing");
    // A valid session round-trips through the tool with clamped wait and tail arguments.
    let out = tool
        .execute(json!({"action": "new_session", "session_id": "tool", "command": "echo ready; exec sleep 120", "wait_ms": 50}), &ctx)
        .await
        .unwrap();
    assert_eq!(out.metadata.get("alive"), Some(&json!(true)));
    let started = Instant::now();
    let out: ToolOutput = tool
        .execute(json!({"action": "capture_pane", "session_id": "tool", "tail_lines": 99_999, "wait_ms": 120}), &ctx)
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(out.content.contains("ready"), "{}", out.content);
    let list = tool.execute(json!({"action": "list_sessions"}), &ctx).await.unwrap();
    assert_eq!(list.metadata.get("count"), Some(&json!(1)));
    tool.execute(json!({"action": "kill_session", "session_id": "tool"}), &ctx).await.unwrap();
    assert!(mgr.list_sessions().await.unwrap().is_empty());
    let err = match tool.execute(json!({"action": "kill_session", "session_id": "tool"}), &ctx).await {
        Err(e) => e,
        Ok(out) => panic!("double kill must fail: {out:?}"),
    };
    assert!(matches!(err, CoreError::NotFound(_)), "{err:?}");
    mgr.cleanup_all().await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn degenerate_config_is_clamped_and_sessions_still_work() {
    let _guard = proc_lock().await;
    let ws = tempfile::tempdir().unwrap();
    let marker = format!("{MARK_PREFIX}CFG-{}", nonce());
    let mgr = MuxSessionManager::new(
        MuxConfig {
            force_builtin: true,
            default_pane_lines: 0,
            default_cols: 0,
            default_rows: 0,
            max_buffer_bytes: 0,
            command_timeout_ms: 0,
            ..MuxConfig::default()
        },
        ws.path(),
    )
    .unwrap();
    mgr.new_session("tiny", &format!("echo {marker}; exec sleep 120"), ws.path(), &env()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let pane = mgr.capture_pane("tiny", None).await.unwrap();
    assert!(pane.contains(&marker), "{pane:?}");
    assert!(pane.len() <= 1024, "buffer floor is 1 KiB: {}", pane.len());
    let zero = mgr.capture_pane("tiny", Some(0)).await.unwrap();
    assert!(zero.contains(&marker));
    let huge = mgr.capture_pane("tiny", Some(usize::MAX)).await.unwrap();
    assert!(huge.contains(&marker));
    mgr.cleanup_all().await.unwrap();
    assert!(wait_until(3000, || with_marker(&marker).is_empty()).await);
}

// ---------------------------------------------------------------------------------------------
// tmux backend (only when tmux is installed)
// ---------------------------------------------------------------------------------------------

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tmux_backend_bounds_capture_kills_the_session_and_cleans_its_socket() {
    if !detect_tmux(Path::new("tmux")) {
        return;
    }
    let _guard = proc_lock().await;
    let ws = tempfile::tempdir().unwrap();
    let marker = format!("{MARK_PREFIX}TMUX-{}", nonce());
    let mgr = MuxSessionManager::new(MuxConfig::default(), ws.path()).unwrap();
    assert_eq!(mgr.backend_kind(), MuxBackendKind::Tmux, "tmux is installed, so it is preferred");
    let sock = mgr.socket_path().unwrap().to_path_buf();
    assert!(sock.as_os_str().len() <= 96, "sun_path limit: {}", sock.display());

    mgr.new_session("tflood", &format!("yes {marker}"), ws.path(), &env()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let pane = mgr.capture_pane("tflood", Some(20)).await.unwrap();
    assert_eq!(pane.lines().count(), 20, "{pane}");
    assert!(pane.contains(&marker));
    let pane = mgr.capture_pane("tflood", None).await.unwrap();
    assert!(pane.lines().count() <= 200);
    assert!(mgr.list_sessions().await.unwrap()[0].alive);
    mgr.send_keys("tflood", "C-c", false).await.unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;

    mgr.kill_session("tflood").await.unwrap();
    assert!(mgr.list_sessions().await.unwrap().is_empty());
    assert!(wait_until(3000, || with_marker(&marker).is_empty()).await, "tmux reaps the session process");
    // The last kill tears the private server and socket directory down.
    let status = std::process::Command::new("tmux").arg("-S").arg(&sock).arg("list-sessions").output();
    if let Ok(out) = status {
        assert!(!out.status.success(), "private tmux server must be gone");
    }
    assert!(!sock.exists(), "socket removed");
    assert!(mgr.send_keys("tflood", "x", true).await.is_err());
    mgr.cleanup_all().await.unwrap();
}
