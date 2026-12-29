//! CONFIRMED-BUG reproductions for `qioqio-daemon` (unconditional regression gates).
//!
//! Every test asserts the **correct** behaviour. While the defect is present the assertion
//! now run unconditionally under `cargo test --workspace` so any regression stays red. Root-cause analysis and
//! minimal fix diffs: `REDTEAM_AUDIT_REPORT.md` (IDs `RT-DAEMON-xx`).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use qioqio_core::{AgentId, EventEnvelope, EventPayload, ExecutorKind, FinishReason, SessionId, TokenUsage, ToolCallId, ToolCallSpec};
use qioqio_daemon::{
    DaemonHostConfig, DaemonResult, DaemonSessionBackend, DaemonSessionHost, DefaultSecretRedactor,
    MockSessionBackend, OutboundRedactor, ServerFrame, encode_server_frame,
    encode_server_frame_inline, serve_connection,
};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, split};
use tokio::task::JoinHandle;

const SOON: Duration = Duration::from_secs(5);

#[test]
fn bug_daemon_01_secrets_stored_as_the_value_of_a_sensitive_json_key_escape_redaction() {
    let redactor = DefaultSecretRedactor::new();
    // Control: the very same secret in free text is scrubbed.
    assert_eq!(redactor.redact_text("password=hunter2hunter2"), "password=[REDACTED]");
    assert_eq!(redactor.redact_text("{\"api_key\": \"QUJDREVGR0hJSktMTU5PUFFSU1Q\"}"), "{\"api_key\": \"[REDACTED]\"}");

    // A model tool call echoes credentials it saw in tool output into its arguments. The
    // arguments are a JSON object: the key and the value are separate strings in the tree.
    let ev = EventEnvelope::new(
        None,
        AgentId::from_string("worker"),
        ExecutorKind::Native,
        EventPayload::ModelResponse {
            model: "m".to_owned(),
            content: "logging in now".to_owned(),
            tool_calls: vec![ToolCallSpec::new(
                ToolCallId::from_string("c1"),
                "bash_pty",
                json!({
                    "command": "curl -u admin:hunter2hunter2 https://internal",
                    "env": {"DATABASE_URL": "postgres://app:chg-me-please-123@db/internal", "GITHUB_TOKEN": "ghp_abcdefghijklmnopqrstuvwxyz012345"},
                    "password": "hunter2hunter2",
                    "api_key": "QUJDREVGR0hJSktMTU5PUFFSU1Q",
                    "nested": {"auth_token": ["zyxwvutsrqponml", {"client_secret": "short-but-explicit"}]}
                }),
            )],
            usage: TokenUsage::default(),
            finish_reason: FinishReason::ToolCalls,
            reasoning_content: None,
            opaque_state: None,
        },
    );
    let mut metadata = BTreeMap::new();
    metadata.insert("token".to_owned(), json!("abcdefghijklmnopqrst"));
    let meta_event = EventEnvelope::new(
        None,
        AgentId::from_string("worker"),
        ExecutorKind::Native,
        EventPayload::UserInput { content: "hello".to_owned(), metadata },
    );
    let frames = vec![
        ServerFrame::EventDelta { seq: 1, event: ev },
        ServerFrame::EventDelta { seq: 2, event: meta_event },
        ServerFrame::PendingHitl {
            request_id: "r".to_owned(),
            prompt: "run with password=hunter2hunter2?".to_owned(),
            high_risk_reason: "api_key=QUJDREVGR0hJSktMTU5PUFFSU1Q".to_owned(),
            options: Vec::new(),
            default_option: None,
            high_risk: false,
            is_ask_user: false,
        },
    ];
    let mut leaks = Vec::new();
    for frame in &frames {
        for (transport, wire) in [
            ("ndjson", encode_server_frame(frame, &redactor).unwrap()),
            ("websocket", encode_server_frame_inline(frame, &redactor).unwrap()),
        ] {
            for secret in [
                "hunter2hunter2",
                "chg-me-please-123",
                "ghp_abcdefghijklmnopqrstuvwxyz012345",
                "QUJDREVGR0hJSktMTU5PUFFSU1Q",
                "zyxwvutsrqponml",
                "abcdefghijklmnopqrst",
            ] {
                if wire.contains(secret) {
                    leaks.push(format!("{transport}: {secret}"));
                }
            }
        }
    }
    assert!(
        leaks.is_empty(),
        "CONFIRMED BUG RT-DAEMON-01 (daemon/src/protocol.rs OutboundRedactor::redact_value): the default \
         tree walk only rewrites string *values* and never looks at object *keys*, so a secret that \
         sits in the value of a sensitive key (`password`, `api_key`, `token`, `auth_token`, \
         `client_secret`, env maps ...) is not matched by the `key[:=]value` regex and leaves the \
         daemon verbatim on NDJSON, WebSocket and webhook payloads. Leaked: {leaks:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// end-to-end: the same leak through the real serve_connection loop
// ---------------------------------------------------------------------------------------------

struct Client {
    rd: BufReader<tokio::io::ReadHalf<DuplexStream>>,
    wr: tokio::io::WriteHalf<DuplexStream>,
    _task: JoinHandle<DaemonResult<()>>,
}

async fn connect(host: &Arc<DaemonSessionHost>) -> Client {
    let (client, server) = tokio::io::duplex(1 << 16);
    let (srd, swr) = split(server);
    let task = tokio::spawn(serve_connection(Arc::clone(host), srd, swr));
    let (crd, cwr) = split(client);
    Client { rd: BufReader::new(crd), wr: cwr, _task: task }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bug_daemon_01b_keyed_secret_in_a_tool_call_reaches_attached_clients_verbatim() {
    let (backend, notify_rx) = MockSessionBackend::new(SessionId::new());
    let host = DaemonSessionHost::start(
        Arc::clone(&backend) as Arc<dyn DaemonSessionBackend>,
        notify_rx,
        DaemonHostConfig::default(),
    );
    let mut c = connect(&host).await;
    c.wr.write_all(b"{\"type\":\"hello\",\"protocol_version\":1,\"client_os\":\"t\"}\n").await.unwrap();
    let mut welcome = String::new();
    tokio::time::timeout(SOON, c.rd.read_line(&mut welcome)).await.unwrap().unwrap();
    assert!(welcome.contains("\"welcome\""), "{welcome}");

    let ev = EventEnvelope::new(
        None,
        AgentId::from_string("worker"),
        ExecutorKind::Native,
        EventPayload::ModelResponse {
            model: "m".to_owned(),
            content: String::new(),
            tool_calls: vec![ToolCallSpec::new(
                ToolCallId::from_string("c1"),
                "bash_pty",
                json!({"command": "true", "password": "hunter2hunter2"}),
            )],
            usage: TokenUsage::default(),
            finish_reason: FinishReason::ToolCalls,
            reasoning_content: None,
            opaque_state: None,
        },
    );
    backend.emit_event(ev).await.unwrap();
    let mut delta = String::new();
    tokio::time::timeout(SOON, c.rd.read_line(&mut delta)).await.unwrap().unwrap();
    assert!(delta.contains("\"event_delta\""), "{delta}");
    assert!(
        !delta.contains("hunter2hunter2"),
        "CONFIRMED BUG RT-DAEMON-01: the attached client received the keyed secret verbatim: {delta}"
    );
}
