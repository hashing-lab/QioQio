#[path = "common/mod.rs"]
mod common;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{EventId, EventLog, SessionId, SessionStatus};
use qioqio_daemon::{
    AttachOptions, AttachTarget, BackendNotification, ClientFrame, DaemonError, DaemonHostConfig,
    DaemonResult, DaemonRunOptions, DaemonSessionBackend, IpcEndpoint, PendingHitlItem, ServerFrame,
    SessionCapability, attach_session, detach_session, resolve_unix_socket_path, start_daemon,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use common::{HarnessCmd, TestDir, profiles_dir, read_events_jsonl};

struct CapturedHttpRequest {
    path: String,
    body: Value,
}

async fn read_http_request(socket: &mut tokio::net::TcpStream) -> Option<(String, Value)> {
    let mut reader = BufReader::new(socket);
    let mut request_line = String::new();
    let n = reader.read_line(&mut request_line).await.ok()?;
    if n == 0 {
        return None;
    }
    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .to_owned();
    let mut content_len: usize = 0;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).await.ok()?;
        if read == 0 || line == "\r\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            content_len = v.trim().parse().unwrap_or(0);
        }
    }
    let mut raw = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut raw).await.ok()?;
    }
    let parsed: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    Some((path, parsed))
}

async fn spawn_openai_capture_server(
    replies: Vec<&'static str>,
) -> (
    String,
    Arc<Mutex<Vec<CapturedHttpRequest>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let captured_srv = Arc::clone(&captured);
    let queue = Arc::new(Mutex::new(VecDeque::from(replies)));

    let handle = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let Some((path, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            let is_stream = body
                .get("stream")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let reply_text = queue
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or("default ack reply");
            let prompt_tokens = body.to_string().len() as u64 / 4;
            captured_srv
                .lock()
                .unwrap()
                .push(CapturedHttpRequest { path, body });

            if is_stream {
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                    )
                    .await
                    .unwrap();
                let c1 = json!({
                    "id": "chatcmpl-compaction-test",
                    "model": "gpt-4o-mini",
                    "choices": [{"index": 0, "delta": {"role": "assistant", "content": reply_text}, "finish_reason": null}]
                });
                let c2 = json!({
                    "id": "chatcmpl-compaction-test",
                    "model": "gpt-4o-mini",
                    "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": prompt_tokens, "completion_tokens": 12, "total_tokens": prompt_tokens + 12}
                });
                socket
                    .write_all(format!("data: {c1}\n\ndata: {c2}\n\ndata: [DONE]\n\n").as_bytes())
                    .await
                    .unwrap();
            } else {
                let payload = json!({
                    "id": "chatcmpl-compaction-test",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": reply_text},
                        "finish_reason": "stop"
                    }],
                    "usage": {
                        "prompt_tokens": prompt_tokens,
                        "completion_tokens": 12,
                        "total_tokens": prompt_tokens + 12
                    }
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                socket.write_all(resp.as_bytes()).await.unwrap();
            }
            let _ = socket.shutdown().await;
            if queue.lock().unwrap().is_empty() {
                // Keep accepting in case of unexpected extra probe only up to drain
                continue;
            }
        }
    });

    (format!("http://{addr}/v1/"), captured, handle)
}

fn write_local_eval_overlay(dir: &TestDir) -> PathBuf {
    dir.write_file(
        "compact_overlay.toml",
        concat!(
            "[sandbox]\nkind = \"local\"\n\n",
            "[plugins.config.m10_safety_guard]\nredact_secrets_in_output = false\n\n",
            "[plugins.config.m05_context_hygiene]\n",
            "compaction_message_threshold = 999\n",
            "compaction_target_tokens = 120\n",
            "compaction_keep_recent = 2\n",
        ),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_multiturn_native_compaction_shrinks_next_http_request_and_preserves_events_jsonl() {
    let dir = TestDir::new("real_compaction_shrink");
    let sess = dir.child("sess");
    let overlay = write_local_eval_overlay(&dir);

    let (base_url, captured, srv_handle) = spawn_openai_capture_server(vec![
        "ACK_ALPHA_RESPONSE",
        "ACK_BETA_RESPONSE",
        "ACK_GAMMA_RESPONSE",
        "ACK_DELTA_RESPONSE",
    ])
    .await;

    let run_chat = |prompt: &str, resume_log: Option<PathBuf>| {
        let mut cmd = HarnessCmd::new(&dir)
            .allow_local_network()
            .env("OPENAI_BASE_URL", &base_url)
            .env("OPENAI_API_KEY", "test-openai-compaction-key")
            .args([
                "chat",
                "--print",
                "--output-format",
                "json",
                "--profiles-dir",
            ])
            .arg(profiles_dir())
            .args(["--profile-overlay"])
            .arg(&overlay)
            .args(["--provider", "openai", "--model", "gpt-4o-mini", "--session-dir"])
            .arg(&sess);
        if let Some(log) = resume_log {
            cmd = cmd.arg("--resume").arg(log);
        }
        cmd.arg("--prompt").arg(prompt).run()
    };

    let pad_alpha = "ALPHA_DETAIL ".repeat(35);
    let pad_beta = "BETA_DETAIL ".repeat(35);
    let prompt1 = format!("MARKER_ALPHA_001 {pad_alpha}");
    let prompt2 = format!("MARKER_BETA_002 {pad_beta}");
    let prompt3 = "MARKER_GAMMA_003 summarize current status briefly.";
    let prompt4 = "MARKER_DELTA_004 what was our latest check?";

    let log_path = sess.join("events.jsonl");

    let o1 = run_chat(&prompt1, None);
    assert!(o1.success, "turn 1 failed: {}\n{}", o1.stdout, o1.stderr);
    let o2 = run_chat(&prompt2, Some(log_path.clone()));
    assert!(o2.success, "turn 2 failed: {}\n{}", o2.stdout, o2.stderr);
    let o3 = run_chat(prompt3, Some(log_path.clone()));
    assert!(o3.success, "turn 3 failed: {}\n{}", o3.stdout, o3.stderr);

    let events_before = read_events_jsonl(&log_path);
    assert!(
        events_before.len() >= 6,
        "expected >=6 events across 3 turns, got {}",
        events_before.len()
    );
    let raw_before = std::fs::read_to_string(&log_path).expect("read pre-compact events.jsonl");

    // Authoritative L2 runtime compaction
    let compact_out = HarnessCmd::new(&dir)
        .args(["compact", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--target-tokens", "80", "--keep-recent", "2", "--json"])
        .run();
    assert!(
        compact_out.success,
        "compact cmd failed: {}\n{}",
        compact_out.stdout, compact_out.stderr
    );
    let compact_json = compact_out.parse_json();
    assert_eq!(compact_json["compacted"], Value::Bool(true), "{compact_json}");
    assert!(
        compact_json["checkpoint_event_id"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "checkpoint_event_id missing: {compact_json}"
    );
    let before_msgs = compact_json["before_messages"].as_u64().unwrap();
    let after_msgs = compact_json["after_messages"].as_u64().unwrap();
    let before_tok = compact_json["before_estimated_tokens"].as_u64().unwrap();
    let after_tok = compact_json["after_estimated_tokens"].as_u64().unwrap();
    assert!(after_msgs < before_msgs, "{compact_json}");
    assert!(after_tok < before_tok, "{compact_json}");

    // Original events.jsonl history is strictly preserved (append-only + 1 CompactionCheckpoint)
    let raw_after = std::fs::read_to_string(&log_path).expect("read post-compact events.jsonl");
    assert!(
        raw_after.starts_with(&raw_before),
        "events.jsonl must be append-only and never rewrite/truncate prior history"
    );
    let events_after = read_events_jsonl(&log_path);
    assert_eq!(events_after.len(), events_before.len() + 1);
    assert_eq!(
        events_after
            .last()
            .and_then(|e| e.pointer("/payload/type"))
            .and_then(Value::as_str),
        Some("compaction_checkpoint")
    );

    // Turn 4 against real mock HTTP server: verify the actual serialized HTTP request shrinks
    let o4 = run_chat(prompt4, Some(log_path.clone()));
    assert!(o4.success, "turn 4 failed: {}\n{}", o4.stdout, o4.stderr);

    srv_handle.abort();

    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 4, "expected 4 HTTP model requests");
    for req in reqs.iter() {
        assert!(
            req.path.contains("/chat/completions"),
            "unexpected path {}",
            req.path
        );
    }
    let turn3_msgs = reqs[2].body["messages"].as_array().expect("turn 3 messages");
    let turn4_msgs = reqs[3].body["messages"].as_array().expect("turn 4 messages");
    let turn3_wire = serde_json::to_string(turn3_msgs).unwrap();
    let turn4_wire = serde_json::to_string(turn4_msgs).unwrap();

    assert!(
        turn3_wire.contains("MARKER_ALPHA_001") && turn3_wire.contains("MARKER_BETA_002"),
        "pre-compaction turn 3 must carry full prior history"
    );
    assert!(
        turn4_wire.len() < turn3_wire.len(),
        "post-compaction HTTP request payload must shrink (turn4={} bytes vs turn3={} bytes)",
        turn4_wire.len(),
        turn3_wire.len()
    );
    assert!(
        turn4_wire.contains("Compaction summary:"),
        "post-compaction HTTP request must carry compacted summary block: {turn4_wire}"
    );
    assert!(
        !turn4_wire.contains("BETA_DETAIL BETA_DETAIL") && !turn4_wire.contains("ACK_BETA_RESPONSE"),
        "compacted-away turn 2 messages must not be re-sent verbatim on the wire: {turn4_wire}"
    );
    assert!(
        turn4_wire.contains("MARKER_GAMMA_003") && turn4_wire.contains("MARKER_DELTA_004"),
        "recent kept turn and current prompt must be present in turn 4 HTTP request: {turn4_wire}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compact_noop_and_corrupt_log_failure_preserve_original_log() {
    let dir = TestDir::new("compact_noop_and_err");
    let sess = dir.child("sess");
    let overlay = write_local_eval_overlay(&dir);
    let (base_url, _captured, srv_handle) = spawn_openai_capture_server(vec!["SHORT_ACK"]).await;

    let o1 = HarnessCmd::new(&dir)
        .allow_local_network()
        .env("OPENAI_BASE_URL", &base_url)
        .env("OPENAI_API_KEY", "test-openai-compaction-key")
        .args(["chat", "--print", "--output-format", "json", "--profiles-dir"])
        .arg(profiles_dir())
        .args(["--profile-overlay"])
        .arg(&overlay)
        .args(["--provider", "openai", "--model", "gpt-4o-mini", "--session-dir"])
        .arg(&sess)
        .args(["--prompt", "short hello"])
        .run();
    srv_handle.abort();
    assert!(o1.success, "short chat failed: {}\n{}", o1.stdout, o1.stderr);

    let log_path = sess.join("events.jsonl");
    let before_bytes = std::fs::read(&log_path).expect("read short events.jsonl");

    // Large target-tokens budget -> clean no-op without altering events.jsonl
    let noop = HarnessCmd::new(&dir)
        .args(["compact", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--target-tokens", "50000", "--json"])
        .run();
    assert!(noop.success, "noop compact failed: {}", noop.stderr);
    let noop_json = noop.parse_json();
    assert_eq!(noop_json["compacted"], Value::Bool(false), "{noop_json}");
    assert_eq!(
        std::fs::read(&log_path).expect("re-read short events.jsonl"),
        before_bytes
    );

    // Corrupt log must fail cleanly without truncating or inventing records
    let bad_log = dir.write_file("bad_events.jsonl", "{not valid json\n");
    let bad_before = std::fs::read(&bad_log).unwrap();
    let bad_out = HarnessCmd::new(&dir)
        .args(["compact", "--workdir"])
        .arg(dir.path())
        .args(["--log"])
        .arg(&bad_log)
        .args(["--json"])
        .run();
    assert!(
        !bad_out.success,
        "corrupt events.jsonl must return non-zero exit"
    );
    assert_eq!(std::fs::read(&bad_log).unwrap(), bad_before);
}

struct BusyGuardBackend {
    session_id: SessionId,
    busy: AtomicBool,
    compact_calls: AtomicUsize,
    last_target: Mutex<Option<usize>>,
    active_est: AtomicUsize,
    _notify_tx: mpsc::UnboundedSender<BackendNotification>,
}

impl BusyGuardBackend {
    fn new(id: &str) -> (Arc<Self>, mpsc::UnboundedReceiver<BackendNotification>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Arc::new(Self {
                session_id: SessionId::from_string(id),
                busy: AtomicBool::new(true),
                compact_calls: AtomicUsize::new(0),
                last_target: Mutex::new(None),
                active_est: AtomicUsize::new(9_600),
                _notify_tx: tx,
            }),
            rx,
        )
    }
}

#[async_trait]
impl DaemonSessionBackend for BusyGuardBackend {
    fn session_id(&self) -> SessionId {
        self.session_id.clone()
    }

    async fn status(&self) -> SessionStatus {
        if self.busy.load(Ordering::SeqCst) {
            SessionStatus::Active
        } else {
            SessionStatus::Paused
        }
    }

    async fn head_event_id(&self) -> Option<EventId> {
        None
    }

    async fn pending_hitl(&self) -> Vec<PendingHitlItem> {
        Vec::new()
    }

    async fn submit_follow_up(
        &self,
        _prompt: String,
        _attachments: Vec<qioqio_daemon::AttachmentRef>,
    ) -> DaemonResult<()> {
        Ok(())
    }

    async fn submit_steer(&self, _target_agent: Option<String>, _message: String) -> DaemonResult<()> {
        Ok(())
    }

    async fn submit_hitl_decision(
        &self,
        _request_id: String,
        _approved: bool,
        _user_input: Option<String>,
    ) -> DaemonResult<()> {
        Ok(())
    }

    async fn cancel_current_turn(&self, _target_agent: Option<String>) -> DaemonResult<()> {
        Ok(())
    }

    async fn rewind(&self, _target_event_id: EventId, _include_workspace: bool) -> DaemonResult<()> {
        Ok(())
    }

    async fn compact(
        &self,
        target_tokens: Option<usize>,
        _keep_recent: Option<usize>,
        _request_id: Option<String>,
    ) -> DaemonResult<qioqio_daemon::DaemonCompactOutcome> {
        if self.busy.load(Ordering::SeqCst) {
            return Err(DaemonError::Backend(
                "cannot compact while a turn is running".to_owned(),
            ));
        }
        self.compact_calls.fetch_add(1, Ordering::SeqCst);
        *self.last_target.lock().unwrap() = target_tokens;
        self.active_est.store(1_400, Ordering::SeqCst);
        Ok(qioqio_daemon::DaemonCompactOutcome {
            compacted: true,
            checkpoint_event_id: Some("ev-compact-mock-1".to_owned()),
            pruned_up_to: Some("ev-old-1".to_owned()),
            summary: Some("Compacted active context cleanly.".to_owned()),
            before_messages: 8,
            after_messages: 3,
            kept_messages_count: 2,
            before_estimated_tokens: 9_600,
            after_estimated_tokens: 1_400,
            reason: None,
            idempotent_replay: false,
        })
    }

    async fn compaction_capability(&self) -> SessionCapability {
        SessionCapability::Supported
    }

    async fn context_snapshot(&self) -> qioqio_daemon::SessionContextSnapshot {
        qioqio_daemon::SessionContextSnapshot {
            active_context_tokens_est: Some(self.active_est.load(Ordering::SeqCst) as u64),
            last_input_tokens: Some(8_420),
            last_turn_input_tokens: Some(8_420),
            context_limit_tokens: Some(200_000),
        }
    }

    async fn shutdown(&self) -> DaemonResult<()> {
        Ok(())
    }
}

#[cfg(unix)]
#[tokio::test]
async fn daemon_ipc_compact_rejects_active_turn_and_succeeds_when_idle() {
    let dir = TestDir::new("daemon_compact_ipc");
    let sock_path = resolve_unix_socket_path(
        "sess-compact-ipc",
        Some(dir.path().to_str().unwrap()),
        None,
    )
    .unwrap();
    let (backend, notify_rx) = BusyGuardBackend::new("sess-compact-ipc");
    let mut run_opts = DaemonRunOptions::for_ipc(IpcEndpoint::UnixSocket(sock_path.clone()));
    run_opts.host_config = DaemonHostConfig::default();

    let running = start_daemon(Arc::clone(&backend) as Arc<_>, notify_rx, run_opts)
        .await
        .expect("start daemon ipc");

    let mut session = attach_session(
        AttachTarget::Ipc(IpcEndpoint::UnixSocket(sock_path)),
        AttachOptions {
            subscribe_from_seq: 0,
            auth_token: None,
            ..AttachOptions::default()
        },
    )
    .await
    .expect("attach session");

    // Handshake Welcome advertises capability + snapshot
    let welcome = session.welcome.clone();
    assert_eq!(
        welcome.status_snapshot.compaction_capability,
        SessionCapability::Supported
    );
    assert_eq!(welcome.status_snapshot.active_context_tokens_est, Some(9_600));
    assert_eq!(welcome.status_snapshot.last_input_tokens, Some(8_420));
    assert_eq!(welcome.status_snapshot.context_limit_tokens, Some(200_000));

    // Busy turn -> ClientFrame::Compact is rejected with compact_failed
    session
        .send(&ClientFrame::Compact {
            target_tokens: Some(256),
            keep_recent: None,
            request_id: None,
        })
        .await
        .unwrap();
    let frame = tokio::time::timeout(Duration::from_secs(5), session.recv())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    match frame {
        ServerFrame::Error { code, message } => {
            assert_eq!(code, "compact_failed");
            assert!(message.contains("turn is running"), "{message}");
        }
        other => panic!("expected compact_failed error while busy, got {other:?}"),
    }
    assert_eq!(backend.compact_calls.load(Ordering::SeqCst), 0);

    // Idle -> ClientFrame::Compact executes cleanly and returns CompactResult
    backend.busy.store(false, Ordering::SeqCst);
    session
        .send(&ClientFrame::Compact {
            target_tokens: Some(256),
            keep_recent: None,
            request_id: Some("req-ipc-1".to_owned()),
        })
        .await
        .unwrap();
    let mut got_result = false;
    for _ in 0..4 {
        let frame = tokio::time::timeout(Duration::from_secs(5), session.recv())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        match frame {
            ServerFrame::CompactResult(out) => {
                assert!(out.compacted);
                assert_eq!(out.after_estimated_tokens, 1_400);
                got_result = true;
                break;
            }
            ServerFrame::StatusUpdate { .. } => continue,
            other => panic!("unexpected frame after idle compact: {other:?}"),
        }
    }
    assert!(got_result, "expected CompactResult after idle compact");
    assert_eq!(backend.compact_calls.load(Ordering::SeqCst), 1);
    assert_eq!(*backend.last_target.lock().unwrap(), Some(256));

    detach_session(&mut session).await.unwrap();
    running.shutdown();
    running.wait().await.unwrap();
}

struct GatedReply {
    text: &'static str,
    entered_tx: Option<tokio::sync::oneshot::Sender<()>>,
    release_rx: Option<tokio::sync::oneshot::Receiver<()>>,
}

impl GatedReply {
    fn immediate(text: &'static str) -> Self {
        Self {
            text,
            entered_tx: None,
            release_rx: None,
        }
    }

    fn gated(
        text: &'static str,
    ) -> (
        Self,
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        (
            Self {
                text,
                entered_tx: Some(entered_tx),
                release_rx: Some(release_rx),
            },
            entered_rx,
            release_tx,
        )
    }
}

async fn spawn_gated_openai_server(
    replies: Vec<GatedReply>,
) -> (
    String,
    Arc<Mutex<Vec<CapturedHttpRequest>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let captured_srv = Arc::clone(&captured);
    let queue = Arc::new(Mutex::new(VecDeque::from(replies)));

    let handle = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let captured_conn = Arc::clone(&captured_srv);
            let queue_conn = Arc::clone(&queue);
            tokio::spawn(async move {
                let Some((path, body)) = read_http_request(&mut socket).await else {
                    return;
                };
                let is_stream = body
                    .get("stream")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let reply = queue_conn
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| GatedReply::immediate("default ack reply"));
                let prompt_tokens = (body.to_string().len() as u64 / 4).max(1);
                captured_conn
                    .lock()
                    .unwrap()
                    .push(CapturedHttpRequest { path, body });

                if let Some(entered) = reply.entered_tx {
                    let _ = entered.send(());
                }
                if let Some(release) = reply.release_rx {
                    let _ = release.await;
                }

                if is_stream {
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    let c1 = json!({
                        "id": "chatcmpl-gated-test",
                        "model": "gpt-4o-mini",
                        "choices": [{"index": 0, "delta": {"role": "assistant", "content": reply.text}, "finish_reason": null}]
                    });
                    let c2 = json!({
                        "id": "chatcmpl-gated-test",
                        "model": "gpt-4o-mini",
                        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": prompt_tokens, "completion_tokens": 12, "total_tokens": prompt_tokens + 12}
                    });
                    let _ = socket
                        .write_all(
                            format!("data: {c1}\n\ndata: {c2}\n\ndata: [DONE]\n\n").as_bytes(),
                        )
                        .await;
                } else {
                    let payload = json!({
                        "id": "chatcmpl-gated-test",
                        "object": "chat.completion",
                        "model": "gpt-4o-mini",
                        "choices": [{
                            "index": 0,
                            "message": {"role": "assistant", "content": reply.text},
                            "finish_reason": "stop"
                        }],
                        "usage": {
                            "prompt_tokens": prompt_tokens,
                            "completion_tokens": 12,
                            "total_tokens": prompt_tokens + 12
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
            });
        }
    });

    (format!("http://{addr}/v1/"), captured, handle)
}

fn write_openai_local_overlay(dir: &TestDir) -> PathBuf {
    dir.write_file(
        "openai_local_overlay.toml",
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
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_turn_blocks_standalone_compact_and_rollback_while_other_session_runs_parallel() {
    let dir = TestDir::new("ownership_active_turn_barrier");
    let sess_a = dir.child("sess_a");
    let sess_b = dir.child("sess_b");
    let overlay = write_openai_local_overlay(&dir);

    let (gated_turn2, entered_rx, release_tx) = GatedReply::gated("TURN2_GATED_ACK");
    let (base_url, _captured, srv_handle) = spawn_gated_openai_server(vec![
        GatedReply::immediate("TURN1_SEED_ACK"),
        gated_turn2,
        GatedReply::immediate("SESS_B_PARALLEL_ACK"),
    ])
    .await;

    // Seed session A with 1 turn so events.jsonl exists and has an event ID for rollback tests
    let seed = HarnessCmd::new(&dir)
        .allow_local_network()
        .env("OPENAI_BASE_URL", &base_url)
        .env("OPENAI_API_KEY", "test-key")
        .args(["run", "--profiles-dir"])
        .arg(profiles_dir())
        .args(["--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_a)
        .args(["--prompt", "Seed turn 1", "--json"])
        .run();
    assert!(seed.success, "seed run failed: {}", seed.stderr);
    let seed_log = sess_a.join("events.jsonl");
    let seed_events = read_events_jsonl(&seed_log);
    let first_event_id = seed_events[0]
        .get("id")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned();

    // Start a real gated turn on session A and deterministically wait until it hits HTTP
    let mut turn2_cmd = HarnessCmd::new(&dir)
        .allow_local_network()
        .env("OPENAI_BASE_URL", &base_url)
        .env("OPENAI_API_KEY", "test-key")
        .args(["run", "--profiles-dir"])
        .arg(profiles_dir())
        .args(["--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_a)
        .args(["--prompt", "Active gated turn 2", "--json"]);
    turn2_cmd
        .cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let turn2_child = turn2_cmd.cmd.spawn().expect("spawn gated run");

    tokio::time::timeout(Duration::from_secs(15), entered_rx)
        .await
        .expect("timed out waiting for turn 2 to enter HTTP server")
        .expect("entered_rx dropped");

    // 1. Standalone compact against locked session A MUST fail closed (never drop checkpoint)
    let compact_conflict = HarnessCmd::new(&dir)
        .args(["compact", "--session-dir"])
        .arg(&sess_a)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--keep-recent", "1", "--json"])
        .run();
    assert!(
        !compact_conflict.success,
        "compact must fail while active turn owns session lock\nstdout: {}\nstderr: {}",
        compact_conflict.stdout, compact_conflict.stderr
    );
    assert!(
        compact_conflict.stderr.contains("locked by"),
        "expected lock conflict diagnostic, got: {}",
        compact_conflict.stderr
    );

    // 2. Concurrent standalone `run` against locked session A MUST fail closed
    let run_conflict = HarnessCmd::new(&dir)
        .allow_local_network()
        .env("OPENAI_BASE_URL", &base_url)
        .env("OPENAI_API_KEY", "test-key")
        .args(["run", "--profiles-dir"])
        .arg(profiles_dir())
        .args(["--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_a)
        .args(["--prompt", "Competing turn", "--json"])
        .run();
    assert!(
        !run_conflict.success,
        "competing run on same session must fail closed"
    );

    // 3. Standalone `tree --rollback` against locked session A MUST fail closed
    let rollback_conflict = HarnessCmd::new(&dir)
        .args(["tree", "--log"])
        .arg(&seed_log)
        .args(["--rollback", &first_event_id, "--json"])
        .run();
    assert!(
        !rollback_conflict.success,
        "tree --rollback on locked session must fail closed"
    );

    // 4. Different session B runs concurrently in parallel without blocking on session A's lock
    let parallel_b = HarnessCmd::new(&dir)
        .allow_local_network()
        .env("OPENAI_BASE_URL", &base_url)
        .env("OPENAI_API_KEY", "test-key")
        .args(["run", "--profiles-dir"])
        .arg(profiles_dir())
        .args(["--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_b)
        .args(["--prompt", "Independent session B turn", "--json"])
        .run();
    assert!(
        parallel_b.success,
        "different session B must execute in parallel cleanly: {}",
        parallel_b.stderr
    );

    // Release gated turn 2 and verify clean completion with zero dropped checkpoints
    let _ = release_tx.send(());
    let turn2_out = tokio::task::spawn_blocking(move || turn2_child.wait_with_output().unwrap())
        .await
        .unwrap();
    assert!(
        turn2_out.status.success(),
        "gated turn 2 failed: {}",
        String::from_utf8_lossy(&turn2_out.stderr)
    );
    let final_events = read_events_jsonl(&seed_log);
    assert!(
        final_events
            .iter()
            .all(|e| e.pointer("/payload/type").and_then(Value::as_str) != Some("compaction_checkpoint")),
        "rejected concurrent compaction must leave zero orphaned checkpoints"
    );
    srv_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standalone_compact_blocks_concurrent_writer_is_idempotent_and_survives_crash_before_head() {
    let dir = TestDir::new("compact_lock_idem_crash");
    let sess = dir.child("sess");
    let overlay = write_openai_local_overlay(&dir);

    let (base_url, _captured, srv_handle) = spawn_gated_openai_server(vec![
        GatedReply::immediate("R1"),
        GatedReply::immediate("R2"),
        GatedReply::immediate("R3"),
    ])
    .await;

    let run_turn = |prompt: &str, resume: Option<PathBuf>| {
        let mut cmd = HarnessCmd::new(&dir)
            .allow_local_network()
            .env("OPENAI_BASE_URL", &base_url)
            .env("OPENAI_API_KEY", "test-key")
            .args(["chat", "--print", "--output-format", "json", "--profiles-dir"])
            .arg(profiles_dir())
            .args(["--profile-overlay"])
            .arg(&overlay)
            .args(["--provider", "openai", "--model", "gpt-4o-mini", "--session-dir"])
            .arg(&sess);
        if let Some(r) = resume {
            cmd = cmd.arg("--resume").arg(r);
        }
        cmd.args(["--prompt", prompt]).run()
    };

    let log_path = sess.join("events.jsonl");
    assert!(run_turn("Turn 1 long context alpha alpha alpha", None).success);
    assert!(run_turn("Turn 2 long context beta beta beta", Some(log_path.clone())).success);
    assert!(run_turn("Turn 3 gamma", Some(log_path.clone())).success);

    // 1. While another process/handle holds SessionWriteLock, standalone compact fails closed
    {
        let held = qioqio_core::SessionWriteLock::try_acquire(
            &log_path,
            qioqio_core::SessionOwnerInfo::current("cli-compact", None),
        )
        .expect("acquire simulated concurrent compact lock");
        let second = HarnessCmd::new(&dir)
            .args(["compact", "--session-dir"])
            .arg(&sess)
            .args(["--workdir"])
            .arg(dir.path())
            .args(["--keep-recent", "2", "--json"])
            .run();
        assert!(!second.success, "concurrent standalone compact must fail closed");
        assert!(second.stderr.contains("locked by"), "{}", second.stderr);
        drop(held);
    }

    // 2. Crash/failure between append and .head commit must fail AND never promote uncommitted checkpoint
    let head_before_crash = qioqio_core::JsonlTreeEventLog::open_read_only(&log_path)
        .unwrap()
        .head()
        .await
        .unwrap()
        .expect("head before crash");
    let crashed = HarnessCmd::new(&dir)
        .env("QIOQIO_TEST_FAIL_BEFORE_HEAD_COMMIT", "1")
        .args(["compact", "--session-dir"])
        .arg(&sess)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--keep-recent", "2", "--request-id", "req-crash-1", "--json"])
        .run();
    assert!(
        !crashed.success,
        "crash before .head commit must return non-zero failure"
    );
    let ro_after_crash = qioqio_core::JsonlTreeEventLog::open_read_only(&log_path).unwrap();
    let head_after_crash = ro_after_crash.head().await.unwrap().expect("head after crash");
    assert_eq!(
        head_after_crash, head_before_crash,
        ".head must stay at prior committed event after crash before head commit"
    );
    let lineage_after_crash = ro_after_crash.lineage(&head_after_crash).await.unwrap();
    assert!(
        lineage_after_crash
            .iter()
            .all(|e| !matches!(e.payload, qioqio_core::EventPayload::CompactionCheckpoint { .. })),
        "uncommitted checkpoint must NOT be promoted into active lineage on reopen"
    );

    // 3. Normal compact with request_id commits cleanly; retrying same request_id is idempotent
    let (out1, val1) = HarnessCmd::new(&dir)
        .args(["compact", "--session-dir"])
        .arg(&sess)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--keep-recent", "2", "--request-id", "req-idem-e2e", "--json"])
        .run_json();
    assert!(out1.success, "first compact failed: {}", out1.stderr);
    assert_eq!(val1.get("compacted").and_then(Value::as_bool), Some(true));
    assert_eq!(val1.get("idempotent_replay").and_then(Value::as_bool), Some(false));
    let ckpt1 = val1
        .get("checkpoint_event_id")
        .and_then(Value::as_str)
        .expect("ckpt1")
        .to_owned();

    let ro_after_1 = qioqio_core::JsonlTreeEventLog::open_read_only(&log_path).unwrap();
    let active_ckpts_1 = ro_after_1
        .lineage(&ro_after_1.head().await.unwrap().unwrap())
        .await
        .unwrap()
        .into_iter()
        .filter(|e| matches!(e.payload, qioqio_core::EventPayload::CompactionCheckpoint { .. }))
        .count();
    assert_eq!(active_ckpts_1, 1);

    // Retry same request_id (simulating lost response + client retry) -> NO second checkpoint
    let (out2, val2) = HarnessCmd::new(&dir)
        .args(["compact", "--session-dir"])
        .arg(&sess)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--keep-recent", "2", "--request-id", "req-idem-e2e", "--json"])
        .run_json();
    assert!(out2.success, "idempotent retry failed: {}", out2.stderr);
    assert_eq!(val2.get("compacted").and_then(Value::as_bool), Some(true));
    assert_eq!(val2.get("idempotent_replay").and_then(Value::as_bool), Some(true));
    assert_eq!(
        val2.get("checkpoint_event_id").and_then(Value::as_str),
        Some(ckpt1.as_str())
    );
    let ro_after_2 = qioqio_core::JsonlTreeEventLog::open_read_only(&log_path).unwrap();
    let active_ckpts_2 = ro_after_2
        .lineage(&ro_after_2.head().await.unwrap().unwrap())
        .await
        .unwrap()
        .into_iter()
        .filter(|e| matches!(e.payload, qioqio_core::EventPayload::CompactionCheckpoint { .. }))
        .count();
    assert_eq!(active_ckpts_2, 1, "idempotent retry must not create duplicate checkpoint");

    srv_handle.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_owned_session_routes_standalone_compact_blocks_bypass_and_broadcasts_status_sync() {
    use std::io::BufRead as _;

    let dir = TestDir::new("daemon_owner_route_compact");
    let sess = dir.child("sess_daemon");
    let sock = dir.child("daemon.sock");
    let overlay = write_openai_local_overlay(&dir);

    let (gated_t3, t3_entered_rx, t3_release_tx) = GatedReply::gated("DAEMON_TURN3_ACK");
    let (base_url, captured, srv_handle) = spawn_gated_openai_server(vec![
        GatedReply::immediate("DAEMON_TURN1_ACK"),
        GatedReply::immediate("DAEMON_TURN2_ACK"),
        gated_t3,
        GatedReply::immediate("DAEMON_POST_COMPACT_ACK"),
    ])
    .await;

    let mut daemon_cmd = HarnessCmd::new(&dir)
        .allow_local_network()
        .env("OPENAI_BASE_URL", &base_url)
        .env("OPENAI_API_KEY", "test-key")
        .args([
            "daemon",
            "--session-id",
            "sess-daemon-owner",
            "--profiles-dir",
        ])
        .arg(profiles_dir())
        .args(["--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--ipc-path"])
        .arg(&sock);
    daemon_cmd
        .cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut daemon_child = daemon_cmd.cmd.spawn().expect("spawn live daemon");
    let daemon_stderr = daemon_child.stderr.take().expect("daemon stderr");

    // Deterministically wait for daemon listening banner (emitted after IPC bind + lock update)
    let ready_line = tokio::task::spawn_blocking(move || {
        let mut reader = std::io::BufReader::new(daemon_stderr);
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line).unwrap_or(0);
            if n == 0 || line.contains("qioqio-daemon listening") {
                return line;
            }
        }
    })
    .await
    .unwrap();
    assert!(
        ready_line.contains("qioqio-daemon listening"),
        "daemon failed to start cleanly: {ready_line}"
    );

    let mut client = attach_session(
        AttachTarget::Ipc(IpcEndpoint::UnixSocket(sock.clone())),
        AttachOptions {
            subscribe_from_seq: 0,
            auth_token: None,
            ..AttachOptions::default()
        },
    )
    .await
    .expect("attach to live daemon");

    // Helper: wait until StatusUpdate arrives with updated active_context_tokens_est after a turn
    async fn wait_for_turn_status(
        client: &mut qioqio_daemon::AttachedSession,
        min_active_est: u64,
    ) -> qioqio_daemon::SessionStatusSnapshot {
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match client.recv().await.expect("recv").expect("frame") {
                    ServerFrame::StatusUpdate { status_snapshot }
                        if status_snapshot.active_context_tokens_est.unwrap_or(0) >= min_active_est =>
                    {
                        return status_snapshot;
                    }
                    _ => continue,
                }
            }
        })
        .await
        .expect("timed out waiting for StatusUpdate after turn")
    }

    // Run Turn 1 and Turn 2 through the Daemon owner, verifying live StatusUpdate grows context estimate
    let pad1 = "DAEMON_ALPHA ".repeat(40);
    let pad2 = "DAEMON_BETA ".repeat(40);
    client
        .send(&ClientFrame::FollowUp {
            prompt: format!("MARKER_D1 {pad1}"),
            attachments: Vec::new(),
        })
        .await
        .unwrap();
    let snap1 = wait_for_turn_status(&mut client, 100).await;
    let est1 = snap1.active_context_tokens_est.expect("est1");

    client
        .send(&ClientFrame::FollowUp {
            prompt: format!("MARKER_D2 {pad2}"),
            attachments: Vec::new(),
        })
        .await
        .unwrap();
    let snap2 = wait_for_turn_status(&mut client, est1 + 50).await;
    let est2 = snap2.active_context_tokens_est.expect("est2");
    assert!(est2 > est1, "live StatusUpdate must reflect growing active context ({est1} -> {est2})");

    // Start gated Turn 3 inside Daemon -> deterministically wait until mid-turn
    client
        .send(&ClientFrame::FollowUp {
            prompt: "MARKER_D3 gated mid-turn".to_owned(),
            attachments: Vec::new(),
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(15), t3_entered_rx)
        .await
        .expect("daemon turn 3 entered HTTP")
        .unwrap();

    // While Daemon turn is active:
    // (a) standalone `compact` routes to Daemon IPC and is REJECTED cleanly (busy)
    let busy_compact = HarnessCmd::new(&dir)
        .args(["compact", "--session-dir"])
        .arg(&sess)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--keep-recent", "2", "--json"])
        .run();
    assert!(
        !busy_compact.success,
        "standalone compact during active daemon turn must be rejected by daemon"
    );
    assert!(
        busy_compact.stderr.contains("daemon rejected compaction"),
        "expected daemon IPC busy rejection, got: {}",
        busy_compact.stderr
    );

    // (b) standalone `run` MUST fail closed (cannot bypass daemon)
    let bypass_run = HarnessCmd::new(&dir)
        .allow_local_network()
        .env("OPENAI_BASE_URL", &base_url)
        .env("OPENAI_API_KEY", "test-key")
        .args(["run", "--profiles-dir"])
        .arg(profiles_dir())
        .args(["--profile-overlay"])
        .arg(&overlay)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--prompt", "Bypass attempt", "--json"])
        .run();
    assert!(!bypass_run.success, "standalone run must not bypass live daemon");
    assert!(bypass_run.stderr.contains("locked by daemon"), "{}", bypass_run.stderr);

    // Release Turn 3 and wait for live StatusUpdate once idle
    let _ = t3_release_tx.send(());
    let snap3 = wait_for_turn_status(&mut client, est2 + 1).await;
    let est3 = snap3.active_context_tokens_est.expect("est3");

    // Now Daemon is idle -> standalone `compact` routes through Daemon IPC, succeeds, and updates Daemon memory
    let (routed_out, routed_val) = HarnessCmd::new(&dir)
        .args(["compact", "--session-dir"])
        .arg(&sess)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--keep-recent", "2", "--request-id", "req-daemon-route-1", "--json"])
        .run_json();
    assert!(routed_out.success, "routed compact failed: {}", routed_out.stderr);
    assert_eq!(routed_val.get("compacted").and_then(Value::as_bool), Some(true));
    let routed_ckpt = routed_val
        .get("checkpoint_event_id")
        .and_then(Value::as_str)
        .expect("routed ckpt")
        .to_owned();
    let after_est = routed_val
        .get("after_estimated_tokens")
        .and_then(Value::as_u64)
        .expect("after est");
    assert!(after_est < est3, "compaction must reduce active est ({est3} -> {after_est})");

    // Attached client must receive live StatusUpdate reflecting the compacted active context estimate
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match client.recv().await.expect("recv").expect("frame") {
                ServerFrame::StatusUpdate { status_snapshot }
                    if status_snapshot.active_context_tokens_est == Some(after_est) =>
                {
                    break;
                }
                _ => continue,
            }
        }
    })
    .await
    .expect("attached client should receive live StatusUpdate after routed compact");

    // Retrying routed compact with same request_id is idempotent
    let (retry_out, retry_val) = HarnessCmd::new(&dir)
        .args(["compact", "--session-dir"])
        .arg(&sess)
        .args(["--workdir"])
        .arg(dir.path())
        .args(["--keep-recent", "2", "--request-id", "req-daemon-route-1", "--json"])
        .run_json();
    assert!(retry_out.success, "routed retry failed: {}", retry_out.stderr);
    assert_eq!(retry_val.get("idempotent_replay").and_then(Value::as_bool), Some(true));
    assert_eq!(
        retry_val.get("checkpoint_event_id").and_then(Value::as_str),
        Some(routed_ckpt.as_str())
    );

    // Follow-up turn inside Daemon MUST send the compacted summary over real HTTP
    client
        .send(&ClientFrame::FollowUp {
            prompt: "MARKER_D4 verify compacted daemon history".to_owned(),
            attachments: Vec::new(),
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            match client.recv().await.expect("recv").expect("frame") {
                ServerFrame::EventDelta { event, .. }
                    if matches!(
                        &event.payload,
                        qioqio_core::EventPayload::ModelResponse { content, .. }
                            if content.contains("DAEMON_POST_COMPACT_ACK")
                    ) =>
                {
                    break;
                }
                _ => continue,
            }
        }
    })
    .await
    .expect("timed out waiting for post-compact Daemon turn response");

    {
        let reqs = captured.lock().unwrap();
        assert!(reqs.len() >= 4, "expected at least 4 HTTP requests, got {}", reqs.len());
        let pre_compact_msgs = reqs[2]
            .body
            .get("messages")
            .map(Value::to_string)
            .unwrap_or_default();
        let last_req = reqs.last().expect("post-compact HTTP request");
        let last_msgs_val = last_req
            .body
            .get("messages")
            .and_then(Value::as_array)
            .expect("messages array");
        let msgs_str = Value::Array(last_msgs_val.clone()).to_string();
        assert!(
            msgs_str.contains("Compaction summary:"),
            "post-compact Daemon HTTP request must carry compacted summary: {msgs_str}"
        );
        assert!(
            !last_msgs_val.iter().any(|m| {
                m.get("role").and_then(Value::as_str) == Some("user")
                    && m.get("content")
                        .and_then(Value::as_str)
                        .is_some_and(|c| c.contains("MARKER_D1"))
            }),
            "pruned Turn 1 raw user message must not be resent in Daemon active context: {msgs_str}"
        );
        assert!(
            msgs_str.len() < pre_compact_msgs.len(),
            "post-compact Daemon HTTP payload ({}) must be smaller than pre-compact Turn 3 ({})",
            msgs_str.len(),
            pre_compact_msgs.len()
        );
    }

    let _ = client.send(&ClientFrame::ShutdownDaemon).await;
    let _ = tokio::task::spawn_blocking(move || daemon_child.wait()).await;
    srv_handle.abort();
}
