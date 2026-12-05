//! Stage 11.3 QUIC Relay 在真实 Daemon 运行态（Supervisor + Control API）的端到端集成测试。

mod support;

use std::net::SocketAddr;
use std::time::Duration;

use qioqio_capture::quic_initial::{
    QuicVersion, build_sample_quic_tls_client_hello, seal_quic_initial_packet_fixture,
};
use serde_json::json;
use support::{cleanup, http_request, temp_home};
use tokio::net::UdpSocket;

#[tokio::test]
async fn daemon_starts_quic_relay_via_options_and_stops_cleanly_on_shutdown() {
    let upstream = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let up_addr = upstream.local_addr().unwrap();
    let home = temp_home("quic-opt");

    let mut opts = support::test_options(&home);
    opts.quic_relay_listen = Some("127.0.0.1:0".parse::<SocketAddr>().unwrap());
    opts.quic_relay_upstream = Some(up_addr);

    let started = qioqio_gateway_daemon::start_runtime(opts).await.unwrap();
    let ctrl_port = started.ports.control;
    let tok = started.runtime.token.clone();
    let rt = started.runtime.clone();
    let join = tokio::spawn(started.run_until_shutdown());

    // runtime-ports.json 必须包含已分配的 quicRelay 端口
    let ports_raw =
        std::fs::read_to_string(home.join("runtime/router/state/runtime-ports.json")).unwrap();
    let ports_json: serde_json::Value = serde_json::from_str(&ports_raw).unwrap();
    let quic_port = ports_json["quicRelay"]
        .as_u64()
        .expect("quicRelay port in runtime-ports.json") as u16;
    assert!(quic_port > 0);

    // 真实 UDP QUIC v1 Initial 数据报穿过 Daemon 中继并双向回传
    let ch = build_sample_quic_tls_client_hello("api.anthropic.com", "h3");
    let pkt = seal_quic_initial_packet_fixture(
        QuicVersion::V1,
        b"\x21\x22\x23\x24\x25\x26\x27\x28",
        1,
        &[(0, &ch)],
        1200,
    );
    let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let relay_addr: SocketAddr = format!("127.0.0.1:{quic_port}").parse().unwrap();
    client.send_to(&pkt, relay_addr).await.unwrap();

    let mut buf = vec![0u8; 4096];
    let (n, peer) = tokio::time::timeout(Duration::from_secs(3), upstream.recv_from(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf[..n], pkt.as_slice());
    upstream.send_to(b"daemon-quic-ok", peer).await.unwrap();
    let (rn, _) = tokio::time::timeout(Duration::from_secs(3), client.recv_from(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf[..rn], b"daemon-quic-ok");

    let status_resp = http_request(ctrl_port, "GET", "/api/network/quic", Some(&tok), None).await;
    assert_eq!(status_resp.status, 200, "{}", status_resp.body);
    let sj = status_resp.json();
    assert_eq!(sj["running"], true);
    assert_eq!(sj["mitmStatus"], "passthrough_only");
    assert_eq!(sj["snapshot"]["packetsCaptured"], 1);
    assert_eq!(sj["snapshot"]["packetsForwarded"], 1);
    assert!(
        sj["snapshot"]["recentObservations"][0]["ja4"]
            .as_str()
            .unwrap()
            .starts_with('q')
    );

    rt.request_shutdown();
    let code = tokio::time::timeout(Duration::from_secs(10), join)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(code, 0);
    assert!(rt.quic_observer.capability().listen_addr.is_none());
    cleanup(&home);
}

#[tokio::test]
async fn control_api_starts_and_stops_quic_relay_with_loopback_guard() {
    let upstream = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let up_addr = upstream.local_addr().unwrap();
    let home = temp_home("quic-ctrl");

    let started = qioqio_gateway_daemon::start_runtime(support::test_options(&home))
        .await
        .unwrap();
    let ctrl_port = started.ports.control;
    let tok = started.runtime.token.clone();
    let rt = started.runtime.clone();
    let join = tokio::spawn(started.run_until_shutdown());

    // 拒绝非 loopback listen 地址
    let bad = http_request(
        ctrl_port,
        "POST",
        "/api/network/quic/relay",
        Some(&tok),
        Some(
            &json!({"action": "start", "listen": "0.0.0.0:18443", "upstream": up_addr.to_string()})
                .to_string(),
        ),
    )
    .await;
    assert_eq!(bad.status, 400);

    // 启动中继
    let started_resp = http_request(
        ctrl_port,
        "POST",
        "/api/network/quic/relay",
        Some(&tok),
        Some(
            &json!({"action": "start", "listen": "127.0.0.1:0", "upstream": up_addr.to_string()})
                .to_string(),
        ),
    )
    .await;
    assert_eq!(started_resp.status, 200, "{}", started_resp.body);
    let sj = started_resp.json();
    assert_eq!(sj["running"], true);
    let listen_addr: SocketAddr = sj["listenAddr"].as_str().unwrap().parse().unwrap();

    // 发 QUIC v2 + 非 QUIC UDP 报文验证计数准确
    let ch = build_sample_quic_tls_client_hello("api.mistral.ai", "h3");
    let pkt = seal_quic_initial_packet_fixture(
        QuicVersion::V2,
        b"\x31\x32\x33\x34\x35\x36\x37\x38",
        0,
        &[(0, &ch)],
        1200,
    );
    let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    client.send_to(&pkt, listen_addr).await.unwrap();
    client.send_to(b"\x05plain-udp", listen_addr).await.unwrap();

    let mut buf = vec![0u8; 4096];
    let (n1, _) = tokio::time::timeout(Duration::from_secs(3), upstream.recv_from(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf[..n1], pkt.as_slice());
    let (n2, _) = tokio::time::timeout(Duration::from_secs(3), upstream.recv_from(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf[..n2], b"\x05plain-udp");

    let q_get = http_request(ctrl_port, "GET", "/api/network/quic", Some(&tok), None).await;
    assert_eq!(q_get.status, 200);
    let qj = q_get.json();
    assert_eq!(qj["running"], true);
    assert_eq!(qj["snapshot"]["packetsCaptured"], 1);
    assert_eq!(qj["snapshot"]["nonQuicPackets"], 1);
    assert_eq!(qj["snapshot"]["packetsForwarded"], 2);

    // 停止中继
    let stopped_resp = http_request(
        ctrl_port,
        "POST",
        "/api/network/quic/relay",
        Some(&tok),
        Some(r#"{"action":"stop"}"#),
    )
    .await;
    assert_eq!(stopped_resp.status, 200, "{}", stopped_resp.body);
    assert_eq!(stopped_resp.json()["running"], false);

    let ports_raw =
        std::fs::read_to_string(home.join("runtime/router/state/runtime-ports.json")).unwrap();
    assert!(!ports_raw.contains("quicRelay"));

    rt.request_shutdown();
    let code = tokio::time::timeout(Duration::from_secs(10), join)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(code, 0);
    cleanup(&home);
}
