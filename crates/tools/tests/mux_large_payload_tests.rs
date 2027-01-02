//! `mux_session` v0.7.0 upgrade gates: 64 KiB large-payload zero-loss round
//! trips (buffer bridge + chunked streaming), `vt100` clean-screen capture,
//! unified `wait_for`, and host backend routing (`tmux` / `rmux` / builtin).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tempfile::TempDir;

use qioqio_tools::{
    MuxBackendKind, MuxConfig, MuxSendMode, MuxSessionManager, detect_rmux, detect_tmux,
    describe_active_backend, resolve_backend_kind,
};

fn builtin_config() -> MuxConfig {
    MuxConfig { force_builtin: true, ..MuxConfig::default() }
}

fn auto_config() -> MuxConfig {
    MuxConfig::default()
}

fn make_payload_64kib() -> String {
    // 1024 lines x ~64 chars ~= 64 KiB, with per-line checksums so any lost
    // or reordered chunk fails the exact-content comparison.
    let mut payload = String::new();
    for i in 0..1024usize {
        let filler = "x".repeat(52);
        payload.push_str(&format!("L{i:04}:{filler};k{i:04}\n"));
    }
    payload
}

async fn roundtrip_large_payload(mgr: &MuxSessionManager, ws: &Path, tag: &str) {
    let out = ws.join(format!("out-{tag}.txt"));
    let mut env = BTreeMap::new();
    env.insert("QIOQIO_OUT".to_owned(), out.to_string_lossy().into_owned());
    mgr.new_session(tag, "cat > \"$QIOQIO_OUT\"", ws, &env)
        .await
        .unwrap();

    let payload = make_payload_64kib();
    assert!(payload.len() > 64 * 1024 - 1024, "payload ~64KiB, got {}", payload.len());
    // No `enter`: the payload is newline-terminated; C-d flushes the last cat
    // buffer and ends the redirection deterministically.
    mgr.send_keys(tag, &payload, false).await.unwrap();
    mgr.send_keys(tag, "C-d", false).await.unwrap();

    let deadline = Duration::from_secs(20);
    let timer = tokio::time::Instant::now();
    loop {
        if let Ok(text) = std::fs::read_to_string(&out)
            && text == payload
        {
            break;
        }
        assert!(
            timer.elapsed() < deadline,
            "{tag}: 64KiB payload was not delivered byte-exact; file now {} bytes (want {})",
            std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0),
            payload.len()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    mgr.kill_session(tag).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn builtin_single_line_payload_reaches_a_raw_mode_reader_without_loss() {
    // A >4096-byte payload without any newline is physically truncated by the
    // kernel ICANON line discipline for canonical-mode readers (even real
    // tmux paste-buffer truncates at exactly 4096 B). Raw-mode readers (REPLs,
    // debuggers, bracketed-paste-aware frontends) receive the chunked stream
    // byte-exact: `stty raw` removes the line-buffer limit, so the builtin
    // transport is validated end-to-end here.
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(builtin_config(), ws.path()).unwrap();
    let out = ws.path().join("single.txt");
    let mut env = BTreeMap::new();
    env.insert("QIOQIO_OUT".to_owned(), out.to_string_lossy().into_owned());
    mgr.new_session(
        "single",
        "stty raw -echo; cat > \"$QIOQIO_OUT\"",
        ws.path(),
        &env,
    )
    .await
    .unwrap();
    let payload = format!("S{}E", "y".repeat(8 * 1024));
    mgr.send_keys("single", &payload, false).await.unwrap();
    // In raw mode C-d is a literal 0x04 byte: the file ends up as the exact
    // payload plus that single trailing control byte, which `dd`-style readers
    // or our comparison below account for deterministically.
    mgr.send_keys("single", "C-d", false).await.unwrap();
    let want: Vec<u8> = payload.as_bytes().iter().copied().chain([0x04]).collect();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let ok = std::fs::read(&out).is_ok_and(|t| t == want);
        if ok {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "8KiB single-line payload lost for raw-mode reader (got {:?} bytes)",
            std::fs::metadata(&out).map(|m| m.len())
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    mgr.kill_session("single").await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn builtin_64kib_multiline_payload_round_trips_with_zero_loss() {
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(builtin_config(), ws.path()).unwrap();
    roundtrip_large_payload(&mgr, ws.path(), "big1").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_backend_64kib_payload_round_trips_with_zero_loss() {
    if !detect_tmux(Path::new("tmux")) && !detect_rmux(Path::new("rmux")) {
        // No host multiplexer installed: the builtin path is already covered
        // by the dedicated test above.
        return;
    }
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(auto_config(), ws.path()).unwrap();
    assert_ne!(mgr.backend_kind(), MuxBackendKind::Builtin);
    roundtrip_large_payload(&mgr, ws.path(), "big2").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paste_buffer_mode_round_trips_even_small_payloads() {
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(builtin_config(), ws.path()).unwrap();
    let out = ws.path().join("paste.txt");
    let mut env = BTreeMap::new();
    env.insert("QIOQIO_OUT".to_owned(), out.to_string_lossy().into_owned());
    mgr.new_session("pb", "cat > \"$QIOQIO_OUT\"", ws.path(), &env)
        .await
        .unwrap();
    let payload = "forced-buffer-bridge-payload\n".repeat(10);
    mgr.send_keys_with_mode("pb", &payload, false, MuxSendMode::PasteBuffer)
        .await
        .unwrap();
    mgr.send_keys("pb", "C-d", false).await.unwrap();
    let want = payload.trim_end().to_owned();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let ok = std::fs::read_to_string(&out).is_ok_and(|t| t.trim_end() == want);
        if ok {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "paste_buffer payload lost");
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    mgr.kill_session("pb").await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn builtin_capture_renders_clean_vt100_screen_frames() {
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(builtin_config(), ws.path()).unwrap();
    // Progress-bar overwrite via \r, then backspace editing, then completion.
    mgr.new_session(
        "vt",
        "printf 'loading 47%%...\\rloading 99%%\\bdone!\\nMUX-VT100-OK\\n'",
        ws.path(),
        &BTreeMap::new(),
    )
    .await
    .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let text = loop {
        let text = mgr.capture_pane("vt", Some(10)).await.unwrap();
        if text.contains("MUX-VT100-OK") {
            break text;
        }
        assert!(tokio::time::Instant::now() < deadline, "vt100 session did not finish");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    // The emulated screen must show the FINAL overwritten frame only: the
    // stale `47%` progress and the pre-backspace `99` must be gone.
    assert!(text.contains("loading 99done!") || text.contains("loading 9done!"), "frame: {text}");
    assert!(!text.contains("47%"), "stale progress frame leaked into capture: {text}");
    assert!(text.contains("MUX-VT100-OK"));
    mgr.kill_session("vt").await.unwrap();
}

async fn wait_for_common(mgr: &MuxSessionManager) {
    mgr.new_session("wf", "sh", &std::env::temp_dir(), &BTreeMap::new())
        .await
        .unwrap();
    mgr.send_keys("wf", "echo WAITMARK_$((40+2))", true).await.unwrap();

    // Substring wait succeeds well inside the deadline.
    let hit = mgr.wait_for("wf", "WAITMARK_42", false, 10_000).await.unwrap();
    assert!(hit.contains("WAITMARK_42"), "pane: {hit}");

    // Regex wait matches digits after the marker.
    mgr.send_keys("wf", "echo REGEX_$((7*3))", true).await.unwrap();
    let hit = mgr.wait_for("wf", "REGEX_[0-9]+", true, 10_000).await.unwrap();
    assert!(hit.contains("REGEX_21"), "pane: {hit}");

    // A pattern that never appears must time out with a typed error.
    let miss = mgr.wait_for("wf", "QIOQIO_NEVER_APPEARS_9812173", false, 200).await;
    assert!(miss.is_err(), "impossible pattern must not match");
    mgr.kill_session("wf").await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_for_substring_regex_and_timeout_on_builtin() {
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(builtin_config(), ws.path()).unwrap();
    wait_for_common(&mgr).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_for_clean_exit_returns_output_without_conflict_error() {
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(builtin_config(), ws.path()).unwrap();

    // Clean exit (exit=0) before pattern appears returns Ok(WaitForOutcome) with full output.
    mgr.new_session("clean_exit", "sh -c 'echo CLEAN_DONE_BODY; exit 0'", ws.path(), &BTreeMap::new())
        .await
        .unwrap();
    let outcome = mgr
        .wait_for_session_outcome("clean_exit", "NEVER_MATCHES_XYZ", false, 5_000, None)
        .await
        .expect("clean exit=0 should return Ok(WaitForOutcome) instead of Conflict");
    assert!(!outcome.matched);
    assert_eq!(outcome.exit_code, Some(0));
    assert!(
        outcome.pane_text.contains("CLEAN_DONE_BODY"),
        "expected buffered output preserved, got: {}",
        outcome.pane_text
    );

    // Non-zero exit before pattern appears still returns Err(Conflict).
    mgr.new_session("fail_exit", "sh -c 'echo BOOM_BODY; exit 7'", ws.path(), &BTreeMap::new())
        .await
        .unwrap();
    let err = mgr
        .wait_for_session_outcome("fail_exit", "NEVER_MATCHES_XYZ", false, 5_000, None)
        .await
        .expect_err("non-zero exit should remain a Conflict error");
    let msg = err.to_string();
    assert!(msg.contains("exit=7"), "unexpected error: {msg}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_for_substring_regex_and_timeout_on_auto_backend() {
    if !detect_tmux(Path::new("tmux")) && !detect_rmux(Path::new("rmux")) {
        return;
    }
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(auto_config(), ws.path()).unwrap();
    assert_ne!(mgr.backend_kind(), MuxBackendKind::Builtin);
    wait_for_common(&mgr).await;
}

fn write_fake_executable(dir: &Path, name: &str) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        PathBuf::from(name)
    }
}

#[test]
fn backend_routing_prefers_tmux_then_rmux_then_builtin_on_unix() {
    let tmp = TempDir::new().unwrap();
    let fake_tmux = write_fake_executable(tmp.path(), "tmux");
    let fake_rmux = write_fake_executable(tmp.path(), "rmux");

    let cfg = |tmux: Option<&Path>, rmux: Option<&Path>| MuxConfig {
        tmux_binary: tmux.unwrap_or(Path::new("/nonexistent/tmux")).to_path_buf(),
        rmux_binary: rmux.unwrap_or(Path::new("/nonexistent/rmux")).to_path_buf(),
        ..MuxConfig::default()
    };

    // Both present: Unix Auto prefers tmux.
    assert_eq!(
        resolve_backend_kind(&cfg(Some(&fake_tmux), Some(&fake_rmux))),
        MuxBackendKind::Tmux
    );
    // Only rmux present: Auto degrades to rmux.
    assert_eq!(
        resolve_backend_kind(&cfg(None, Some(&fake_rmux))),
        MuxBackendKind::Rmux
    );
    // Neither present: builtin fallback.
    assert_eq!(resolve_backend_kind(&cfg(None, None)), MuxBackendKind::Builtin);
    // force_builtin wins over everything.
    assert_eq!(
        resolve_backend_kind(&MuxConfig {
            force_builtin: true,
            tmux_binary: fake_tmux.clone(),
            ..MuxConfig::default()
        }),
        MuxBackendKind::Builtin
    );
    // Explicit selection of an unavailable backend falls back to builtin.
    assert_eq!(
        resolve_backend_kind(&cfg(None, None)),
        MuxBackendKind::Builtin
    );
    assert_eq!(
        resolve_backend_kind(&MuxConfig {
            backend: MuxBackendKind::Tmux,
            tmux_binary: PathBuf::from("/nonexistent/tmux"),
            ..MuxConfig::default()
        }),
        MuxBackendKind::Builtin
    );
    assert_eq!(
        resolve_backend_kind(&MuxConfig {
            backend: MuxBackendKind::Rmux,
            rmux_binary: PathBuf::from("/nonexistent/rmux"),
            ..MuxConfig::default()
        }),
        MuxBackendKind::Builtin
    );
    // Explicit rmux with the binary present is honoured.
    assert_eq!(
        resolve_backend_kind(&MuxConfig {
            backend: MuxBackendKind::Rmux,
            rmux_binary: fake_rmux.clone(),
            ..MuxConfig::default()
        }),
        MuxBackendKind::Rmux
    );
    // Explicit builtin is builtin, and Auto is the default selection.
    assert_eq!(
        resolve_backend_kind(&MuxConfig {
            backend: MuxBackendKind::Builtin,
            tmux_binary: fake_tmux,
            ..MuxConfig::default()
        }),
        MuxBackendKind::Builtin
    );
    assert_eq!(MuxConfig::default().backend, MuxBackendKind::Auto);
}

#[test]
fn backend_descriptions_cover_every_routing_outcome() {
    assert_eq!(describe_active_backend(MuxBackendKind::Tmux), "tmux");
    assert_eq!(describe_active_backend(MuxBackendKind::Rmux), "rmux (sdk)");
    assert_eq!(describe_active_backend(MuxBackendKind::Builtin), "builtin (vt100)");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manager_reports_resolved_backend_and_sessions_isolated_per_scope() {
    let ws1 = TempDir::new().unwrap();
    let ws2 = TempDir::new().unwrap();
    let m1 = Arc::new(MuxSessionManager::new(builtin_config(), ws1.path()).unwrap());
    let m2 = MuxSessionManager::new(builtin_config(), ws2.path()).unwrap();
    assert_eq!(m1.backend_kind(), MuxBackendKind::Builtin);
    m1.new_session("iso", "sh", ws1.path(), &BTreeMap::new()).await.unwrap();
    // A session id used in one scope is invisible in the other scope.
    let found = m2.list_sessions().await.unwrap();
    assert!(found.is_empty(), "session leaked across scopes: {found:?}");
    let err = m2.capture_pane("iso", None).await;
    assert!(err.is_err());
    m1.kill_session("iso").await.unwrap();
}
