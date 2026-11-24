//! Gateway 有界 Capability Tool Loop（非侵入式能力增强闭环）。
//!
//! 严格安全与性能不变量（Phases 9 / 10 / 11）：
//! - 仅在 `GlobalTrafficMode::NormalRouting` 下触发；`LlmPassthrough` / `FullBypass` 零介入；
//! - 若请求 JSON 已携带非空客户端原生 `tools` / `functions`（如 Claude Code / Codex / OpenAI SDK），
//!   绝不重复注入 QioQio 能力工具，避免双份工具冲突；
//! - 若 Site Adapter 检测到 PoW (`x-ds-pow-response`)、Challenge 或不兼容响应，立即诚实退避为透传；
//! - 最多运行 `MAX_TOOL_TURNS = 6` 轮，每轮均核验实时 `capability_revision` 并注入变更通知；
//! - 支持非流式 JSON 与 SSE 增量输出（边收边解析、绝不泄露 `<<<QIOQIO_TOOL_CALL>>>` 协议分隔符）。

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::stream;
use http::{HeaderMap, HeaderValue, Method, Response};
use http_body::Frame;
use http_body_util::{BodyExt, StreamBody};
use qioqio_policy::AppIdentity;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::authority::Authority;
use crate::capability_bridge::{
    CapabilityBridgeDecision, CapabilityLoopBridge, CapabilityRequestMeta,
};
use crate::egress::{EgressTarget, EgressTransportManager};
use crate::fingerprint::ConnectionFingerprintStore;
use crate::forward::{BoxBody, BoxError, ForwardSpec, forward_request, full_body};
use crate::prompt_tool::{
    PromptToolCall, PromptToolEvent, PromptToolStreamParser, format_tool_result_message,
};
use crate::site_adapter::{AdapterCapabilityLevel, SiteAdapter, match_site_adapter};
use crate::tls::UpstreamTls;
use crate::upstream::UpstreamConnector;

pub const MAX_TOOL_TURNS: usize = 6;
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
    has_tools || has_funcs
}

pub struct CapabilityLoopContext {
    pub bridge: Arc<dyn CapabilityLoopBridge>,
    pub adapter_id: String,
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
    if !traffic_normal || !decision_to_gateway {
        return None;
    }
    let bridge = bridge?;
    if has_client_native_tools(raw_body) {
        return None;
    }
    let site_adapter = match_site_adapter(host, path)?;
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
            adapter_id: site_adapter.id().to_string(),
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
    let Some(adapter) = match_site_adapter(ctx.target.host(), path_str) else {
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

    for turn in 0..MAX_TOOL_TURNS {
        let Some(raw_text) = adapter.extract_json_assistant_text(&cur_bytes) else {
            return Response::from_parts(cur_parts, full_body(cur_bytes));
        };
        let (clean_text, calls) = parse_complete_text(&raw_text);
        if calls.is_empty() || turn + 1 >= MAX_TOOL_TURNS {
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

        let Some(next_req_body) =
            execute_calls_and_build_next_turn(&ctx, adapter, &clean_text, &calls).await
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
        let mut current_body = Some(first_body);
        for turn in 0..MAX_TOOL_TURNS {
            let Some(body_stream) = current_body.take() else {
                break;
            };
            let turn_res = pump_sse_turn_streaming(adapter.as_ref(), body_stream, &tx).await;
            match turn_res {
                SseTurnOutcome::Finished {
                    clean_text,
                    tool_calls,
                } => {
                    if tool_calls.is_empty() || turn + 1 >= MAX_TOOL_TURNS {
                        if !tool_calls.is_empty() {
                            let _ = send_sse_text_chunk(&tx, "\n[QioQio Tool Loop limit reached]")
                                .await;
                        }
                        let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
                        break;
                    }
                    let Some(next_req) = execute_calls_and_build_next_turn(
                        &ctx,
                        adapter.as_ref(),
                        &clean_text,
                        &tool_calls,
                    )
                    .await
                    else {
                        let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
                        break;
                    };
                    ctx.current_req_body = Bytes::from(next_req);
                    match dispatch_turn_request(&ctx).await {
                        Ok(next_resp) if next_resp.status().is_success() => {
                            if adapter
                                .detect_pow_or_challenge(
                                    next_resp.headers(),
                                    &[],
                                    Some(next_resp.status().as_u16()),
                                )
                                .blocked
                            {
                                let _ = send_sse_text_chunk(
                                    &tx,
                                    "\n[QioQio detected upstream challenge; stopping tool loop]",
                                )
                                .await;
                                let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
                                break;
                            }
                            current_body = Some(next_resp.into_body());
                        }
                        _ => {
                            let _ = tx.send(Ok(Bytes::from_static(b"data: [DONE]\n\n"))).await;
                            break;
                        }
                    }
                }
                SseTurnOutcome::ClientClosed => break,
            }
        }
    });

    let body_stream = stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item.map(Frame::data), rx))
    });
    let boxed: BoxBody = StreamBody::new(body_stream).boxed_unsync();
    Response::from_parts(parts, boxed)
}

enum SseTurnOutcome {
    Finished {
        clean_text: String,
        tool_calls: Vec<PromptToolCall>,
    },
    ClientClosed,
}

async fn pump_sse_turn_streaming(
    adapter: &dyn SiteAdapter,
    mut body: BoxBody,
    tx: &mpsc::Sender<Result<Bytes, BoxError>>,
) -> SseTurnOutcome {
    let mut parser = PromptToolStreamParser::new();
    let mut clean_text = String::new();
    let mut tool_calls = Vec::new();
    let mut line_buf = String::new();
    let mut total_bytes = 0usize;

    while let Some(frame_res) = body.frame().await {
        let Ok(frame) = frame_res else {
            break;
        };
        let Ok(chunk) = frame.into_data() else {
            continue;
        };
        total_bytes = total_bytes.saturating_add(chunk.len());
        if total_bytes > MAX_SSE_TURN_BYTES {
            break;
        }
        line_buf.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(nl) = line_buf.find('\n') {
            let line = line_buf[..nl].trim_end_matches('\r').to_string();
            line_buf.drain(..=nl);
            if !process_sse_line(
                adapter,
                &line,
                &mut parser,
                &mut clean_text,
                &mut tool_calls,
                tx,
            )
            .await
            {
                return SseTurnOutcome::ClientClosed;
            }
        }
    }
    if !line_buf.trim().is_empty() {
        let tail = std::mem::take(&mut line_buf);
        let _ = process_sse_line(
            adapter,
            tail.trim_end_matches('\r'),
            &mut parser,
            &mut clean_text,
            &mut tool_calls,
            tx,
        )
        .await;
    }

    for ev in parser.finish() {
        match ev {
            PromptToolEvent::Text(t) => {
                clean_text.push_str(&t);
                if send_sse_text_chunk(tx, &t).await.is_err() {
                    return SseTurnOutcome::ClientClosed;
                }
            }
            PromptToolEvent::ToolCall(c) => tool_calls.push(c),
            PromptToolEvent::MalformedProtocol(_) => {}
        }
    }

    SseTurnOutcome::Finished {
        clean_text,
        tool_calls,
    }
}

async fn process_sse_line(
    adapter: &dyn SiteAdapter,
    line: &str,
    parser: &mut PromptToolStreamParser,
    clean_text: &mut String,
    tool_calls: &mut Vec<PromptToolCall>,
    tx: &mpsc::Sender<Result<Bytes, BoxError>>,
) -> bool {
    let Some(data) = line.strip_prefix("data:") else {
        return true;
    };
    let trimmed = data.trim();
    if trimmed.is_empty() || trimmed == "[DONE]" {
        return true;
    }
    if let Some(delta_text) = adapter.extract_sse_delta_text(trimmed) {
        for ev in parser.push_chunk(&delta_text) {
            match ev {
                PromptToolEvent::Text(t) => {
                    clean_text.push_str(&t);
                    if send_sse_text_chunk(tx, &t).await.is_err() {
                        return false;
                    }
                }
                PromptToolEvent::ToolCall(c) => tool_calls.push(c),
                PromptToolEvent::MalformedProtocol(_) => {}
            }
        }
    }
    true
}

async fn send_sse_text_chunk(
    tx: &mpsc::Sender<Result<Bytes, BoxError>>,
    text: &str,
) -> Result<(), ()> {
    if text.is_empty() {
        return Ok(());
    }
    let chunk = json!({
        "id": "chatcmpl-qioqio",
        "object": "chat.completion.chunk",
        "choices": [{
            "index": 0,
            "delta": { "content": text },
        }]
    });
    let frame = format!(
        "data: {}\n\n",
        serde_json::to_string(&chunk).unwrap_or_default()
    );
    tx.send(Ok(Bytes::from(frame))).await.map_err(|_| ())
}

async fn execute_calls_and_build_next_turn(
    ctx: &CapabilityLoopContext,
    adapter: &dyn SiteAdapter,
    clean_text: &str,
    calls: &[PromptToolCall],
) -> Option<Vec<u8>> {
    let mut combined_results = Vec::new();
    for call in calls {
        let exec = ctx
            .bridge
            .execute_tool(
                &ctx.session_id,
                ctx.agent_id.as_deref(),
                ctx.site_domain.as_deref(),
                &call.name,
                call.arguments.clone(),
            )
            .await;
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
    let combined = combined_results.join("\n\n");
    let assistant_excerpt = if clean_text.trim().is_empty() {
        "Executing requested tool.".to_string()
    } else {
        clean_text.to_string()
    };
    adapter.append_tool_result_turn(&ctx.current_req_body, &assistant_excerpt, &combined)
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
                let mut raw = [0u8; 8192];
                let n = sock.read(&mut raw).await.unwrap();
                let req_str = String::from_utf8_lossy(&raw[..n]).to_string();
                let body = if turn == 0 {
                    assert!(req_str.contains("qioqio.tool.v1"));
                    concat!(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"Checking now... \"}}]}\n\n",
                        "data: {\"choices\":[{\"delta\":{\"content\":\"<<<QIOQIO_TOOL\"}}]}\n\n",
                        "data: {\"choices\":[{\"delta\":{\"content\":\"_CALL>>>{\\\"protocol\\\":\\\"qioqio.tool.v1\\\",\\\"id\\\":\\\"t1\\\",\\\"name\\\":\\\"qioqio.runtime.status\\\",\\\"arguments\\\":{}}<<<END_QIOQIO_TOOL_CALL>>>\"}}]}\n\n",
                        "data: [DONE]\n\n"
                    )
                } else {
                    assert!(req_str.contains("QIOQIO_TOOL_RESULT"));
                    assert!(req_str.contains("CAPABILITY_SYNC"));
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
}
