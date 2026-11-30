use super::*;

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
