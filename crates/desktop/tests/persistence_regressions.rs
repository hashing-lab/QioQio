#![cfg(unix)]

mod ui_harness;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use gpui_kit::TestAppContext;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

use qioqio_desktop::domain::{TimelineItem, ToastLevel};
use qioqio_desktop::infra::config::DesktopConfig;
use qioqio_desktop::infra::logging::TracingRingBuffer;
use qioqio_desktop::state::DesktopStore;
use ui_harness::UiDriver;

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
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
    for profile in ["debug", "release"] {
        let candidate = workspace_target.join(profile).join("qioqio-harness");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn workspace_profiles_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("profiles")
}

async fn read_http_body(socket: &mut tokio::net::TcpStream) -> Option<Value> {
    let mut reader = BufReader::new(socket);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).await.ok()? == 0 {
        return None;
    }
    let mut content_len = 0usize;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await.ok()?;
        if n == 0 || line == "\r\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            content_len = v.trim().parse().unwrap_or(0);
        }
    }
    let mut buf = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut buf).await.ok()?;
    }
    Some(serde_json::from_slice(&buf).unwrap_or(Value::Null))
}

fn spawn_local_openai_server(rt: &tokio::runtime::Runtime) -> (String, tokio::task::JoinHandle<()>) {
    rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            let mut turn_idx = 0u64;
            while let Ok((mut socket, _)) = listener.accept().await {
                let Some(body) = read_http_body(&mut socket).await else {
                    continue;
                };
                turn_idx += 1;
                let is_stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
                let prompt_tokens = (body.to_string().len() as u64 / 4).max(16);
                let reply = format!("REAL_LOCAL_HTTP_ACK_{turn_idx}");
                if is_stream {
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    let c1 = json!({
                        "id": format!("chatcmpl-persist-{turn_idx}"),
                        "model": "gpt-4o-mini",
                        "choices": [{"index": 0, "delta": {"role": "assistant", "content": reply}, "finish_reason": null}]
                    });
                    let c2 = json!({
                        "id": format!("chatcmpl-persist-{turn_idx}"),
                        "model": "gpt-4o-mini",
                        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": prompt_tokens, "completion_tokens": 14, "total_tokens": prompt_tokens + 14}
                    });
                    let _ = socket
                        .write_all(format!("data: {c1}\n\ndata: {c2}\n\ndata: [DONE]\n\n").as_bytes())
                        .await;
                } else {
                    let payload = json!({
                        "id": format!("chatcmpl-persist-{turn_idx}"),
                        "object": "chat.completion",
                        "model": "gpt-4o-mini",
                        "choices": [{
                            "index": 0,
                            "message": {"role": "assistant", "content": reply},
                            "finish_reason": "stop"
                        }],
                        "usage": {
                            "prompt_tokens": prompt_tokens,
                            "completion_tokens": 14,
                            "total_tokens": prompt_tokens + 14
                        }
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        payload.len(),
                        payload
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                }
                let _ = socket.shutdown().await;
            }
        });
        (format!("http://{addr}/v1"), handle)
    })
}

fn write_openai_overlay(dir: &Path) -> PathBuf {
    let overlay = dir.join("persist_overlay.toml");
    fs::write(
        &overlay,
        concat!(
            "[model]\nprovider = \"openai\"\ndefault_model = \"gpt-4o-mini\"\n\n",
            "[sandbox]\nkind = \"local\"\n\n",
            "[plugins.config.m10_safety_guard]\nredact_secrets_in_output = false\n\n",
            "[plugins.config.m05_context_hygiene]\n",
            "compaction_message_threshold = 999\n",
            "compaction_target_tokens = 120\n",
            "compaction_keep_recent = 2\n",
        ),
    )
    .expect("write overlay");
    overlay
}

fn pump_for(ui: &UiDriver, cx: &mut TestAppContext, dur: Duration) {
    let deadline = Instant::now() + dur;
    while Instant::now() < deadline {
        ui.render(cx);
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[gpui_kit::test]
fn real_desktop_lost_response_compaction_retry_and_reopen_reconciles_without_duplicates(
    cx: &mut TestAppContext,
) {
    let Some(real_harness) = find_workspace_harness_bin() else {
        eprintln!("skipping: qioqio-harness binary not built yet");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let workspace = tmp.path().join("workspace");
    let qioqio_home = tmp.path().join("qioqio_home");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&qioqio_home).unwrap();

    // Wrapper binary for `compact`: runs real `qioqio-harness compact`, logs every `--request-id`,
    // and drops stdout once whenever `drop_flag` exists (simulating lost stdout / killed worker
    // AFTER runtime already committed the CompactionCheckpoint).
    let wrapper = tmp.path().join("harness-wrapper.sh");
    let drop_flag = tmp.path().join("drop-next-stdout.flag");
    let fail_silent_flag = tmp.path().join("fail-silent-before-commit.flag");
    let calls_log = tmp.path().join("compact-calls.log");
    fs::write(
        &wrapper,
        format!(
            "#!/usr/bin/env bash\n\
             set -euo pipefail\n\
             if [[ \"${{1:-}}\" == \"compact\" ]]; then\n\
               req=\"\"\n\
               args=(\"$@\")\n\
               for ((i=0; i<${{#args[@]}}; i++)); do\n\
                 if [[ \"${{args[$i]}}\" == \"--request-id\" ]]; then\n\
                   req=\"${{args[$((i+1))]}}\"\n\
                 fi\n\
               done\n\
               printf '%s\\n' \"$req\" >> \"{}\"\n\
               if [[ -f \"{}\" ]]; then\n\
                 rm -f \"{}\"\n\
                 exit 1\n\
               fi\n\
               out=\"$(\"{}\" \"$@\")\"\n\
               if [[ -f \"{}\" ]]; then\n\
                 rm -f \"{}\"\n\
                 exit 0\n\
               fi\n\
               printf '%s\\n' \"$out\"\n\
               exit 0\n\
             fi\n\
             exec \"{}\" \"$@\"\n",
            calls_log.display(),
            fail_silent_flag.display(),
            fail_silent_flag.display(),
            real_harness.display(),
            drop_flag.display(),
            drop_flag.display(),
            real_harness.display()
        ),
    )
    .expect("write wrapper");
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();

    let ui = UiDriver::launch(cx);
    let rt = ui.store_read(cx, |s| s.runtime.clone());
    let (base_url, srv_handle) = spawn_local_openai_server(&rt);

    let db_path = tmp.path().join("desktop.db");
    let cfg_path = tmp.path().join("desktop.toml");
    DesktopConfig {
        auto_start_daemon: false,
        use_in_memory_db: false,
        default_model_id: "gpt-4o-mini".to_owned(),
        ..DesktopConfig::default()
    }
    .save(&cfg_path)
    .unwrap();

    let env_overrides = vec![
        ("QIOQIO_HARNESS_BIN".to_owned(), wrapper.to_string_lossy().into_owned()),
        ("QIOQIO_ALLOW_LOCAL_NETWORK".to_owned(), "1".to_owned()),
        ("QIOQIO_HOME".to_owned(), qioqio_home.to_string_lossy().into_owned()),
        ("OPENAI_BASE_URL".to_owned(), base_url),
        ("OPENAI_API_KEY".to_owned(), "test-local-key".to_owned()),
    ];
    ui.store_update(cx, |s| {
        *s = DesktopStore::bootstrap(
            s.runtime.clone(),
            cfg_path.clone(),
            db_path.clone(),
            false,
            TracingRingBuffer::new(),
        );
        s.disable_auto_acp_probe = true;
        s.live_turn_env_overrides = env_overrides.clone();
        s.add_project_from_path(&workspace);
    });

    let tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    let sess_log = ui.store_read(cx, |s| s.thread_session_dir(&tid).join("events.jsonl"));

    let send_turn = |cx: &mut TestAppContext, prompt: &str, expected_responses: usize| {
        ui.set_composer_text(cx, prompt);
        ui.click(cx, "cmp-send-circle");
        assert!(
            ui.wait_until(cx, Duration::from_secs(15), |s| {
                fs::read_to_string(&sess_log)
                    .unwrap_or_default()
                    .matches("\"type\":\"model_response\"")
                    .count()
                    >= expected_responses
                    && s.active_live_turn.is_none()
                    && !s.active_thread().unwrap().status.is_active_work()
            }),
            "timed out waiting for turn {expected_responses}"
        );
    };

    // Seed 3 real turns (6 active messages > default keep_recent=4 -> compactable)
    send_turn(cx, &format!("RETRY_TURN_1 {}", "alpha context ".repeat(90)), 1);
    send_turn(cx, &format!("RETRY_TURN_2 {}", "beta context ".repeat(90)), 2);
    send_turn(cx, "RETRY_TURN_3 brief status", 3);

    // 1. Arm lost stdout and trigger /compact -> runtime commits checkpoint #1, Desktop sees UnknownOutcome
    fs::write(&drop_flag, b"1").unwrap();
    ui.set_composer_text(cx, "/compact 100");
    ui.click(cx, "cmp-send-circle");
    assert!(
        ui.wait_until(cx, Duration::from_secs(12), |s| {
            s.compaction_in_flight.is_none()
                && s.toasts.iter().any(|t| t.level == ToastLevel::Error)
        }),
        "lost-response compact must surface an error toast and clear in-flight"
    );

    let ckpts_after_lost = fs::read_to_string(&sess_log)
        .unwrap()
        .matches("\"type\":\"compaction_checkpoint\"")
        .count();
    assert_eq!(ckpts_after_lost, 1, "runtime committed checkpoint #1");
    let pending_req_1 = ui.store_read(cx, |s| {
        let db_snap = s.db.load_workspace().unwrap().unwrap();
        let db_th = db_snap.threads.iter().find(|t| t.id == tid).unwrap();
        let db_cards = db_snap.timelines[&tid]
            .iter()
            .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
            .count();
        assert_eq!(db_cards, 0, "unconfirmed compact must not fabricate card yet");
        db_th.pending_compaction_request_id.clone()
    });
    let req_1 = pending_req_1.expect("pending_compaction_request_id must be retained in SQLite");

    // 2. Retry /compact in Desktop UI -> reconciles checkpoint #1 WITHOUT appending a 2nd checkpoint!
    ui.set_composer_text(cx, "/compact 100");
    ui.click(cx, "cmp-send-circle");
    assert!(
        ui.wait_until(cx, Duration::from_secs(10), |s| {
            s.compaction_in_flight.is_none()
                && s.active_timeline()
                    .iter()
                    .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
                    .count()
                    == 1
        }),
        "retry /compact must reconcile the missing card"
    );
    assert_eq!(
        fs::read_to_string(&sess_log)
            .unwrap()
            .matches("\"type\":\"compaction_checkpoint\"")
            .count(),
        1,
        "retrying /compact after lost response MUST NOT append a duplicate CompactionCheckpoint"
    );
    assert_eq!(
        ui.store_read(cx, |s| s
            .active_thread()
            .unwrap()
            .pending_compaction_request_id
            .clone()),
        None,
        "pending_compaction_request_id must clear once reconciled"
    );

    // 3. Run 3 more turns, lose stdout on compact #2, then verify reopening a fresh DesktopStore reconciles it!
    send_turn(cx, &format!("RETRY_TURN_4 {}", "gamma context ".repeat(90)), 4);
    send_turn(cx, &format!("RETRY_TURN_5 {}", "delta context ".repeat(90)), 5);
    send_turn(cx, "RETRY_TURN_6 check", 6);
    ui.store_update(cx, |s| s.toasts.clear());
    fs::write(&drop_flag, b"1").unwrap();
    ui.set_composer_text(cx, "/compact 100");
    ui.click(cx, "cmp-send-circle");
    assert!(
        ui.wait_until(cx, Duration::from_secs(12), |s| {
            s.compaction_in_flight.is_none()
                && s.toasts.iter().any(|t| t.level == ToastLevel::Error)
        }),
        "second lost-response compact must surface error"
    );
    let req_2 = ui
        .store_read(cx, |s| {
            s.active_thread()
                .unwrap()
                .pending_compaction_request_id
                .clone()
        })
        .expect("req_2 retained after second lost response");
    assert_ne!(
        req_2, req_1,
        "fresh compaction after confirmed success must generate a new request_id"
    );
    assert_eq!(
        fs::read_to_string(&sess_log)
            .unwrap()
            .matches("\"type\":\"compaction_checkpoint\"")
            .count(),
        2
    );

    // Reopen fresh DesktopStore from SQLite -> reconciles card #2 & clears pending_compaction_request_id
    let reopened = DesktopStore::bootstrap(
        rt.clone(),
        cfg_path.clone(),
        db_path.clone(),
        false,
        TracingRingBuffer::new(),
    );
    let reopened_th = reopened.threads.iter().find(|t| t.id == tid).unwrap();
    assert_eq!(
        reopened_th.pending_compaction_request_id, None,
        "reopen must reconcile committed pending compaction and clear request_id"
    );
    let reopened_cards = reopened.timelines[&tid]
        .iter()
        .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
        .count();
    assert_eq!(reopened_cards, 2, "reopen must backfill checkpoint card #2");
    assert_eq!(
        reopened.timelines[&tid]
            .iter()
            .filter(|i| matches!(i, TimelineItem::UserMessage { .. }))
            .count(),
        6,
        "all 6 original UserMessages must be preserved verbatim"
    );

    // 4. Subsequent /compact after 3 more turns: first attempt fails silently BEFORE commit
    //    (UnknownOutcome, 0 new checkpoints), then retry MUST reuse the exact same `--request-id`
    //    and commit checkpoint #3 once!
    ui.store_update(cx, |s| {
        *s = reopened;
        s.disable_auto_acp_probe = true;
        s.live_turn_env_overrides = env_overrides.clone();
    });
    send_turn(cx, &format!("RETRY_TURN_7 {}", "epsilon context ".repeat(90)), 7);
    send_turn(cx, &format!("RETRY_TURN_8 {}", "zeta context ".repeat(90)), 8);
    send_turn(cx, "RETRY_TURN_9 final", 9);

    ui.store_update(cx, |s| s.toasts.clear());
    fs::write(&fail_silent_flag, b"1").unwrap();
    ui.set_composer_text(cx, "/compact 100");
    ui.click(cx, "cmp-send-circle");
    assert!(
        ui.wait_until(cx, Duration::from_secs(12), |s| {
            s.compaction_in_flight.is_none()
                && s.toasts.iter().any(|t| t.level == ToastLevel::Error)
        }),
        "silent pre-commit failure must surface error and retain request_id"
    );
    let req_3_pending = ui
        .store_read(cx, |s| {
            s.active_thread()
                .unwrap()
                .pending_compaction_request_id
                .clone()
        })
        .expect("req_3 must be retained after silent pre-commit failure");
    assert_ne!(req_3_pending, req_1);
    assert_ne!(req_3_pending, req_2);

    ui.set_composer_text(cx, "/compact 100");
    ui.click(cx, "cmp-send-circle");
    assert!(
        ui.wait_until(cx, Duration::from_secs(12), |s| {
            s.compaction_in_flight.is_none()
                && s.active_timeline()
                    .iter()
                    .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
                    .count()
                    == 3
        }),
        "retry after pre-commit silent failure must commit card #3"
    );
    assert_eq!(
        fs::read_to_string(&sess_log)
            .unwrap()
            .matches("\"type\":\"compaction_checkpoint\"")
            .count(),
        3
    );
    let logged_reqs: Vec<String> = fs::read_to_string(&calls_log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        logged_reqs.len(),
        4,
        "expected 4 subprocess invocations (req_1, req_2, req_3 failed, req_3 retried), got {logged_reqs:?}"
    );
    assert_eq!(logged_reqs[0], req_1);
    assert_eq!(logged_reqs[1], req_2);
    assert_eq!(logged_reqs[2], req_3_pending);
    assert_eq!(
        logged_reqs[3], req_3_pending,
        "retry must forward the EXACT same pending request_id"
    );

    srv_handle.abort();
}

#[gpui_kit::test]
fn real_daemon_sqlite_fault_blocks_status_bypass_and_reconnect_replay_preserves_newer_estimate(
    cx: &mut TestAppContext,
) {
    let Some(real_harness) = find_workspace_harness_bin() else {
        eprintln!("skipping: qioqio-harness binary not built yet");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let workspace = tmp.path().join("workspace");
    let daemon_sess = tmp.path().join("daemon_sess");
    let qioqio_home = tmp.path().join("daemon_home");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&daemon_sess).unwrap();
    fs::create_dir_all(&qioqio_home).unwrap();
    let overlay = write_openai_overlay(tmp.path());
    let sock = tmp.path().join("persist-daemon.sock");
    let daemon_log = daemon_sess.join("events.jsonl");

    let ui = UiDriver::launch(cx);
    let rt = ui.store_read(cx, |s| s.runtime.clone());
    let (base_url, srv_handle) = spawn_local_openai_server(&rt);

    let _daemon_guard = ChildGuard(Some(
        Command::new(&real_harness)
            .args([
                "daemon",
                "--workdir",
                &workspace.to_string_lossy(),
                "--session-id",
                "persist-daemon-sqlite",
                "--session-dir",
                &daemon_sess.to_string_lossy(),
                "--ipc-path",
                &sock.to_string_lossy(),
                "--profiles-dir",
                &workspace_profiles_dir().to_string_lossy(),
                "--profile-overlay",
                &overlay.to_string_lossy(),
            ])
            .env("QIOQIO_ALLOW_LOCAL_NETWORK", "1")
            .env("QIOQIO_HOME", &qioqio_home)
            .env("OPENAI_BASE_URL", &base_url)
            .env("OPENAI_API_KEY", "test-daemon-key")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn qioqio-harness daemon"),
    ));

    let sock_deadline = Instant::now() + Duration::from_secs(10);
    while !sock.exists() {
        assert!(
            Instant::now() < sock_deadline,
            "timed out waiting for daemon socket {}",
            sock.display()
        );
        std::thread::sleep(Duration::from_millis(30));
    }

    let db_path = tmp.path().join("daemon-ui.db");
    let cfg_path = tmp.path().join("daemon-ui.toml");
    DesktopConfig {
        auto_start_daemon: false,
        use_in_memory_db: false,
        ..DesktopConfig::default()
    }
    .save(&cfg_path)
    .unwrap();
    ui.store_update(cx, |s| {
        *s = DesktopStore::bootstrap(
            s.runtime.clone(),
            cfg_path.clone(),
            db_path.clone(),
            false,
            TracingRingBuffer::new(),
        );
        s.disable_auto_acp_probe = true;
        s.add_project_from_path(&workspace);
    });

    let attach = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            ui.app_state.update(cx, |s, cx| {
                s.attach_discovered_session(
                    "persist-daemon-sqlite".into(),
                    sock.to_string_lossy().into_owned(),
                    cx,
                );
            });
        });
        assert!(ui.wait_until(cx, Duration::from_secs(8), |s| {
            s.active_harness_bridge.is_some()
        }));
    };
    attach(cx);

    let tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    let send = |cx: &mut TestAppContext, text: &str| {
        ui.set_composer_text(cx, text);
        ui.click(cx, "cmp-send-circle");
    };
    let turns = |n: usize| {
        fs::read_to_string(&daemon_log)
            .unwrap_or_default()
            .matches("\"type\":\"model_response\"")
            .count()
            >= n
    };
    let estimate = |cx: &mut TestAppContext| {
        ui.store_read(cx, |s| s.active_thread().unwrap().active_context_tokens_est)
    };

    // 1. Run 2 real Daemon turns -> establish pre-compaction context estimate `before`
    send(cx, &format!("DAEMON_P4_FIRST {}", "long context body ".repeat(180)));
    assert!(ui.wait_until(cx, Duration::from_secs(12), |s| {
        turns(1) && s.active_thread().unwrap().active_context_tokens_est.unwrap_or(0) > 100
    }));
    let after_one = estimate(cx);
    send(cx, "DAEMON_P4_SECOND");
    assert!(ui.wait_until(cx, Duration::from_secs(12), |s| {
        turns(2) && s.active_thread().unwrap().active_context_tokens_est > after_one
    }));
    let before = estimate(cx).expect("before estimate");

    // 2. Install SQLite trigger rejecting `context_compaction` inserts, then trigger `/compact 100`
    let conn = rusqlite::Connection::open(&db_path).expect("open db");
    conn.execute_batch(
        "CREATE TRIGGER reject_remote_card BEFORE INSERT ON timeline_items \
         WHEN NEW.payload_json LIKE '%context_compaction%' \
         BEGIN SELECT RAISE(ABORT, 'test remote projection write fault'); END;",
    )
    .expect("install trigger");

    send(cx, "/compact 100");
    assert!(
        ui.wait_until(cx, Duration::from_secs(12), |s| {
            s.compaction_in_flight.is_none()
                && s.toasts.iter().any(|t| t.level == ToastLevel::Error)
                && fs::read_to_string(&daemon_log)
                    .unwrap_or_default()
                    .matches("\"type\":\"compaction_checkpoint\"")
                    .count()
                    == 1
        }),
        "daemon compact must commit in runtime while surfacing SQLite save error in Desktop"
    );
    // Drain any subsequent StatusUpdate / CompactResult frames from the daemon
    pump_for(&ui, cx, Duration::from_millis(350));

    let (mem_est_during_fault, db_est_during_fault, db_cards_during_fault) =
        ui.store_read(cx, |s| {
            let snap = s.db.load_workspace().unwrap().unwrap();
            let db_th = snap.threads.iter().find(|t| t.id == tid).unwrap();
            let cards = snap.timelines[&tid]
                .iter()
                .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
                .count();
            (
                s.active_thread().unwrap().active_context_tokens_est,
                db_th.active_context_tokens_est,
                cards,
            )
        });
    assert_eq!(db_cards_during_fault, 0);
    assert_eq!(
        mem_est_during_fault,
        Some(before),
        "UI estimate must remain rolled back to {before} when paired card failed SQLite save"
    );
    assert_eq!(
        db_est_during_fault,
        Some(before),
        "StatusUpdate MUST NOT overwrite SQLite active_context_tokens_est without its paired card"
    );

    // 3. Drop SQLite trigger -> disconnect & re-attach -> atomic backfill of card + compacted estimate
    conn.execute_batch("DROP TRIGGER reject_remote_card;")
        .expect("drop trigger");
    cx.update(|cx| {
        ui.app_state
            .update(cx, qioqio_desktop::state::AppState::disconnect_harness_session);
    });
    assert!(ui.wait_until(cx, Duration::from_secs(8), |s| {
        s.active_harness_bridge.is_none()
            && s.toasts.iter().any(|t| t.title == "Harness Disconnected")
    }));
    attach(cx);
    assert!(
        ui.wait_until(cx, Duration::from_secs(8), |s| {
            s.active_timeline()
                .iter()
                .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
                .count()
                == 1
                && s.active_thread()
                    .unwrap()
                    .active_context_tokens_est
                    .is_some_and(|est| est < before)
        }),
        "reconnect after dropping fault must atomically backfill card and compacted estimate"
    );
    let compacted_est = estimate(cx).expect("compacted estimate");
    assert!(compacted_est < before);
    assert_eq!(
        ui.store_read(cx, |s| s
            .active_timeline()
            .iter()
            .filter(|i| matches!(i, TimelineItem::UserMessage { .. }))
            .count()),
        2,
        "both original UserMessages must survive reconnect backfill"
    );

    // 4. Run a 3rd long turn so owner active_context_tokens_est rises well above compacted_est,
    //    then disconnect & re-attach again -> historical EventDelta(CompactionCheckpoint) replay
    //    MUST preserve the newer Welcome estimate (never rewinding back to `compacted_est`)!
    send(
        cx,
        &format!("DAEMON_P5A_LONG_TURN {}", "post compaction context ".repeat(220)),
    );
    assert!(ui.wait_until(cx, Duration::from_secs(12), |s| {
        turns(3)
            && s.active_thread()
                .unwrap()
                .active_context_tokens_est
                .unwrap_or(0)
                > compacted_est + 300
    }));
    let newer_est = estimate(cx).expect("newer post-turn3 estimate");
    assert!(newer_est > compacted_est + 300);

    ui.store_update(cx, |s| s.toasts.clear());
    cx.update(|cx| {
        ui.app_state
            .update(cx, qioqio_desktop::state::AppState::disconnect_harness_session);
    });
    assert!(ui.wait_until(cx, Duration::from_secs(8), |s| {
        s.active_harness_bridge.is_none()
            && s.toasts.iter().any(|t| t.title == "Harness Disconnected")
    }));
    attach(cx);
    // Let ALL historical EventDelta catch-up frames (including old CompactionCheckpoint) finish
    pump_for(&ui, cx, Duration::from_millis(500));

    let (mem_after_replay, db_after_replay, db_cards_after_replay) = ui.store_read(cx, |s| {
        let snap = s.db.load_workspace().unwrap().unwrap();
        let db_th = snap.threads.iter().find(|t| t.id == tid).unwrap();
        let cards = snap.timelines[&tid]
            .iter()
            .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
            .count();
        (
            s.active_thread().unwrap().active_context_tokens_est,
            db_th.active_context_tokens_est,
            cards,
        )
    });
    assert_eq!(db_cards_after_replay, 1);
    assert_eq!(
        mem_after_replay,
        Some(newer_est),
        "historical EventDelta(CompactionCheckpoint) replay MUST NOT rewind UI estimate ({newer_est} -> {compacted_est})"
    );
    assert_eq!(
        db_after_replay,
        Some(newer_est),
        "historical EventDelta(CompactionCheckpoint) replay MUST NOT rewind SQLite estimate"
    );

    srv_handle.abort();
}
