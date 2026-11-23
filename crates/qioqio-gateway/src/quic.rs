//! Stage 08：UDP/QUIC 安全透传中继与被动 QUIC Initial (JA4 `q...`) 观测器。
//!
//! 严格边界：
//! - **只做 UDP 字节级安全透传与只读 QUIC Initial 解析**，绝不尝试完整 HTTP/3 / QUIC MITM；
//! - 指纹提取状态（`fingerprintStatus`: `captured` / `incomplete` / `unsupported_version` /
//!   `insufficient_key_material` / `parse_failed`）与 MITM 状态（恒为 `passthrough_only`）严格分离；
//! - 会话与样本缓存全部有界（256 并发对端映射 + 128 条最近观测）。

use std::{
    collections::{HashMap, VecDeque},
    io,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use qioqio_capture::quic_initial::{
    QuicFeedOutcome, QuicInitialAssembler, QuicInspectionOutcome, classify_feed_outcome,
    inspect_packet_header, inspect_quic_datagrams, live_runtime_quic_capability,
};
use qioqio_contract::{
    QuicCaptureCapability, QuicInspectResponse, QuicObservationRecord, QuicRuntimeSnapshot,
};
use tokio::{net::UdpSocket, task::JoinHandle};

const MAX_OBSERVATIONS: usize = 128;
const MAX_UDP_SESSIONS: usize = 256;
const UDP_SESSION_IDLE_TTL: Duration = Duration::from_secs(60);

fn now_unix_secs_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Default)]
struct ObserverState {
    seq: u64,
    listen_addr: Option<String>,
    observations: VecDeque<QuicObservationRecord>,
}

/// QUIC Initial 指纹观测、失败分类与安全透传状态注册表。
#[derive(Debug, Default)]
pub struct QuicObserverRegistry {
    packets_forwarded: AtomicU64,
    packets_captured: AtomicU64,
    parse_failures: AtomicU64,
    unsupported_versions: AtomicU64,
    insufficient_key_material: AtomicU64,
    state: Mutex<ObserverState>,
}

impl QuicObserverRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_listen_addr(&self, addr: Option<String>) {
        if let Ok(mut guard) = self.state.lock() {
            guard.listen_addr = addr;
        }
    }

    #[must_use]
    pub fn capability(&self) -> QuicCaptureCapability {
        let listen_addr = self
            .state
            .lock()
            .ok()
            .and_then(|guard| guard.listen_addr.clone());
        live_runtime_quic_capability(listen_addr)
    }

    /// 针对离线/测试 UDP QUIC 样本执行解密与分类（同时记入计数与诊断）。
    #[must_use]
    pub fn inspect_samples(&self, datagrams: &[&[u8]]) -> QuicInspectResponse {
        let outcome = inspect_quic_datagrams(datagrams, now_unix_ms());
        self.record_outcome(
            None,
            None,
            &outcome,
            false,
        );
        QuicInspectResponse {
            fingerprint_status: outcome.fingerprint_status,
            mitm_status: outcome.mitm_status,
            quic_version: outcome.quic_version,
            quic_version_raw: outcome.quic_version_raw,
            ingress_tls: outcome.ingress_tls,
            detail: outcome.detail,
        }
    }

    /// 被动观察一条从 UDP 透传中继经过的数据报（绝不阻断/修改原始载荷）。
    pub fn observe_passthrough_datagram(
        &self,
        peer_addr: SocketAddr,
        upstream_addr: SocketAddr,
        assembler: &mut QuicInitialAssembler,
        datagram: &[u8],
    ) -> QuicInspectionOutcome {
        self.packets_forwarded.fetch_add(1, Ordering::Relaxed);
        let probe = inspect_packet_header(datagram);
        let feed = assembler.feed_datagram(datagram, now_unix_ms());
        let outcome = classify_feed_outcome(&feed, &probe, now_unix_ms());
        let should_push_record = !matches!(feed, QuicFeedOutcome::NeedMoreData)
            || probe.version_raw.is_some()
            || probe.is_quic_protected_non_initial;
        self.record_outcome(
            Some(peer_addr.to_string()),
            Some(upstream_addr.to_string()),
            &outcome,
            should_push_record,
        );
        outcome
    }

    fn record_outcome(
        &self,
        peer_addr: Option<String>,
        upstream_addr: Option<String>,
        outcome: &QuicInspectionOutcome,
        push_to_ring: bool,
    ) {
        match outcome.fingerprint_status.as_str() {
            "captured" => {
                self.packets_captured.fetch_add(1, Ordering::Relaxed);
            }
            "unsupported_version" => {
                self.unsupported_versions.fetch_add(1, Ordering::Relaxed);
            }
            "insufficient_key_material" => {
                self.insufficient_key_material
                    .fetch_add(1, Ordering::Relaxed);
            }
            "parse_failed" => {
                self.parse_failures.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }

        if !push_to_ring {
            return;
        }
        let Ok(mut guard) = self.state.lock() else {
            return;
        };
        guard.seq += 1;
        let rec = QuicObservationRecord {
            id: format!("quic-{}", guard.seq),
            observed_at: now_unix_secs_f64(),
            peer_addr: peer_addr.unwrap_or_else(|| "inspect_sample".to_string()),
            upstream_addr,
            quic_version: outcome.quic_version.clone(),
            fingerprint_status: outcome.fingerprint_status.clone(),
            mitm_status: outcome.mitm_status.clone(),
            ja4: outcome.ingress_tls.ja4.clone(),
            ja3: outcome.ingress_tls.ja3.clone(),
            alpn: outcome.ingress_tls.alpn.clone(),
            sni_present: outcome.ingress_tls.sni_present,
            detail: outcome.detail.clone(),
        };
        if guard.observations.len() >= MAX_OBSERVATIONS {
            guard.observations.pop_front();
        }
        guard.observations.push_back(rec);
    }

    #[must_use]
    pub fn snapshot(&self) -> QuicRuntimeSnapshot {
        let (capability, recent_observations) = match self.state.lock() {
            Ok(guard) => (
                live_runtime_quic_capability(guard.listen_addr.clone()),
                guard.observations.iter().rev().cloned().collect(),
            ),
            Err(_) => (live_runtime_quic_capability(None), Vec::new()),
        };
        QuicRuntimeSnapshot {
            capability,
            packets_forwarded: self.packets_forwarded.load(Ordering::Relaxed),
            packets_captured: self.packets_captured.load(Ordering::Relaxed),
            parse_failures: self.parse_failures.load(Ordering::Relaxed),
            unsupported_versions: self.unsupported_versions.load(Ordering::Relaxed),
            insufficient_key_material: self.insufficient_key_material.load(Ordering::Relaxed),
            recent_observations,
        }
    }
}

/// 活跃 UDP/QUIC 安全透传中继句柄。
pub struct QuicPassthroughHandle {
    local_addr: SocketAddr,
    registry: Arc<QuicObserverRegistry>,
    task: JoinHandle<()>,
}

impl QuicPassthroughHandle {
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn shutdown(self) {
        self.registry.set_listen_addr(None);
        self.task.abort();
    }
}

impl Drop for QuicPassthroughHandle {
    fn drop(&mut self) {
        self.registry.set_listen_addr(None);
        self.task.abort();
    }
}

struct PeerSession {
    upstream_socket: Arc<UdpSocket>,
    assembler: QuicInitialAssembler,
    captured_logged: bool,
    last_seen: Instant,
    reply_task: JoinHandle<()>,
}

impl Drop for PeerSession {
    fn drop(&mut self) {
        self.reply_task.abort();
    }
}

/// UDP/QUIC 安全透传与被动 Initial 指纹提取中继。
pub struct QuicPassthroughRelay;

impl QuicPassthroughRelay {
    /// 在本机 `bind_addr` 上监听 UDP，将其安全无修改透传至 `upstream_addr`，同时旁路提取 QUIC Initial JA4 指纹。
    ///
    /// # Errors
    /// 当 UDP Socket 绑定失败时返回 I/O 错误。
    pub async fn bind(
        bind_addr: SocketAddr,
        upstream_addr: SocketAddr,
        registry: Arc<QuicObserverRegistry>,
    ) -> io::Result<QuicPassthroughHandle> {
        let front_socket = Arc::new(UdpSocket::bind(bind_addr).await?);
        let local_addr = front_socket.local_addr()?;
        registry.set_listen_addr(Some(local_addr.to_string()));

        let reg = Arc::clone(&registry);
        let task = tokio::spawn(async move {
            let mut buf = vec![0u8; 64 * 1024];
            let mut sessions: HashMap<SocketAddr, PeerSession> = HashMap::new();
            let mut cleanup_tick = tokio::time::interval(Duration::from_secs(15));
            loop {
                tokio::select! {
                    recv = front_socket.recv_from(&mut buf) => {
                        let Ok((len, peer)) = recv else {
                            break;
                        };
                        let payload = &buf[..len];
                        if !sessions.contains_key(&peer) {
                            if sessions.len() >= MAX_UDP_SESSIONS
                                && let Some(oldest_peer) = sessions
                                    .iter()
                                    .min_by_key(|(_, s)| s.last_seen)
                                    .map(|(k, _)| *k)
                            {
                                sessions.remove(&oldest_peer);
                            }
                            let bind_ip = if upstream_addr.is_ipv6() {
                                "[::]:0"
                            } else {
                                "0.0.0.0:0"
                            };
                            let Ok(up_sock) = UdpSocket::bind(bind_ip).await else {
                                continue;
                            };
                            if up_sock.connect(upstream_addr).await.is_err() {
                                continue;
                            }
                            let up_sock = Arc::new(up_sock);
                            let up_recv = Arc::clone(&up_sock);
                            let front_reply = Arc::clone(&front_socket);
                            let reply_task = tokio::spawn(async move {
                                let mut rbuf = vec![0u8; 64 * 1024];
                                while let Ok(n) = up_recv.recv(&mut rbuf).await {
                                    if front_reply.send_to(&rbuf[..n], peer).await.is_err() {
                                        break;
                                    }
                                }
                            });
                            sessions.insert(
                                peer,
                                PeerSession {
                                    upstream_socket: up_sock,
                                    assembler: QuicInitialAssembler::new(),
                                    captured_logged: false,
                                    last_seen: Instant::now(),
                                    reply_task,
                                },
                            );
                        }
                        if let Some(session) = sessions.get_mut(&peer) {
                            session.last_seen = Instant::now();
                            if !session.captured_logged {
                                let outcome = reg.observe_passthrough_datagram(
                                    peer,
                                    upstream_addr,
                                    &mut session.assembler,
                                    payload,
                                );
                                if outcome.fingerprint_status == "captured" {
                                    session.captured_logged = true;
                                }
                            } else {
                                reg.packets_forwarded.fetch_add(1, Ordering::Relaxed);
                            }
                            let _ = session.upstream_socket.send(payload).await;
                        }
                    }
                    _ = cleanup_tick.tick() => {
                        let now = Instant::now();
                        sessions.retain(|_, s| now.duration_since(s.last_seen) < UDP_SESSION_IDLE_TTL);
                    }
                }
            }
        });

        Ok(QuicPassthroughHandle {
            local_addr,
            registry,
            task,
        })
    }
}
