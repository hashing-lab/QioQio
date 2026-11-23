//! mitmproxy Rust core 原生传输适配层（feature `mitmproxy-native`，默认关闭）。
//!
//! # 上游依赖
//!
//! - `mitmproxy` v0.12.10，固定 git rev `07dae2c9e6609eb9840b2355450139bdeef0360a`
//!   （MSRV 1.88，在 rustc 1.93.1 下规划阶段实测 `cargo check` 通过；需要上游 lock
//!   pins：`internet-packet` 固定 0.2.3、`boringtun` 用上游 git patch，见根
//!   `Cargo.toml`）。
//! - **不能**写 `mitmproxy = "0.12.10"`：crates.io 上该名字只有 `0.0.1` 占位
//!   （`cargo search mitmproxy` 实测输出保留说明）。
//! - 上游只提供 packet source（macOS Redirector / WireGuard / DNS）、网络栈与证书
//!   存取，**不含 TLS MITM / HTTP 代理**；本 crate 不重复实现 MITM，TLS/HTTP 层在
//!   qioqio-gateway。
//!
//! # 与上游 API 的映射
//!
//! 说明：任务书引用的 `MITMPROXY_RS.md` 未随本仓库提交（仓库内未找到该文件）；
//! 以下映射按上游 rev 07dae2c9 的源码逐项核对：
//! `src/messages.rs`、`src/packet_sources/mod.rs`、`src/packet_sources/macos.rs`、
//! `src/network/task.rs`、`src/shutdown.rs`。
//!
//! | 上游（mitmproxy v0.12.10） | 本模块 |
//! |---|---|
//! | `PacketSourceConf::build(transport_events_tx, transport_commands_rx, shutdown)` | 调用方（daemon）持有 `mpsc::Receiver<TransportEvent>` + `mpsc::UnboundedSender<TransportCommand>`，交给 [`NativeBridge::new`]；本模块不构造也不拉起任何 packet source |
//! | `PacketSourceTask::run` / `MacosConf`（硬编码拉起 `/Applications/Mitmproxy Redirector.app`，`src/packet_sources/macos.rs:26`） | 不在本模块职责内；启用 redirector 前置检查见 [`crate::redirector`]，真实拉起由 daemon 决策 |
//! | `network::add_network_layer`（上游内部网络栈） | 桥不触碰；上游网络栈到本模块只有 `TransportEvent` / `TransportCommand` 两个通道 |
//! | `TransportEvent::ConnectionEstablished { connection_id, src_addr, dst_addr, tunnel_info, command_tx }` | [`NativeBridge::next_flow`] 产出 [`BridgedFlow`]：`meta: FlowMetadata` + 有界 `tokio::io::duplex` 客户端半端 |
//! | `TransportCommand::ReadData(id, n, oneshot)` | 下行 pump 每次恰好挂一个未决 read（上游 `handle_tcp` 断言单未决 read） |
//! | `TransportCommand::WriteData(id, data)` | 上行 pump 把 duplex 读到的字节交给栈 |
//! | `TransportCommand::DrainWriter` | 不发送：`write_all` + 有界 pipe 天然背压，无写缓冲需要 drain |
//! | `TransportCommand::CloseConnection(id, half)` | 代理侧写 EOF → `half=true`（半关闭）；出错/取消/关停 → `half=false`（中止） |
//! | `TunnelInfo` | [`flow_metadata_from_tunnel`] → `FlowMetadata`（进程归因词表用契约 `AttributionSource::NetworkExtension`） |
//!
//! # 并发模型
//!
//! 每条被捕获连接：`tokio::io::duplex(capacity)`（**有界**，超过容量写入会挂起——
//! 背压来自 pipe 本身，不会无界缓冲）+ 两个 pump task：
//!
//! - 下行（app → 代理）：`ReadData` → 写入 duplex；空 Vec = app 侧 EOF →
//!   `shutdown()` duplex 写半（代理读到 EOF，写方向保留）；
//! - 上行（代理 → app）：读 duplex；EOF → `CloseConnection(half=true)`；
//!   读错误 → `CloseConnection(half=false)`。
//!
//! 全部测试用 fake transport（本地 mpsc 通道伪造上游网络栈），不依赖真实上游、
//! 真实 Redirector 或真实 Network Extension。

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use mitmproxy::messages::{ConnectionId, TransportCommand, TransportEvent, TunnelInfo};
use qioqio_contract::{Attribution, AttributionConfidence, AttributionSource};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::mpsc::{Receiver, UnboundedSender};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::flow::{FlowCounters, FlowMetadata, FlowSource};
use crate::quic_initial::{
    QuicInitialAssembler, current_runtime_quic_capability, parse_quic_initial_datagram,
};
use qioqio_contract::{IngressTlsInfo, QuicCaptureCapability};

/// 桥配置。两个值都必须非零（构造时钳到 ≥1）。
#[derive(Debug, Clone)]
pub struct NativeBridgeConfig {
    /// `tokio::io::duplex` 每方向在途字节上限（有界缓冲 = 背压）。
    pub capacity: usize,
    /// 每次 `TransportCommand::ReadData` 请求的字节数（duplex 读块大小）。
    pub chunk: u32,
}

impl Default for NativeBridgeConfig {
    fn default() -> Self {
        Self {
            capacity: 16 * 1024,
            chunk: 32 * 1024,
        }
    }
}

/// 把 mitmproxy Rust core 的 `TransportEvent` 流翻译成本地 `AsyncRead + AsyncWrite` 流。
///
/// 用法（daemon 启用原生捕获时）：
///
/// ```text
/// let (events_tx, events_rx) = mpsc::channel(256);               // 上游 PacketSourceConf::build 需要
/// let (commands_tx, commands_rx) = mpsc::unbounded_channel();    // 同上
/// //   … 组装 PacketSourceConf（如 MacosConf）并 spawn …
/// let mut bridge = NativeBridge::new(events_rx, commands_tx, NativeBridgeConfig::default());
/// while let Some(flow) = bridge.next_flow().await {
///     // flow.meta: FlowMetadata；flow.io: 交给中继（MITM/明文 relay）处理
/// }
/// ```
pub struct NativeBridge {
    events_rx: Receiver<TransportEvent>,
    commands_tx: UnboundedSender<TransportCommand>,
    cfg: NativeBridgeConfig,
    shutdown_tx: watch::Sender<bool>,
    shutdown_rx: watch::Receiver<bool>,
    pumps: Vec<JoinHandle<()>>,
}

impl NativeBridge {
    pub fn new(
        events_rx: Receiver<TransportEvent>,
        commands_tx: UnboundedSender<TransportCommand>,
        cfg: NativeBridgeConfig,
    ) -> Self {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        Self {
            events_rx,
            commands_tx,
            cfg: NativeBridgeConfig {
                capacity: cfg.capacity.max(1),
                chunk: cfg.chunk.max(1),
            },
            shutdown_tx,
            shutdown_rx,
            pumps: Vec::new(),
        }
    }

    /// 等下一条被捕获连接；桥已关停或上游事件通道关闭时返回 `None`。
    pub async fn next_flow(&mut self) -> Option<BridgedFlow> {
        tokio::select! {
            // watch 的 sender 被 drop（bridge 消费）或被置 true 都会唤醒。
            _ = self.shutdown_rx.changed() => None,
            event = self.events_rx.recv() => {
                let TransportEvent::ConnectionEstablished {
                    connection_id,
                    tunnel_info,
                    command_tx,
                    ..
                } = event?;
                let meta = flow_metadata_from_tunnel(&tunnel_info);
                let (client_io, adapter_io) = tokio::io::duplex(self.cfg.capacity);
                // 上游为每条连接给出专用命令通道（command_tx）；
                // 缺省（None）时回落到主命令通道，与上游语义一致。
                let commands = command_tx.unwrap_or_else(|| self.commands_tx.clone());
                let counters: Arc<FlowCounters> = Arc::new(FlowCounters::default());
                let pumps = spawn_pumps(
                    connection_id,
                    adapter_io,
                    commands.clone(),
                    Arc::clone(&counters),
                    self.shutdown_rx.clone(),
                    self.cfg.chunk,
                );
                self.pumps.retain(|handle| !handle.is_finished());
                self.pumps.extend(pumps);
                Some(BridgedFlow {
                    meta,
                    connection_id,
                    io: client_io,
                    counters,
                    abort_commands: commands,
                })
            }
        }
    }

    /// 关停桥：通知所有 pump 以 `CloseConnection(half=false)` 结束并等待其退出。
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        // sender 在 self 返回时 drop；pump 侧 `changed()` 返回 Err 也会唤醒，双保险。
        let pumps = std::mem::take(&mut self.pumps);
        for handle in pumps {
            let _ = handle.await;
        }
    }
}

/// 桥产出的一条被捕获连接。
///
/// `io` 是 duplex 的客户端半端：代理（MITM 或明文中继）把它当成普通
/// `AsyncRead + AsyncWrite` 流使用。丢弃本结构会经 pump 触发连接终结：
/// 写半 drop → 上行 pump 读到 EOF → `CloseConnection(half=true)`；读半 drop →
/// 下行 pump 写失败 → `CloseConnection(half=false)`。
pub struct BridgedFlow {
    /// 元数据（TunnelInfo 映射；不含 payload）。
    pub meta: FlowMetadata,
    pub connection_id: ConnectionId,
    pub io: DuplexStream,
    /// 双方向字节计数（元数据）。
    pub counters: Arc<FlowCounters>,
    abort_commands: UnboundedSender<TransportCommand>,
}

impl BridgedFlow {
    /// 立即中止这条流：向栈发送 `CloseConnection(half=false)` 并丢弃本地半端。
    pub fn abort(self) {
        let _ = self
            .abort_commands
            .send(TransportCommand::CloseConnection(self.connection_id, false));
        drop(self.io);
    }
}

impl std::fmt::Debug for BridgedFlow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BridgedFlow")
            .field("meta", &self.meta)
            .field("connection_id", &self.connection_id)
            .finish_non_exhaustive()
    }
}

/// `TunnelInfo` → `FlowMetadata`。
///
/// 归因规则：redirector 上报 `pid` 视为权威（`authoritative`）；只有进程名按
/// best-effort 记；两者皆无则来源仍是 `network_extension` 但置信度 `unknown`。
/// `TunnelInfo::None` 与 WireGuard（无进程信息）归为 unknown，绝不猜测。
pub fn flow_metadata_from_tunnel(tunnel: &TunnelInfo) -> FlowMetadata {
    let mut meta = FlowMetadata::default();
    match tunnel {
        TunnelInfo::LocalRedirector {
            pid,
            process_name,
            remote_endpoint,
        } => {
            meta.source = FlowSource::NativeRedirector;
            meta.pid = *pid;
            meta.process_name = process_name.clone();
            meta.attribution = Attribution {
                source: AttributionSource::NetworkExtension,
                confidence: match (pid, process_name) {
                    (Some(_), _) => AttributionConfidence::Authoritative,
                    (None, Some(_)) => AttributionConfidence::BestEffort,
                    (None, None) => AttributionConfidence::Unknown,
                },
            };
            // macOS TCP 流可能没有可用 sockname，只有未解析的 remote_endpoint
            // （上游 macos.rs 注释），用它作为目标。
            if let Some((host, port)) = remote_endpoint {
                meta.target_host = Some(host.clone());
                meta.target_port = Some(*port);
            }
        }
        TunnelInfo::WireGuard { dst_addr, .. } => {
            meta.source = FlowSource::WireGuard;
            // WireGuard 隧道只给地址，不给进程；目标取 dst。
            if !dst_addr.ip().is_unspecified() && dst_addr.port() != 0 {
                meta.target_host = Some(dst_addr.ip().to_string());
                meta.target_port = Some(dst_addr.port());
            }
        }
        TunnelInfo::None => {}
    }
    meta.opened_at_ms = now_ms();
    meta
}

/// feature `mitmproxy-native` 下可挂接的 QUIC Initial UDP 数据报观测入口（解耦纯解析；当前运行时不虚报已捕获实时 UDP 流）。
#[must_use]
pub fn observe_quic_initial_datagram(datagram: &[u8], observed_at: u64) -> IngressTlsInfo {
    parse_quic_initial_datagram(datagram, observed_at)
}

/// 为未来原生 UDP 会话预留的有界 CRYPTO 重组器构造入口。
#[must_use]
pub fn new_quic_initial_assembler() -> QuicInitialAssembler {
    QuicInitialAssembler::new()
}

/// mitmproxy-native 路径下的 QUIC 能力声明（在真正接入 UDP redirector 前恒为 `unobservable`）。
#[must_use]
pub fn native_quic_capability() -> QuicCaptureCapability {
    current_runtime_quic_capability()
}

fn now_ms() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as u64)
}

/// 两个 pump task：把 duplex 的桥侧半端翻译成 `TransportCommand`。
///
/// - 下行：恰好一个未决 `ReadData`（对齐上游 `handle_tcp` 的断言）；空响应 =
///   app 侧 EOF → duplex 写半 `shutdown()`（代理读到 EOF，写方向保留）；
/// - 上行：duplex 读 EOF → `CloseConnection(half=true)`；读错误 → `half=false`。
fn spawn_pumps(
    connection_id: ConnectionId,
    adapter_io: DuplexStream,
    commands: UnboundedSender<TransportCommand>,
    counters: Arc<FlowCounters>,
    shutdown_rx: watch::Receiver<bool>,
    chunk: u32,
) -> Vec<JoinHandle<()>> {
    let chunk = chunk.max(1);
    let (mut read_half, mut write_half) = tokio::io::split(adapter_io);

    // 下行：captured app → 代理。
    let down = {
        let commands = commands.clone();
        let counters = Arc::clone(&counters);
        let mut shutdown_rx = shutdown_rx.clone();
        tokio::spawn(async move {
            loop {
                let (tx, rx) = tokio::sync::oneshot::channel();
                if commands
                    .send(TransportCommand::ReadData(connection_id, chunk, tx))
                    .is_err()
                {
                    break; // 栈侧命令通道已关：连接终结。
                }
                let data = tokio::select! {
                    _ = shutdown_rx.changed() => {
                        let _ = commands.send(TransportCommand::CloseConnection(connection_id, false));
                        break;
                    }
                    data = rx => match data {
                        Ok(data) => data,
                        // oneshot 被 drop：连接已被栈终结。
                        Err(_) => break,
                    },
                };
                if data.is_empty() {
                    // app 侧 EOF → 半关闭：代理读方向给 EOF，写方向保留。
                    if write_half.shutdown().await.is_err() {
                        let _ =
                            commands.send(TransportCommand::CloseConnection(connection_id, false));
                    }
                    break;
                }
                if write_half.write_all(&data).await.is_err() {
                    // 代理侧已不再读：中止连接。
                    let _ = commands.send(TransportCommand::CloseConnection(connection_id, false));
                    break;
                }
                counters.add_app_to_proxy(data.len() as u64);
            }
        })
    };

    // 上行：代理 → captured app。
    let up = tokio::spawn(async move {
        let mut buf = vec![0u8; chunk as usize];
        let mut shutdown_rx = shutdown_rx;
        loop {
            let n = tokio::select! {
                _ = shutdown_rx.changed() => {
                    let _ = commands.send(TransportCommand::CloseConnection(connection_id, false));
                    break;
                }
                read = read_half.read(&mut buf) => match read {
                    Ok(0) => {
                        // 代理侧写方向关闭 → 对 app 半关闭（half=true）。
                        let _ = commands.send(TransportCommand::CloseConnection(connection_id, true));
                        break;
                    }
                    Ok(n) => n,
                    Err(_) => {
                        let _ = commands.send(TransportCommand::CloseConnection(connection_id, false));
                        break;
                    }
                },
            };
            if commands
                .send(TransportCommand::WriteData(
                    connection_id,
                    buf[..n].to_vec(),
                ))
                .is_err()
            {
                break;
            }
            counters.add_proxy_to_app(n as u64);
        }
    });

    vec![down, up]
}

#[cfg(test)]
mod tests {
    use super::*;
    use mitmproxy::messages::ConnectionIdGenerator;
    use std::time::Duration;
    use tokio::io::AsyncReadExt;
    use tokio::sync::mpsc;
    use tokio::time::{Instant, timeout};

    const TIMEOUT: Duration = Duration::from_secs(2);

    fn tcp_connection_id() -> ConnectionId {
        ConnectionIdGenerator::tcp().next_id()
    }

    fn established(pid: Option<u32>) -> TransportEvent {
        TransportEvent::ConnectionEstablished {
            connection_id: tcp_connection_id(),
            src_addr: "127.0.0.1:0".parse().unwrap(),
            dst_addr: "0.0.0.0:0".parse().unwrap(),
            tunnel_info: TunnelInfo::LocalRedirector {
                pid,
                process_name: pid.map(|_| "python3".to_string()),
                remote_endpoint: Some(("api.anthropic.com".to_string(), 443)),
            },
            command_tx: None,
        }
    }

    fn setup(
        capacity: usize,
        chunk: u32,
    ) -> (
        NativeBridge,
        mpsc::Sender<TransportEvent>,
        mpsc::UnboundedReceiver<TransportCommand>,
    ) {
        let (events_tx, events_rx) = mpsc::channel(8);
        let (commands_tx, commands_rx) = mpsc::unbounded_channel();
        let bridge = NativeBridge::new(
            events_rx,
            commands_tx,
            NativeBridgeConfig { capacity, chunk },
        );
        (bridge, events_tx, commands_rx)
    }

    #[tokio::test]
    async fn maps_local_redirector_tunnel_to_metadata() {
        let (mut bridge, events_tx, _commands_rx) = setup(4096, 4096);
        events_tx.send(established(Some(7))).await.unwrap();

        let flow = bridge.next_flow().await.expect("flow expected");
        assert_eq!(flow.meta.source, FlowSource::NativeRedirector);
        assert_eq!(flow.meta.pid, Some(7));
        assert_eq!(flow.meta.process_name.as_deref(), Some("python3"));
        assert_eq!(flow.meta.target_host.as_deref(), Some("api.anthropic.com"));
        assert_eq!(flow.meta.target_port, Some(443));
        assert_eq!(
            flow.meta.attribution.source,
            AttributionSource::NetworkExtension
        );
        assert_eq!(
            flow.meta.attribution.confidence,
            AttributionConfidence::Authoritative
        );
        assert!(flow.meta.opened_at_ms.is_some());
    }

    #[tokio::test]
    async fn tunnel_without_pid_downgrades_confidence_never_guesses() {
        let (mut bridge, events_tx, _) = setup(4096, 4096);
        events_tx.send(established(None)).await.unwrap();

        let flow = bridge.next_flow().await.unwrap();
        assert_eq!(flow.meta.pid, None);
        assert_eq!(flow.meta.process_name, None);
        assert_eq!(
            flow.meta.attribution.confidence,
            AttributionConfidence::Unknown
        );
    }

    #[tokio::test]
    async fn wireguard_and_none_tunnels_stay_unknown_attribution() {
        let meta = flow_metadata_from_tunnel(&TunnelInfo::WireGuard {
            src_addr: "10.0.0.2:1234".parse().unwrap(),
            dst_addr: "1.2.3.4:443".parse().unwrap(),
        });
        assert_eq!(meta.source, FlowSource::WireGuard);
        assert_eq!(meta.attribution.source, AttributionSource::Unknown);
        assert_eq!(meta.target_host.as_deref(), Some("1.2.3.4"));

        let meta = flow_metadata_from_tunnel(&TunnelInfo::None);
        assert_eq!(meta.source, FlowSource::Unknown);
        assert_eq!(meta.target_host, None);
        assert_eq!(meta.attribution.confidence, AttributionConfidence::Unknown);
    }

    /// 背压（app → 代理方向的有界性）：代理不读流时，下行 pump 把 capacity 字节
    /// 写满 duplex pipe 后必须挂起——不再发新的 `ReadData`（在途数据被
    /// capacity + 一个 chunk 约束，不会无界搬运）。代理开始读后 pump 恢复。
    ///
    /// 说明：上游命令通道按协议是 `unbounded_channel`（代理 → app 方向的排队由
    /// 上游 WriteData 语义决定，不在本桥的有界性承诺内）。
    #[tokio::test]
    async fn backpressure_bounded_by_duplex_capacity() {
        let (mut bridge, events_tx, mut commands_rx) = setup(4096, 4096);
        events_tx.send(established(Some(1))).await.unwrap();
        let flow = bridge.next_flow().await.unwrap();
        let _id = flow.connection_id;
        let mut io = flow.io;

        let chunk = vec![0xBBu8; 4096];
        let mut served = 0usize;

        // 应答第一、二个 ReadData：第一块填满 pipe，第二块让 pump 卡在 write_all。
        for _ in 0..2 {
            let cmd = timeout(TIMEOUT, commands_rx.recv()).await.unwrap().unwrap();
            let TransportCommand::ReadData(_, _, tx) = cmd else {
                panic!("expected ReadData, got {cmd:?}");
            };
            tx.send(chunk.clone()).unwrap();
            served += 1;
        }

        // 代理不读：pump 挂起在 write_all 里，不能再发新的 ReadData。
        let stalled = timeout(Duration::from_millis(300), commands_rx.recv()).await;
        assert!(
            stalled.is_err(),
            "downlink pump must stall once the duplex pipe is full"
        );

        // 代理开始读 → pipe 排空 → pump 恢复发 ReadData。
        let mut buf = vec![0u8; 4096 + 2048];
        io.read_exact(&mut buf)
            .await
            .expect("proxy read must drain the pipe");
        let cmd = timeout(TIMEOUT, commands_rx.recv()).await.unwrap().unwrap();
        let TransportCommand::ReadData(_, n, tx) = cmd else {
            panic!("expected ReadData after drain, got {cmd:?}");
        };
        assert_eq!(n, 4096);
        tx.send(Vec::new()).ok(); // 收尾：回 EOF，让 pump 退出。
        assert_eq!(served, 2);
    }

    /// 半关闭：app 侧 EOF → 代理读到 EOF，但写方向保留（WriteData 继续到达）；
    /// 代理随后关闭写方向 → 对 app 半关闭 `CloseConnection(half=true)`。
    #[tokio::test]
    async fn half_close_from_app_gives_eof_but_keeps_write_direction() {
        let (mut bridge, events_tx, mut commands_rx) = setup(4096, 4096);
        events_tx.send(established(Some(2))).await.unwrap();
        let flow = bridge.next_flow().await.unwrap();
        let id = flow.connection_id;
        let mut io = flow.io;

        // 1) 第一个 ReadData → 回空 Vec = app 侧 EOF。
        let cmd = timeout(TIMEOUT, commands_rx.recv()).await.unwrap().unwrap();
        let TransportCommand::ReadData(read_id, _, tx) = cmd else {
            panic!("expected ReadData, got {cmd:?}");
        };
        assert_eq!(read_id, id);
        tx.send(Vec::new()).unwrap();

        // 2) 代理读方向看到 EOF。
        let mut buf = [0u8; 16];
        let n = timeout(TIMEOUT, io.read(&mut buf)).await.unwrap().unwrap();
        assert_eq!(n, 0, "app EOF must surface as EOF on the proxy half");

        // 3) EOF 后写方向保留：写出数据必须以 WriteData 到达 fake 栈。
        io.write_all(b"still-here").await.unwrap();
        let cmd = timeout(TIMEOUT, commands_rx.recv()).await.unwrap().unwrap();
        match cmd {
            TransportCommand::WriteData(cmd_id, data) => {
                assert_eq!(cmd_id, id);
                assert_eq!(data, b"still-here".to_vec());
            }
            other => panic!("expected WriteData after EOF, got {other:?}"),
        }

        // 4) 代理关闭写方向（drop io）→ 对 app 半关闭（half=true）。
        drop(io);
        let cmd = timeout(TIMEOUT, commands_rx.recv()).await.unwrap().unwrap();
        match cmd {
            TransportCommand::CloseConnection(cmd_id, true) => assert_eq!(cmd_id, id),
            other => panic!("expected CloseConnection(half=true), got {other:?}"),
        }
    }

    /// 取消：`abort()` 必须发出 `CloseConnection(half=false)`。
    #[tokio::test]
    async fn abort_sends_full_close() {
        let (mut bridge, events_tx, mut commands_rx) = setup(4096, 4096);
        events_tx.send(established(Some(3))).await.unwrap();
        let flow = bridge.next_flow().await.unwrap();
        let id = flow.connection_id;

        flow.abort();
        let cmd = timeout(TIMEOUT, commands_rx.recv()).await.unwrap().unwrap();
        match cmd {
            TransportCommand::CloseConnection(cmd_id, false) => assert_eq!(cmd_id, id),
            other => panic!("expected CloseConnection(false), got {other:?}"),
        }
    }

    /// 取消：直接 drop BridgedFlow 也必须终结连接。
    #[tokio::test]
    async fn dropping_flow_tears_connection_down() {
        let (mut bridge, events_tx, mut commands_rx) = setup(4096, 4096);
        events_tx.send(established(Some(4))).await.unwrap();
        let flow = bridge.next_flow().await.unwrap();
        drop(flow);

        let mut saw_close = false;
        let deadline = Instant::now() + TIMEOUT;
        while !saw_close && Instant::now() < deadline {
            if let Ok(Some(cmd)) = timeout(Duration::from_millis(200), commands_rx.recv()).await
                && matches!(cmd, TransportCommand::CloseConnection(..))
            {
                saw_close = true;
            }
        }
        assert!(saw_close, "expected CloseConnection after drop");
        bridge.shutdown().await;
    }

    /// 关停：bridge.shutdown() 后所有活动流的两个 pump 各发 `CloseConnection(false)`
    /// 并退出（2 流 × 2 pump = 4 条），shutdown 等到全部 pump join。
    #[tokio::test]
    async fn shutdown_closes_active_flows_and_joins_pumps() {
        let (mut bridge, events_tx, mut commands_rx) = setup(4096, 4096);
        events_tx.send(established(Some(5))).await.unwrap();
        events_tx.send(established(Some(6))).await.unwrap();
        let _flow_a = bridge.next_flow().await.unwrap();
        let _flow_b = bridge.next_flow().await.unwrap();

        timeout(TIMEOUT, bridge.shutdown())
            .await
            .expect("shutdown must join all pumps");

        let mut close_count = 0;
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            match timeout(Duration::from_millis(100), commands_rx.recv()).await {
                Ok(Some(TransportCommand::CloseConnection(_, false))) => close_count += 1,
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) => break,
            }
        }
        assert_eq!(
            close_count, 4,
            "2 flows × 2 pumps must each send Close(false)"
        );
    }

    /// 事件通道关闭（packet source 退出）→ next_flow 返回 None。
    #[tokio::test]
    async fn closed_event_channel_ends_next_flow() {
        let (mut bridge, events_tx, _commands_rx) = setup(4096, 4096);
        drop(events_tx);
        assert!(bridge.next_flow().await.is_none());
    }

    /// 上游 per-connection 命令通道（command_tx = Some）优先于主通道。
    #[tokio::test]
    async fn per_connection_command_channel_is_preferred() {
        let (mut bridge, events_tx, mut main_commands_rx) = setup(4096, 4096);
        let (conn_tx, mut conn_rx) = mpsc::unbounded_channel();
        let id = tcp_connection_id();
        let event = TransportEvent::ConnectionEstablished {
            connection_id: id,
            src_addr: "127.0.0.1:0".parse().unwrap(),
            dst_addr: "0.0.0.0:0".parse().unwrap(),
            tunnel_info: TunnelInfo::None,
            command_tx: Some(conn_tx),
        };
        events_tx.send(event).await.unwrap();
        let flow = bridge.next_flow().await.unwrap();
        assert_eq!(flow.connection_id, id);
        let mut io = flow.io;

        io.write_all(b"ping").await.unwrap();

        // WriteData 必须走 per-conn 通道（中间穿插的 ReadData 回 EOF）。
        let mut saw_write = false;
        let deadline = Instant::now() + TIMEOUT;
        while !saw_write && Instant::now() < deadline {
            let cmd = timeout(Duration::from_millis(500), conn_rx.recv())
                .await
                .expect("per-conn command expected")
                .expect("channel open");
            match cmd {
                TransportCommand::ReadData(_, _, tx) => {
                    tx.send(Vec::new()).ok();
                }
                TransportCommand::WriteData(cmd_id, data) => {
                    assert_eq!(cmd_id, id);
                    assert_eq!(data, b"ping".to_vec());
                    saw_write = true;
                }
                other => panic!("unexpected command {other:?}"),
            }
        }
        assert!(
            saw_write,
            "WriteData must arrive on the per-connection channel"
        );

        // 主通道应保持静默。
        assert!(
            timeout(Duration::from_millis(150), main_commands_rx.recv())
                .await
                .is_err(),
            "main channel must stay silent while per-conn channel is used"
        );
    }
}
