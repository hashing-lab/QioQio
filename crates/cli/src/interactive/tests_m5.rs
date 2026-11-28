use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_core::EventPayload;
use qioqio_profiles::{CliOverrides, NetworkPolicy};
use qioqio_sandbox::net_proxy::{ScopedNetProxy, ScopedNetworkPolicy};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use rustyline::error::ReadlineError;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use unicode_width::UnicodeWidthStr;

use super::tests::{TempDirGuard, collect_until_idle, load_local_test_profile, write_mock_script};
use crate::i18n::Locale;
use crate::interactive::controller::{
    ControllerConfig, ControllerEvent, InteractiveSessionController, SessionMetrics,
};
use crate::interactive::distill::PendingDistillSkill;
use crate::interactive::interception::{
    InterceptionBanner, InterceptionChoice, InterceptionKind, extract_target_host,
    handle_net_interception_choice, persist_allowed_domain,
};
use crate::interactive::plain::{PlainInputDriver, PlainLineReader, run_plain_with_driver};
use crate::interactive::settings::SettingScope;
use crate::interactive::slash::{SlashCommand, execute_slash_command};
use crate::interactive::tui::{TuiAction, handle_key_event};
use crate::interactive::tui_render;
use crate::interactive::tui_state::ChatAppState;
use crate::wiring::{load_effective_profile_5layer_with, resolve_profiles_dir};

struct ScriptedPlainReader {
    responses: VecDeque<rustyline::Result<String>>,
}

impl ScriptedPlainReader {
    fn new(responses: Vec<rustyline::Result<String>>) -> Self {
        Self {
            responses: responses.into(),
        }
    }
}

impl PlainLineReader for ScriptedPlainReader {
    fn read_line(&mut self, _prompt: &str) -> rustyline::Result<String> {
        self.responses.pop_front().unwrap_or(Err(ReadlineError::Eof))
    }

    fn add_history(&mut self, _line: &str) {}
    fn clear_screen(&mut self) {}
}

async fn spawn_loopback_http_server() -> (SocketAddr, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&hits);
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            hits_bg.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await;
            let _ = s
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
                .await;
        }
    });
    (addr, hits)
}

async fn send_proxy_http_get(proxy_port: u16, token: &str, target_port: u16) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", proxy_port))
        .await
        .expect("connect proxy");
    let req = format!(
        "GET http://127.0.0.1:{target_port}/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Bearer {token}\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.expect("write proxy req");
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out).await;
    String::from_utf8_lossy(&out).into_owned()
}

fn buffer_text(backend: &TestBackend) -> String {
    let buf = backend.buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        let mut x = 0;
        while x < buf.area.width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            let w = UnicodeWidthStr::width(sym);
            x += w.max(1) as u16;
        }
        out.push('\n');
    }
    out
}

fn render_tui(state: &mut ChatAppState, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("init test terminal");
    terminal
        .draw(|f| tui_render::render(f, state))
        .expect("draw frame");
    buffer_text(terminal.backend())
}

#[test]
fn interception_extract_target_host_handles_ipv6_and_blocks_wildcards_and_metadata() {
    assert_eq!(extract_target_host("api.example.com").unwrap(), "api.example.com");
    assert_eq!(extract_target_host("API.Example.COM:443").unwrap(), "api.example.com");
    assert_eq!(extract_target_host("127.0.0.1:8080").unwrap(), "127.0.0.1");
    assert_eq!(extract_target_host("[2001:db8::1]:443").unwrap(), "2001:db8::1");
    assert_eq!(extract_target_host("2001:db8::1:443").unwrap(), "2001:db8::1");
    assert_eq!(extract_target_host("2001:db8::1").unwrap(), "2001:db8::1");

    for bad in [
        "",
        "   ",
        "*",
        "*.",
        "*.example.com",
        "http://api.example.com/path",
        "user@example.com",
        "169.254.169.254:80",
        "[fe80::1]:80",
        "fe80::1:80",
        "fd00:ec2::254:80",
        "[::ffff:169.254.169.254]:80",
        "::ffff:169.254.169.254:80",
        "metadata.google.internal:80",
    ] {
        assert!(
            extract_target_host(bad).is_err(),
            "expected extract_target_host({bad:?}) to reject fail-closed"
        );
    }
}

#[tokio::test]
async fn interception_proxy_allow_once_session_wildcard_and_metadata() {
    let (srv_addr, hits) = spawn_loopback_http_server().await;
    let proxy = ScopedNetProxy::start(ScopedNetworkPolicy {
        allowed_domains: vec!["only.allowed.local".to_owned()],
        allowed_cidrs: Vec::new(),
    })
    .await
    .expect("start proxy");
    let mut blocked_rx = proxy.subscribe_blocked();

    let r1 = send_proxy_http_get(proxy.port(), proxy.token(), srv_addr.port()).await;
    assert!(r1.starts_with("HTTP/1.1 403"), "expected initial 403, got {r1}");
    let ev1 = blocked_rx.recv().await.expect("expected BlockedNetEvent");
    assert_eq!(ev1.target, format!("127.0.0.1:{}", srv_addr.port()));

    // Wildcards and cloud metadata MUST fail closed without mutating proxy
    assert!(
        handle_net_interception_choice(&proxy, "*", InterceptionChoice::AllowSession)
            .await
            .is_err()
    );
    assert!(
        handle_net_interception_choice(&proxy, "fe80::1:80", InterceptionChoice::AllowSession)
            .await
            .is_err()
    );
    assert!(
        handle_net_interception_choice(&proxy, "169.254.169.254:80", InterceptionChoice::AllowOnce)
            .await
            .is_err()
    );

    // [1] Allow once -> 1 request succeeds, 2nd returns 403
    let host = handle_net_interception_choice(&proxy, &ev1.target, InterceptionChoice::AllowOnce)
        .await
        .expect("allow once");
    assert_eq!(host, "127.0.0.1");
    let r2 = send_proxy_http_get(proxy.port(), proxy.token(), srv_addr.port()).await;
    assert!(r2.starts_with("HTTP/1.1 200"), "expected 200 after AllowOnce, got {r2}");
    let r3 = send_proxy_http_get(proxy.port(), proxy.token(), srv_addr.port()).await;
    assert!(r3.starts_with("HTTP/1.1 403"), "expected 403 after AllowOnce consumed, got {r3}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // [2] Allow session -> multiple requests succeed
    handle_net_interception_choice(&proxy, &ev1.target, InterceptionChoice::AllowSession)
        .await
        .expect("allow session");
    for _ in 0..2 {
        let ok = send_proxy_http_get(proxy.port(), proxy.token(), srv_addr.port()).await;
        assert!(ok.starts_with("HTTP/1.1 200"), "expected 200 after AllowSession, got {ok}");
    }
    assert_eq!(hits.load(Ordering::SeqCst), 3);
}

#[test]
fn persist_allowed_domain_preserves_scenario_domains_across_5_layers() {
    let dir = TempDirGuard::new("persist_domain");
    let home = dir.path().join("qioqio_home");
    let workdir = dir.path().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workdir).unwrap();

    // Project scope writes <workdir>/.qioqio/profile.toml using $append and deduplicates
    let p1 = persist_allowed_domain(&home, &workdir, SettingScope::Session, true, "api.ctf.local:8443")
        .expect("persist project domain")
        .expect("project path");
    assert!(p1.ends_with(".qioqio/profile.toml"));
    let _ = persist_allowed_domain(&home, &workdir, SettingScope::Project, true, "api.ctf.local")
        .expect("dedup project domain");

    // 5-layer load over pentest-ctf keeps Scenario's ["localhost", "*.ctf.local"] + appends "api.ctf.local"
    let profiles_dir = resolve_profiles_dir(None);
    let (loaded, _) = load_effective_profile_5layer_with(
        &profiles_dir,
        &workdir,
        None,
        Some("pentest-ctf"),
        &[],
        Some(&CliOverrides::default()),
        Some(&home),
        None,
        None,
        false,
    )
    .expect("load 5-layer profile");
    assert!(loaded.profile.safety.allowed_domains.contains(&"localhost".to_owned()));
    assert!(loaded.profile.safety.allowed_domains.contains(&"*.ctf.local".to_owned()));
    assert_eq!(
        loaded
            .profile
            .safety
            .allowed_domains
            .iter()
            .filter(|d| d.as_str() == "api.ctf.local")
            .count(),
        1
    );

    // User scope writes $QIOQIO_HOME/config.toml only when persist_user_config == true
    assert!(
        persist_allowed_domain(&home, &workdir, SettingScope::User, false, "user.local")
            .unwrap()
            .is_none()
    );
    let u_path = persist_allowed_domain(&home, &workdir, SettingScope::User, true, "user.local")
        .unwrap()
        .expect("user config path");
    assert_eq!(u_path, home.join("config.toml"));
    assert!(std::fs::read_to_string(&u_path).unwrap().contains("user.local"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn controller_scoped_proxy_interception_allows_retry_and_preserves_home_block() {
    let dir = TempDirGuard::new("ctrl_net_intercept");
    let home = dir.path().join("qioqio_home");
    let workdir = dir.path().join("ws");
    let session_dir = dir.path().join("sess");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workdir).unwrap();

    let (srv_addr, hits) = spawn_loopback_http_server().await;
    let url = format!("http://127.0.0.1:{}/ping", srv_addr.port());
    let fetch_cmd = format!(
        "python3 -c \"import urllib.request; print(urllib.request.urlopen('{url}').read().decode())\""
    );
    let script_path = write_mock_script(
        dir.path(),
        "mock_net.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "content": "probing target",
                        "finish_reason": "tool_calls",
                        "tool_calls": [{
                            "call_id": "c1",
                            "name": "bash_pty",
                            "arguments": { "command": fetch_cmd }
                        }]
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": { "content": "blocked first", "finish_reason": "stop" }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "content": "retrying target",
                        "finish_reason": "tool_calls",
                        "tool_calls": [{
                            "call_id": "c2",
                            "name": "bash_pty",
                            "arguments": { "command": fetch_cmd }
                        }]
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": { "content": "allowed second", "finish_reason": "stop" }
                }
            ]
        }),
    );

    let mut profile = load_local_test_profile(&[]);
    profile.sandbox.network_allowed = true;
    profile.safety.network_mode = NetworkPolicy::ScopedWhitelist;
    profile.safety.allowed_domains = vec!["authorized.local".to_owned()];
    profile.plugins.config.m07_deterministic_verifier.stop_verify_commands.clear();
    profile.plugins.config.m10_safety_guard.require_hitl_for_high_risk = false;

    let (ctrl, mut ev_rx, _hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: workdir.clone(),
        session_dir: Some(session_dir),
        resume: None,
        initial_prompt: None,
        mock_script: Some(script_path),
        run_stop_without_writes: false,
        locale: Locale::EnUs,
        qioqio_home: Some(home),
    })
    .await
    .expect("spawn controller");

    // Turn 1: blocked by ScopedNetProxy -> emits InterceptionRequested banner
    ctrl.submit_input("fetch ping").await.unwrap();
    let evs1 = collect_until_idle(&mut ev_rx, 15).await;
    let banner = evs1
        .iter()
        .find_map(|ev| match ev {
            ControllerEvent::InterceptionRequested(b)
                if b.kind == InterceptionKind::ScopedNetProxy =>
            {
                Some(b.clone())
            }
            _ => None,
        })
        .expect("expected ScopedNetProxy InterceptionRequested");
    assert!(banner.target.contains("127.0.0.1"), "unexpected target: {}", banner.target);
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // Resolve [2] Allow in session/config
    let msg = ctrl
        .resolve_interception(banner, InterceptionChoice::AllowSession)
        .await
        .expect("resolve AllowSession");
    assert!(msg.contains("127.0.0.1"), "unexpected resolution msg: {msg}");

    // Turn 2: retries the same proxy call -> hits loopback server!
    ctrl.submit_input("retry fetch").await.unwrap();
    let _evs2 = collect_until_idle(&mut ev_rx, 15).await;
    assert!(hits.load(Ordering::SeqCst) >= 1, "expected Turn 2 to reach loopback server");

    // Audit HookDecision events recorded
    let all_events = ctrl.event_log().all_events().await.unwrap();
    let proxy_decisions: Vec<&str> = all_events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::HookDecision {
                plugin_id, decision, ..
            } if plugin_id == "scoped_net_proxy" => Some(decision.as_str()),
            _ => None,
        })
        .collect();
    assert!(proxy_decisions.contains(&"block"));
    assert!(proxy_decisions.contains(&"allow_session"));

    // $HOME isolation check: resolving M10Policy never relaxes M10 / os_sandbox
    let m10_ack = ctrl
        .resolve_interception(
            InterceptionBanner::from_m10_block("m10_safety_guard", "denied path ~/.claude"),
            InterceptionChoice::AllowSession,
        )
        .await
        .expect("m10 resolve");
    assert!(m10_ack.contains("remains active") || m10_ack.contains("保持生效"));

    ctrl.shutdown().await.unwrap();
}

#[test]
fn tui_interception_banner_and_distill_modal_render_and_keys() {
    let mut state = ChatAppState::new(SessionMetrics::default());

    // 1. ScopedNetProxy banner
    state.push_net_interception_banner("api.blocked.test", "domain not in allowlist");
    let frame1 = render_tui(&mut state, 120, 35);
    assert!(frame1.contains("api.blocked.test"), "frame:\n{frame1}");
    assert!(frame1.contains("[1]") && frame1.contains("[2]") && frame1.contains("[3]"));

    // Invalid key '9', Esc, duplicate Esc must not panic
    let _ = handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('9'), KeyModifiers::NONE));
    let a_esc = handle_key_event(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(a_esc, TuiAction::Redraw);
    assert!(state.pending_interception.is_none());
    let _ = handle_key_event(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    // Empty composer '2' resolves interception; non-empty composer types normally
    state.push_net_interception_banner("api.test.local:443", "blocked");
    state.take_input();
    let action_2 = handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
    assert!(matches!(
        action_2,
        TuiAction::ResolveInterception {
            choice: InterceptionChoice::AllowSession,
            ..
        }
    ));

    state.push_net_interception_banner("api.test.local:443", "blocked");
    state.insert_str("hello ");
    let action_typed =
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE));
    assert_eq!(action_typed, TuiAction::Redraw);
    assert_eq!(state.input, "hello 1");
    assert!(state.pending_interception.is_some());
    state.pending_interception = None;
    state.take_input();

    // 2. M10Policy banner
    state.push_m10_interception_banner("bash_pty", "high-risk operation blocked by M10");
    let frame2 = render_tui(&mut state, 120, 35);
    assert!(frame2.contains("M10") && frame2.contains("bash_pty"), "frame:\n{frame2}");

    // 3. /distill preview modal + Enter/Esc
    state.pending_interception = None;
    let pending = PendingDistillSkill {
        skill_name: "fix-build".to_owned(),
        target_path: "ws/.agents/skills/fix-build/SKILL.md".into(),
        already_exists: true,
        markdown: "---\nname: fix-build\ndescription: demo\n---\n\n## When to Use\n- Demo\n"
            .to_owned(),
    };
    state.preview_distill_skill(pending.clone());
    let frame3 = render_tui(&mut state, 120, 35);
    assert!(frame3.contains("Distill") && frame3.contains("When to Use"), "frame:\n{frame3}");
    assert!(frame3.contains("overwritten"), "expected overwrite warning:\n{frame3}");

    assert_eq!(
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        TuiAction::Redraw
    );
    assert!(state.pending_distill.is_none());

    state.preview_distill_skill(pending);
    assert!(matches!(
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        TuiAction::ConfirmDistill(_)
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_repl_scoped_proxy_prompt_allows_turn2_retry_and_m10_nonblocking() {
    let dir = TempDirGuard::new("plain_net_intercept");
    let home = dir.path().join("qioqio_home");
    let workdir = dir.path().join("ws");
    let session_dir = dir.path().join("sess");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workdir).unwrap();

    let (srv_addr, hits) = spawn_loopback_http_server().await;
    let url = format!("http://127.0.0.1:{}/ping", srv_addr.port());
    let fetch_cmd = format!(
        "python3 -c \"import urllib.request; print(urllib.request.urlopen('{url}').read().decode())\""
    );
    let script_path = write_mock_script(
        dir.path(),
        "mock_plain_net.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "content": "probing",
                        "finish_reason": "tool_calls",
                        "tool_calls": [{
                            "call_id": "pn1",
                            "name": "bash_pty",
                            "arguments": { "command": fetch_cmd }
                        }]
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": { "content": "blocked first", "finish_reason": "stop" }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "content": "retrying",
                        "finish_reason": "tool_calls",
                        "tool_calls": [{
                            "call_id": "pn2",
                            "name": "bash_pty",
                            "arguments": { "command": fetch_cmd }
                        }]
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": { "content": "allowed second", "finish_reason": "stop" }
                }
            ]
        }),
    );

    let mut profile = load_local_test_profile(&[]);
    profile.sandbox.network_allowed = true;
    profile.safety.network_mode = NetworkPolicy::ScopedWhitelist;
    profile.safety.allowed_domains = vec!["authorized.local".to_owned()];
    profile.plugins.config.m07_deterministic_verifier.stop_verify_commands.clear();
    profile.plugins.config.m10_safety_guard.require_hitl_for_high_risk = false;

    let (ctrl, ev_rx, hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: workdir.clone(),
        session_dir: Some(session_dir),
        resume: None,
        initial_prompt: None,
        mock_script: Some(script_path),
        run_stop_without_writes: false,
        locale: Locale::EnUs,
        qioqio_home: Some(home),
    })
    .await
    .expect("spawn controller");

    let driver = PlainInputDriver::from_reader(Box::new(ScriptedPlainReader::new(vec![
        Ok("fetch ping".to_owned()),
        Ok("2".to_owned()),
        Ok("retry fetch".to_owned()),
        Ok("/quit".to_owned()),
    ])));
    run_plain_with_driver(ctrl, ev_rx, hitl_rx, driver, None, false)
        .await
        .expect("run_plain_with_driver");

    assert!(hits.load(Ordering::SeqCst) >= 1, "expected plain [2] allow to enable Turn 2 hit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_repl_m10_interception_is_nonblocking_on_quit() {
    let dir = TempDirGuard::new("plain_m10_nonblock");
    let home = dir.path().join("qioqio_home");
    let workdir = dir.path().join("ws");
    let session_dir = dir.path().join("sess");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workdir).unwrap();

    let mut profile = load_local_test_profile(&[]);
    profile.plugins.config.m07_deterministic_verifier.stop_verify_commands.clear();
    let (ctrl, _ev_rx, hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir,
        session_dir: Some(session_dir),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: false,
        locale: Locale::EnUs,
        qioqio_home: Some(home),
    })
    .await
    .expect("spawn controller");

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tx.send(ControllerEvent::InterceptionRequested(
        InterceptionBanner::from_m10_block("m10_safety_guard", "denied path ~/.ssh"),
    ))
    .unwrap();
    let driver = PlainInputDriver::from_reader(Box::new(ScriptedPlainReader::new(vec![
        Ok("/quit".to_owned()),
    ])));
    run_plain_with_driver(ctrl, rx, hitl_rx, driver, None, false)
        .await
        .expect("M10 banner must never block /quit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_turn1_bang_allow_session_applies_to_subsequent_bang_and_turn1() {
    let dir = TempDirGuard::new("pre_turn1_bang_allow");
    let home = dir.path().join("qioqio_home");
    let workdir = dir.path().join("ws");
    let session_dir = dir.path().join("sess");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workdir).unwrap();

    let (srv_addr, hits) = spawn_loopback_http_server().await;
    let url = format!("http://127.0.0.1:{}/ping", srv_addr.port());
    let py_fetch = format!(
        "python3 -c \"import urllib.request; print(urllib.request.urlopen('{url}').read().decode())\""
    );
    let script_path = write_mock_script(
        dir.path(),
        "mock_pre_turn1_bang.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "content": "running turn 1 fetch",
                        "finish_reason": "tool_calls",
                        "tool_calls": [{
                            "call_id": "t1c1",
                            "name": "bash_pty",
                            "arguments": { "command": py_fetch }
                        }]
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": { "content": "turn 1 done", "finish_reason": "stop" }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "content": "running post-new fetch",
                        "finish_reason": "tool_calls",
                        "tool_calls": [{
                            "call_id": "t2c1",
                            "name": "bash_pty",
                            "arguments": { "command": py_fetch }
                        }]
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": { "content": "post-new done", "finish_reason": "stop" }
                }
            ]
        }),
    );

    let mut profile = load_local_test_profile(&[]);
    profile.sandbox.network_allowed = true;
    profile.safety.network_mode = NetworkPolicy::ScopedWhitelist;
    profile.safety.allowed_domains = vec!["authorized.local".to_owned()];
    profile.plugins.config.m07_deterministic_verifier.stop_verify_commands.clear();
    profile.plugins.config.m10_safety_guard.require_hitl_for_high_risk = false;

    let (ctrl, mut ev_rx, _hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: workdir.clone(),
        session_dir: Some(session_dir),
        resume: None,
        initial_prompt: None,
        mock_script: Some(script_path),
        run_stop_without_writes: false,
        locale: Locale::EnUs,
        qioqio_home: Some(home),
    })
    .await
    .expect("spawn controller");

    // 1. Pre-Turn-1 !<cmd> hits ScopedNetProxy block -> emits banner
    ctrl.submit_input(format!("!{py_fetch}")).await.unwrap();
    let evs_bang1 = collect_until_idle(&mut ev_rx, 15).await;
    let banner = evs_bang1
        .iter()
        .find_map(|ev| match ev {
            ControllerEvent::InterceptionRequested(b)
                if b.kind == InterceptionKind::ScopedNetProxy =>
            {
                Some(b.clone())
            }
            _ => None,
        })
        .expect("expected pre-Turn-1 ScopedNetProxy InterceptionRequested");
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // 2. [2] AllowSession before Turn 1
    let ack = ctrl
        .resolve_interception(banner, InterceptionChoice::AllowSession)
        .await
        .expect("resolve AllowSession pre-Turn-1");
    assert!(ack.contains("127.0.0.1"), "unexpected ack: {ack}");

    // 3. Subsequent pre-Turn-1 !<cmd> succeeds immediately without re-blocking
    ctrl.submit_input(format!("!{py_fetch}")).await.unwrap();
    let evs_bang2 = collect_until_idle(&mut ev_rx, 15).await;
    assert!(
        !evs_bang2
            .iter()
            .any(|ev| matches!(ev, ControllerEvent::InterceptionRequested(_))),
        "unexpected re-block on 2nd !<cmd>: {evs_bang2:?}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1, "expected 2nd !<cmd> to reach loopback server");

    // 4. Turn 1 bash_pty also uses rebuilt sandbox with updated allowed_domains
    ctrl.submit_input("turn 1 fetch").await.unwrap();
    let evs_turn1 = collect_until_idle(&mut ev_rx, 15).await;
    assert!(
        !evs_turn1
            .iter()
            .any(|ev| matches!(ev, ControllerEvent::InterceptionRequested(_))),
        "unexpected re-block on Turn 1: {evs_turn1:?}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 2, "expected Turn 1 bash_pty to reach loopback server");

    // 5. /new session preserves mid-session allowed_domains in rebuilt sandbox handles
    execute_slash_command(SlashCommand::New, &ctrl)
        .await
        .expect("/new session");
    ctrl.submit_input("post-new fetch").await.unwrap();
    let evs_new = collect_until_idle(&mut ev_rx, 15).await;
    assert!(
        !evs_new
            .iter()
            .any(|ev| matches!(ev, ControllerEvent::InterceptionRequested(_))),
        "unexpected re-block after /new: {evs_new:?}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 3, "expected post-/new bash_pty to reach loopback server");

    ctrl.shutdown().await.unwrap();
}
