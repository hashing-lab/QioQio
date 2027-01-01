//! Real opaque-box E2E tests verifying true rollback ("真撤回") across:
//! 1. Single-session Native (`desktop-stdio` + `client_msg_id` anchor + `tree --rollback` + `__session_start__`)
//! 2. Single-session ACP (`desktop-stdio` + `mock_acp_agent.py` + persisted `UserInput` + rewound history)
//! 3. Persistent CLI ACP (`/rewind` forcing `acp_force_new_session` -> fresh `session/new`)
//! 4. Multi-Agent Room (`RoomSession` with Native + ACP members + live `RoomRewind` + anti-reseed guard)

#[path = "common/mod.rs"]
mod common;

use std::collections::VecDeque;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qioqio_core::{EventLog, EventPayload, JsonlTreeEventLog, USER_INPUT_CLIENT_MSG_ID_KEY};
use qioqio_daemon::local_session::{
    LocalSessionAction, LocalSessionInput, LocalSessionOutput, LocalSessionStart, LocalWorkMode,
    RoomFeedKind, RoomMemberSpec, RoomTaskIsolation,
};
use qioqio_daemon::room_rewind::{read_room_feed_entries, resolve_single_session_rollback_head};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command;

use common::{TestDir, mock_acp_agent_path, profiles_dir};

struct CapturedHttpRequest {
    body: Value,
}

async fn read_http_request(socket: &mut tokio::net::TcpStream) -> Option<Value> {
    let mut reader = BufReader::new(socket);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).await.ok()? == 0 {
        return None;
    }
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
    Some(serde_json::from_slice(&raw).unwrap_or(Value::Null))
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
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let is_stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
            let reply_text = queue
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or("default ack reply");
            captured_srv
                .lock()
                .unwrap()
                .push(CapturedHttpRequest { body });

            if is_stream {
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                    )
                    .await
                    .unwrap();
                let c1 = json!({
                    "id": "chatcmpl-rewind-test",
                    "model": "gpt-4o-mini",
                    "choices": [{"index": 0, "delta": {"role": "assistant", "content": reply_text}, "finish_reason": null}]
                });
                let c2 = json!({
                    "id": "chatcmpl-rewind-test",
                    "model": "gpt-4o-mini",
                    "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 64, "completion_tokens": 12, "total_tokens": 76}
                });
                socket
                    .write_all(format!("data: {c1}\n\ndata: {c2}\n\ndata: [DONE]\n\n").as_bytes())
                    .await
                    .unwrap();
            } else {
                let payload = json!({
                    "id": "chatcmpl-rewind-test",
                    "object": "chat.completion",
                    "model": "gpt-4o-mini",
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": reply_text},
                        "finish_reason": "stop"
                    }],
                    "usage": {"prompt_tokens": 64, "completion_tokens": 12, "total_tokens": 76}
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
        }
    });

    (format!("http://{addr}/v1/"), captured, handle)
}

fn write_acp_overlay(path: &Path, mock_acp: &Path, persistent: bool) {
    let script = mock_acp.display().to_string().replace('\\', "/");
    let toml = format!(
        r#"[acp_templates.claude_code]
adapter_name = "claude_code"
acp_command = "python3"
acp_args = ["{script}"]
persistent_session = {persistent}

[roles.worker]
executor = "acp"
acp_template = "claude_code"
persistent_session = {persistent}
"#
    );
    std::fs::write(path, toml).unwrap();
}

#[allow(clippy::too_many_arguments)]
async fn run_single_desktop_turn(
    workdir: &Path,
    session_dir: &Path,
    home_dir: &Path,
    prompt: &str,
    client_msg_id: &str,
    base_url: Option<&str>,
    executor: Option<&str>,
    overlay: Option<&Path>,
) -> Vec<Value> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_qioqio-harness"));
    cmd.args(["chat", "--ui", "desktop-stdio", "--workdir"])
        .arg(workdir)
        .arg("--session-dir")
        .arg(session_dir)
        .arg("--profiles-dir")
        .arg(profiles_dir())
        .env("QIOQIO_HOME", home_dir)
        .env("QIOQIO_NO_CONFIG", "1")
        .env_remove("QIOQIO_BLACKBOARD_PATH")
        .env_remove("QIOQIO_UNTRUSTED_REPO")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(url) = base_url {
        cmd.args(["--provider", "openai", "--model", "gpt-4o-mini"])
            .env("OPENAI_API_KEY", "sk-test-rollback")
            .env("OPENAI_BASE_URL", url)
            .env_remove("QIOQIO_OFFLINE");
    } else {
        cmd.env("QIOQIO_OFFLINE", "1");
    }
    if let Some(exec) = executor {
        cmd.args(["--executor", exec]);
    }
    if let Some(ov) = overlay {
        cmd.arg("--profile-overlay").arg(ov);
    }
    let mut child = cmd.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let stderr_handle = {
        let mut stderr = child.stderr.take().unwrap();
        tokio::spawn(async move {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s).await;
            s
        })
    };

    let start = LocalSessionStart {
        work_mode: LocalWorkMode::Act,
        previous_scenario: Some("minimal".to_owned()),
        action: LocalSessionAction::Turn {
            prompt: prompt.to_owned(),
            client_msg_id: Some(client_msg_id.to_owned()),
        },
    };
    let line = format!("{}\n", serde_json::to_string(&start).unwrap());
    stdin.write_all(line.as_bytes()).await.unwrap();
    stdin.flush().await.unwrap();

    let frames = tokio::time::timeout(Duration::from_secs(25), async {
        let mut out = Vec::new();
        while let Some(raw) = lines.next_line().await.unwrap() {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                let done = val.get("type").and_then(Value::as_str) == Some("local_done");
                out.push(val);
                if done {
                    break;
                }
            }
        }
        out
    })
    .await
    .expect("desktop-stdio turn timed out");
    drop(stdin);

    let status = child.wait().await.unwrap();
    let stderr = stderr_handle.await.unwrap_or_default();
    assert!(
        status.success(),
        "desktop-stdio turn failed ({status:?}): stderr={stderr}\nframes={frames:?}"
    );
    frames
}

#[tokio::test]
async fn e2e_single_session_native_true_rollback_and_session_start_reset() {
    let dir = TestDir::new("e2e_single_native_rollback");
    let workdir = dir.path().join("ws");
    let session_dir = dir.path().join("session");
    let home_dir = dir.path().join("home");
    std::fs::create_dir_all(&workdir).unwrap();
    std::fs::create_dir_all(&session_dir).unwrap();
    std::fs::create_dir_all(&home_dir).unwrap();

    let (base_url, captured, _srv) = spawn_openai_capture_server(vec![
        "Recorded ALPHA_TOKEN_111.",
        "Recorded BETA_SECRET_222.",
        "Only ALPHA_TOKEN_111 exists.",
        "Blank fresh session.",
    ])
    .await;

    // Turn 1 & Turn 2 with explicit `client_msg_id` anchors
    let f1 = run_single_desktop_turn(
        &workdir,
        &session_dir,
        &home_dir,
        "Remember ALPHA_TOKEN_111",
        "u-turn-1",
        Some(&base_url),
        None,
        None,
    )
    .await;
    assert!(
        f1.iter().any(|v| {
            v.get("type").and_then(Value::as_str) == Some("user_input_persisted")
                && v.get("client_msg_id").and_then(Value::as_str) == Some("u-turn-1")
        }),
        "Turn 1 must emit user_input_persisted with client_msg_id; frames={f1:?}"
    );

    let _f2 = run_single_desktop_turn(
        &workdir,
        &session_dir,
        &home_dir,
        "Remember BETA_SECRET_222",
        "u-turn-2",
        Some(&base_url),
        None,
        None,
    )
    .await;

    // Resolve rollback target for Turn 2 using the shared SSOT resolver
    let log_path = session_dir.join("events.jsonl");
    let log = JsonlTreeEventLog::open_read_only(&log_path).unwrap();
    let head = log.head().await.unwrap().expect("head after turn 2");
    let lineage = log.lineage(&head).await.unwrap();
    assert!(
        lineage.iter().any(|ev| matches!(
            &ev.payload,
            EventPayload::UserInput { metadata, .. }
                if metadata.get(USER_INPUT_CLIENT_MSG_ID_KEY).and_then(Value::as_str) == Some("u-turn-2")
        )),
        "events.jsonl must persist client_msg_id on UserInput"
    );

    let rollback_target =
        resolve_single_session_rollback_head(&lineage, "u-turn-2", 1, "Remember BETA_SECRET_222")
            .expect("must find u-turn-2")
            .expect("Turn 2 parent must be Turn 1 end");
    drop(log);

    // Execute real `tree --rollback <parent_id>`
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_qioqio-harness"))
        .args(["tree", "--log"])
        .arg(&log_path)
        .args(["--rollback", rollback_target.as_str(), "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "tree --rollback failed: {out:?}");

    // Turn 3 must see Turn 1 and ZERO trace of Turn 2
    let _f3 = run_single_desktop_turn(
        &workdir,
        &session_dir,
        &home_dir,
        "What tokens do you remember?",
        "u-turn-3",
        Some(&base_url),
        None,
        None,
    )
    .await;
    {
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 3, "expected 3 LLM calls so far");
        let turn3_wire = reqs[2].body["messages"].to_string();
        assert!(
            turn3_wire.contains("ALPHA_TOKEN_111"),
            "Turn 3 must keep Turn 1 context: {turn3_wire}"
        );
        assert!(
            !turn3_wire.contains("BETA_SECRET_222"),
            "Turn 3 MUST NOT contain rolled-back Turn 2 prompt/reply: {turn3_wire}"
        );
    }

    // Roll back BEFORE Turn 1 using `__session_start__` sentinel -> `.head == null`
    let out_start = std::process::Command::new(env!("CARGO_BIN_EXE_qioqio-harness"))
        .args(["tree", "--log"])
        .arg(&log_path)
        .args(["--rollback", "__session_start__", "--json"])
        .output()
        .unwrap();
    assert!(
        out_start.status.success(),
        "tree --rollback __session_start__ failed: {out_start:?}"
    );
    let parsed_tree: Value = serde_json::from_slice(&out_start.stdout).unwrap();
    assert!(
        parsed_tree["head"].is_null(),
        "head must be null after __session_start__ rollback: {parsed_tree}"
    );

    // Turn 4 starts completely clean
    let _f4 = run_single_desktop_turn(
        &workdir,
        &session_dir,
        &home_dir,
        "Brand new start",
        "u-turn-4",
        Some(&base_url),
        None,
        None,
    )
    .await;
    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 4);
    let turn4_wire = reqs[3].body["messages"].to_string();
    assert!(!turn4_wire.contains("ALPHA_TOKEN_111"), "Turn 4 must not see Turn 1");
    assert!(!turn4_wire.contains("BETA_SECRET_222"), "Turn 4 must not see Turn 2");
}

#[tokio::test]
async fn e2e_single_session_acp_persists_user_input_and_rewinds_context() {
    let dir = TestDir::new("e2e_single_acp_rollback");
    let workdir = dir.path().join("ws");
    let session_dir = dir.path().join("session");
    let home_dir = dir.path().join("home");
    std::fs::create_dir_all(&workdir).unwrap();
    std::fs::create_dir_all(&session_dir).unwrap();
    std::fs::create_dir_all(&home_dir).unwrap();

    let overlay = dir.path().join("acp_overlay.toml");
    write_acp_overlay(&overlay, &mock_acp_agent_path(), false);

    let f1 = run_single_desktop_turn(
        &workdir,
        &session_dir,
        &home_dir,
        "ACP_FACT_ONE",
        "u-acp-1",
        None,
        Some("acp:claude_code"),
        Some(&overlay),
    )
    .await;
    assert!(
        f1.iter().any(|v| {
            v.get("type").and_then(Value::as_str) == Some("user_input_persisted")
                && v.get("client_msg_id").and_then(Value::as_str) == Some("u-acp-1")
        }),
        "ACP Turn 1 must persist UserInput with client_msg_id; frames={f1:?}"
    );

    let _f2 = run_single_desktop_turn(
        &workdir,
        &session_dir,
        &home_dir,
        "ACP_SECRET_TWO",
        "u-acp-2",
        None,
        Some("acp:claude_code"),
        Some(&overlay),
    )
    .await;

    // Roll back before Turn 2 using shared SSOT resolver
    let log_path = session_dir.join("events.jsonl");
    let log = JsonlTreeEventLog::open_exclusive(
        &log_path,
        qioqio_core::SessionOwnerInfo::current("test-acp-undo", None),
    )
    .unwrap();
    let head = log.head().await.unwrap().expect("acp head");
    let lineage = log.lineage(&head).await.unwrap();
    let target = resolve_single_session_rollback_head(&lineage, "u-acp-2", 1, "ACP_SECRET_TWO")
        .expect("must locate ACP Turn 2 UserInput");
    assert!(target.is_some(), "Turn 2 parent must point to Turn 1");
    log.set_head(target).await.unwrap();
    drop(log);

    // Turn 3 runs with echo mode; the echoed prompt MUST contain ACP_FACT_ONE and NOT ACP_SECRET_TWO
    let f3 = run_single_desktop_turn(
        &workdir,
        &session_dir,
        &home_dir,
        "ACP_FINAL_CHECK",
        "u-acp-3",
        None,
        Some("acp:claude_code"),
        Some(&overlay),
    )
    .await;
    let final_output = f3
        .iter()
        .find(|v| v.get("type").and_then(Value::as_str) == Some("final_result"))
        .and_then(|v| v.pointer("/result/final_output").and_then(Value::as_str))
        .unwrap_or("");
    assert!(
        final_output.contains("ACP_FACT_ONE"),
        "ACP Turn 3 must preserve Turn 1 in Conversation History: {final_output}"
    );
    assert!(
        !final_output.contains("ACP_SECRET_TWO"),
        "ACP Turn 3 MUST NOT contain rolled-back Turn 2: {final_output}"
    );
}

#[tokio::test]
async fn e2e_room_host_live_rewind_truncates_feed_and_rewinds_native_and_acp_members() {
    let dir = TestDir::new("e2e_room_live_rewind");
    let workdir = dir.path().join("ws");
    let session_dir = dir.path().join("session");
    let home_dir = dir.path().join("home");
    std::fs::create_dir_all(&workdir).unwrap();
    std::fs::create_dir_all(&session_dir).unwrap();
    std::fs::create_dir_all(&home_dir).unwrap();

    // Seed a legacy pre-room single-agent `events.jsonl` to prove full room rewind (target_seq=1)
    // leaves a 0-byte `room_feed.jsonl` and prevents re-seeding old single-agent events on restart.
    {
        let pre_log = JsonlTreeEventLog::open_exclusive(
            session_dir.join("events.jsonl"),
            qioqio_core::SessionOwnerInfo::current("pre-room", None),
        )
        .unwrap();
        pre_log
            .append(qioqio_core::EventEnvelope::new(
                None,
                qioqio_core::AgentId::from_string("worker"),
                qioqio_core::ExecutorKind::Native,
                EventPayload::UserInput {
                    content: "LEGACY_PRE_ROOM_PROMPT".to_owned(),
                    metadata: std::collections::BTreeMap::new(),
                },
            ))
            .await
            .unwrap();
    }

    let overlay = dir.path().join("room_acp_overlay.toml");
    write_acp_overlay(&overlay, &mock_acp_agent_path(), true);

    let (base_url, captured, _srv) = spawn_openai_capture_server(vec![
        "Lead ack ALPHA_ROOM_1.",
        "Lead ack BETA_ROOM_2.",
        "Lead after rewind.",
    ])
    .await;

    let members = vec![
        RoomMemberSpec {
            id: "m-lead".into(),
            handle: "lead".into(),
            display_name: "Lead".into(),
            executor: "native".into(),
            provider: Some("openai".into()),
            model_id: Some("gpt-4o-mini".into()),
            effort: None,
            role_prompt: None,
            read_only: false,
            is_lead: true,
            context_window: None,
        },
        RoomMemberSpec {
            id: "m-acp".into(),
            handle: "claude".into(),
            display_name: "Claude".into(),
            executor: "acp:claude_code".into(),
            provider: None,
            model_id: None,
            effort: None,
            role_prompt: None,
            read_only: false,
            is_lead: false,
            context_window: None,
        },
    ];

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_qioqio-harness"));
    cmd.args([
        "chat",
        "--ui",
        "desktop-stdio",
        "--workdir",
    ])
    .arg(&workdir)
    .arg("--session-dir")
    .arg(&session_dir)
    .arg("--profiles-dir")
    .arg(profiles_dir())
    .arg("--profile-overlay")
    .arg(&overlay)
    .args(["--provider", "openai", "--model", "gpt-4o-mini"])
    .env("QIOQIO_HOME", &home_dir)
    .env("QIOQIO_NO_CONFIG", "1")
    .env("OPENAI_API_KEY", "sk-test-room-rewind")
    .env("OPENAI_BASE_URL", &base_url)
    .env_remove("QIOQIO_OFFLINE")
    .env_remove("QIOQIO_BLACKBOARD_PATH")
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);

    let mut child = cmd.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();

    async fn send_json(stdin: &mut tokio::process::ChildStdin, val: &impl serde::Serialize) {
        let line = format!("{}\n", serde_json::to_string(val).unwrap());
        stdin.write_all(line.as_bytes()).await.unwrap();
        stdin.flush().await.unwrap();
    }

    async fn read_until<F>(
        lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
        mut pred: F,
    ) -> Vec<LocalSessionOutput>
    where
        F: FnMut(&LocalSessionOutput) -> bool,
    {
        tokio::time::timeout(Duration::from_secs(25), async {
            let mut seen = Vec::new();
            while let Some(raw) = lines.next_line().await.unwrap() {
                if let Ok(frame) = serde_json::from_str::<LocalSessionOutput>(&raw) {
                    let matched = pred(&frame);
                    seen.push(frame);
                    if matched {
                        break;
                    }
                }
            }
            seen
        })
        .await
        .expect("timed out waiting for RoomSession frame")
    }

    send_json(
        &mut stdin,
        &LocalSessionStart {
            work_mode: LocalWorkMode::Act,
            previous_scenario: Some("minimal".to_owned()),
            action: LocalSessionAction::RoomSession {
                members: members.clone(),
                default_target_member_id: Some("m-lead".into()),
            },
        },
    )
    .await;
    let ready_frames =
        read_until(&mut lines, |f| matches!(f, LocalSessionOutput::RoomReady { .. })).await;
    assert!(ready_frames
        .iter()
        .any(|f| matches!(f, LocalSessionOutput::RoomReady { .. })));

    // Turn 1: send to both @lead and @claude
    send_json(
        &mut stdin,
        &LocalSessionInput::RoomSend {
            request_id: "u-r1".into(),
            prompt: "Keep ALPHA_ROOM_1".into(),
            target_member_ids: vec!["m-lead".into(), "m-acp".into()],
            isolation: RoomTaskIsolation::Shared,
            task_label: None,
            private: false,
        },
    )
    .await;
    let mut finished_t1 = 0usize;
    let t1_frames = read_until(&mut lines, |f| {
        if matches!(f, LocalSessionOutput::RoomMemberTurnFinished { .. }) {
            finished_t1 += 1;
        }
        finished_t1 >= 2
    })
    .await;
    let u1_seq = t1_frames
        .iter()
        .find_map(|f| match f {
            LocalSessionOutput::RoomFeedAppended { entry }
                if entry.kind == RoomFeedKind::User && entry.request_id.as_deref() == Some("u-r1") =>
            {
                Some(entry.seq)
            }
            _ => None,
        })
        .expect("Turn 1 must emit RoomFeedAppended with request_id=u-r1");

    // Turn 2: send BETA_ROOM_2 to both @lead and @claude
    send_json(
        &mut stdin,
        &LocalSessionInput::RoomSend {
            request_id: "u-r2".into(),
            prompt: "Forget BETA_ROOM_2".into(),
            target_member_ids: vec!["m-lead".into(), "m-acp".into()],
            isolation: RoomTaskIsolation::Shared,
            task_label: None,
            private: false,
        },
    )
    .await;
    let mut finished_t2 = 0usize;
    let t2_frames = read_until(&mut lines, |f| {
        if matches!(f, LocalSessionOutput::RoomMemberTurnFinished { .. }) {
            finished_t2 += 1;
        }
        finished_t2 >= 2
    })
    .await;
    let u2_seq = t2_frames
        .iter()
        .find_map(|f| match f {
            LocalSessionOutput::RoomFeedAppended { entry }
                if entry.kind == RoomFeedKind::User && entry.request_id.as_deref() == Some("u-r2") =>
            {
                Some(entry.seq)
            }
            _ => None,
        })
        .expect("Turn 2 must emit RoomFeedAppended with request_id=u-r2");
    assert!(u2_seq > u1_seq);

    // Live RoomRewind to before Turn 2 (`target_seq = u2_seq`)
    send_json(
        &mut stdin,
        &LocalSessionInput::RoomRewind {
            request_id: "rw-1".into(),
            target_seq: u2_seq,
        },
    )
    .await;
    let rw_frames = read_until(&mut lines, |f| {
        matches!(
            f,
            LocalSessionOutput::RoomRewound { request_id, .. } if request_id == "rw-1"
        )
    })
    .await;
    let Some(LocalSessionOutput::RoomRewound {
        latest_seq,
        rewound_members,
        error,
        ..
    }) = rw_frames.into_iter().last()
    else {
        panic!("missing RoomRewound receipt");
    };
    assert_eq!(error, None);
    assert!(latest_seq < u2_seq);
    assert!(rewound_members.contains(&"m-lead".to_owned()));
    assert!(rewound_members.contains(&"m-acp".to_owned()));

    // Verify room_feed.jsonl was atomically truncated on disk
    let feed_after = read_room_feed_entries(&session_dir.join("room_feed.jsonl"));
    assert!(
        feed_after.iter().all(|e| !e.text.contains("BETA_ROOM_2")),
        "room_feed.jsonl must not retain BETA_ROOM_2: {feed_after:?}"
    );

    // Turn 3 on the SAME live Room Host: both Native and ACP must retain ALPHA_ROOM_1 and ZERO BETA_ROOM_2
    send_json(
        &mut stdin,
        &LocalSessionInput::RoomSend {
            request_id: "u-r3".into(),
            prompt: "Confirm memory after rewind".into(),
            target_member_ids: vec!["m-lead".into(), "m-acp".into()],
            isolation: RoomTaskIsolation::Shared,
            task_label: None,
            private: false,
        },
    )
    .await;
    let mut finished_t3 = 0usize;
    let t3_frames = read_until(&mut lines, |f| {
        if matches!(f, LocalSessionOutput::RoomMemberTurnFinished { .. }) {
            finished_t3 += 1;
        }
        finished_t3 >= 2
    })
    .await;

    // 1. Check Native @lead LLM request payload
    {
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 3, "expected 3 OpenAI requests from @lead");
        let turn3_wire = reqs[2].body["messages"].to_string();
        assert!(
            turn3_wire.contains("ALPHA_ROOM_1"),
            "Native room member must keep Turn 1: {turn3_wire}"
        );
        assert!(
            !turn3_wire.contains("BETA_ROOM_2"),
            "Native room member MUST NOT retain rewound Turn 2: {turn3_wire}"
        );
    }

    // 2. Check ACP @claude echoed final_text (freshly seeded from rewound `members/m-acp/events.jsonl`)
    let acp_t3_text = t3_frames
        .iter()
        .find_map(|f| match f {
            LocalSessionOutput::RoomMemberTurnFinished {
                member_id,
                final_text,
                ..
            } if member_id == "m-acp" => Some(final_text.as_str()),
            _ => None,
        })
        .expect("ACP Turn 3 finished frame");
    assert!(
        acp_t3_text.contains("ALPHA_ROOM_1"),
        "ACP room member must carry pre-rewind Turn 1 into fresh session/new: {acp_t3_text}"
    );
    assert!(
        !acp_t3_text.contains("BETA_ROOM_2"),
        "ACP room member MUST NOT retain rewound Turn 2: {acp_t3_text}"
    );

    // Full RoomRewind to empty (`target_seq = 1`) and close
    send_json(
        &mut stdin,
        &LocalSessionInput::RoomRewind {
            request_id: "rw-all".into(),
            target_seq: 1,
        },
    )
    .await;
    let rw_all_frames = read_until(&mut lines, |f| {
        matches!(
            f,
            LocalSessionOutput::RoomRewound { request_id, .. } if request_id == "rw-all"
        )
    })
    .await;
    assert!(matches!(
        rw_all_frames.last(),
        Some(LocalSessionOutput::RoomRewound {
            latest_seq: 0,
            error: None,
            ..
        })
    ));
    send_json(&mut stdin, &LocalSessionInput::RoomClose).await;
    let _ = read_until(&mut lines, |f| matches!(f, LocalSessionOutput::LocalDone)).await;
    let _ = child.wait().await;

    // Restart Room Host and verify legacy single-agent `events.jsonl` is NOT re-seeded!
    let mut child2 = Command::new(env!("CARGO_BIN_EXE_qioqio-harness"))
        .args(["chat", "--ui", "desktop-stdio", "--workdir"])
        .arg(&workdir)
        .arg("--session-dir")
        .arg(&session_dir)
        .arg("--profiles-dir")
        .arg(profiles_dir())
        .arg("--profile-overlay")
        .arg(&overlay)
        .env("QIOQIO_HOME", &home_dir)
        .env("QIOQIO_NO_CONFIG", "1")
        .env("QIOQIO_OFFLINE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin2 = child2.stdin.take().unwrap();
    let mut lines2 = BufReader::new(child2.stdout.take().unwrap()).lines();
    send_json(
        &mut stdin2,
        &LocalSessionStart {
            work_mode: LocalWorkMode::Act,
            previous_scenario: Some("minimal".to_owned()),
            action: LocalSessionAction::RoomSession {
                members,
                default_target_member_id: Some("m-lead".into()),
            },
        },
    )
    .await;
    let restart_ready =
        read_until(&mut lines2, |f| matches!(f, LocalSessionOutput::RoomReady { .. })).await;
    assert!(
        matches!(
            restart_ready.last(),
            Some(LocalSessionOutput::RoomReady { latest_seq: 0, .. })
        ),
        "restarted room after full rewind must stay empty (latest_seq=0), got {restart_ready:?}"
    );
    send_json(&mut stdin2, &LocalSessionInput::RoomClose).await;
    let _ = child2.wait().await;
}

#[tokio::test]
async fn e2e_persistent_cli_acp_rewind_forces_fresh_session_new() {
    let dir = TestDir::new("e2e_cli_persistent_acp_rewind");
    let workdir = dir.path().join("ws");
    let session_dir = dir.path().join("session");
    let home_dir = dir.path().join("home");
    std::fs::create_dir_all(&workdir).unwrap();
    std::fs::create_dir_all(&session_dir).unwrap();
    std::fs::create_dir_all(&home_dir).unwrap();

    let overlay = dir.path().join("persistent_acp.toml");
    write_acp_overlay(&overlay, &mock_acp_agent_path(), true);

    let (mut loaded, _) = qioqio_profiles::load_effective_profile_with_user(
        &profiles_dir(),
        Some(&home_dir),
        None,
        Some("minimal"),
        &[overlay],
        None,
    )
    .unwrap();
    loaded.safety.fail_closed = false;
    loaded.plugins.config.m10_safety_guard.fail_closed = false;

    let cfg = qioqio_cli::interactive::controller::ControllerConfig {
        profile: loaded,
        workdir,
        session_dir: Some(session_dir),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: false,
        locale: qioqio_cli::i18n::Locale::EnUs,
        qioqio_home: Some(home_dir),
    };

    let (ctrl, mut events, _hitl) =
        qioqio_cli::interactive::controller::InteractiveSessionController::spawn(cfg)
            .await
            .unwrap();

    async fn wait_turn_output(
        events: &mut tokio::sync::mpsc::UnboundedReceiver<
            qioqio_cli::interactive::controller::ControllerEvent,
        >,
    ) -> String {
        use qioqio_cli::interactive::controller::ControllerEvent;
        use qioqio_cli::interactive::history::RunUiState;
        let mut last_stdout = String::new();
        let mut errors = Vec::new();
        let mut saw_running = false;
        tokio::time::timeout(Duration::from_secs(20), async {
            while let Some(ev) = events.recv().await {
                match ev {
                    ControllerEvent::StatusChanged(RunUiState::Running) => {
                        saw_running = true;
                    }
                    ControllerEvent::EventObserved(env) => {
                        if let EventPayload::ExternalAgentOutput {
                            stream,
                            content,
                            ..
                        } = env.payload
                            && stream == "stdout"
                            && !content.trim().is_empty()
                        {
                            last_stdout.push_str(&content);
                        }
                    }
                    ControllerEvent::ErrorNotice(err) => {
                        errors.push(err);
                    }
                    ControllerEvent::StatusChanged(RunUiState::Idle) if saw_running => break,
                    _ => {}
                }
            }
        })
        .await
        .expect("persistent ACP turn timed out");
        assert!(errors.is_empty(), "unexpected controller errors: {errors:?}");
        last_stdout
    }

    // Turn 1: persistent session #1, prompt #1
    ctrl.submit_input("[mode:session_echo] first turn").await.unwrap();
    let out1 = wait_turn_output(&mut events).await;
    let j1: Value = serde_json::from_str(&out1)
        .unwrap_or_else(|e| panic!("expected JSON from session_echo ({e}): {out1}"));
    let sid1 = j1["sessionId"].as_str().unwrap().to_owned();
    assert_eq!(j1["sessionPrompts"].as_u64(), Some(1));

    // Turn 2: reuses the SAME persistent ACP session #1, prompt #2
    ctrl.submit_input("[mode:session_echo] second turn").await.unwrap();
    let out2 = wait_turn_output(&mut events).await;
    let j2: Value = serde_json::from_str(&out2)
        .unwrap_or_else(|e| panic!("expected JSON from session_echo ({e}): {out2}"));
    assert_eq!(j2["sessionId"].as_str(), Some(sid1.as_str()));
    assert_eq!(j2["sessionPrompts"].as_u64(), Some(2));

    // Execute `/rewind 1 1` (memory-only rewind to Turn 1)
    let rewind_res = ctrl
        .execute_slash(qioqio_cli::interactive::slash::SlashCommand::Rewind {
            target: Some("1".to_owned()),
            mode: Some(qioqio_cli::interactive::rewind::RewindMode::MemoryOnly),
            force: false,
        })
        .await
        .expect("/rewind 1 1 must succeed");
    assert!(matches!(
        rewind_res,
        qioqio_cli::interactive::slash::SlashOutcome::HistorySynced { .. }
    ));

    // Turn 3 MUST force `session/new` (brand-new sessionId and sessionPrompts == 1!)
    ctrl.submit_input("[mode:session_echo] third turn after rewind")
        .await
        .unwrap();
    let out3 = wait_turn_output(&mut events).await;
    let j3: Value = serde_json::from_str(&out3)
        .unwrap_or_else(|e| panic!("expected JSON from session_echo ({e}): {out3}"));
    let sid3 = j3["sessionId"].as_str().unwrap().to_owned();
    assert_ne!(
        sid3, sid1,
        "CLI /rewind on persistent ACP MUST force a fresh session/new (got same sessionId={sid3})"
    );
    assert_eq!(
        j3["sessionPrompts"].as_u64(),
        Some(1),
        "fresh session after rewind must start at prompt #1: {j3}"
    );

    ctrl.shutdown().await.unwrap();
}
