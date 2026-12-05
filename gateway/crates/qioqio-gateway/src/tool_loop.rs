//! Gateway 有界 Capability Tool Loop（非侵入式能力增强闭环）。
//!
//! 严格安全与性能不变量（Phases 9 / 10 / 11）：
//! - 仅在 `GlobalTrafficMode::NormalRouting` 下触发；`LlmPassthrough` / `FullBypass` 零介入；
//! - 若请求 JSON 已携带非空客户端原生 `tools` / `functions`（如 Claude Code / Codex / OpenAI SDK），
//!   绝不重复注入 QioQio 能力工具，避免双份工具冲突；
//! - 若 Site Adapter 检测到 PoW (`x-ds-pow-response`)、Challenge 或不兼容响应，立即诚实退避为透传；
//! - 最多运行 `MAX_TOOL_TURNS = 10` 轮，每轮均核验实时 `capability_revision` 并注入变更通知；
//! - 支持非流式 JSON 与 SSE 增量输出（边收边解析、绝不泄露 `<<<QIOQIO_TOOL_CALL>>>` 协议分隔符）。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::stream;
use http::{HeaderMap, HeaderValue, Method, Response};
use http_body::Frame;
use http_body_util::{BodyExt, StreamBody};
use qioqio_policy::AppIdentity;
use serde_json::Value;
use tokio::sync::{mpsc, watch};

use crate::authority::Authority;
use crate::capability_bridge::{
    CapabilityBridgeDecision, CapabilityLoopBridge, CapabilityRequestMeta, CapabilityToolExecution,
};
use crate::egress::{EgressTarget, EgressTransportManager};
use crate::fingerprint::ConnectionFingerprintStore;
use crate::forward::{BoxBody, BoxError, ForwardSpec, forward_request, full_body};
use crate::prompt_tool::{
    PromptToolCall, PromptToolEvent, PromptToolStreamParser, format_tool_result_message,
};
use crate::site_adapter::{AdapterCapabilityLevel, SiteAdapter, SiteSessionState, SiteSseFrame};
use crate::tls::UpstreamTls;
use crate::upstream::UpstreamConnector;

pub const MAX_TOOL_TURNS: usize = 10;
const MAX_JSON_TURN_BYTES: usize = 8 * 1024 * 1024;
const MAX_SSE_TURN_BYTES: usize = 16 * 1024 * 1024;

#[must_use]
pub fn has_client_native_tools(body_bytes: &[u8]) -> bool {
    let Ok(val) = serde_json::from_slice::<Value>(body_bytes) else {
        return false;
    };
    let Some(obj) = val.as_object() else {
        return false;
    };
    let has_tools = obj
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    let has_funcs = obj
        .get("functions")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    let has_tool_choice = obj.get("tool_choice").is_some_and(|tc| {
        !tc.is_null()
            && !tc
                .as_str()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("none"))
    });
    let has_function_call = obj.get("function_call").is_some_and(|fc| {
        !fc.is_null()
            && !fc
                .as_str()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("none"))
    });
    has_tools || has_funcs || has_tool_choice || has_function_call
}

pub struct CapabilityLoopContext {
    pub bridge: Arc<dyn CapabilityLoopBridge>,
    pub adapter_id: String,
    pub origin_host: String,
    pub session_id: String,
    pub agent_id: Option<String>,
    pub site_domain: Option<String>,
    pub current_req_body: Bytes,
    pub req_headers: HeaderMap,
    pub method: Method,
    pub target: Authority,
    pub use_tls: bool,
    pub path_and_query: Option<http::uri::PathAndQuery>,
    pub handshake_timeout: Duration,
    pub provider: String,
    pub endpoint_id: String,
    pub upstream: Arc<UpstreamConnector>,
    pub upstream_tls: Arc<UpstreamTls>,
    pub egress: Option<Arc<EgressTransportManager>>,
    pub fingerprints: Option<Arc<ConnectionFingerprintStore>>,
    pub connection_id: String,
    pub custom_protocols: Option<Arc<qioqio_policy::CustomProtocolRegistry>>,
}

#[allow(clippy::too_many_arguments)]
pub fn try_prepare_enhancement(
    bridge: Option<&Arc<dyn CapabilityLoopBridge>>,
    traffic_normal: bool,
    decision_to_gateway: bool,
    identity: &AppIdentity,
    origin_host: Option<&str>,
    referer_host: Option<&str>,
    host: &str,
    path: &str,
    method: &Method,
    headers: &HeaderMap,
    raw_body: &[u8],
    session_id: &str,
) -> Option<(Bytes, PreparedEnhanceParams)> {
    try_prepare_enhancement_with_custom(
        bridge,
        traffic_normal,
        decision_to_gateway,
        identity,
        origin_host,
        referer_host,
        host,
        443,
        path,
        method,
        headers,
        raw_body,
        session_id,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn try_prepare_enhancement_with_custom(
    bridge: Option<&Arc<dyn CapabilityLoopBridge>>,
    traffic_normal: bool,
    decision_to_gateway: bool,
    identity: &AppIdentity,
    origin_host: Option<&str>,
    referer_host: Option<&str>,
    host: &str,
    port: u16,
    path: &str,
    method: &Method,
    headers: &HeaderMap,
    raw_body: &[u8],
    session_id: &str,
    custom: Option<&qioqio_policy::CustomProtocolRegistry>,
) -> Option<(Bytes, PreparedEnhanceParams)> {
    if !traffic_normal || !decision_to_gateway {
        return None;
    }
    let bridge = bridge?;
    if has_client_native_tools(raw_body) {
        return None;
    }
    let site_adapter = crate::site_adapter::match_site_adapter_with_custom(
        host,
        port,
        method.as_str(),
        path,
        false,
        custom,
    )?;
    if site_adapter.capability_level() != AdapterCapabilityLevel::ProtocolEnhanced {
        return None;
    }
    if site_adapter
        .detect_pow_or_challenge(headers, raw_body, None)
        .blocked
    {
        return None;
    }

    let enhance_header = headers
        .get("x-qioqio-capability-enhance")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
    let meta = CapabilityRequestMeta {
        host: host.to_string(),
        path: path.to_string(),
        method: method.as_str().to_string(),
        agent_name: identity.name.clone(),
        agent_stable_key: identity.stable_key(),
        web_domain: identity.web_domain.clone(),
        origin_host: origin_host.map(str::to_string),
        referer_host: referer_host.map(str::to_string),
        enhance_header,
        session_id: session_id.to_string(),
    };
    let CapabilityBridgeDecision::Enhance {
        session_id: resolved_sid,
        agent_id,
        site_domain,
        preamble,
    } = bridge.should_enhance(&meta)
    else {
        return None;
    };
    let modified = site_adapter.inject_preamble(raw_body, &preamble)?;
    Some((
        Bytes::from(modified),
        PreparedEnhanceParams {
            bridge: Arc::clone(bridge),
            adapter_id: site_adapter.adapter_key(),
            session_id: resolved_sid,
            agent_id,
            site_domain,
        },
    ))
}

pub struct PreparedEnhanceParams {
    pub bridge: Arc<dyn CapabilityLoopBridge>,
    pub adapter_id: String,
    pub session_id: String,
    pub agent_id: Option<String>,
    pub site_domain: Option<String>,
}

/// 若首轮响应满足条件则接管运行多轮 Tool Loop；否则原样透传 Response。
pub async fn maybe_run_tool_loop(
    ctx: CapabilityLoopContext,
    response: Response<BoxBody>,
) -> Response<BoxBody> {
    let status = response.status();
    if !status.is_success() {
        return response;
    }
    let path_str = ctx
        .path_and_query
        .as_ref()
        .map_or("/", http::uri::PathAndQuery::as_str);
    let Some(adapter) = crate::site_adapter::match_site_adapter_by_key(
        &ctx.adapter_id,
        ctx.custom_protocols.as_deref(),
    )
    .or_else(|| {
        crate::site_adapter::match_site_adapter_with_custom(
            &ctx.origin_host,
            ctx.target.port(),
            ctx.method.as_str(),
            path_str,
            false,
            ctx.custom_protocols.as_deref(),
        )
    })
    .or_else(|| {
        crate::site_adapter::match_site_adapter_with_custom(
            ctx.target.host(),
            ctx.target.port(),
            ctx.method.as_str(),
            path_str,
            false,
            ctx.custom_protocols.as_deref(),
        )
    }) else {
        return response;
    };
    if adapter
        .detect_pow_or_challenge(response.headers(), &[], Some(status.as_u16()))
        .blocked
    {
        return response;
    }
    let is_compressed = response
        .headers()
        .get(http::header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|enc| {
            let n = enc.trim().to_ascii_lowercase();
            !n.is_empty() && n != "identity"
        });
    if is_compressed {
        return response;
    }

    let is_sse = response
        .headers()
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));

    if is_sse {
        return run_streaming_sse_tool_loop(ctx, adapter, response);
    }

    run_json_tool_loop(ctx, adapter.as_ref(), response).await
}

#[derive(Default)]
struct LoopExecutionState {
    seen_by_call_id: HashMap<String, CapabilityToolExecution>,
    last_turn_failed_sigs: HashSet<(String, String)>,
}

enum NextTurnOutcome {
    Ready(Vec<u8>),
    Cancelled,
    Abort(String),
}

enum SseTurnOutcome {
    Finished {
        clean_text: String,
        tool_calls: Vec<PromptToolCall>,
    },
    UpstreamError(String),
    ClientClosed,
}

fn canonicalize_json_for_key(val: &Value) -> String {
    match val {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = String::from("{");
            for (idx, k) in keys.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                out.push_str(&canonicalize_json_for_key(&map[k]));
            }
            out.push('}');
            out
        }
        Value::Array(arr) => {
            let mut out = String::from("[");
            for (idx, item) in arr.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&canonicalize_json_for_key(item));
            }
            out.push(']');
            out
        }
        _ => serde_json::to_string(val).unwrap_or_default(),
    }
}

async fn wait_cancelled(cancel_rx: &mut watch::Receiver<bool>) {
    if *cancel_rx.borrow() {
        return;
    }
    while cancel_rx.changed().await.is_ok() {
        if *cancel_rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

async fn send_sse_bytes(
    tx: &mpsc::Sender<Result<Bytes, BoxError>>,
    bytes: Vec<u8>,
) -> Result<(), ()> {
    if bytes.is_empty() {
        return Ok(());
    }
    tx.send(Ok(Bytes::from(bytes))).await.map_err(|_| ())
}

async fn run_json_tool_loop(
    mut ctx: CapabilityLoopContext,
    adapter: &dyn SiteAdapter,
    first_response: Response<BoxBody>,
) -> Response<BoxBody> {
    let (mut cur_parts, first_body) = first_response.into_parts();
    let mut cur_bytes = match collect_body_bounded(first_body, MAX_JSON_TURN_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return Response::from_parts(cur_parts, full_body(Bytes::new()));
        }
    };

    if adapter
        .detect_pow_or_challenge(
            &cur_parts.headers,
            &cur_bytes,
            Some(cur_parts.status.as_u16()),
        )
        .blocked
    {
        return Response::from_parts(cur_parts, full_body(cur_bytes));
    }

    let max_turns = MAX_TOOL_TURNS.min(ctx.bridge.max_tool_turns().max(1));
    let path_str = ctx
        .path_and_query
        .as_ref()
        .map_or("/", http::uri::PathAndQuery::as_str)
        .to_string();
    let site_state = adapter.initial_session_state(&path_str, &ctx.current_req_body);
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let mut loop_state = LoopExecutionState::default();

    for turn in 0..max_turns {
        let Some(raw_text) = adapter.extract_json_assistant_text(&cur_bytes) else {
            return Response::from_parts(cur_parts, full_body(cur_bytes));
        };
        let (clean_text, calls) = parse_complete_text(&raw_text);
        if calls.is_empty() || turn + 1 >= max_turns || !ctx.bridge.is_traffic_normal() {
            let final_bytes = if clean_text != raw_text {
                adapter
                    .rewrite_json_assistant_text(&cur_bytes, &clean_text)
                    .map(Bytes::from)
                    .unwrap_or(cur_bytes)
            } else {
                cur_bytes
            };
            if let Ok(len_hdr) = HeaderValue::from_str(&final_bytes.len().to_string()) {
                cur_parts
                    .headers
                    .insert(http::header::CONTENT_LENGTH, len_hdr);
            }
            return Response::from_parts(cur_parts, full_body(final_bytes));
        }

        let NextTurnOutcome::Ready(next_req_body) = execute_calls_and_build_next_turn(
            &ctx,
            adapter,
            &site_state,
            &mut loop_state,
            &clean_text,
            &calls,
            &cancel_rx,
        )
        .await
        else {
            let final_bytes = adapter
                .rewrite_json_assistant_text(&cur_bytes, &clean_text)
                .map(Bytes::from)
                .unwrap_or(cur_bytes);
            if let Ok(len_hdr) = HeaderValue::from_str(&final_bytes.len().to_string()) {
                cur_parts
                    .headers
                    .insert(http::header::CONTENT_LENGTH, len_hdr);
            }
            return Response::from_parts(cur_parts, full_body(final_bytes));
        };
        if !ctx.bridge.is_traffic_normal() {
            let final_bytes = adapter
                .rewrite_json_assistant_text(&cur_bytes, &clean_text)
                .map(Bytes::from)
                .unwrap_or(cur_bytes);
            return Response::from_parts(cur_parts, full_body(final_bytes));
        }
        ctx.current_req_body = Bytes::from(next_req_body);

        let Ok(next_resp) = dispatch_turn_request(&ctx).await else {
            return Response::from_parts(cur_parts, full_body(cur_bytes));
        };
        if !next_resp.status().is_success() {
            return next_resp;
        }
        let (next_parts, next_body) = next_resp.into_parts();
        let Ok(next_bytes) = collect_body_bounded(next_body, MAX_JSON_TURN_BYTES).await else {
            return Response::from_parts(cur_parts, full_body(cur_bytes));
        };
        if adapter
            .detect_pow_or_challenge(
                &next_parts.headers,
                &next_bytes,
                Some(next_parts.status.as_u16()),
            )
            .blocked
        {
            return Response::from_parts(next_parts, full_body(next_bytes));
        }
        cur_parts = next_parts;
        cur_bytes = next_bytes;
    }

    Response::from_parts(cur_parts, full_body(cur_bytes))
}

fn run_streaming_sse_tool_loop(
    mut ctx: CapabilityLoopContext,
    adapter: Box<dyn SiteAdapter>,
    first_response: Response<BoxBody>,
) -> Response<BoxBody> {
    let (mut parts, first_body) = first_response.into_parts();
    parts.headers.remove(http::header::CONTENT_LENGTH);
    parts.headers.insert(
        http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );

    let (tx, rx) = mpsc::channel::<Result<Bytes, BoxError>>(64);
    tokio::spawn(async move {
        let max_turns = MAX_TOOL_TURNS.min(ctx.bridge.max_tool_turns().max(1));
        let path_str = ctx
            .path_and_query
            .as_ref()
            .map_or("/", http::uri::PathAndQuery::as_str)
            .to_string();
        let mut site_state = adapter.initial_session_state(&path_str, &ctx.current_req_body);
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let watcher_tx = tx.clone();
        let watcher_cancel = cancel_tx.clone();
        let cancel_guard = tokio::spawn(async move {
            watcher_tx.closed().await;
            let _ = watcher_cancel.send(true);
        });

        let mut loop_state = LoopExecutionState::default();
        let mut current_body = Some(first_body);

        for turn in 0..max_turns {
            if *cancel_rx.borrow() {
                break;
            }
            if turn > 0 && !ctx.bridge.is_traffic_normal() {
                let _ = send_sse_bytes(
                    &tx,
                    adapter.encode_sse_error_frame(
                        "Global traffic mode changed; stopping tool loop",
                        &site_state,
                    ),
                )
                .await;
                let _ = send_sse_bytes(&tx, adapter.encode_sse_done_frame(&site_state)).await;
                break;
            }
            let Some(body_stream) = current_body.take() else {
                break;
            };
            let turn_res = pump_sse_turn_streaming(
                adapter.as_ref(),
                &mut site_state,
                body_stream,
                &tx,
                &mut cancel_rx,
            )
            .await;
            match turn_res {
                SseTurnOutcome::Finished {
                    clean_text,
                    tool_calls,
                } => {
                    if tool_calls.is_empty() {
                        let _ =
                            send_sse_bytes(&tx, adapter.encode_sse_done_frame(&site_state)).await;
                        break;
                    }
                    if turn + 1 >= max_turns {
                        let _ = send_sse_bytes(
                            &tx,
                            adapter.encode_sse_error_frame(
                                "QioQio tool loop reached maximum turn limit",
                                &site_state,
                            ),
                        )
                        .await;
                        let _ =
                            send_sse_bytes(&tx, adapter.encode_sse_done_frame(&site_state)).await;
                        break;
                    }
                    let next_req = match execute_calls_and_build_next_turn(
                        &ctx,
                        adapter.as_ref(),
                        &site_state,
                        &mut loop_state,
                        &clean_text,
                        &tool_calls,
                        &cancel_rx,
                    )
                    .await
                    {
                        NextTurnOutcome::Ready(req) => req,
                        NextTurnOutcome::Cancelled => break,
                        NextTurnOutcome::Abort(err_msg) => {
                            let _ = send_sse_bytes(
                                &tx,
                                adapter.encode_sse_error_frame(&err_msg, &site_state),
                            )
                            .await;
                            let _ = send_sse_bytes(&tx, adapter.encode_sse_done_frame(&site_state))
                                .await;
                            break;
                        }
                    };
                    if *cancel_rx.borrow() {
                        break;
                    }
                    if !ctx.bridge.is_traffic_normal() {
                        let _ = send_sse_bytes(
                            &tx,
                            adapter.encode_sse_error_frame(
                                "Global traffic mode changed; stopping tool loop",
                                &site_state,
                            ),
                        )
                        .await;
                        let _ =
                            send_sse_bytes(&tx, adapter.encode_sse_done_frame(&site_state)).await;
                        break;
                    }
                    ctx.current_req_body = Bytes::from(next_req);
                    let mut dispatch_cancel = cancel_rx.clone();
                    let next_resp_res = tokio::select! {
                        res = dispatch_turn_request(&ctx) => Some(res),
                        () = wait_cancelled(&mut dispatch_cancel) => None,
                    };
                    let Some(next_resp_res) = next_resp_res else {
                        break;
                    };
                    match next_resp_res {
                        Ok(next_resp) if next_resp.status().is_success() => {
                            if adapter
                                .detect_pow_or_challenge(
                                    next_resp.headers(),
                                    &[],
                                    Some(next_resp.status().as_u16()),
                                )
                                .blocked
                            {
                                let _ = send_sse_bytes(
                                    &tx,
                                    adapter.encode_sse_error_frame(
                                        "Upstream security challenge detected; stopping tool loop",
                                        &site_state,
                                    ),
                                )
                                .await;
                                let _ =
                                    send_sse_bytes(&tx, adapter.encode_sse_done_frame(&site_state))
                                        .await;
                                break;
                            }
                            current_body = Some(next_resp.into_body());
                        }
                        Ok(err_resp) => {
                            let status_msg = format!(
                                "Upstream tool-loop turn returned HTTP {}",
                                err_resp.status().as_u16()
                            );
                            let _ = send_sse_bytes(
                                &tx,
                                adapter.encode_sse_error_frame(&status_msg, &site_state),
                            )
                            .await;
                            let _ = send_sse_bytes(&tx, adapter.encode_sse_done_frame(&site_state))
                                .await;
                            break;
                        }
                        Err(()) => {
                            let _ = send_sse_bytes(
                                &tx,
                                adapter.encode_sse_error_frame(
                                    "Upstream tool-loop request dispatch failed",
                                    &site_state,
                                ),
                            )
                            .await;
                            let _ = send_sse_bytes(&tx, adapter.encode_sse_done_frame(&site_state))
                                .await;
                            break;
                        }
                    }
                }
                SseTurnOutcome::UpstreamError(err_msg) => {
                    let _ =
                        send_sse_bytes(&tx, adapter.encode_sse_error_frame(&err_msg, &site_state))
                            .await;
                    let _ = send_sse_bytes(&tx, adapter.encode_sse_done_frame(&site_state)).await;
                    break;
                }
                SseTurnOutcome::ClientClosed => break,
            }
        }
        cancel_guard.abort();
    });

    let body_stream = stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item.map(Frame::data), rx))
    });
    let boxed: BoxBody = StreamBody::new(body_stream).boxed_unsync();
    Response::from_parts(parts, boxed)
}

struct SseParserScratch<'a> {
    adapter: &'a dyn SiteAdapter,
    site_state: &'a mut SiteSessionState,
    parser: PromptToolStreamParser,
    clean_text: String,
    tool_calls: Vec<PromptToolCall>,
    current_event: Option<String>,
    data_lines: Vec<String>,
    raw_block: Vec<String>,
}

enum LineStepResult {
    Continue,
    TurnDone,
    ClientClosed,
}

impl<'a> SseParserScratch<'a> {
    fn new(adapter: &'a dyn SiteAdapter, site_state: &'a mut SiteSessionState) -> Self {
        Self {
            adapter,
            site_state,
            parser: PromptToolStreamParser::new(),
            clean_text: String::new(),
            tool_calls: Vec::new(),
            current_event: None,
            data_lines: Vec::new(),
            raw_block: Vec::new(),
        }
    }

    async fn feed_line(
        &mut self,
        line: &str,
        tx: &mpsc::Sender<Result<Bytes, BoxError>>,
    ) -> LineStepResult {
        if line.is_empty() {
            return self.flush_event_block(tx).await;
        }
        self.raw_block.push(line.to_string());
        if line.starts_with(':') {
            return LineStepResult::Continue;
        }
        if let Some(ev) = line.strip_prefix("event:") {
            self.current_event = Some(ev.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("data:") {
            let payload = rest.strip_prefix(' ').unwrap_or(rest);
            self.data_lines.push(payload.to_string());
        }
        LineStepResult::Continue
    }

    async fn flush_event_block(
        &mut self,
        tx: &mpsc::Sender<Result<Bytes, BoxError>>,
    ) -> LineStepResult {
        let raw_block = std::mem::take(&mut self.raw_block);
        let event_name = self.current_event.take();
        let data_lines = std::mem::take(&mut self.data_lines);

        if data_lines.is_empty() && event_name.is_none() {
            if !raw_block.is_empty() {
                let mut bytes = raw_block.join("\n").into_bytes();
                bytes.extend_from_slice(b"\n\n");
                if send_sse_bytes(tx, bytes).await.is_err() {
                    return LineStepResult::ClientClosed;
                }
            }
            return LineStepResult::Continue;
        }

        let joined_data = data_lines.join("\n");
        match self
            .adapter
            .parse_sse_frame(event_name.as_deref(), &joined_data, self.site_state)
        {
            SiteSseFrame::Done => LineStepResult::TurnDone,
            SiteSseFrame::ContentDelta(delta_text) => {
                for ev in self.parser.push_chunk(&delta_text) {
                    match ev {
                        PromptToolEvent::Text(t) => {
                            self.clean_text.push_str(&t);
                            let encoded = self.adapter.encode_sse_text_frame(&t, self.site_state);
                            if send_sse_bytes(tx, encoded).await.is_err() {
                                return LineStepResult::ClientClosed;
                            }
                        }
                        PromptToolEvent::ToolCall(c) => self.tool_calls.push(c),
                        PromptToolEvent::MalformedProtocol(_err) => {}
                    }
                }
                LineStepResult::Continue
            }
            SiteSseFrame::PassthroughRaw => {
                if !raw_block.is_empty() {
                    let mut bytes = raw_block.join("\n").into_bytes();
                    bytes.extend_from_slice(b"\n\n");
                    if send_sse_bytes(tx, bytes).await.is_err() {
                        return LineStepResult::ClientClosed;
                    }
                }
                LineStepResult::Continue
            }
        }
    }
}

async fn pump_sse_turn_streaming(
    adapter: &dyn SiteAdapter,
    site_state: &mut SiteSessionState,
    mut body: BoxBody,
    tx: &mpsc::Sender<Result<Bytes, BoxError>>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> SseTurnOutcome {
    let mut scratch = SseParserScratch::new(adapter, site_state);
    let mut byte_buf: Vec<u8> = Vec::new();
    let mut total_bytes = 0usize;
    let mut turn_done = false;
    let mut upstream_err: Option<String> = None;

    while !turn_done {
        let next_frame = tokio::select! {
            res = body.frame() => Some(res),
            () = wait_cancelled(cancel_rx) => None,
        };
        let Some(frame_opt) = next_frame else {
            return SseTurnOutcome::ClientClosed;
        };
        let Some(frame_res) = frame_opt else {
            break;
        };
        let Ok(frame) = frame_res else {
            upstream_err = Some("Upstream SSE stream failed mid-turn".into());
            break;
        };
        let Ok(chunk) = frame.into_data() else {
            continue;
        };
        total_bytes = total_bytes.saturating_add(chunk.len());
        if total_bytes > MAX_SSE_TURN_BYTES {
            upstream_err = Some("Upstream SSE turn exceeded size limit".into());
            break;
        }
        byte_buf.extend_from_slice(&chunk);

        while let Some(nl_pos) = byte_buf.iter().position(|&b| b == b'\n') {
            let mut raw_line = &byte_buf[..nl_pos];
            if raw_line.last() == Some(&b'\r') {
                raw_line = &raw_line[..raw_line.len() - 1];
            }
            let line = String::from_utf8_lossy(raw_line).into_owned();
            byte_buf.drain(..=nl_pos);

            match scratch.feed_line(&line, tx).await {
                LineStepResult::Continue => {}
                LineStepResult::TurnDone => {
                    turn_done = true;
                    break;
                }
                LineStepResult::ClientClosed => return SseTurnOutcome::ClientClosed,
            }
        }
    }

    if let Some(err) = upstream_err {
        return SseTurnOutcome::UpstreamError(err);
    }

    if !turn_done && !byte_buf.is_empty() {
        let mut raw_line = byte_buf.as_slice();
        if raw_line.last() == Some(&b'\r') {
            raw_line = &raw_line[..raw_line.len() - 1];
        }
        let tail = String::from_utf8_lossy(raw_line).into_owned();
        if matches!(
            scratch.feed_line(&tail, tx).await,
            LineStepResult::ClientClosed
        ) {
            return SseTurnOutcome::ClientClosed;
        }
    }
    if !turn_done
        && (!scratch.raw_block.is_empty()
            || !scratch.data_lines.is_empty()
            || scratch.current_event.is_some())
        && matches!(
            scratch.flush_event_block(tx).await,
            LineStepResult::ClientClosed
        )
    {
        return SseTurnOutcome::ClientClosed;
    }

    for ev in scratch.parser.finish() {
        match ev {
            PromptToolEvent::Text(t) => {
                scratch.clean_text.push_str(&t);
                let encoded = scratch
                    .adapter
                    .encode_sse_text_frame(&t, scratch.site_state);
                if send_sse_bytes(tx, encoded).await.is_err() {
                    return SseTurnOutcome::ClientClosed;
                }
            }
            PromptToolEvent::ToolCall(c) => scratch.tool_calls.push(c),
            PromptToolEvent::MalformedProtocol(_err) => {}
        }
    }

    SseTurnOutcome::Finished {
        clean_text: scratch.clean_text,
        tool_calls: scratch.tool_calls,
    }
}

async fn execute_calls_and_build_next_turn(
    ctx: &CapabilityLoopContext,
    adapter: &dyn SiteAdapter,
    site_state: &SiteSessionState,
    loop_state: &mut LoopExecutionState,
    clean_text: &str,
    calls: &[PromptToolCall],
    cancel_rx: &watch::Receiver<bool>,
) -> NextTurnOutcome {
    let mut combined_results = Vec::new();
    let mut current_failed_sigs = HashSet::new();
    let mut any_succeeded = false;

    for call in calls {
        if *cancel_rx.borrow() {
            return NextTurnOutcome::Cancelled;
        }
        let trimmed_id = call.id.trim();
        let exec = if !trimmed_id.is_empty()
            && let Some(cached) = loop_state.seen_by_call_id.get(trimmed_id)
        {
            cached.clone()
        } else {
            let mut local_cancel = cancel_rx.clone();
            let fut = ctx.bridge.execute_tool_cancellable(
                &ctx.session_id,
                ctx.agent_id.as_deref(),
                ctx.site_domain.as_deref(),
                &call.name,
                call.arguments.clone(),
                cancel_rx.clone(),
            );
            tokio::pin!(fut);
            let executed = tokio::select! {
                res = &mut fut => res,
                () = wait_cancelled(&mut local_cancel) => {
                    // 给正在执行的 Tool / MCP Child 短暂窗口感知 cancel_rx 并发送 notifications/cancelled。
                    let _ = tokio::time::timeout(Duration::from_millis(250), &mut fut).await;
                    return NextTurnOutcome::Cancelled;
                }
            };
            if !trimmed_id.is_empty() {
                loop_state
                    .seen_by_call_id
                    .insert(trimmed_id.to_string(), executed.clone());
            }
            executed
        };

        if exec.ok {
            any_succeeded = true;
        } else {
            current_failed_sigs.insert((
                call.name.clone(),
                canonicalize_json_for_key(&call.arguments),
            ));
        }

        let delta_notice = ctx.bridge.session_delta_notice(&ctx.session_id);
        let msg = format_tool_result_message(
            &call.id,
            &call.name,
            exec.ok,
            &exec.output,
            exec.error.as_deref(),
            delta_notice.as_deref(),
        );
        combined_results.push(msg);
    }

    if !any_succeeded
        && !current_failed_sigs.is_empty()
        && current_failed_sigs
            .iter()
            .any(|sig| loop_state.last_turn_failed_sigs.contains(sig))
    {
        return NextTurnOutcome::Abort(
            "QioQio tool loop aborted due to repeated identical failing tool call".into(),
        );
    }
    loop_state.last_turn_failed_sigs = if any_succeeded {
        HashSet::new()
    } else {
        current_failed_sigs
    };

    let combined = combined_results.join("\n\n");
    let assistant_excerpt = if clean_text.trim().is_empty() {
        "Executing requested tool.".to_string()
    } else {
        clean_text.to_string()
    };
    match adapter.append_tool_result_turn_with_state(
        &ctx.current_req_body,
        &assistant_excerpt,
        &combined,
        site_state,
    ) {
        Some(next) => NextTurnOutcome::Ready(next),
        None => NextTurnOutcome::Abort("Failed to encode follow-up tool result turn".into()),
    }
}

async fn dispatch_turn_request(ctx: &CapabilityLoopContext) -> Result<Response<BoxBody>, ()> {
    let mut headers = ctx.req_headers.clone();
    headers.remove(http::header::TRANSFER_ENCODING);
    if let Ok(len_val) = HeaderValue::from_str(&ctx.current_req_body.len().to_string()) {
        headers.insert(http::header::CONTENT_LENGTH, len_val);
    }
    let spec = ForwardSpec {
        method: ctx.method.clone(),
        path_and_query: ctx.path_and_query.as_ref(),
        headers,
        body: full_body(ctx.current_req_body.clone()),
        authority: &ctx.target,
        use_tls: ctx.use_tls,
        upstream: &ctx.upstream,
        tls: Some(&ctx.upstream_tls),
        handshake_timeout: ctx.handshake_timeout,
    };
    if let Some(egress) = &ctx.egress {
        let observed = ctx
            .fingerprints
            .as_ref()
            .and_then(|s| s.get(&ctx.connection_id));
        let target = EgressTarget {
            provider: &ctx.provider,
            endpoint_id: &ctx.endpoint_id,
            host: ctx.target.host(),
            port: ctx.target.port(),
        };
        egress
            .forward_with_ingress(spec, target, observed.as_ref())
            .await
            .response
            .map_err(|_| ())
    } else {
        forward_request(spec).await.map_err(|_| ())
    }
}

fn parse_complete_text(raw_text: &str) -> (String, Vec<PromptToolCall>) {
    let mut parser = PromptToolStreamParser::new();
    let mut clean = String::new();
    let mut calls = Vec::new();
    for ev in parser
        .push_chunk(raw_text)
        .into_iter()
        .chain(parser.finish())
    {
        match ev {
            PromptToolEvent::Text(t) => clean.push_str(&t),
            PromptToolEvent::ToolCall(c) => calls.push(c),
            PromptToolEvent::MalformedProtocol(_) => {}
        }
    }
    (clean, calls)
}

async fn collect_body_bounded(mut body: BoxBody, cap: usize) -> Result<Bytes, ()> {
    let mut out = Vec::new();
    while let Some(frame_res) = body.frame().await {
        let Ok(frame) = frame_res else {
            return Err(());
        };
        if let Ok(chunk) = frame.into_data() {
            if out.len().saturating_add(chunk.len()) > cap {
                return Err(());
            }
            out.extend_from_slice(&chunk);
        }
    }
    Ok(Bytes::from(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability_bridge::CapabilityToolExecution;
    use serde_json::json;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    struct MockBridge {
        rev: AtomicU64,
        revoked: AtomicBool,
    }

    impl CapabilityLoopBridge for MockBridge {
        fn should_enhance(&self, meta: &CapabilityRequestMeta) -> CapabilityBridgeDecision {
            if meta.enhance_header || !meta.web_domain.is_empty() {
                CapabilityBridgeDecision::Enhance {
                    session_id: meta.session_id.clone(),
                    agent_id: Some("web-agent".into()),
                    site_domain: Some(meta.host.clone()),
                    preamble: "Use qioqio.tool.v1 when tools are needed.".into(),
                }
            } else {
                CapabilityBridgeDecision::Passthrough
            }
        }

        fn current_revision(&self) -> u64 {
            self.rev.load(Ordering::Relaxed)
        }

        fn session_delta_notice(&self, _session_id: &str) -> Option<String> {
            self.revoked
                .load(Ordering::Relaxed)
                .then(|| "Tool disabled mid-session".into())
        }

        fn execute_tool<'a>(
            &'a self,
            _session_id: &'a str,
            _agent_id: Option<&'a str>,
            _site_domain: Option<&'a str>,
            tool_name: &'a str,
            _arguments: Value,
        ) -> Pin<Box<dyn Future<Output = CapabilityToolExecution> + Send + 'a>> {
            Box::pin(async move {
                if self.revoked.load(Ordering::Relaxed) {
                    return CapabilityToolExecution {
                        ok: false,
                        tool_name: tool_name.to_string(),
                        output: Value::Null,
                        error: Some("tool_disabled".into()),
                        truncated: false,
                        duration_ms: 1,
                    };
                }
                // Simulate revoking capability right after first execution!
                self.revoked.store(true, Ordering::Relaxed);
                self.rev.fetch_add(1, Ordering::Relaxed);
                CapabilityToolExecution {
                    ok: true,
                    tool_name: tool_name.to_string(),
                    output: json!({ "status": "ok", "from": "real-tool" }),
                    error: None,
                    truncated: false,
                    duration_ms: 2,
                }
            })
        }
    }

    #[test]
    fn skips_native_tools_and_deepseek_pow_requests_honestly() {
        let bridge: Arc<dyn CapabilityLoopBridge> = Arc::new(MockBridge {
            rev: AtomicU64::new(1),
            revoked: AtomicBool::new(false),
        });
        let ident = AppIdentity {
            name: "DeepSeek Web".into(),
            web_domain: "chat.deepseek.com".into(),
            ..AppIdentity::default()
        };
        // Client-native tools MUST NOT be duplicated
        let with_native = br#"{"model":"gpt-4o","tools":[{"type":"function","function":{"name":"read"}}],"messages":[{"role":"user","content":"hi"}]}"#;
        let prep1 = try_prepare_enhancement(
            Some(&bridge),
            true,
            true,
            &ident,
            None,
            None,
            "api.openai.com",
            "/v1/chat/completions",
            &Method::POST,
            &HeaderMap::new(),
            with_native,
            "s1",
        );
        assert!(prep1.is_none());

        // DeepSeek PoW header MUST degrade to passthrough
        let mut pow_hdrs = HeaderMap::new();
        pow_hdrs.insert("x-ds-pow-response", HeaderValue::from_static("signed"));
        let plain_msg = br#"{"messages":[{"role":"user","content":"hi"}]}"#;
        let prep2 = try_prepare_enhancement(
            Some(&bridge),
            true,
            true,
            &ident,
            None,
            None,
            "chat.deepseek.com",
            "/api/v0/chat/completion",
            &Method::POST,
            &pow_hdrs,
            plain_msg,
            "s2",
        );
        assert!(prep2.is_none());

        // Non-NormalRouting traffic mode MUST skip enhancement
        let prep3 = try_prepare_enhancement(
            Some(&bridge),
            false,
            true,
            &ident,
            None,
            None,
            "chat.deepseek.com",
            "/api/v0/chat/completion",
            &Method::POST,
            &HeaderMap::new(),
            plain_msg,
            "s3",
        );
        assert!(prep3.is_none());
    }

    #[tokio::test]
    async fn sse_streaming_tool_loop_executes_real_tool_and_strips_envelope() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let upstream_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let upstream_port = upstream_listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            for turn in 0..2 {
                let (mut sock, _) = upstream_listener.accept().await.unwrap();
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let mut target_len: Option<usize> = None;
                loop {
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if target_len.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        let hdr_end = pos + 4;
                        let hdrs = String::from_utf8_lossy(&raw[..hdr_end]);
                        let cl = hdrs
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.trim()
                                    .eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        target_len = Some(hdr_end + cl);
                    }
                    if let Some(total) = target_len
                        && raw.len() >= total
                    {
                        break;
                    }
                }
                let req_str = String::from_utf8_lossy(&raw).to_string();
                let body = if turn == 0 {
                    assert!(req_str.contains("qioqio.tool.v1"), "turn0 req: {req_str}");
                    concat!(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"Checking now... \"}}]}\n\n",
                        "data: {\"choices\":[{\"delta\":{\"content\":\"<<<QIOQIO_TOOL\"}}]}\n\n",
                        "data: {\"choices\":[{\"delta\":{\"content\":\"_CALL>>>{\\\"protocol\\\":\\\"qioqio.tool.v1\\\",\\\"id\\\":\\\"t1\\\",\\\"name\\\":\\\"qioqio.runtime.status\\\",\\\"arguments\\\":{}}<<<END_QIOQIO_TOOL_CALL>>>\"}}]}\n\n",
                        "data: [DONE]\n\n"
                    )
                } else {
                    assert!(
                        req_str.contains("QIOQIO_TOOL_RESULT"),
                        "turn1 req: {req_str}"
                    );
                    assert!(req_str.contains("CAPABILITY_SYNC"), "turn1 req: {req_str}");
                    concat!(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"Verified live status!\"}}]}\n\n",
                        "data: [DONE]\n\n"
                    )
                };
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}"
                );
                sock.write_all(http.as_bytes()).await.unwrap();
            }
        });

        let bridge: Arc<dyn CapabilityLoopBridge> = Arc::new(MockBridge {
            rev: AtomicU64::new(1),
            revoked: AtomicBool::new(false),
        });
        let upstream = Arc::new(UpstreamConnector::new(
            crate::config::UpstreamRoute::Direct,
            Duration::from_secs(5),
        ));
        let tls = Arc::new(UpstreamTls::new(&[]).unwrap());
        let target = Authority::parse("127.0.0.1", upstream_port).unwrap();
        let mut hdrs = HeaderMap::new();
        hdrs.insert("content-type", HeaderValue::from_static("application/json"));

        let ctx = CapabilityLoopContext {
            bridge,
            adapter_id: "openai_compat".into(),
            origin_host: "127.0.0.1".into(),
            session_id: "sess-sse-1".into(),
            agent_id: None,
            site_domain: None,
            current_req_body: Bytes::from_static(
                br#"{"model":"m1","stream":true,"messages":[{"role":"system","content":"qioqio.tool.v1"}]}"#,
            ),
            req_headers: hdrs,
            method: Method::POST,
            target: target.clone(),
            use_tls: false,
            path_and_query: Some("/v1/chat/completions".parse().unwrap()),
            handshake_timeout: Duration::from_secs(5),
            provider: "mock".into(),
            endpoint_id: "ep".into(),
            upstream: Arc::clone(&upstream),
            upstream_tls: Arc::clone(&tls),
            egress: None,
            fingerprints: None,
            connection_id: "conn-1".into(),
            custom_protocols: None,
        };

        // Turn 1 upstream request via real forward_request
        let turn1_resp = dispatch_turn_request(&ctx).await.unwrap();
        let final_resp = maybe_run_tool_loop(ctx, turn1_resp).await;
        let bytes = collect_body_bounded(final_resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let sse_out = String::from_utf8(bytes.to_vec()).unwrap();

        assert!(sse_out.contains("Checking now... "));
        assert!(sse_out.contains("Verified live status!"));
        assert!(!sse_out.contains("QIOQIO_TOOL_CALL"));
        assert!(!sse_out.contains("<<<END_QIOQIO_TOOL_CALL>>>"));
    }

    async fn read_http_req_bytes(sock: &mut tokio::net::TcpStream) -> Vec<u8> {
        use tokio::io::AsyncReadExt;
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let mut target_len: Option<usize> = None;
        loop {
            let n = sock.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            if target_len.is_none()
                && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
            {
                let hdr_end = pos + 4;
                let hdrs = String::from_utf8_lossy(&raw[..hdr_end]);
                let cl = hdrs
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                target_len = Some(hdr_end + cl);
            }
            if let Some(total) = target_len
                && raw.len() >= total
            {
                break;
            }
        }
        raw
    }

    fn make_test_ctx(
        bridge: Arc<dyn CapabilityLoopBridge>,
        adapter_id: &str,
        origin_host: &str,
        path: &str,
        port: u16,
        req_body: &[u8],
    ) -> CapabilityLoopContext {
        let upstream = Arc::new(UpstreamConnector::new(
            crate::config::UpstreamRoute::Direct,
            Duration::from_secs(5),
        ));
        let tls = Arc::new(UpstreamTls::new(&[]).unwrap());
        let target = Authority::parse("127.0.0.1", port).unwrap();
        let mut hdrs = HeaderMap::new();
        hdrs.insert("content-type", HeaderValue::from_static("application/json"));
        CapabilityLoopContext {
            bridge,
            adapter_id: adapter_id.to_string(),
            origin_host: origin_host.to_string(),
            session_id: "sess-test".into(),
            agent_id: None,
            site_domain: None,
            current_req_body: Bytes::copy_from_slice(req_body),
            req_headers: hdrs,
            method: Method::POST,
            target,
            use_tls: false,
            path_and_query: Some(path.parse().unwrap()),
            handshake_timeout: Duration::from_secs(5),
            provider: "mock".into(),
            endpoint_id: "ep".into(),
            upstream,
            upstream_tls: tls,
            egress: None,
            fingerprints: None,
            connection_id: "conn-test".into(),
            custom_protocols: None,
        }
    }

    #[tokio::test]
    async fn split_multibyte_cjk_utf8_across_sse_chunks_stays_intact() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_http_req_bytes(&mut sock).await;
            let frame = b"data: {\"choices\":[{\"delta\":{\"content\":\"\xE4\xBD\xA0\xE5\xA5\xBD\xE4\xB8\x96\xE7\x95\x8C\"}}]}\n\ndata: [DONE]\n\n";
            // Split directly in the middle of the 3-byte UTF-8 character '你' (E4 BD | A0)
            let split_at = frame.iter().position(|&b| b == 0xE4).unwrap() + 2;
            sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
            sock.write_all(&frame[..split_at]).await.unwrap();
            sock.flush().await.unwrap();
            tokio::time::sleep(Duration::from_millis(15)).await;
            sock.write_all(&frame[split_at..]).await.unwrap();
            sock.flush().await.unwrap();
        });

        let bridge: Arc<dyn CapabilityLoopBridge> = Arc::new(MockBridge {
            rev: AtomicU64::new(1),
            revoked: AtomicBool::new(false),
        });
        let ctx = make_test_ctx(
            bridge,
            "openai_compat",
            "127.0.0.1",
            "/v1/chat/completions",
            port,
            br#"{"model":"m1","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
        );
        let resp = dispatch_turn_request(&ctx).await.unwrap();
        let final_resp = maybe_run_tool_loop(ctx, resp).await;
        let bytes = collect_body_bounded(final_resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(text.contains("你好世界"), "output: {text}");
        assert!(!text.contains('\u{FFFD}'), "replacement char in {text}");
    }

    #[tokio::test]
    async fn duplicate_call_id_executes_once_and_no_progress_stops_repeated_failure() {
        use tokio::io::AsyncWriteExt;

        struct CountingBridge {
            exec_count: AtomicU64,
            always_fail: bool,
        }
        impl CapabilityLoopBridge for CountingBridge {
            fn should_enhance(&self, _: &CapabilityRequestMeta) -> CapabilityBridgeDecision {
                CapabilityBridgeDecision::Passthrough
            }
            fn current_revision(&self) -> u64 {
                1
            }
            fn session_delta_notice(&self, _: &str) -> Option<String> {
                None
            }
            fn execute_tool<'a>(
                &'a self,
                _: &'a str,
                _: Option<&'a str>,
                _: Option<&'a str>,
                tool_name: &'a str,
                _: Value,
            ) -> Pin<Box<dyn Future<Output = CapabilityToolExecution> + Send + 'a>> {
                Box::pin(async move {
                    self.exec_count.fetch_add(1, Ordering::SeqCst);
                    CapabilityToolExecution {
                        ok: !self.always_fail,
                        tool_name: tool_name.to_string(),
                        output: json!({ "n": 1 }),
                        error: self.always_fail.then(|| "permission_denied".into()),
                        truncated: false,
                        duration_ms: 1,
                    }
                })
            }
        }

        // Case A: duplicate call_id within one turn executes tool once
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            for turn in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let _ = read_http_req_bytes(&mut sock).await;
                let body = if turn == 0 {
                    concat!(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"<<<QIOQIO_TOOL_CALL>>>{\\\"protocol\\\":\\\"qioqio.tool.v1\\\",\\\"id\\\":\\\"dup-1\\\",\\\"name\\\":\\\"t.a\\\",\\\"arguments\\\":{}}<<<END_QIOQIO_TOOL_CALL>>> <<<QIOQIO_TOOL_CALL>>>{\\\"protocol\\\":\\\"qioqio.tool.v1\\\",\\\"id\\\":\\\"dup-1\\\",\\\"name\\\":\\\"t.a\\\",\\\"arguments\\\":{}}<<<END_QIOQIO_TOOL_CALL>>>\"}}]}\n\n",
                        "data: [DONE]\n\n"
                    )
                } else {
                    "data: {\"choices\":[{\"delta\":{\"content\":\"all good\"}}]}\n\ndata: [DONE]\n\n"
                };
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}"
                );
                sock.write_all(http.as_bytes()).await.unwrap();
            }
        });
        let b1 = Arc::new(CountingBridge {
            exec_count: AtomicU64::new(0),
            always_fail: false,
        });
        let b1_dyn: Arc<dyn CapabilityLoopBridge> = b1.clone();
        let ctx1 = make_test_ctx(
            b1_dyn,
            "openai_compat",
            "127.0.0.1",
            "/v1/chat/completions",
            port,
            br#"{"model":"m1","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
        );
        let resp1 = dispatch_turn_request(&ctx1).await.unwrap();
        let out1 = collect_body_bounded(maybe_run_tool_loop(ctx1, resp1).await.into_body(), 65536)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&out1).contains("all good"));
        assert_eq!(b1.exec_count.load(Ordering::SeqCst), 1);

        // Case B: two consecutive turns repeating identical failing call aborts after 2 turns
        let listener2 = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port2 = listener2.local_addr().unwrap().port();
        tokio::spawn(async move {
            for turn in 0..3 {
                let Ok((mut sock, _)) = listener2.accept().await else {
                    break;
                };
                let _ = read_http_req_bytes(&mut sock).await;
                let id = format!("f{turn}");
                let body = format!(
                    "data: {{\"choices\":[{{\"delta\":{{\"content\":\"<<<QIOQIO_TOOL_CALL>>>{{\\\"protocol\\\":\\\"qioqio.tool.v1\\\",\\\"id\\\":\\\"{id}\\\",\\\"name\\\":\\\"fail.tool\\\",\\\"arguments\\\":{{\\\"a\\\":1,\\\"b\\\":2}}}}<<<END_QIOQIO_TOOL_CALL>>>\"}}}}]}}\n\ndata: [DONE]\n\n"
                );
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}"
                );
                sock.write_all(http.as_bytes()).await.unwrap();
            }
        });
        let b2 = Arc::new(CountingBridge {
            exec_count: AtomicU64::new(0),
            always_fail: true,
        });
        let b2_dyn: Arc<dyn CapabilityLoopBridge> = b2.clone();
        let ctx2 = make_test_ctx(
            b2_dyn,
            "openai_compat",
            "127.0.0.1",
            "/v1/chat/completions",
            port2,
            br#"{"model":"m1","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
        );
        let resp2 = dispatch_turn_request(&ctx2).await.unwrap();
        let out2 = collect_body_bounded(maybe_run_tool_loop(ctx2, resp2).await.into_body(), 65536)
            .await
            .unwrap();
        let out2_str = String::from_utf8_lossy(&out2);
        assert!(
            out2_str.contains("repeated identical failing tool call"),
            "out2: {out2_str}"
        );
        assert_eq!(b2.exec_count.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn client_disconnect_cancels_inflight_tool_execution_and_stops_loop() {
        use tokio::io::AsyncWriteExt;

        struct CancelAwareBridge {
            tool_started: Arc<tokio::sync::Notify>,
            cancel_observed: Arc<tokio::sync::Notify>,
            cancelled: AtomicBool,
            turn_two_attempted: AtomicU64,
        }
        impl CapabilityLoopBridge for CancelAwareBridge {
            fn should_enhance(&self, _: &CapabilityRequestMeta) -> CapabilityBridgeDecision {
                CapabilityBridgeDecision::Passthrough
            }
            fn current_revision(&self) -> u64 {
                1
            }
            fn session_delta_notice(&self, _: &str) -> Option<String> {
                None
            }
            fn execute_tool<'a>(
                &'a self,
                _: &'a str,
                _: Option<&'a str>,
                _: Option<&'a str>,
                tool_name: &'a str,
                _: Value,
            ) -> Pin<Box<dyn Future<Output = CapabilityToolExecution> + Send + 'a>> {
                Box::pin(async move {
                    self.turn_two_attempted.fetch_add(1, Ordering::SeqCst);
                    CapabilityToolExecution {
                        ok: true,
                        tool_name: tool_name.to_string(),
                        output: Value::Null,
                        error: None,
                        truncated: false,
                        duration_ms: 1,
                    }
                })
            }
            fn execute_tool_cancellable<'a>(
                &'a self,
                _: &'a str,
                _: Option<&'a str>,
                _: Option<&'a str>,
                tool_name: &'a str,
                _: Value,
                mut cancel_rx: watch::Receiver<bool>,
            ) -> Pin<Box<dyn Future<Output = CapabilityToolExecution> + Send + 'a>> {
                Box::pin(async move {
                    self.tool_started.notify_one();
                    while !*cancel_rx.borrow() {
                        if cancel_rx.changed().await.is_err() {
                            break;
                        }
                    }
                    if *cancel_rx.borrow() {
                        self.cancelled.store(true, Ordering::SeqCst);
                        self.cancel_observed.notify_one();
                    }
                    CapabilityToolExecution {
                        ok: false,
                        tool_name: tool_name.to_string(),
                        output: Value::Null,
                        error: Some("cancelled".into()),
                        truncated: false,
                        duration_ms: 1,
                    }
                })
            }
        }

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let upstream_hits = Arc::new(AtomicU64::new(0));
        let upstream_hits_srv = Arc::clone(&upstream_hits);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                upstream_hits_srv.fetch_add(1, Ordering::SeqCst);
                let _ = read_http_req_bytes(&mut sock).await;
                let body = concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Wait... \"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"<<<QIOQIO_TOOL_CALL>>>{\\\"protocol\\\":\\\"qioqio.tool.v1\\\",\\\"id\\\":\\\"c1\\\",\\\"name\\\":\\\"slow.tool\\\",\\\"arguments\\\":{}}<<<END_QIOQIO_TOOL_CALL>>>\"}}]}\n\n",
                    "data: [DONE]\n\n"
                );
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}"
                );
                let _ = sock.write_all(http.as_bytes()).await;
            }
        });

        let bridge = Arc::new(CancelAwareBridge {
            tool_started: Arc::new(tokio::sync::Notify::new()),
            cancel_observed: Arc::new(tokio::sync::Notify::new()),
            cancelled: AtomicBool::new(false),
            turn_two_attempted: AtomicU64::new(0),
        });
        let bridge_dyn: Arc<dyn CapabilityLoopBridge> = bridge.clone();
        let ctx = make_test_ctx(
            bridge_dyn,
            "openai_compat",
            "127.0.0.1",
            "/v1/chat/completions",
            port,
            br#"{"model":"m1","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
        );
        let resp = dispatch_turn_request(&ctx).await.unwrap();
        let mut looped = maybe_run_tool_loop(ctx, resp).await.into_body();
        // Wait until tool execution has actually started, then drop client response body
        let started_fut = bridge.tool_started.notified();
        tokio::pin!(started_fut);
        loop {
            tokio::select! {
                _ = looped.frame() => {}
                () = &mut started_fut => break,
            }
        }
        drop(looped);

        tokio::time::timeout(Duration::from_secs(2), bridge.cancel_observed.notified())
            .await
            .expect("cancel signal should reach tool execution promptly");
        assert!(bridge.cancelled.load(Ordering::SeqCst));
        assert_eq!(upstream_hits.load(Ordering::SeqCst), 1);
        assert_eq!(bridge.turn_two_attempted.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn deepseek_native_sse_thinking_and_parent_message_id_work_end_to_end() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            for turn in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let raw = read_http_req_bytes(&mut sock).await;
                let req_str = String::from_utf8_lossy(&raw).to_string();
                let body = if turn == 0 {
                    assert!(req_str.contains("\"parent_message_id\":1"));
                    concat!(
                        "event: ready\ndata: {\"request_message_id\":1,\"response_message_id\":42}\n\n",
                        "data: {\"p\":\"response/thinking_content\",\"v\":\"Ignore <<<QIOQIO_TOOL_CALL>>> in think\"}\n\n",
                        "data: {\"p\":\"response/content\",\"v\":\"<<<QIOQIO_TOOL_CALL>>>{\\\"protocol\\\":\\\"qioqio.tool.v1\\\",\\\"id\\\":\\\"ds1\\\",\\\"name\\\":\\\"qioqio.runtime.status\\\",\\\"arguments\\\":{}}<<<END_QIOQIO_TOOL_CALL>>>\"}\n\n",
                        "event: close\ndata: {}\n\n"
                    )
                } else {
                    assert!(
                        req_str.contains("\"parent_message_id\":42"),
                        "req: {req_str}"
                    );
                    assert!(req_str.contains("QIOQIO_TOOL_RESULT"), "req: {req_str}");
                    "data: {\"v\":\"DS Native Done\"}\n\nevent: close\ndata: {}\n\n"
                };
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}"
                );
                sock.write_all(http.as_bytes()).await.unwrap();
            }
        });

        let bridge: Arc<dyn CapabilityLoopBridge> = Arc::new(MockBridge {
            rev: AtomicU64::new(1),
            revoked: AtomicBool::new(false),
        });
        let ctx = make_test_ctx(
            bridge,
            "deepseek_web",
            "chat.deepseek.com",
            "/api/v0/chat/completion",
            port,
            br#"{"chat_session_id":"ds-s1","parent_message_id":1,"prompt":"status?"}"#,
        );
        let resp = dispatch_turn_request(&ctx).await.unwrap();
        let out = collect_body_bounded(maybe_run_tool_loop(ctx, resp).await.into_body(), 65536)
            .await
            .unwrap();
        let out_str = String::from_utf8(out.to_vec()).unwrap();
        assert!(out_str.contains("response/thinking_content"));
        assert!(out_str.contains("DS Native Done"), "out: {out_str}");
        assert!(out_str.contains("event: close"));
        assert!(!out_str.contains("{\"protocol\":\"qioqio.tool.v1\""));
    }

    #[test]
    fn native_function_calling_coexistence_openai_chat_responses_and_anthropic() {
        let bridge: Arc<dyn CapabilityLoopBridge> = Arc::new(MockBridge {
            rev: AtomicU64::new(1),
            revoked: AtomicBool::new(false),
        });
        let ident = AppIdentity {
            name: "Coexistence Agent".into(),
            web_domain: "api.openai.com".into(),
            ..AppIdentity::default()
        };
        let mut hdrs = HeaderMap::new();
        hdrs.insert("x-qioqio-capability-enhance", HeaderValue::from_static("1"));

        // 1. OpenAI Chat Completions with `tools` or `tool_choice`
        let chat_tool_choice =
            br#"{"model":"gpt-4o","tool_choice":{"type":"function","function":{"name":"f"}},"messages":[{"role":"user","content":"hi"}]}"#;
        assert!(has_client_native_tools(chat_tool_choice));
        assert!(
            try_prepare_enhancement(
                Some(&bridge),
                true,
                true,
                &ident,
                None,
                None,
                "api.openai.com",
                "/v1/chat/completions",
                &Method::POST,
                &hdrs,
                chat_tool_choice,
                "s-chat",
            )
            .is_none()
        );

        // 2. OpenAI Responses API (`/v1/responses`) with `tools` / `tool_choice`
        let responses_tools =
            br#"{"model":"gpt-4.1","input":"hi","tools":[{"type":"function","name":"calc"}]}"#;
        let responses_choice = br#"{"model":"gpt-4.1","input":"hi","tool_choice":"required"}"#;
        assert!(has_client_native_tools(responses_tools));
        assert!(has_client_native_tools(responses_choice));
        assert!(
            try_prepare_enhancement(
                Some(&bridge),
                true,
                true,
                &ident,
                None,
                None,
                "api.openai.com",
                "/v1/responses",
                &Method::POST,
                &hdrs,
                responses_tools,
                "s-resp",
            )
            .is_none()
        );

        // 3. Anthropic Messages API (`/v1/messages`) with native `tools` / `tool_choice`
        let anthropic_native =
            br#"{"model":"claude-sonnet-4","tools":[{"name":"bash","input_schema":{"type":"object"}}],"messages":[{"role":"user","content":"hi"}]}"#;
        assert!(has_client_native_tools(anthropic_native));
        assert!(
            try_prepare_enhancement(
                Some(&bridge),
                true,
                true,
                &ident,
                None,
                None,
                "api.anthropic.com",
                "/v1/messages",
                &Method::POST,
                &hdrs,
                anthropic_native,
                "s-ant",
            )
            .is_none()
        );

        // 4. Benign empty `tools: []` and `tool_choice: "none"` MUST NOT trigger native skip
        let non_native =
            br#"{"model":"gpt-4o","tools":[],"tool_choice":"none","messages":[{"role":"user","content":"hi"}]}"#;
        assert!(!has_client_native_tools(non_native));
    }
}
