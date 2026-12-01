use std::collections::BTreeMap;

use qioqio_core::{AgentId, EventId, EventPayload, ExecutorKind};
use qioqio_daemon::{DefaultSecretRedactor, OutboundRedactor, ServerFrame};
use qioqio_profiles::{NetworkPolicy, ProfileLoader};
use qioqio_sandbox::{ScopedNetProxy, ScopedNetworkPolicy};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::i18n::Locale;
use crate::interactive::controller::{
    ControllerConfig, ControllerSpawnOptions, InteractiveSessionController, SessionMetrics,
};
use crate::interactive::mode_switch::InteractionMode;
use crate::interactive::slash::{SlashCommand, SlashOutcome, execute_slash_command};
use crate::interactive::tests::{
    TempDirGuard, collect_until_idle, load_local_test_profile, write_mock_script,
};
use crate::interactive::tui_state::ChatAppState;
use crate::wiring::daemon_bridge::M10OutboundRedactor;
use crate::wiring::resolve_profiles_dir;

fn mock_turn(text: &str) -> serde_json::Value {
    json!({
        "role": "worker",
        "action": "response",
        "response": {
            "model": "mock-model",
            "content": text,
            "tool_calls": [],
            "usage": { "input_tokens": 10, "output_tokens": 5, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
            "finish_reason": "stop"
        }
    })
}

fn mock_reviewer_turn(text: &str) -> serde_json::Value {
    json!({
        "role": "reviewer",
        "action": "response",
        "response": {
            "model": "mock-model",
            "content": text,
            "tool_calls": [],
            "usage": { "input_tokens": 10, "output_tokens": 5, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
            "finish_reason": "stop"
        }
    })
}

async fn model_request_message_counts(ctrl: &InteractiveSessionController) -> Vec<usize> {
    ctrl.event_log()
        .all_events()
        .await
        .expect("all_events")
        .into_iter()
        .filter_map(|e| match e.payload {
            EventPayload::ModelRequest { message_count, .. } => Some(message_count),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn untrusted_repo_roundtrip_resets_when_not_explicit_and_locks_when_forced() {
    let ws = TempDirGuard::new("v061_untrusted_roundtrip");
    std::fs::create_dir_all(ws.path().join(".qioqio")).unwrap();
    std::fs::write(ws.path().join("CLAUDE.md"), "TRUSTED_CLAUDE_RULE_MARKER").unwrap();
    std::fs::write(
        ws.path().join(".qioqio/MEMORY.md"),
        "TRUSTED_PROJECT_MEMORY_MARKER",
    )
    .unwrap();

    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                mock_reviewer_turn("audit-reply"),
                mock_turn("dev-reply")
            ]
        }),
    );

    let mut profile = load_local_test_profile(&[]);
    profile
        .plugins
        .config
        .m07_deterministic_verifier
        .stop_verify_commands
        .clear();

    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn_with_options(
        ControllerConfig {
            profile: profile.clone(),
            workdir: ws.path().to_path_buf(),
            session_dir: Some(ws.path().join("sess_unlocked")),
            resume: None,
            initial_prompt: None,
            mock_script: Some(mock.clone()),
            run_stop_without_writes: false,
            locale: Locale::EnUs,
            qioqio_home: Some(ws.path().join("qhome")),
        },
        ControllerSpawnOptions::default(),
    )
    .await
    .expect("spawn");

    let mut state = ChatAppState::new(SessionMetrics::default());
    while let Ok(ev) = ev_rx.try_recv() {
        state.apply_controller_event(ev);
    }
    assert!(!ctrl.is_untrusted_repo());
    assert!(!state.untrusted_repo);
    assert!(!state.explicit_untrusted);

    // Switch software-dev -> code-audit
    execute_slash_command(SlashCommand::Mode(Some("code-audit".to_owned())), &ctrl)
        .await
        .expect("switch to code-audit");
    while let Ok(ev) = ev_rx.try_recv() {
        state.apply_controller_event(ev);
    }
    assert!(ctrl.is_untrusted_repo());
    assert!(!ctrl.is_explicit_untrusted_repo());
    assert!(state.untrusted_repo);
    assert!(state.profile_implied_untrusted);
    assert!(!state.explicit_untrusted);

    ctrl.submit_input("audit turn").await.expect("audit turn");
    let _ = collect_until_idle(&mut ev_rx, 10).await;
    let counts_after_audit = model_request_message_counts(&ctrl).await;
    assert_eq!(
        counts_after_audit.len(),
        1,
        "expected 1 ModelRequest in code-audit"
    );
    assert_eq!(
        crate::interactive::memory_history::load_project_memory_for_prompt(
            ws.path(),
            ctrl.is_untrusted_repo(),
        ),
        None,
        "code-audit must suppress .qioqio/MEMORY.md"
    );
    // Role instructions + M11 roster + user message (no CLAUDE.md + no MEMORY.md injections).
    assert_eq!(
        counts_after_audit[0], 3,
        "code-audit must isolate repo rules and MEMORY.md: {counts_after_audit:?}"
    );

    // Switch back code-audit -> software-dev (must NOT remain one-way locked!)
    execute_slash_command(SlashCommand::Mode(Some("software-dev".to_owned())), &ctrl)
        .await
        .expect("switch back to software-dev");
    while let Ok(ev) = ev_rx.try_recv() {
        state.apply_controller_event(ev);
    }
    assert!(!ctrl.is_untrusted_repo());
    assert!(!state.untrusted_repo);
    assert!(!state.profile_implied_untrusted);
    assert_eq!(
        crate::interactive::memory_history::load_project_memory_for_prompt(
            ws.path(),
            ctrl.is_untrusted_repo(),
        )
        .as_deref(),
        Some("TRUSTED_PROJECT_MEMORY_MARKER")
    );

    ctrl.submit_input("dev turn").await.expect("dev turn");
    let _ = collect_until_idle(&mut ev_rx, 10).await;
    let counts_after_dev = model_request_message_counts(&ctrl).await;
    assert_eq!(counts_after_dev.len(), 2);
    // Switching back restores CLAUDE.md + MEMORY.md injections in addition to prior history.
    assert!(
        counts_after_dev[1] >= counts_after_audit[0] + 3,
        "expected restored CLAUDE.md + MEMORY.md in dev turn: {counts_after_dev:?}"
    );
    ctrl.shutdown().await.expect("shutdown");

    // Explicit --untrusted-repo remains forced across code-audit -> software-dev
    let (forced_ctrl, mut forced_rx, _hitl2) = InteractiveSessionController::spawn_with_options(
        ControllerConfig {
            profile,
            workdir: ws.path().to_path_buf(),
            session_dir: Some(ws.path().join("sess_locked")),
            resume: None,
            initial_prompt: None,
            mock_script: None,
            run_stop_without_writes: true,
            locale: Locale::EnUs,
            qioqio_home: Some(ws.path().join("qhome")),
        },
        ControllerSpawnOptions {
            untrusted_repo: true,
            ..ControllerSpawnOptions::default()
        },
    )
    .await
    .expect("spawn forced");
    let mut forced_state = ChatAppState::new(SessionMetrics::default());
    execute_slash_command(SlashCommand::Mode(Some("code-audit".to_owned())), &forced_ctrl)
        .await
        .expect("forced audit");
    execute_slash_command(
        SlashCommand::Mode(Some(InteractionMode::Normal.cli_token())),
        &forced_ctrl,
    )
    .await
    .expect("forced back to normal");
    while let Ok(ev) = forced_rx.try_recv() {
        forced_state.apply_controller_event(ev);
    }
    assert!(forced_ctrl.is_untrusted_repo());
    assert!(forced_ctrl.is_explicit_untrusted_repo());
    assert!(forced_state.untrusted_repo);
    assert!(forced_state.explicit_untrusted);
    forced_ctrl.shutdown().await.expect("shutdown forced");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seed_short_secret_redacts_across_cli_and_daemon_outbound() {
    let ws = TempDirGuard::new("v061_seed_short_secret");
    let profile = load_local_test_profile(&[]);
    let (ctrl, _rx, _hitl) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("qhome")),
    })
    .await
    .expect("spawn");

    let outbound = M10OutboundRedactor::new(ctrl.secret_redactor());
    let short_tok = "t9k4z";
    let SlashOutcome::Output(_) = execute_slash_command(
        SlashCommand::Seed(format!("curl 'https://lab.local/api' -b 'sid={short_tok}'")),
        &ctrl,
    )
    .await
    .expect("/seed")
    else {
        panic!("expected Output");
    };

    assert_eq!(
        ctrl.secret_redactor().redact_str("cookie=t9k4z"),
        "cookie=[REDACTED]"
    );
    let frame = ServerFrame::ActionableAlert {
        kind: "info".to_owned(),
        message: format!("header sid={short_tok}"),
        options: vec![],
    };
    let redacted = outbound.redact_server_frame(&frame).expect("redact");
    let serialized = serde_json::to_string(&redacted).unwrap();
    assert!(!serialized.contains(short_tok), "daemon frame leaked short token: {serialized}");
    assert!(serialized.contains("[REDACTED]"));

    let dsr = DefaultSecretRedactor::new();
    dsr.register_explicit_secrets(["t9k4z", "true", "false", "null", "none"].map(str::to_owned));
    assert_eq!(
        dsr.redact_text("v=t9k4z b=true f=false n=null z=none"),
        "v=[REDACTED] b=true f=false n=null z=none"
    );

    // Env auto-guess add_literals still keeps >= 8 char guard
    ctrl.secret_redactor().add_literals(["short".to_owned()]);
    assert_eq!(ctrl.secret_redactor().redact_str("short"), "short");

    let _unused = (AgentId::from_string("a"), EventId::new(), ExecutorKind::Native, BTreeMap::<String, serde_json::Value>::new());
    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn pentest_ctf_profile_uses_scoped_whitelist_and_proxy_enforces_scope() {
    let profiles_dir = resolve_profiles_dir(None);
    let pentest = ProfileLoader::from_profiles_dir(&profiles_dir, Some("claude"), Some("pentest-ctf"), None)
        .expect("pentest-ctf load & validate");
    assert!(pentest.sandbox.network_allowed);
    assert_eq!(pentest.safety.network_mode, NetworkPolicy::ScopedWhitelist);

    let cidrs = pentest
        .safety
        .allowed_cidrs
        .iter()
        .map(|s| s.parse().expect("valid cidr"))
        .collect();
    let policy = ScopedNetworkPolicy {
        allowed_domains: pentest.safety.allowed_domains.clone(),
        allowed_cidrs: cidrs,
        allow_all: false,
        };

    let target_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind target");
    let target_port = target_listener.local_addr().unwrap().port();
    let proxy = ScopedNetProxy::start(policy).await.expect("start proxy");

    let send_connect = |host_port: &str| {
        let proxy_port = proxy.port();
        let token = proxy.token().to_owned();
        let hp = host_port.to_owned();
        async move {
            let mut s = TcpStream::connect(("127.0.0.1", proxy_port))
                .await
                .expect("connect proxy");
            let req = format!(
                "CONNECT {hp} HTTP/1.1\r\nHost: {hp}\r\nProxy-Authorization: Bearer {token}\r\n\r\n"
            );
            s.write_all(req.as_bytes()).await.unwrap();
            let mut buf = [0u8; 512];
            let n = s.read(&mut buf).await.unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        }
    };

    let ok_resp = send_connect(&format!("127.0.0.1:{target_port}")).await;
    assert!(ok_resp.starts_with("HTTP/1.1 200"), "expected 200 for localhost target: {ok_resp}");
    let meta_resp = send_connect("169.254.169.254:80").await;
    assert!(meta_resp.contains("403"), "cloud metadata must be 403: {meta_resp}");
    let oos_resp = send_connect("example.com:80").await;
    assert!(oos_resp.contains("403"), "out-of-scope domain must be 403: {oos_resp}");
}
