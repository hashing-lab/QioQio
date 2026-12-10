use std::time::Duration;

use qioqio_core::EventPayload;
use qioqio_llm::{
    ContentPolicyFilterProvider, EndpointOverride, FailoverConfig, FailoverProviderPool,
    GenaiLlmProvider, GenaiProviderConfig,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

use super::*;
use crate::i18n::Locale;
use crate::interactive::tests::{TempDirGuard, load_local_test_profile};
use crate::ui_core::{SemanticBlock, StreamingDelta, TurnPhase, UiAction, UiController, UiEvent};

const WAIT: Duration = Duration::from_secs(10);

async fn open_sse(listener: &TcpListener) -> TcpStream {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut request = Vec::new();
    let mut buf = [0; 8192];
    loop {
        let n = socket.read(&mut buf).await.unwrap();
        assert!(n != 0, "HTTP request ended early");
        request.extend_from_slice(&buf[..n]);
        let Some(header_end) = request.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let headers = std::str::from_utf8(&request[..header_end]).unwrap();
        let length: usize = headers
            .lines()
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse().unwrap())
            })
            .unwrap();
        if request.len() >= header_end + 4 + length {
            let body: Value = serde_json::from_slice(&request[header_end + 4..]).unwrap();
            assert_eq!(body["stream"], true);
            break;
        }
    }
    socket
        .write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
    socket
}

async fn chunk(socket: &mut TcpStream, delta: Value, finish_reason: Option<&str>) {
    let payload = json!({
        "id": "local-stream", "model": "gpt-4o-mini",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}],
    });
    socket
        .write_all(format!("data: {payload}\n\n").as_bytes())
        .await
        .unwrap();
}

async fn finish(socket: &mut TcpStream, reason: &str) {
    chunk(socket, json!({}), Some(reason)).await;
    socket.write_all(b"data: [DONE]\n\n").await.unwrap();
    socket.shutdown().await.unwrap();
}

async fn collect_through_idle(rx: &mut mpsc::UnboundedReceiver<UiEvent>) -> Vec<UiEvent> {
    let mut seen = Vec::new();
    loop {
        let event = tokio::time::timeout(WAIT, rx.recv())
            .await
            .unwrap()
            .unwrap();
        let idle = event == UiEvent::TurnPhase(TurnPhase::Idle);
        seen.push(event);
        if idle {
            return seen;
        }
    }
}

async fn committed_responses(log: &dyn EventLog) -> Vec<EventPayload> {
    let head = log.head().await.unwrap().unwrap();
    log.lineage(&head)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|event| {
            matches!(event.payload, EventPayload::ModelResponse { .. }).then_some(event.payload)
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_streaming_reaches_ui_before_done_and_recovers_after_cancel() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1/", listener.local_addr().unwrap());
    let (finish_tool, allow_finish_tool) = oneshot::channel();
    let (saw_disconnect, disconnected) = oneshot::channel();
    let (break_stream, allow_break) = oneshot::channel();
    let server = tokio::spawn(async move {
        let mut socket = open_sse(&listener).await;
        chunk(
            &mut socket,
            json!({"reasoning_content": "Inspecting "}),
            None,
        )
        .await;
        chunk(&mut socket, json!({"content": "Reading "}), None).await;
        chunk(
            &mut socket,
            json!({"tool_calls": [{
                "index": 0, "id": "read-1", "type": "function",
                "function": {"name": "read", "arguments": "{\"pa"}
            }]}),
            None,
        )
        .await;
        allow_finish_tool.await.unwrap();
        chunk(
            &mut socket,
            json!({"tool_calls": [{
                "index": 0, "function": {"arguments": "th\":\"fixture.txt\"}"}
            }]}),
            None,
        )
        .await;
        finish(&mut socket, "tool_calls").await;

        let mut socket = open_sse(&listener).await;
        chunk(&mut socket, json!({"content": "Read finished."}), None).await;
        finish(&mut socket, "stop").await;

        let mut socket = open_sse(&listener).await;
        chunk(&mut socket, json!({"content": "Cancelled preview "}), None).await;
        let mut byte = [0; 1];
        assert_eq!(socket.read(&mut byte).await.unwrap(), 0);
        saw_disconnect.send(()).unwrap();

        let mut socket = open_sse(&listener).await;
        chunk(&mut socket, json!({"content": "Clean recovery "}), None).await;
        finish(&mut socket, "stop").await;

        let mut socket = open_sse(&listener).await;
        chunk(
            &mut socket,
            json!({"content": "Interrupted preview "}),
            None,
        )
        .await;
        allow_break.await.unwrap();
        socket
            .write_all(
                b"data: malformed

",
            )
            .await
            .unwrap();
        socket.shutdown().await.unwrap();

        let mut socket = open_sse(&listener).await;
        chunk(&mut socket, json!({"content": "Fallback finished "}), None).await;
        finish(&mut socket, "stop").await;
    });

    let guarded = Arc::new(PrefixStabilityGuard::from_provider(
        ContentPolicyFilterProvider::new(Arc::new(
            GenaiLlmProvider::new(
                GenaiProviderConfig::new("local-stream").with_endpoint(
                    EndpointOverride::new()
                        .with_base_url(base_url)
                        .with_api_key("local-test-key")
                        .with_adapter_kind("openai"),
                ),
            )
            .unwrap(),
        )),
    ));
    let pool = FailoverProviderPool::from_providers(
        "local-pool",
        vec![guarded.clone()],
        FailoverConfig::default(),
    )
    .unwrap();
    let workspace = TempDirGuard::new("native_stream");
    std::fs::write(
        workspace.path().join("fixture.txt"),
        "fixture read marker\n",
    )
    .unwrap();
    let mut profile = load_local_test_profile(&[]);
    profile.scenario.topology = qioqio_profiles::TopologyKind::Single;
    profile.model.default_model = "gpt-4o-mini".to_owned();
    profile.model.fallback_models = vec!["gpt-4o".to_owned()];
    for role in profile.roles.values_mut() {
        role.model = Some(profile.model.default_model.clone());
    }
    profile
        .plugins
        .config
        .m07_deterministic_verifier
        .stop_verify_commands = vec!["test -f fixture.txt".to_owned()];
    let role = profile.scenario.default_role.clone();
    let (controller, events, hitl) = spawn_controller_with_role_llms(
        ControllerConfig {
            profile,
            workdir: workspace.path().to_path_buf(),
            session_dir: Some(workspace.path().join("session")),
            resume: None,
            initial_prompt: None,
            mock_script: None,
            run_stop_without_writes: true,
            locale: Locale::EnUs,
            qioqio_home: Some(workspace.path().join("home")),
        },
        ControllerSpawnOptions {
            explicit_profile: true,
            user_aux: Some(UserAuxConfig::default()),
            ..Default::default()
        },
        BTreeMap::from([(
            role,
            (Arc::new(pool) as Arc<dyn LlmProvider>, Some(guarded)),
        )]),
        None,
    )
    .await
    .unwrap();
    let mut ui = UiController::spawn(controller.clone(), events, hitl)
        .await
        .unwrap();

    ui.action_tx
        .send(UiAction::SubmitInput {
            raw_text: "Read fixture.txt".to_owned(),
        })
        .unwrap();
    tokio::time::timeout(WAIT, async {
        let (mut thinking, mut text) = (false, false);
        loop {
            match ui.event_rx.recv().await.unwrap() {
                UiEvent::StreamingDelta(StreamingDelta::ThinkingDelta(value)) => {
                    thinking |= value == "Inspecting ";
                }
                UiEvent::StreamingDelta(StreamingDelta::TextDelta(value)) => {
                    text |= value == "Reading ";
                }
                UiEvent::StreamingDelta(StreamingDelta::ToolCallProgress { call_id, .. })
                    if call_id == "read-1" =>
                {
                    break;
                }
                event => assert!(
                    !matches!(
                        event,
                        UiEvent::CommitBlock(SemanticBlock::AssistantMarkdownBlock { .. })
                    ),
                    "assistant committed before the server finished: {event:?}"
                ),
            }
        }
        assert!(thinking && text);
    })
    .await
    .unwrap();

    let path = controller.session_dir().join("events.jsonl");
    let pre_done = JsonlTreeEventLog::open(&path)
        .unwrap()
        .all_events()
        .await
        .unwrap();
    assert!(!pre_done.iter().any(|event| matches!(
        event.payload,
        EventPayload::ModelResponse { .. } | EventPayload::ToolCall { .. }
    )));
    finish_tool.send(()).unwrap();

    let events = collect_through_idle(&mut ui.event_rx).await;
    assert!(events.iter().any(|event| matches!(
        event, UiEvent::CommitBlock(SemanticBlock::AssistantMarkdownBlock { markdown_raw })
            if markdown_raw == "Read finished."
    )));
    let log = JsonlTreeEventLog::open(&path).unwrap();
    let responses = committed_responses(&log).await;
    assert_eq!(responses.len(), 2);
    assert!(matches!(
        &responses[0], EventPayload::ModelResponse { tool_calls, .. }
            if tool_calls.len() == 1 && tool_calls[0].arguments == json!({"path":"fixture.txt"})
    ));
    let all = log.all_events().await.unwrap();
    assert_eq!(
        all.iter()
            .filter(|event| matches!(
                &event.payload, EventPayload::ToolResult { output, .. }
                    if output.content.contains("fixture read marker") && !output.is_error
            ))
            .count(),
        1
    );
    assert!(all.iter().any(|event| matches!(
        event.payload,
        EventPayload::VerificationResult { passed: true, .. }
    )));

    ui.action_tx
        .send(UiAction::SubmitInput {
            raw_text: "Cancel this turn".to_owned(),
        })
        .unwrap();
    tokio::time::timeout(WAIT, async {
        while let Some(event) = ui.event_rx.recv().await {
            if matches!(event, UiEvent::StreamingDelta(StreamingDelta::TextDelta(value))
                if value == "Cancelled preview ")
            {
                return;
            }
        }
        panic!("preview unavailable");
    })
    .await
    .unwrap();
    controller.cancel_turn().await.unwrap();
    let events = collect_through_idle(&mut ui.event_rx).await;
    assert!(!events.iter().any(|event| matches!(
        event,
        UiEvent::CommitBlock(SemanticBlock::AssistantMarkdownBlock { .. })
    )));
    tokio::time::timeout(WAIT, disconnected)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        committed_responses(&JsonlTreeEventLog::open(&path).unwrap()).await,
        responses
    );

    ui.action_tx
        .send(UiAction::SubmitInput {
            raw_text: "Recover".to_owned(),
        })
        .unwrap();
    let events = collect_through_idle(&mut ui.event_rx).await;
    assert!(events.iter().any(|event| matches!(
        event, UiEvent::StreamingDelta(StreamingDelta::TextDelta(value)) if value == "Clean recovery "
    )));
    assert_eq!(
        committed_responses(&JsonlTreeEventLog::open(&path).unwrap())
            .await
            .len(),
        3
    );
    ui.action_tx
        .send(UiAction::SubmitInput {
            raw_text: "Test provider retry".to_owned(),
        })
        .unwrap();
    tokio::time::timeout(WAIT, async {
        loop {
            let event = ui.event_rx.recv().await.unwrap();
            if matches!(event, UiEvent::StreamingDelta(StreamingDelta::TextDelta(value))
                if value == "Interrupted preview ")
            {
                break;
            }
        }
    })
    .await
    .unwrap();
    break_stream.send(()).unwrap();
    let events = collect_through_idle(&mut ui.event_rx).await;
    assert!(
        events.iter().any(|event| matches!(
            event, UiEvent::CommitBlock(SemanticBlock::AssistantMarkdownBlock { markdown_raw })
                if markdown_raw == "Fallback finished "
        )),
        "{events:?}"
    );
    assert!(
        !events.iter().any(|event| matches!(
            event, UiEvent::StreamingDelta(StreamingDelta::TextDelta(value))
                if value.contains("Fallback")
        )),
        "replacement deltas must not append to the discarded preview"
    );
    let responses = committed_responses(&JsonlTreeEventLog::open(&path).unwrap()).await;
    assert_eq!(responses.len(), 4);
    assert!(
        matches!(&responses[3], EventPayload::ModelResponse { content, .. }
        if content == "Fallback finished ")
    );
    server.await.unwrap();
    controller.shutdown().await.unwrap();
}
