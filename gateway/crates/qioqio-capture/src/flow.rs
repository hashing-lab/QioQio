//! 流量元数据与 `RawFlow`：显式代理路径（HTTP frontend / MITM）与原生捕获共享的流量描述。
//!
//! 职责边界（stage-9 plan §3.2）：
//! - 本 crate **不做** TLS MITM、不解析 HTTP、不解释协议——那是 qioqio-gateway 的职责；
//! - 本 crate **不再提供**"假装 running"的捕获开关（旧 `start()` 恒返回 running 的
//!   假绿灯语义已删除）；真实捕获状态由 platform/proxy 提供；
//! - 这里只负责把「这条流是谁的、从哪进来」与流句柄绑定在一起传递。
//!
//! 隐私约束：`FlowMetadata` 只含归因与地址元数据，字段集合里没有 header、query、
//! body、凭据的容身之处；日志/事件只允许记录这些元数据。

use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use qioqio_contract::{Attribution, AttributionConfidence, AttributionSource};
use serde::{Deserialize, Serialize};

/// 流量进入 QioQio 的入口类型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FlowSource {
    /// 显式代理入口：客户端显式把流量配置给 QioQio（系统代理 / 环境变量注入）。
    /// `listener` 与 qioqio-gateway decision 事件的 `listener: frontend|mitm` 词表对齐。
    ExplicitProxy {
        listener: ProxyListener,
        client_addr: SocketAddr,
    },
    /// 官方 Mitmproxy Redirector（System Extension / Network Extension 透明捕获）。
    /// 进程归因由扩展随流上报（见 `crate::native`）。
    NativeRedirector,
    /// WireGuard 隧道捕获。
    WireGuard,
    /// 未知入口。与契约「source=unknown 绝不猜测」一致，作为缺省值。
    #[serde(rename = "unknown")]
    Unknown,
}

/// 显式代理的监听面（与 qioqio-gateway decision 事件词表一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyListener {
    /// HTTP(S) frontend（系统代理入口）。
    Frontend,
    /// MITM TLS 入口。
    Mitm,
}

/// 一条流量的元数据。只含归因与地址信息；**绝不**包含 header / query / body / 凭据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowMetadata {
    /// 入口类型。
    pub source: FlowSource,
    /// 进程 ID（尽力归属；未知为 `None`，绝不猜测）。
    pub pid: Option<u32>,
    /// 进程名（由扩展 / discovery 提供；未知为 `None`）。
    pub process_name: Option<String>,
    /// 归因三元组（契约 §1.3）。
    pub attribution: Attribution,
    /// 目标 host：CONNECT 目标名，或 redirector 上报的 `remote_endpoint.0`。
    pub target_host: Option<String>,
    /// 目标端口。
    pub target_port: Option<u16>,
    /// 流建立时间（Unix epoch 毫秒）；时钟不可用时为 `None`。
    pub opened_at_ms: Option<u64>,
}

impl Default for FlowMetadata {
    /// 全 unknown 的缺省元数据：`source=unknown`、归因 `unknown/unknown`、无 pid、无目标。
    fn default() -> Self {
        Self {
            source: FlowSource::Unknown,
            pid: None,
            process_name: None,
            attribution: Attribution {
                source: AttributionSource::Unknown,
                confidence: AttributionConfidence::Unknown,
            },
            target_host: None,
            target_port: None,
            opened_at_ms: None,
        }
    }
}

impl FlowMetadata {
    /// 显式代理路径的元数据入口：frontend / MITM accept 一条连接后调用。
    ///
    /// 显式代理没有内核级 socket→PID 证据，归因按 MVP 结论记为
    /// `socket_attribution`（best-effort）；daemon 拿到 launchd/console 的
    /// 权威身份后可用 [`FlowMetadata::with_attribution`] 升级，不得降级伪造。
    pub fn explicit_proxy(listener: ProxyListener, client_addr: SocketAddr) -> Self {
        Self {
            source: FlowSource::ExplicitProxy {
                listener,
                client_addr,
            },
            attribution: Attribution {
                source: AttributionSource::SocketAttribution,
                confidence: AttributionConfidence::BestEffort,
            },
            ..Self::default()
        }
    }

    /// 全 unknown 元数据（绝不猜测）。
    pub fn unknown() -> Self {
        Self::default()
    }

    /// 附加进程 ID。
    #[must_use]
    pub fn with_pid(mut self, pid: u32) -> Self {
        self.pid = Some(pid);
        self
    }

    /// 附加进程名。
    #[must_use]
    pub fn with_process_name(mut self, name: impl Into<String>) -> Self {
        self.process_name = Some(name.into());
        self
    }

    /// 覆盖归因三元组（升级归因时使用；调用方保证与观测证据一致）。
    #[must_use]
    pub fn with_attribution(mut self, attribution: Attribution) -> Self {
        self.attribution = attribution;
        self
    }

    /// 附加目标 host:port。
    #[must_use]
    pub fn with_target(mut self, host: impl Into<String>, port: u16) -> Self {
        self.target_host = Some(host.into());
        self.target_port = Some(port);
        self
    }

    /// 附加建立时间（epoch 毫秒）。
    #[must_use]
    pub fn with_opened_at_ms(mut self, ms: u64) -> Self {
        self.opened_at_ms = Some(ms);
        self
    }
}

/// 一条原始流量：元数据 + 双向字节流句柄。
///
/// 泛型 `S` 是任意 `AsyncRead + AsyncWrite`（显式代理路径传 TCP/TLS 流，
/// 原生捕获路径传 `tokio::io::DuplexStream` 的客户端半端）。
#[derive(Debug)]
pub struct RawFlow<S> {
    pub meta: FlowMetadata,
    pub io: S,
}

impl<S> RawFlow<S> {
    /// 绑定元数据与流。
    pub fn new(meta: FlowMetadata, io: S) -> Self {
        Self { meta, io }
    }

    pub fn meta(&self) -> &FlowMetadata {
        &self.meta
    }

    /// 拆开元数据与流（交给中继方）。
    pub fn split(self) -> (FlowMetadata, S) {
        (self.meta, self.io)
    }

    /// 变换流类型（例如把 TCP 流升级为 TLS 流），元数据保持不变。
    pub fn map_io<T>(self, f: impl FnOnce(S) -> T) -> RawFlow<T> {
        RawFlow {
            meta: self.meta,
            io: f(self.io),
        }
    }
}

/// 泵送方向的字节计数。只是元数据计数器，不含任何 payload。
#[derive(Debug, Default)]
pub struct FlowCounters {
    /// 捕获侧 app → 代理方向的字节数。
    bytes_app_to_proxy: AtomicU64,
    /// 代理 → 捕获侧 app 方向的字节数。
    bytes_proxy_to_app: AtomicU64,
}

pub type SharedFlowCounters = Arc<FlowCounters>;

impl FlowCounters {
    pub fn add_app_to_proxy(&self, n: u64) {
        self.bytes_app_to_proxy.fetch_add(n, Ordering::Relaxed);
    }

    pub fn add_proxy_to_app(&self, n: u64) {
        self.bytes_proxy_to_app.fetch_add(n, Ordering::Relaxed);
    }

    pub fn app_to_proxy(&self) -> u64 {
        self.bytes_app_to_proxy.load(Ordering::Relaxed)
    }

    pub fn proxy_to_app(&self) -> u64 {
        self.bytes_proxy_to_app.load(Ordering::Relaxed)
    }
}

/// 计数单向中继：把 `from` 读到的全部字节写入 `to`，返回搬运的字节数。
///
/// 这是给显式代理路径用的可选原语——若中继已由 qioqio-gateway 完成，
/// 直接用其自身的 relay 即可，不必经过这里（本 crate 不重复实现 MITM）。
/// `from` 侧 EOF（或读错误）即返回；写方向的错误原样上报。
pub async fn relay_counted<R, W>(
    from: &mut R,
    to: &mut W,
    counters: &FlowCounters,
    buf_size: usize,
) -> std::io::Result<u64>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut buf = vec![0u8; buf_size.max(1)];
    let mut total: u64 = 0;
    loop {
        let n = from.read(&mut buf).await?;
        if n == 0 {
            return Ok(total);
        }
        to.write_all(&buf[..n]).await?;
        counters.add_app_to_proxy(n as u64);
        total += n as u64;
    }
}

impl<S: fmt::Debug> RawFlow<S> {
    /// 元数据的日志安全摘要（复用派生 Debug：字段集合本身已排除敏感内容）。
    pub fn meta_summary(&self) -> String {
        format!("{:?}", self.meta)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn sample_explicit_proxy() -> FlowMetadata {
        FlowMetadata::explicit_proxy(ProxyListener::Frontend, "127.0.0.1:54321".parse().unwrap())
            .with_pid(4242)
            .with_process_name("python3")
            .with_target("api.anthropic.com", 443)
            .with_opened_at_ms(1_700_000_000_000)
    }

    #[test]
    fn explicit_proxy_defaults_to_best_effort_socket_attribution() {
        let meta =
            FlowMetadata::explicit_proxy(ProxyListener::Mitm, "127.0.0.1:5000".parse().unwrap());
        assert_eq!(
            meta.source,
            FlowSource::ExplicitProxy {
                listener: ProxyListener::Mitm,
                client_addr: "127.0.0.1:5000".parse().unwrap(),
            }
        );
        assert_eq!(
            meta.attribution.source,
            AttributionSource::SocketAttribution
        );
        assert_eq!(
            meta.attribution.confidence,
            AttributionConfidence::BestEffort
        );
        assert_eq!(meta.pid, None);
    }

    #[test]
    fn unknown_metadata_never_guesses() {
        let meta = FlowMetadata::unknown();
        assert_eq!(meta.source, FlowSource::Unknown);
        assert_eq!(meta.pid, None);
        assert_eq!(meta.process_name, None);
        assert_eq!(meta.attribution.source, AttributionSource::Unknown);
        assert_eq!(meta.attribution.confidence, AttributionConfidence::Unknown);
        assert_eq!(meta.target_host, None);
        assert_eq!(meta.target_port, None);
    }

    #[test]
    fn metadata_serialization_has_no_payload_shaped_fields() {
        let value: Value = serde_json::to_value(sample_explicit_proxy()).unwrap();
        let obj = value.as_object().unwrap();
        // 元数据字段集合固定；不可能出现 header/query/body/凭据形态的键。
        for key in [
            "authorization",
            "cookie",
            "body",
            "query",
            "headers",
            "prompt",
        ] {
            assert!(!obj.contains_key(key), "unexpected key: {key}");
        }
        assert_eq!(obj.get("pid"), Some(&json!(4242)));
        assert_eq!(obj.get("targetHost"), Some(&json!("api.anthropic.com")));
        assert_eq!(obj.get("targetPort"), Some(&json!(443)));
        assert_eq!(
            obj.get("source").and_then(|s| s.get("kind")),
            Some(&json!("explicit_proxy"))
        );
        // 归因三元组可往返（契约 §1.3 字段名）。
        let roundtrip: FlowMetadata = serde_json::from_value(value).unwrap();
        assert_eq!(roundtrip, sample_explicit_proxy());
    }

    #[test]
    fn raw_flow_split_and_map_keep_metadata() {
        let (tx, rx) = tokio::io::duplex(64);
        let flow = RawFlow::new(sample_explicit_proxy(), tx);
        let meta_summary = flow.meta_summary();
        assert!(meta_summary.contains("api.anthropic.com"));

        let flow = flow.map_io(|_| rx);
        let (meta, _) = flow.split();
        assert_eq!(meta, sample_explicit_proxy());
    }

    #[tokio::test]
    async fn relay_counted_moves_all_bytes_and_counts() {
        use tokio::io::AsyncReadExt;

        let counters = Arc::new(FlowCounters::default());
        let mut reader = std::io::Cursor::new(b"hello native".to_vec());
        let (mut sink_tx, mut sink_rx) = tokio::io::duplex(64);

        let counters_for_task = Arc::clone(&counters);
        let relay_task = tokio::spawn(async move {
            relay_counted(&mut reader, &mut sink_tx, &counters_for_task, 4).await
        });

        let mut got = Vec::new();
        sink_rx.read_to_end(&mut got).await.unwrap();
        let relayed = relay_task.await.unwrap().unwrap();

        assert_eq!(got, b"hello native");
        assert_eq!(relayed, 12);
        assert_eq!(counters.app_to_proxy(), 12);
        assert_eq!(counters.proxy_to_app(), 0);
    }

    #[test]
    fn counters_track_both_directions() {
        let counters = FlowCounters::default();
        counters.add_app_to_proxy(10);
        counters.add_app_to_proxy(5);
        counters.add_proxy_to_app(3);
        assert_eq!(counters.app_to_proxy(), 15);
        assert_eq!(counters.proxy_to_app(), 3);
    }
}
