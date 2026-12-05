//! Stage 11.3 UDP/QUIC 安全透传中继集成测试（8 项核心场景 + 全链路零 HTTP/3 MITM 边界）。

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use qioqio_capture::quic_initial::{
    QuicVersion, build_sample_quic_tls_client_hello, seal_quic_initial_packet_fixture,
};
use qioqio_gateway::{QuicObserverRegistry, QuicPassthroughRelay};
use tokio::net::UdpSocket;

async fn recv_with_timeout(sock: &UdpSocket, buf: &mut [u8]) -> (usize, SocketAddr) {
    tokio::time::timeout(Duration::from_secs(3), sock.recv_from(buf))
        .await
        .expect("UDP recv timeout")
        .expect("UDP recv failed")
}

#[tokio::test]
async fn quic_01_v1_initial_passthrough_and_ja4_q_capture() {
    let upstream = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let up_addr = upstream.local_addr().unwrap();
    let registry = Arc::new(QuicObserverRegistry::new());
    let relay =
        QuicPassthroughRelay::bind("127.0.0.1:0".parse().unwrap(), up_addr, registry.clone())
            .await
            .unwrap();
    let relay_addr = relay.local_addr();

    let cap = registry.capability();
    assert!(cap.live_capture_active);
    assert_eq!(
        cap.mitm_status.as_deref(),
        Some("passthrough_only_http3_mitm_unsupported")
    );
    assert_eq!(
        cap.listen_addr.as_deref(),
        Some(relay_addr.to_string().as_str())
    );

    let ch = build_sample_quic_tls_client_hello("api.openai.com", "h3");
    let pkt = seal_quic_initial_packet_fixture(
        QuicVersion::V1,
        b"\x11\x22\x33\x44\x55\x66\x77\x88",
        1,
        &[(0, &ch)],
        1200,
    );

    let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    client.send_to(&pkt, relay_addr).await.unwrap();

    let mut buf = vec![0u8; 4096];
    let (n, peer_at_up) = recv_with_timeout(&upstream, &mut buf).await;
    assert_eq!(
        &buf[..n],
        pkt.as_slice(),
        "relay must forward exact unmodified QUIC bytes"
    );
    upstream.send_to(b"up-v1-ack", peer_at_up).await.unwrap();

    let (rn, from) = recv_with_timeout(&client, &mut buf).await;
    assert_eq!(from, relay_addr);
    assert_eq!(&buf[..rn], b"up-v1-ack");

    let snap = registry.snapshot();
    assert_eq!(snap.packets_forwarded, 1);
    assert_eq!(snap.packets_captured, 1);
    assert_eq!(snap.parse_failures, 0);
    let obs = &snap.recent_observations[0];
    assert_eq!(obs.quic_version.as_deref(), Some("v1"));
    assert_eq!(obs.mitm_status, "passthrough_only");
    assert_eq!(obs.sni_present, Some(true));
    assert_eq!(obs.alpn.as_deref(), Some("h3"));
    assert!(obs.ja4.as_deref().is_some_and(|j| j.starts_with('q')));

    relay.stop_and_wait().await;
}

#[tokio::test]
async fn quic_02_v2_initial_and_bidirectional_forward() {
    let upstream = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let up_addr = upstream.local_addr().unwrap();
    let registry = Arc::new(QuicObserverRegistry::new());
    let relay =
        QuicPassthroughRelay::bind("127.0.0.1:0".parse().unwrap(), up_addr, registry.clone())
            .await
            .unwrap();

    let ch = build_sample_quic_tls_client_hello("claude.ai", "h3");
    let pkt = seal_quic_initial_packet_fixture(
        QuicVersion::V2,
        b"\xaa\xbb\xcc\xdd\xee\xff\x00\x11",
        0,
        &[(0, &ch)],
        1200,
    );

    let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    client.send_to(&pkt, relay.local_addr()).await.unwrap();

    let mut buf = vec![0u8; 4096];
    let (n, peer) = recv_with_timeout(&upstream, &mut buf).await;
    assert_eq!(&buf[..n], pkt.as_slice());
    upstream.send_to(b"v2-server-reply", peer).await.unwrap();
    let (rn, _) = recv_with_timeout(&client, &mut buf).await;
    assert_eq!(&buf[..rn], b"v2-server-reply");

    let snap = registry.snapshot();
    assert_eq!(snap.packets_captured, 1);
    assert_eq!(
        snap.recent_observations[0].quic_version.as_deref(),
        Some("v2")
    );
    assert_eq!(snap.recent_observations[0].mitm_status, "passthrough_only");

    relay.stop_and_wait().await;
}

#[tokio::test]
async fn quic_03_fragmented_crypto_reassembly_across_multiple_datagrams() {
    let upstream = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let up_addr = upstream.local_addr().unwrap();
    let registry = Arc::new(QuicObserverRegistry::new());
    let relay =
        QuicPassthroughRelay::bind("127.0.0.1:0".parse().unwrap(), up_addr, registry.clone())
            .await
            .unwrap();

    let ch = build_sample_quic_tls_client_hello("generativelanguage.googleapis.com", "h3");
    let mid = ch.len() / 2;
    let dcid = b"\x01\x02\x03\x04\x05\x06\x07\x08";
    let pkt1 = seal_quic_initial_packet_fixture(QuicVersion::V1, dcid, 0, &[(0, &ch[..mid])], 1200);
    let pkt2 =
        seal_quic_initial_packet_fixture(QuicVersion::V1, dcid, 1, &[(mid, &ch[mid..])], 1200);

    let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    client.send_to(&pkt1, relay.local_addr()).await.unwrap();
    client.send_to(&pkt2, relay.local_addr()).await.unwrap();

    let mut buf = vec![0u8; 4096];
    let (n1, _) = recv_with_timeout(&upstream, &mut buf).await;
    assert_eq!(&buf[..n1], pkt1.as_slice());
    let (n2, _) = recv_with_timeout(&upstream, &mut buf).await;
    assert_eq!(&buf[..n2], pkt2.as_slice());

    let snap = registry.snapshot();
    assert_eq!(snap.packets_forwarded, 2);
    assert_eq!(snap.packets_captured, 1);
    assert!(
        snap.recent_observations[0]
            .ja4
            .as_deref()
            .is_some_and(|j| j.starts_with('q'))
    );

    relay.stop_and_wait().await;
}

#[tokio::test]
async fn quic_04_non_quic_udp_passthrough_increments_counter() {
    let upstream = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let up_addr = upstream.local_addr().unwrap();
    let registry = Arc::new(QuicObserverRegistry::new());
    let relay =
        QuicPassthroughRelay::bind("127.0.0.1:0".parse().unwrap(), up_addr, registry.clone())
            .await
            .unwrap();

    // 首字节最高两位均 0（非长头 QUIC，亦不触发 1-RTT 固定位），真实模拟普通 UDP（如 DNS）。
    let non_quic_a = b"\x12\x34\x01\x00\x00\x01dns-query";
    let non_quic_b = b"\x12\x35\x01\x00\x00\x01dns-query-2";

    let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    client
        .send_to(non_quic_a, relay.local_addr())
        .await
        .unwrap();
    client
        .send_to(non_quic_b, relay.local_addr())
        .await
        .unwrap();

    let mut buf = vec![0u8; 2048];
    let (n1, peer) = recv_with_timeout(&upstream, &mut buf).await;
    assert_eq!(&buf[..n1], non_quic_a);
    let (n2, _) = recv_with_timeout(&upstream, &mut buf).await;
    assert_eq!(&buf[..n2], non_quic_b);

    upstream
        .send_to(b"\x12\x34\x81\x80pong", peer)
        .await
        .unwrap();
    let (rn, _) = recv_with_timeout(&client, &mut buf).await;
    assert_eq!(&buf[..rn], b"\x12\x34\x81\x80pong");

    let snap = registry.snapshot();
    assert_eq!(snap.packets_forwarded, 2);
    assert_eq!(snap.non_quic_packets, 2);
    assert_eq!(snap.parse_failures, 0);

    relay.stop_and_wait().await;
}

#[tokio::test]
async fn quic_05_concurrent_clients_isolated_by_peer_socket() {
    let upstream = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let up_addr = upstream.local_addr().unwrap();
    let registry = Arc::new(QuicObserverRegistry::new());
    let relay =
        QuicPassthroughRelay::bind("127.0.0.1:0".parse().unwrap(), up_addr, registry.clone())
            .await
            .unwrap();
    let relay_addr = relay.local_addr();

    let up_echo = Arc::clone(&upstream);
    let echo_task = tokio::spawn(async move {
        let mut buf = vec![0u8; 2048];
        for _ in 0..4 {
            let (n, peer) = up_echo.recv_from(&mut buf).await.unwrap();
            let mut reply = b"echo:".to_vec();
            reply.extend_from_slice(&buf[..n]);
            let _ = up_echo.send_to(&reply, peer).await;
        }
    });

    let mut handles = Vec::new();
    for idx in 0..4u8 {
        handles.push(tokio::spawn(async move {
            let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let msg = [0x10 + idx, 0x01, 0x02, idx];
            sock.send_to(&msg, relay_addr).await.unwrap();
            let mut buf = [0u8; 64];
            let (n, _) = recv_with_timeout(&sock, &mut buf).await;
            assert_eq!(
                &buf[..n],
                &[b'e', b'c', b'h', b'o', b':', 0x10 + idx, 0x01, 0x02, idx]
            );
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    echo_task.await.unwrap();
    assert_eq!(registry.snapshot().packets_forwarded, 4);

    relay.stop_and_wait().await;
}

#[tokio::test]
async fn quic_06_upstream_unreachable_never_panics_and_shutdown_cleans_port() {
    // 先绑再立即释放，获得几乎必拒连的闭口 UDP 地址
    let closed_up = {
        let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        s.local_addr().unwrap()
    };
    let registry = Arc::new(QuicObserverRegistry::new());
    let relay =
        QuicPassthroughRelay::bind("127.0.0.1:0".parse().unwrap(), closed_up, registry.clone())
            .await
            .unwrap();
    let relay_addr = relay.local_addr();

    let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    for _ in 0..3 {
        client.send_to(b"\x01ping", relay_addr).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 优雅停机释放监听地址与端口，并允许同端口或新实例清理后重用
    relay.stop_and_wait().await;
    assert!(!registry.capability().live_capture_active);
    assert!(registry.capability().listen_addr.is_none());

    // 验证端口确实已被释放（重新绑回同一 relay_addr）
    let rebound = UdpSocket::bind(relay_addr).await;
    assert!(
        rebound.is_ok(),
        "stopped QUIC relay socket must be released"
    );
}
