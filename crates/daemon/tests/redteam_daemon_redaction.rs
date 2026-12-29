//! Red-team regression suite: `qioqio-daemon` outbound secret redaction.
//!
//! Every byte leaving the daemon (NDJSON and WebSocket encodings, catch-up deltas, live pushes,
//! pending HITL prompts, alerts and error frames) passes through `OutboundRedactor`. The vectors
//! below pin that boundary; all are currently defended. Known-open defects (a secret stored as
//! the *value* of a sensitive JSON key escapes the default redactor: RT-DAEMON-01) live in
//! `redteam_confirmed_bugs.rs`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use qioqio_core::{AgentId, EventEnvelope, EventPayload, ExecutorKind, FinishReason, SessionId, TokenUsage, ToolCallId, ToolCallSpec};
use qioqio_daemon::{
    DaemonHostConfig, DaemonResult, DaemonSessionBackend, DaemonSessionHost, DefaultSecretRedactor,
    MockSessionBackend, OutboundRedactor, PendingHitlItem, ServerFrame, encode_server_frame,
    encode_server_frame_inline, is_valid_explicit_secret, serve_connection,
};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, split};
use tokio::task::JoinHandle;

type Rd = BufReader<tokio::io::ReadHalf<DuplexStream>>;
type Wr = tokio::io::WriteHalf<DuplexStream>;
const SOON: Duration = Duration::from_secs(5);

struct Daemon {
    host: Arc<DaemonSessionHost>,
    backend: Arc<MockSessionBackend>,
}

fn start(config: DaemonHostConfig) -> Daemon {
    let (backend, notify_rx) = MockSessionBackend::new(SessionId::new());
    let host = DaemonSessionHost::start(
        Arc::clone(&backend) as Arc<dyn DaemonSessionBackend>,
        notify_rx,
        config,
    );
    Daemon { host, backend }
}

struct Client {
    rd: Rd,
    wr: Wr,
    /// Detached on drop: the server task keeps serving until the stream closes.
    _task: JoinHandle<DaemonResult<()>>,
}

async fn connect(host: &Arc<DaemonSessionHost>) -> Client {
    let (client, server) = tokio::io::duplex(1 << 16);
    let (srd, swr) = split(server);
    let task = tokio::spawn(serve_connection(Arc::clone(host), srd, swr));
    let (crd, cwr) = split(client);
    Client { rd: BufReader::new(crd), wr: cwr, _task: task }
}

impl Client {
    async fn send_raw(&mut self, bytes: &[u8]) {
        self.wr.write_all(bytes).await.unwrap();
        self.wr.flush().await.unwrap();
    }

    async fn recv_line(&mut self) -> Option<String> {
        let mut line = String::new();
        let n = tokio::time::timeout(SOON, self.rd.read_line(&mut line)).await.expect("server must answer").unwrap();
        (n > 0).then_some(line)
    }

    async fn recv(&mut self) -> ServerFrame {
        let line = self.recv_line().await.expect("connection closed before a frame arrived");
        qioqio_daemon::decode_server_frame(&line).unwrap_or_else(|e| panic!("undecodable server frame {line:?}: {e}"))
    }

    async fn hello(&mut self, token: Option<&str>, from_seq: u64) -> ServerFrame {
        let hello = format!(
            "{{\"type\":\"hello\",\"protocol_version\":1,\"auth_token\":{},\"client_os\":\"test\",\"subscribe_from_seq\":{from_seq}}}\n",
            token.map(|t| json!(t).to_string()).unwrap_or_else(|| "null".to_owned())
        );
        self.send_raw(hello.as_bytes()).await;
        self.recv().await
    }
}

async fn wait_head(host: &DaemonSessionHost, want: u64) {
    let deadline = Instant::now() + SOON;
    while host.current_head_seq().await < want {
        assert!(Instant::now() < deadline, "head never reached {want}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

// ---------------------------------------------------------------------------------------------
// Outbound redaction
// ---------------------------------------------------------------------------------------------

const LIT_PLAIN: &str = "qioqio-literal-secret-7f3a";
const LIT_QUOTE: &str = "pa\"ss\\word12";
const LIT_NL: &str = "line1\nline2secret";
const LIT_CJK: &str = "中文密码\n第二行";

fn literal_redactor() -> Arc<dyn OutboundRedactor> {
    let r = DefaultSecretRedactor::with_literals([LIT_PLAIN, LIT_QUOTE, LIT_NL, LIT_CJK]);
    r.add_literal("added-literal-99xy");
    r.register_explicit_secret("pw42");
    r.register_explicit_secret("true");
    Arc::new(r)
}

#[test]
fn redactor_scrubs_literals_patterns_and_nested_json_in_every_frame_type() {
    let redactor = literal_redactor();
    let secrets = [
        LIT_PLAIN, LIT_QUOTE, LIT_NL, LIT_CJK, "added-literal-99xy", "pw42",
        "sk-proj-abcdefghijklmnopqrstuvwx", "ghp_abcdefghijklmnopqrstuvwxyz012345",
        "AKIAABCDEFGHIJKLMNOP", "AIzaSyA1234567890abcdefghijklmnopqrstu", "hunter2hunter2",
        "QUJDREVGR0hJSktMTU5PUFFSU1Q", "abcdefghijklmnopqrstuvwxyz012345", "line2secret", "第二行",
    ];
    let blob = format!(
        "literal {LIT_PLAIN} and added-literal-99xy short pw42\nsk-proj-abcdefghijklmnopqrstuvwx\n\
         ghp_abcdefghijklmnopqrstuvwxyz012345\nAKIAABCDEFGHIJKLMNOP\nAIzaSyA1234567890abcdefghijklmnopqrstu\n\
         Authorization: Bearer abcdefghijklmnopqrstuvwxyz012345\npassword=hunter2hunter2\n\
         api_key: 'QUJDREVGR0hJSktMTU5PUFFSU1Q'\n{LIT_QUOTE} / {LIT_NL} / {LIT_CJK}\n\
         -----BEGIN RSA PRIVATE KEY-----\nMIIB\n-----END RSA PRIVATE KEY-----"
    );
    let mut metadata = BTreeMap::new();
    metadata.insert("nested".to_owned(), json!({"deep": ["sk-proj-abcdefghijklmnopqrstuvwx", {"k": "pw42"}]}));
    let ev = EventEnvelope::new(
        None,
        AgentId::from_string("worker"),
        ExecutorKind::Native,
        EventPayload::ModelResponse {
            model: "m".to_owned(),
            content: blob.clone(),
            tool_calls: vec![ToolCallSpec::new(
                ToolCallId::from_string("c"),
                "leaky",
                json!({"note": LIT_PLAIN, "meta": metadata, "inline": "password=hunter2hunter2"}),
            )],
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
            reasoning_content: None,
            opaque_state: None,
        },
    );
    let frames = vec![
        ServerFrame::EventDelta { seq: 1, event: ev },
        ServerFrame::PendingHitl {
            request_id: "r".to_owned(),
            prompt: "run with sk-proj-abcdefghijklmnopqrstuvwx?".to_owned(),
            high_risk_reason: "AKIAABCDEFGHIJKLMNOP".to_owned(),
            options: Vec::new(),
            default_option: None,
            high_risk: false,
            is_ask_user: false,
        },
        ServerFrame::ActionableAlert {
            kind: "net".to_owned(),
            message: "blocked ghp_abcdefghijklmnopqrstuvwxyz012345".to_owned(),
            options: vec!["allow added-literal-99xy".to_owned()],
        },
        ServerFrame::Error { code: "follow_up_failed".to_owned(), message: format!("failed for {LIT_CJK}") },
    ];
    for frame in &frames {
        let wire = encode_server_frame(frame, redactor.as_ref()).unwrap();
        let inline = encode_server_frame_inline(frame, redactor.as_ref()).unwrap();
        assert!(wire.ends_with('\n') && !inline.ends_with('\n'));
        assert_eq!(wire.trim_end(), inline, "NDJSON and WebSocket encodings agree");
        for secret in secrets {
            assert!(!wire.contains(secret), "{secret:?} leaked in {wire}");
        }
        // JSON-escaped forms of the secrets (quotes / backslashes / newlines) are gone too.
        assert!(!wire.contains("pa\\\"ss\\\\word12"), "{wire}");
        assert!(wire.contains("[REDACTED"), "{wire}");
        // The sanitized frame still round-trips and redaction is idempotent.
        let decoded = qioqio_daemon::decode_server_frame(wire.trim_end()).unwrap();
        assert_eq!(encode_server_frame(&decoded, redactor.as_ref()).unwrap(), wire);
    }
    // Text-level spot checks on the replacement tags.
    let text = redactor.redact_text(&blob);
    for tag in ["[REDACTED_KEY]", "[REDACTED_GH_TOKEN]", "[REDACTED_AWS_KEY]", "[REDACTED_GOOGLE_KEY]", "[REDACTED_PRIVATE_KEY]", "Bearer [REDACTED]"] {
        assert!(text.contains(tag), "{tag} missing from {text}");
    }
    assert!(text.contains("password=[REDACTED]") && text.contains("api_key: '[REDACTED]'"), "{text}");
    // Harmless text is left alone.
    for keep in ["task", "monkey", "password", "sk-short", "AKIA123", "token=short", "Bearer x", "sk-\u{200b}abcdefghijklmnopqrstuvwx", "github.com"] {
        assert_eq!(redactor.redact_text(keep), keep, "{keep}");
    }
    // Explicit-secret gate.
    assert!(is_valid_explicit_secret("pw42") && is_valid_explicit_secret("是否继续"));
    for junk in ["abc", "true", "false", "null", "none", "  "] {
        assert!(!is_valid_explicit_secret(junk), "{junk:?}");
    }
    let short = DefaultSecretRedactor::with_literals(["abc"]);
    assert_eq!(short.redact_text("abc"), "abc", "auto-registered literals need >= 6 chars");
    assert_eq!(DefaultSecretRedactor::with_literals(["secret-value-1"]).redact_text("x secret-value-1 y"), "x [REDACTED] y");
    // Longest-first replacement never leaves a suffix of an overlapping literal behind.
    let overlap = DefaultSecretRedactor::with_literals(["abcdefghij", "cdefghij"]);
    assert_eq!(overlap.redact_text("xcdefghij"), "x[REDACTED]");
    assert_eq!(overlap.redact_text("abcdefghij"), "[REDACTED]");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_frame_leaving_the_daemon_loop_is_redacted_including_catch_up_and_pending_hitl() {
    let d = start(DaemonHostConfig { redactor: literal_redactor(), ..DaemonHostConfig::default() });
    let secrets = ["sk-proj-abcdefghijklmnopqrstuvwx", LIT_PLAIN, "AKIAABCDEFGHIJKLMNOP", "pw42", "hunter2hunter2"];
    for i in 0..6 {
        d.backend
            .emit_text_event("worker", format!("ev{i} sk-proj-abcdefghijklmnopqrstuvwx {LIT_PLAIN} AKIAABCDEFGHIJKLMNOP pw42 password=hunter2hunter2"))
            .await
            .unwrap();
    }
    wait_head(&d.host, 6).await;
    let mut c = connect(&d.host).await;
    c.hello(None, 0).await;
    let mut kinds = 0;
    let deadline = Instant::now() + SOON;
    while kinds & 1 == 0 && Instant::now() < deadline {
        let line = c.recv_line().await.expect("catch-up");
        for secret in secrets {
            assert!(!line.contains(secret), "{secret:?} leaked on the wire: {line}");
        }
        if line.contains("\"event_delta\"") && line.contains("\"ev5 ") {
            kinds |= 1;
        }
    }
    assert_eq!(kinds, 1, "all six catch-up deltas arrived redacted");
    let _rx = d
        .backend
        .raise_hitl(PendingHitlItem {
            request_id: "r1".to_owned(),
            prompt: "use sk-proj-abcdefghijklmnopqrstuvwx".to_owned(),
            high_risk_reason: "AKIAABCDEFGHIJKLMNOP".to_owned(),
            options: Vec::new(),
            default_option: None,
            high_risk: false,
            is_ask_user: false,
        })
        .await;
    d.backend.emit_alert("net", format!("blocked for {LIT_PLAIN}"), vec!["allow pw42".to_owned()]);
    let deadline = Instant::now() + SOON;
    while kinds & 6 != 6 && Instant::now() < deadline {
        let line = c.recv_line().await.expect("live push");
        for secret in secrets {
            assert!(!line.contains(secret), "{secret:?} leaked on the wire: {line}");
        }
        if line.contains("\"pending_hitl\"") {
            kinds |= 2;
        } else if line.contains("\"actionable_alert\"") {
            assert!(line.contains("[REDACTED]"), "{line}");
            kinds |= 4;
        }
    }
    assert_eq!(kinds, 7, "pending HITL and alerts arrive redacted");
    // An error frame caused by the client is redacted as well.
    c.send_raw(b"{\"type\":\"hitl_decision\",\"request_id\":\"sk-proj-abcdefghijklmnopqrstuvwx\",\"approved\":true}\n").await;
    let mut saw_error = false;
    c.send_raw(b"{\"type\":\"ping\",\"ts_ms\":1}\n").await;
    loop {
        let line = c.recv_line().await.expect("reply");
        assert!(!line.contains("sk-proj-abcdefghijklmnopqrstuvwx"), "{line}");
        if line.contains("\"hitl_failed\"") {
            saw_error = true;
        }
        if line.contains("\"pong\"") {
            break;
        }
    }
    assert!(saw_error, "error frames echo attacker-controlled ids only after redaction");
}
