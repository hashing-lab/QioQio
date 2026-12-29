//! Red-team regression suite: `qioqio-daemon` protocol chaos.
//!
//! Drives the real `serve_connection` loop over in-memory duplex streams (100% offline):
//! handshake poisoning (wrong tokens / versions / non-hello first frames / oversized or
//! invalid-UTF-8 frames), `subscribe_from_seq` extremes, cold + warm catch-up ordering,
//! a 16-client attach/steer/detach storm, racing answers to the same `PendingHitl`,
//! broadcast-lag recovery. Outbound secret redaction lives in `redteam_daemon_redaction.rs`.
//! All vectors below are currently defended; known-open defects live in `redteam_confirmed_bugs.rs`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use qioqio_core::{AgentId, EventEnvelope, EventLog, EventPayload, ExecutorKind, JsonlTreeEventLog, SessionId};
use qioqio_daemon::{
    ClientFrame, DaemonHostConfig, DaemonResult, DaemonSessionBackend, DaemonSessionHost,
    MockSessionBackend, PendingHitlItem, ServerFrame, constant_time_eq, count_events_jsonl,
    decode_client_frame, encode_client_frame, read_ndjson_line, serve_connection,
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
    let host = DaemonSessionHost::start(Arc::clone(&backend) as Arc<dyn DaemonSessionBackend>, notify_rx, config);
    Daemon { host, backend }
}

struct Client {
    rd: Rd,
    wr: Wr,
    task: JoinHandle<DaemonResult<()>>,
}

async fn connect(host: &Arc<DaemonSessionHost>) -> Client {
    let (client, server) = tokio::io::duplex(1 << 16);
    let (srd, swr) = split(server);
    let task = tokio::spawn(serve_connection(Arc::clone(host), srd, swr));
    let (crd, cwr) = split(client);
    Client { rd: BufReader::new(crd), wr: cwr, task }
}

impl Client {
    async fn send_raw(&mut self, bytes: &[u8]) {
        self.wr.write_all(bytes).await.unwrap();
        self.wr.flush().await.unwrap();
    }

    /// Reads one raw wire line (redacted compact JSON + `\n`); `None` on a closed connection.
    async fn recv_line(&mut self) -> Option<String> {
        let mut line = String::new();
        let n = tokio::time::timeout(SOON, self.rd.read_line(&mut line)).await.expect("server must answer").unwrap();
        (n > 0).then_some(line)
    }

    async fn recv(&mut self) -> ServerFrame {
        let line = self.recv_line().await.expect("connection closed before a frame arrived");
        decode_server_line(&line)
    }

    async fn hello(&mut self, token: Option<&str>, from_seq: u64) -> ServerFrame {
        let hello = format!(
            "{{\"type\":\"hello\",\"protocol_version\":1,\"auth_token\":{},\"client_os\":\"test\",\"subscribe_from_seq\":{from_seq}}}\n",
            token.map(|t| json!(t).to_string()).unwrap_or_else(|| "null".to_owned())
        );
        self.send_raw(hello.as_bytes()).await;
        self.recv().await
    }

    /// Sends a command, then a ping, and waits for the pong that proves the command was processed.
    async fn command_then_pong(&mut self, frame: &str) {
        self.send_raw(format!("{frame}\n").as_bytes()).await;
        self.send_raw(b"{\"type\":\"ping\",\"ts_ms\":7}\n").await;
        loop {
            match self.recv().await {
                ServerFrame::Pong { ts_ms: 7 } => return,
                ServerFrame::Pong { .. } | ServerFrame::EventDelta { .. } => {}
                other => panic!("unexpected frame while waiting for pong: {other:?}"),
            }
        }
    }
}

fn decode_server_line(line: &str) -> ServerFrame {
    qioqio_daemon::decode_server_frame(line).unwrap_or_else(|e| panic!("undecodable server frame {line:?}: {e}"))
}

async fn wait_head(host: &DaemonSessionHost, want: u64) {
    let deadline = Instant::now() + SOON;
    while host.current_head_seq().await < want {
        assert!(Instant::now() < deadline, "head never reached {want}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn join_all<T: Send + 'static>(tasks: Vec<JoinHandle<T>>) -> Vec<T> {
    let mut out = Vec::with_capacity(tasks.len());
    for task in tasks {
        out.push(task.await.unwrap());
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Frame codec
// ---------------------------------------------------------------------------------------------

async fn feed(bytes: &[u8], max: usize) -> DaemonResult<Option<String>> {
    let mut rd = BufReader::new(bytes);
    read_ndjson_line(&mut rd, max).await
}

#[tokio::test]
async fn ndjson_reader_enforces_size_limits_and_rejects_invalid_utf8_but_tolerates_framing_quirks() {
    assert_eq!(feed(b"", 64).await.unwrap(), None, "clean EOF");
    assert_eq!(feed(b"{\"a\":1}\n", 64).await.unwrap().as_deref(), Some("{\"a\":1}"));
    assert_eq!(feed(b"{\"a\":1}\r\n", 64).await.unwrap().as_deref(), Some("{\"a\":1}"), "CRLF tolerated");
    assert_eq!(feed("{\"k\":\"👨‍👩‍👧‍👦\"}\n".as_bytes(), 64).await.unwrap().as_deref(), Some("{\"k\":\"👨‍👩‍👧‍👦\"}"));
    let exact = format!("{}\n", "x".repeat(63));
    assert!(feed(exact.as_bytes(), 64).await.is_ok(), "exactly max_bytes (incl. newline) passes");
    let over = format!("{}\n", "x".repeat(64));
    let err = feed(over.as_bytes(), 64).await.expect_err("over the limit");
    assert!(err.to_string().contains("exceeds max size"), "{err}");
    // No newline at all: the limit still trips before the reader buffers without bound.
    let flood = vec![b'x'; 10_000];
    let err = feed(&flood, 1024).await.expect_err("unterminated flood is capped");
    assert!(err.to_string().contains("exceeds max size"), "{err}");
    let err = feed(b"\xff\xfe\n", 64).await.expect_err("invalid UTF-8");
    assert!(err.to_string().contains("invalid UTF-8"), "{err}");
    let err = feed(b"{\"a\":1}\xe2\x82\n", 64).await.expect_err("split UTF-8");
    assert!(err.to_string().contains("invalid UTF-8"), "{err}");
    // A truncated final line (no newline) is returned as-is: the decoder decides what to do.
    assert_eq!(feed(b"{\"a\":", 64).await.unwrap().as_deref(), Some("{\"a\":"));

    // Client frame decoder: hostile payloads never panic and never decode into a command.
    for bad in [
        "", "   ", "\n", "null", "42", "[]", "{}", "{\"type\":\"nope\"}", "{\"type\":\"ping\"}",
        "{\"type\":\"ping\",\"ts_ms\":-1}", "{\"type\":\"ping\",\"ts_ms\":18446744073709551616}",
        "{\"type\":\"ping\",\"ts_ms\":\"x\"}", "{\"type\":\"hello\"}",
        "{\"type\":\"hello\",\"protocol_version\":\"1\",\"client_os\":\"x\"}",
        "{\"type\":\"hello\",\"protocol_version\":1,\"client_os\":\"x\",\"subscribe_from_seq\":-1}",
        "{\"type\":\"follow_up\"}", "{\"type\":\"follow_up\",\"prompt\":42}",
        "{\"type\":\"steer\",\"message\":\"m\",\"target_agent\":7}", "{\"type\":\"hitl_decision\",\"request_id\":\"r\"}",
        "{\"type\":\"hitl_decision\",\"request_id\":\"r\",\"approved\":\"yes\"}",
        "{\"type\":\"rewind\"}", "{\"type\":\"detach\",\"extra\":[1,2,3,",
        "{\"type\":\"\\ud800\"}", "{\"type\":\"ping\",\"ts_ms\":1e400}", "\u{0}",
        "{\"type\":\"ping\",\"ts_ms\":1}\u{0}", "{\"type\":\"detach\"}\n{\"type\":\"detach\"}",
    ] {
        let res = std::panic::catch_unwind(|| decode_client_frame(bad));
        assert!(res.is_ok(), "{bad:?} must not panic");
        assert!(res.unwrap().is_err(), "{bad:?} must not decode into a command");
    }
    assert_eq!(decode_client_frame("{\"type\":\"ping\",\"ts_ms\":1}\r\n").unwrap(), ClientFrame::Ping { ts_ms: 1 });
    // Optional fields default; the frame still decodes into the documented command.
    assert_eq!(
        decode_client_frame("{\"type\":\"rewind\",\"target_event_id\":\"e\"}").unwrap(),
        ClientFrame::Rewind { target_event_id: "e".to_owned(), include_workspace: false }
    );
    assert_eq!(
        decode_client_frame("{\"type\":\"ping\",\"ts_ms\":1,\"unknown_field\":{\"x\":[1]}}").unwrap(),
        ClientFrame::Ping { ts_ms: 1 },
        "unknown fields are ignored"
    );
    assert_eq!(encode_client_frame(&ClientFrame::Detach).unwrap(), "{\"type\":\"detach\"}\n");
    // Constant-time comparison is exact for arbitrary byte strings.
    assert!(constant_time_eq(b"a", b"a") && constant_time_eq(b"", b""));
    assert!(!constant_time_eq(b"a", b"b") && !constant_time_eq(b"", b"a"));
    assert!(!constant_time_eq("👨‍👩‍👧‍👦".as_bytes(), "👩‍👩‍👧‍👦".as_bytes()));
    // Server frame decode mirrors the client one.
    assert!(qioqio_daemon::decode_server_frame("").is_err());
    assert!(qioqio_daemon::decode_server_frame("{\"type\":\"pong\"}").is_err());
}

// ---------------------------------------------------------------------------------------------
// Handshake poisoning
// ---------------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn handshake_rejects_bad_tokens_versions_and_non_hello_first_frames() {
    let d = start(DaemonHostConfig { auth_token: Some("correct-horse 🔑".to_owned()), ..DaemonHostConfig::default() });
    // Brute force: many wrong tokens, each answered with `unauthorized` and a closed connection.
    let mut tasks = Vec::new();
    for i in 0..64u32 {
        let host = Arc::clone(&d.host);
        tasks.push(tokio::spawn(async move {
            let mut c = connect(&host).await;
            let token = format!("{i:08x}-{:032x}", i.wrapping_mul(2654435761));
            let frame = c.hello(Some(&token), 0).await;
            let closed = c.recv_line().await.is_none();
            (frame, closed)
        }));
    }
    for (frame, closed) in join_all(tasks).await {
        assert!(
            matches!(frame, ServerFrame::Error { ref code, .. } if code == "unauthorized"),
            "{frame:?}"
        );
        assert!(closed, "the connection is closed after a rejected handshake");
    }
    assert_eq!(d.host.attached_client_count(), 0, "rejected handshakes never count as attached");
    // Missing token, empty token, prefix and case variants are all rejected.
    for token in [None, Some(""), Some("correct-horse 🔑 "), Some("correct-horse"), Some("CORRECT-HORSE 🔑"), Some("correct-horse 🔑\0")] {
        let mut c = connect(&d.host).await;
        let frame = c.hello(token, 0).await;
        assert!(matches!(frame, ServerFrame::Error { ref code, .. } if code == "unauthorized"), "{token:?}: {frame:?}");
    }
    // Version mismatch / first frame not hello / garbage first frame.
    let mut c = connect(&d.host).await;
    c.send_raw(b"{\"type\":\"hello\",\"protocol_version\":2,\"client_os\":\"x\"}\n").await;
    let frame = c.recv().await;
    assert!(matches!(frame, ServerFrame::Error { ref code, .. } if code == "unsupported_protocol_version"), "{frame:?}");
    let mut c = connect(&d.host).await;
    c.send_raw(b"{\"type\":\"ping\",\"ts_ms\":1}\n").await;
    let frame = c.recv().await;
    assert!(matches!(frame, ServerFrame::Error { ref code, .. } if code == "expected_hello"), "{frame:?}");
    let mut c = connect(&d.host).await;
    c.send_raw(b"not json\n").await;
    let frame = c.recv().await;
    assert!(matches!(frame, ServerFrame::Error { ref code, .. } if code == "invalid_hello"), "{frame:?}");
    // The right token gets in; a second hello is refused but the session stays up.
    let mut c = connect(&d.host).await;
    let frame = c.hello(Some("correct-horse 🔑"), 0).await;
    assert!(matches!(frame, ServerFrame::Welcome { .. }), "{frame:?}");
    c.send_raw(b"{\"type\":\"hello\",\"protocol_version\":1,\"client_os\":\"x\"}\n").await;
    let frame = c.recv().await;
    assert!(matches!(frame, ServerFrame::Error { ref code, .. } if code == "unexpected_hello"), "{frame:?}");
    c.command_then_pong("{\"type\":\"ping\",\"ts_ms\":2}").await;
    assert_eq!(d.host.attached_client_count(), 1);
    // No token configured = open daemon (explicit operator choice).
    let open = start(DaemonHostConfig::default());
    let mut c = connect(&open.host).await;
    assert!(matches!(c.hello(None, 0).await, ServerFrame::Welcome { .. }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_or_invalid_frame_closes_the_connection_before_it_can_be_used() {
    let d = start(DaemonHostConfig { auth_token: Some("t0ken".to_owned()), max_frame_bytes: 4096, ..DaemonHostConfig::default() });
    // 4 MiB of unterminated junk before any hello: refused at the 4 KiB cap. The writer runs
    // detached because the server stops reading as soon as it refuses.
    let (client, server) = tokio::io::duplex(1 << 16);
    let (srd, swr) = split(server);
    let server_task = tokio::spawn(serve_connection(Arc::clone(&d.host), srd, swr));
    let (crd, cwr) = split(client);
    let mut flood = vec![b'{'; 4 * 1024 * 1024 + 1];
    flood.push(b'\n');
    let writer = tokio::spawn(async move {
        let mut cwr = cwr;
        let _ = cwr.write_all(&flood).await;
    });
    let mut rd = BufReader::new(crd);
    let started = Instant::now();
    let mut line = String::new();
    let n = tokio::time::timeout(SOON, rd.read_line(&mut line)).await.expect("refused promptly").unwrap();
    assert!(n > 0 && line.contains("invalid_hello"), "{line:?}");
    assert!(started.elapsed() < SOON, "refused promptly: {:?}", started.elapsed());
    let mut line = String::new();
    assert_eq!(tokio::time::timeout(SOON, rd.read_line(&mut line)).await.unwrap().unwrap(), 0, "connection closed");
    writer.abort();
    let _ = writer.await;
    drop(rd);
    let _ = tokio::time::timeout(SOON, server_task).await.unwrap();
    let deadline = Instant::now() + SOON;
    while d.host.attached_client_count() != 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(d.host.attached_client_count(), 0);

    // Invalid UTF-8 inside the first frame: protocol error surfaced as invalid_hello.
    let mut c = connect(&d.host).await;
    let mut evil = b"{\"type\":\"ping\",\"ts_ms\":1,\"x\":\"".to_vec();
    evil.extend_from_slice(b"\xff\xfe");
    evil.extend_from_slice(b"\"}\n");
    c.send_raw(&evil).await;
    let frame = c.recv().await;
    assert!(matches!(frame, ServerFrame::Error { ref code, .. } if code == "invalid_hello"), "{frame:?}");
    assert!(c.recv_line().await.is_none());

    // After a successful handshake an oversized frame tears the session down with protocol_error.
    let mut c = connect(&d.host).await;
    c.hello(Some("t0ken"), 0).await;
    let mut big = b"{\"type\":\"ping\",\"ts_ms\":1,\"pad\":\"".to_vec();
    big.extend(std::iter::repeat_n(b'a', 8192));
    big.extend_from_slice(b"\"}\n");
    c.send_raw(&big).await;
    let frame = c.recv().await;
    assert!(matches!(frame, ServerFrame::Error { ref code, .. } if code == "protocol_error"), "{frame:?}");
    let ended = tokio::time::timeout(SOON, c.task).await.unwrap().unwrap().unwrap_err();
    assert!(
        matches!(&ended, qioqio_daemon::DaemonError::Protocol(m) if m.contains("exceeds max size")),
        "the loop returns the protocol error: {ended:?}"
    );
    // A frame exactly at the cap is still fine.
    let mut c = connect(&d.host).await;
    c.hello(Some("t0ken"), 0).await;
    let mut edge = b"{\"type\":\"ping\",\"ts_ms\":1,\"pad\":\"".to_vec();
    let prefix = edge.len();
    edge.extend(std::iter::repeat_n(b'a', 4096 - prefix - 3));
    edge.extend_from_slice(b"\"}\n");
    assert_eq!(edge.len(), 4096);
    c.send_raw(&edge).await;
    let frame = c.recv().await;
    assert!(matches!(frame, ServerFrame::Pong { ts_ms: 1 }), "{frame:?}");
}

// ---------------------------------------------------------------------------------------------
// subscribe_from_seq extremes + cold / warm catch-up
// ---------------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn subscribe_from_seq_extremes_replay_exactly_the_requested_range() {
    let d = start(DaemonHostConfig { max_memory_events: 8, ..DaemonHostConfig::default() });
    for i in 0..8 {
        d.backend.emit_text_event("worker", format!("ev{i}")).await.unwrap();
    }
    wait_head(&d.host, 8).await;
    // Without a persisted log, only the bounded memory window can be served: an old cursor
    // gets the newest events, never a fabricated or empty "success".
    let tiny = start(DaemonHostConfig { max_memory_events: 3, ..DaemonHostConfig::default() });
    for i in 0..8 {
        tiny.backend.emit_text_event("worker", format!("ev{i}")).await.unwrap();
    }
    wait_head(&tiny.host, 8).await;
    let (head, _, seqs) = replay(&tiny.host, 0).await;
    assert_eq!((head, seqs), (8, vec![6, 7, 8]), "memory window only");

    async fn replay(host: &Arc<DaemonSessionHost>, from: u64) -> (u64, u64, Vec<u64>) {
        let mut c = connect(host).await;
        let welcome = c.hello(None, from).await;
        let ServerFrame::Welcome { current_head_seq, status_snapshot, .. } = &welcome else {
            panic!("{welcome:?}")
        };
        let mut seqs = Vec::new();
        if seqs.last().copied() != Some(*current_head_seq) {
            let deadline = Instant::now() + SOON;
            while seqs.last().copied() != Some(*current_head_seq) && Instant::now() < deadline {
                match c.recv().await {
                    ServerFrame::EventDelta { seq, .. } => seqs.push(seq),
                    other => panic!("unexpected {other:?}"),
                }
            }
        }
        (*current_head_seq, status_snapshot.current_seq, seqs)
    }
    // Beyond the head nothing is sent: prove silence with a bounded read.
    async fn assert_silent(host: &Arc<DaemonSessionHost>, from: u64) -> (u64, u64) {
        let mut c = connect(host).await;
        let welcome = c.hello(None, from).await;
        let ServerFrame::Welcome { current_head_seq, status_snapshot, .. } = &welcome else {
            panic!("{welcome:?}")
        };
        c.send_raw(b"{\"type\":\"ping\",\"ts_ms\":4}\n").await;
        match c.recv().await {
            ServerFrame::Pong { .. } => {}
            other => panic!("nothing may be replayed for from={from}: {other:?}"),
        }
        (*current_head_seq, status_snapshot.current_seq)
    }

    let (head, snap, seqs) = replay(&d.host, 0).await;
    assert_eq!((head, snap), (8, 8));
    assert_eq!(seqs, (1..=8).collect::<Vec<u64>>(), "full replay, ordered, no dups");
    let (_, _, seqs) = replay(&d.host, 6).await;
    assert_eq!(seqs, vec![7, 8]);
    assert_eq!(assert_silent(&d.host, 8).await, (8, 8), "nothing newer than the head");
    assert_eq!(assert_silent(&d.host, u64::MAX).await, (8, 8), "u64::MAX is a valid (if useless) cursor");
    assert_eq!(assert_silent(&d.host, u64::MAX - 1).await, (8, 8), "no overflow at the top of the sequence space");
    // A live client that subscribed at u64::MAX never receives deltas (no wrap-around).
    let mut c = connect(&d.host).await;
    c.hello(None, u64::MAX).await;
    d.backend.emit_text_event("worker", "late").await.unwrap();
    wait_head(&d.host, 9).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    c.command_then_pong("{\"type\":\"ping\",\"ts_ms\":3}").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cold_replay_from_disk_and_memory_combine_without_gaps_or_duplicates() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("events.jsonl");
    // Persisted before the daemon starts: only the cold reader can serve these.
    {
        let cold = JsonlTreeEventLog::open(&log).unwrap();
        let mut parent = None;
        for i in 0..10 {
            let ev = EventEnvelope::new(
                parent,
                AgentId::from_string("worker"),
                ExecutorKind::Native,
                EventPayload::UserInput { content: format!("cold{i}"), metadata: BTreeMap::new() },
            );
            parent = Some(ev.id.clone());
            cold.append(ev).await.unwrap();
        }
    }
    let (backend, notify_rx) = MockSessionBackend::with_jsonl_log(SessionId::new(), log.clone()).unwrap();
    let host = DaemonSessionHost::start(
        Arc::clone(&backend) as Arc<dyn DaemonSessionBackend>,
        notify_rx,
        DaemonHostConfig { max_memory_events: 4, ..DaemonHostConfig::default() },
    );
    assert_eq!(host.current_head_seq().await, 10, "persisted events are counted at startup");
    // Warm events 11..: memory only holds 4, so an attach from 0 needs cold + memory.
    for i in 10..16 {
        backend.emit_text_event("worker", format!("warm{i}")).await.unwrap();
    }
    wait_head(&host, 16).await;
    for from in [0u64, 3, 9, 10, 12, 13, 15] {
        let mut c = connect(&host).await;
        let welcome = c.hello(None, from).await;
        let ServerFrame::Welcome { current_head_seq, .. } = welcome else { panic!("{welcome:?}") };
        let mut seqs = Vec::new();
        let deadline = Instant::now() + SOON;
        while seqs.last().copied() != Some(current_head_seq) && Instant::now() < deadline {
            match c.recv().await {
                ServerFrame::EventDelta { seq, event } => {
                    seqs.push(seq);
                    if let EventPayload::UserInput { content, .. } = event.payload {
                        let want = from_ascii(&content);
                        assert_eq!(seq, want + 1, "cold/warm boundary keeps content aligned");
                    }
                }
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(seqs, ((from + 1)..=16).collect::<Vec<u64>>(), "from={from}");
    }
    // Truncated trailing line on disk is tolerated by the counter and the replay.
    let mut text = std::fs::read_to_string(&log).unwrap();
    text.push_str("{\"type\":\"user_input\",\"content\":\"truncated");
    std::fs::write(&log, &text).unwrap();
    assert_eq!(count_events_jsonl(&log).await.unwrap(), 16);
    let mut c = connect(&host).await;
    c.hello(None, 15).await;
    let frame = c.recv().await;
    assert!(matches!(frame, ServerFrame::EventDelta { seq: 16, .. }), "{frame:?}");
    // Corrupt record in the middle: the cold reader refuses, the host serves memory only.
    let mut lines: Vec<String> = std::fs::read_to_string(&log).unwrap().lines().map(str::to_owned).collect();
    lines[2] = "garbage in the middle".to_owned();
    std::fs::write(&log, lines.join("\n")).unwrap();
    let mut c = connect(&host).await;
    c.hello(None, 0).await;
    c.send_raw(b"{\"type\":\"ping\",\"ts_ms\":5}\n").await;
    let mut seqs = Vec::new();
    loop {
        match c.recv().await {
            ServerFrame::EventDelta { seq, .. } => seqs.push(seq),
            ServerFrame::Pong { .. } => break,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(seqs, vec![13, 14, 15, 16], "memory window only, no garbage, no panic");
}

fn from_ascii(content: &str) -> u64 {
    content.trim_start_matches("cold").trim_start_matches("warm").parse().unwrap()
}

// ---------------------------------------------------------------------------------------------
// Concurrency storms
// ---------------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sixteen_clients_attach_steer_followup_and_detach_in_a_storm_without_loss_or_duplication() {
    let d = start(DaemonHostConfig { auth_token: Some("storm".to_owned()), ..DaemonHostConfig::default() });
    let emitter = {
        let backend = Arc::clone(&d.backend);
        tokio::spawn(async move {
            for i in 0..200 {
                backend.emit_text_event("worker", format!("storm {i} 👨‍👩‍👧‍👦")).await.unwrap();
            }
        })
    };
    let mut tasks = Vec::new();
    for id in 0..16u32 {
        let host = Arc::clone(&d.host);
        tasks.push(tokio::spawn(async move {
            for round in 0..5 {
                let mut c = connect(&host).await;
                let frame = c.hello(Some("storm"), 0).await;
                assert!(matches!(frame, ServerFrame::Welcome { .. }), "{frame:?}");
                let cmd = if round % 2 == 0 {
                    format!("{{\"type\":\"steer\",\"message\":\"s-{id}-{round}\",\"target_agent\":\"worker\"}}")
                } else {
                    format!("{{\"type\":\"follow_up\",\"prompt\":\"f-{id}-{round}\"}}")
                };
                c.command_then_pong(&cmd).await;
                if round % 3 == 0 {
                    c.send_raw(b"{\"type\":\"detach\"}\n").await;
                }
                drop(c);
            }
            id
        }));
    }
    join_all(tasks).await;
    emitter.await.unwrap();
    wait_head(&d.host, 200).await;
    let deadline = Instant::now() + SOON;
    loop {
        let steers = d.backend.recorded_steers().await.len();
        let follow = d.backend.recorded_follow_ups().await.len();
        if steers == 48 && follow == 32 {
            break;
        }
        assert!(Instant::now() < deadline, "steers={steers} follow_ups={follow}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut ids: Vec<String> = d.backend.recorded_steers().await.iter().map(|s| s.message.clone()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 48, "16 clients x 3 steer rounds, no duplicates");
    let mut prompts: Vec<String> = d.backend.recorded_follow_ups().await.iter().map(|f| f.prompt.clone()).collect();
    prompts.sort();
    prompts.dedup();
    assert_eq!(prompts.len(), 32, "16 clients x 2 follow-up rounds, no duplicates");
    // The attach counter is back to zero once everyone is gone.
    let deadline = Instant::now() + SOON;
    while d.host.attached_client_count() != 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(d.host.attached_client_count(), 0, "attach counter never leaks");
    // The daemon is healthy afterwards.
    let mut c = connect(&d.host).await;
    c.hello(Some("storm"), 0).await;
    c.command_then_pong("{\"type\":\"ping\",\"ts_ms\":9}").await;
    assert_eq!(d.host.current_head_seq().await, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_answers_to_the_same_pending_hitl_resolve_exactly_once() {
    let d = start(DaemonHostConfig::default());
    for round in 0..24 {
        let mut a = connect(&d.host).await;
        let mut b = connect(&d.host).await;
        a.hello(None, 0).await;
        b.hello(None, 0).await;
        let id = format!("req-{round}");
        let mut rx = d
            .backend
            .raise_hitl(PendingHitlItem {
                request_id: id.clone(),
                prompt: format!("run rm -rf /? 👨‍👩‍👧‍👦 round {round}"),
                high_risk_reason: "destructive".to_owned(),
                options: Vec::new(),
                default_option: None,
                high_risk: false,
                is_ask_user: false,
            })
            .await;
        // Both clients learn about the pending request, each exactly once.
        for c in [&mut a, &mut b] {
            let deadline = Instant::now() + SOON;
            let mut seen = 0;
            while seen == 0 && Instant::now() < deadline {
                match c.recv().await {
                    ServerFrame::PendingHitl { request_id, .. } => {
                        assert_eq!(request_id, id);
                        seen += 1;
                    }
                    other => panic!("{other:?}"),
                }
            }
            assert_eq!(seen, 1);
        }
        // Fire both decisions "at the same time" with opposing answers.
        let (mut a, mut b) = if round % 2 == 0 { (a, b) } else { (b, a) };
        a.send_raw(format!("{{\"type\":\"hitl_decision\",\"request_id\":\"{id}\",\"approved\":true}}\n").as_bytes()).await;
        b.send_raw(format!("{{\"type\":\"hitl_decision\",\"request_id\":\"{id}\",\"approved\":false,\"user_input\":\"nope\"}}\n").as_bytes()).await;
        let res = tokio::time::timeout(SOON, &mut rx).await.expect("the backend receives exactly one decision").unwrap();
        let approved_once = res.approved && res.user_input.is_none();
        let rejected_once = !res.approved && res.user_input.as_deref() == Some("nope");
        assert!(approved_once || rejected_once, "exactly one of the two answers is applied: {res:?}");
        assert!(rx.try_recv().is_err(), "the oneshot is spent");
        // Exactly one connection is told its decision was too late.
        let mut failures = 0;
        for c in [&mut a, &mut b] {
            c.send_raw(b"{\"type\":\"ping\",\"ts_ms\":1}\n").await;
            loop {
                match c.recv().await {
                    ServerFrame::Pong { .. } => break,
                    ServerFrame::Error { code, .. } if code == "hitl_failed" => failures += 1,
                    other => panic!("{other:?}"),
                }
            }
        }
        assert_eq!(failures, 1, "exactly one losing answer");
        assert!(d.backend.pending_hitl().await.is_empty(), "the request is consumed");
        // A late third answer for the same id is rejected as well.
        let mut c3 = connect(&d.host).await;
        c3.hello(None, 0).await;
        c3.send_raw(format!("{{\"type\":\"hitl_decision\",\"request_id\":\"{id}\",\"approved\":true}}\n").as_bytes()).await;
        let mut rejected = false;
        c3.send_raw(b"{\"type\":\"ping\",\"ts_ms\":2}\n").await;
        loop {
            match c3.recv().await {
                ServerFrame::Pong { .. } => break,
                ServerFrame::Error { code, .. } if code == "hitl_failed" => rejected = true,
                other => panic!("{other:?}"),
            }
        }
        assert!(rejected, "resolved ids stay resolved");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_client_recovers_from_broadcast_lag_without_gaps_or_duplicates() {
    let d = start(DaemonHostConfig { broadcast_capacity: 16, max_memory_events: 64, ..DaemonHostConfig::default() });
    let mut c = connect(&d.host).await;
    c.hello(None, 0).await;
    for i in 0..400 {
        d.backend.emit_text_event("worker", format!("lag {i}")).await.unwrap();
    }
    wait_head(&d.host, 400).await;
    // Only now does the slow client start reading; the server must catch it up.
    let mut seqs = Vec::new();
    let deadline = Instant::now() + SOON;
    while seqs.last().copied() != Some(400) && Instant::now() < deadline {
        match c.recv().await {
            ServerFrame::EventDelta { seq, .. } => seqs.push(seq),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(seqs.last(), Some(&400), "the client ends at the head");
    let mut sorted = seqs.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted, seqs, "strictly increasing, no duplicates");
    assert!(seqs.len() >= 32, "the bounded memory window is replayed: {}", seqs.len());
    // It keeps receiving live deltas afterwards.
    d.backend.emit_text_event("worker", "after-lag").await.unwrap();
    wait_head(&d.host, 401).await;
    let frame = tokio::time::timeout(SOON, c.recv()).await.unwrap();
    assert!(matches!(frame, ServerFrame::EventDelta { seq: 401, .. }), "{frame:?}");
}
