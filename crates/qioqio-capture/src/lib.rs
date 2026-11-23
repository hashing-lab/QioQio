//! qioqio-capture：流量元数据、官方 Redirector 集成检查与（可选）原生传输适配。
//!
//! 职责边界（stage-9 plan §3.2 / §6）：
//! - **不做 TLS MITM、不解析 HTTP**——协议层在 qioqio-gateway；本 crate 不重复实现；
//! - **不提供"假装 running"的捕获开关**——旧 `start()` 恒返回 running 的假绿灯
//!   语义已按审查结论删除；真实捕获状态由 platform/proxy 提供；
//! - 只负责把「这条流是谁的、从哪进来」（[`flow::FlowMetadata`] / [`flow::RawFlow`]）
//!   与流句柄绑定传递，并做官方 Redirector 的只读可用性检查（[`redirector`]）。
//!
//! feature `mitmproxy-native`（默认关闭）：把 mitmproxy Rust core（v0.12.10，固定
//! git rev 07dae2c9…）的 `TransportEvent::ConnectionEstablished` 翻译成有界
//! `tokio::io::duplex` 字节流，供 daemon 原生捕获路径接线；映射见 [`native`] 模块文档。
//! 默认构建完全不引入 mitmproxy 依赖树。

pub mod flow;
pub mod quic_initial;
pub mod redirector;
pub mod tls_fingerprint;

#[cfg(feature = "mitmproxy-native")]
pub mod native;

pub use quic_initial::{
    QuicFeedOutcome, QuicHeaderProbe, QuicInitialAssembler, QuicInitialError, QuicInitialKeys,
    QuicInspectionOutcome, QuicVersion, build_sample_quic_tls_client_hello, classify_feed_outcome,
    current_runtime_quic_capability, derive_client_initial_keys, inspect_packet_header,
    inspect_quic_datagrams, live_runtime_quic_capability, parse_quic_initial_datagram,
    seal_quic_initial_packet_fixture,
};
