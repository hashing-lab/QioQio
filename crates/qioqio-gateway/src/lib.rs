//! qioqio-gateway — 本地代理网关（Stage 9.2）。
//!
//! 本 crate 是 Python 归档 `router/frontend.py` + `addons/llm_interceptor.py`
//! （proxy/MITM 部分）的 Rust 原生重写：
//!
//! - [`frontend`]：系统代理入口（默认 127.0.0.1:18080）。absolute-form HTTP/1.1
//!   代理 + HTTPS CONNECT 隧道；CONNECT 在 TLS 终止前经 [`policy::PolicyPlane`]
//!   （唯一 PolicyEvaluator，Endpoint-first）判定 bypass/passthrough/route/keep；
//!   非 gateway 决策 raw tunnel 直连或经显式上游，绝不强行 MITM。
//! - [`mitm`]：内部 MITM 监听（默认 127.0.0.1:18081）。只接受携带
//!   `X-Agent-Router-Token` 的 Frontend 链路（常量时间比较，缺失/错误 403）；
//!   TLS 终止用 rustls + rcgen 按 hostname 动态签发 leaf 证书（SAN=host，
//!   带 512 上限缓存）；ALPN 同时提供 `h2` 与 `http/1.1`（hyper 处理协议层）。
//! - [`llm`]：LLM Gateway —— Anthropic Messages / OpenAI Chat / OpenAI
//!   Responses 三协议 adapter（OpenAI-compatible 共用 chat codec）；
//!   provider key 经 platform Keychain 抽象引用；keep/route + 会话亲和；
//!   fallback 只发生在请求提交上游之前；gemini 等只识别不支持的 adapter
//!   显式报错。
//! - [`sse`]：SSE 增量解析（多行/CRLF/分片；有界缓冲）。
//! - [`tap`]：响应体透传 tap —— TTFT/字节数/usage 采集，绝不缓冲完整
//!   响应、不改内容顺序或时序；客户端取消级联取消 upstream。
//! - [`ws`]：RFC6455 帧编解码/握手/双向 relay（不协商 permessage-deflate）。
//! - [`flow`]：FlowRecord + FlowSink（daemon /api/requests）——元数据 +
//!   正文（settings `storeBodies`，默认开、64KiB/侧截断）+ 开发模式采集
//!   （settings `devMode`：正文不截断、query/三组头部/上游 URL）。
//! - [`redact`]：开发模式记录里头部/query 的凭据值掩码（settings
//!   `redact`，默认开）；转发链路不经过本模块。
//! - [`upstream`]：显式上游（直连或 HTTP CONNECT 隧道）；上游 TLS 强制校验
//!   系统 CA + hostname，没有任何关闭校验的开关。
//! - [`tls`]：CA 私钥从 [`qioqio_platform::ca::CaStorePaths`] 的 0600 路径读取；
//!   测试只用临时 CA。
//!
//! 失败路径全部显式：未知 endpoint → passthrough（raw tunnel）；解析失败 →
//! 400/502；内部 token 缺失/错误 → 403；会话凭据错误 → 407；body 超限 → 413；
//! 不支持的 WS/适配器 → 501。
//!
//! 隐私边界（2026-11-23 用户决策修订）：事件/日志只记录连接元数据（host、
//! port、decision、字节数、usage 计数），不含 prompt 或任何凭据值。
//! FlowRecord 按设置额外携带正文与开发模式字段——头部/query 里的凭据值
//! 默认掩码，正文（即对话内容本身）原样保留；内部 MITM token 不属于任何
//! 记录通道的明文部分。
//!
//! 默认端口数字唯一来源是 [`qioqio_contract::ports`]；本 crate 不新造端口字面量。

pub mod authority;
pub mod babeltele;
pub mod body;
pub mod capability_bridge;
pub mod config;
pub mod egress;
pub mod error;
pub mod events;
pub mod fingerprint;
pub mod flow;
pub mod forward;
pub mod frontend;
pub mod headers;
pub mod hooks;
pub mod identity;
pub mod json_model;
pub mod llm;
pub mod middleware;
pub mod mitm;
pub mod policy;
pub mod prompt_tool;
pub mod quic;
pub mod redact;
pub mod relay;
pub mod secret;
pub mod site_adapter;
pub mod sse;
pub mod tap;
pub mod tls;
pub mod tool_loop;
pub mod upload;
pub mod upstream;
pub mod ws;

pub use authority::{Authority, AuthorityError};
pub use babeltele::BabelTeleContextOptimizer;
pub use config::{GatewayConfig, Limits, Timeouts, UploadConfig, UpstreamRoute};
pub use egress::{
    AVAILABLE_EGRESS_PRESETS, EgressForwardResult, EgressTarget, EgressTransportManager,
};
pub use error::{GatewayError, Result};
pub use events::{EventSink, NoopSink};
pub use fingerprint::{ClientHelloTapStream, ConnectionFingerprintStore};
pub use flow::{FlowOutcome, FlowRecord, FlowRecorder, FlowSink, NoopFlowSink};
pub use frontend::{FrontendDeps, FrontendHandle, FrontendServer};
pub use hooks::HookBus;
pub use identity::{FixedIdentityResolver, IdentityResolver, UnknownIdentityResolver};
pub use llm::{KeyResolver, LlmError, LlmGateway, RouteOutcome, RoutePlan};
pub use middleware::MiddlewarePipeline;
pub use mitm::{MitmDeps, MitmHandle, MitmServer};
pub use policy::{MitmAppPayload, PolicyPlane, PolicySnapshot, RegisteredWebTarget};
pub use quic::{QuicObserverRegistry, QuicPassthroughHandle, QuicPassthroughRelay};
pub use sse::{SseDecodeError, SseDecoder, SseEvent};
pub use upstream::UpstreamFailureKind;
pub use ws::{
    Frame, Opcode, Utf8Validator, WsError, WsHandshakeError, WsRelayOutcome, WsRelayResult,
    accept_key, generate_client_key, read_frame, relay_ws_frames, write_frame,
};

use std::sync::Arc;

/// 组装并绑定 Frontend + 内部 MITM 两个监听（daemon 的常规启动路径；
/// 计划 §5.3.1 的独立子进程形态下也可分别调用 `FrontendServer`/`MitmServer`）。
///
/// # Errors
/// 配置校验失败或任一监听 bind 失败。
pub async fn spawn(
    config: Arc<GatewayConfig>,
    frontend_deps: Arc<FrontendDeps>,
    mitm_deps: Arc<MitmDeps>,
) -> Result<(FrontendHandle, MitmHandle)> {
    let mitm = MitmServer::bind(config.clone(), mitm_deps).await?;
    let frontend = FrontendServer::bind(config, frontend_deps).await?;
    Ok((frontend, mitm))
}
