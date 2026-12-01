use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ipnet::IpNet;
use qioqio_sandbox::net_proxy::{ScopedNetProxy, ScopedNetworkPolicy};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn spawn_local_http_server() -> (SocketAddr, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&hits);
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            hits_bg.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await;
            let _ = s
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
                .await;
        }
    });
    (addr, hits)
}

async fn send_proxy_request(proxy_port: u16, raw_req: &str) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", proxy_port))
        .await
        .unwrap();
    s.write_all(raw_req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out).await;
    String::from_utf8_lossy(&out).into_owned()
}

fn b64(s: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let b = s.as_bytes();
    let mut out = String::new();
    for chunk in b.chunks(3) {
        let (b0, b1, b2) = (chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0));
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(b2 & 0x3f) as usize] as char } else { '=' });
    }
    out
}

#[tokio::test]
async fn scoped_net_proxy_auth_cidr_domain_metadata_and_connect_tunnel() {
    let (srv_addr, hits) = spawn_local_http_server().await;
    let cidr: IpNet = "127.0.0.1/32".parse().unwrap();
    let proxy = ScopedNetProxy::start(ScopedNetworkPolicy {
        allowed_domains: vec!["target.local".to_owned()],
        allowed_cidrs: vec![cidr],
        allow_all: false,
        })
    .await
    .unwrap();
    let auth = b64(&format!("qioqio:{}", proxy.token()));

    // 1. Missing Proxy-Authorization -> 407
    let unauth = send_proxy_request(
        proxy.port(),
        &format!("GET http://127.0.0.1:{}/ HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n", srv_addr.port()),
    )
    .await;
    assert!(unauth.starts_with("HTTP/1.1 407"), "expected 407, got {unauth}");

    // 2. Allowed CIDR -> 200 OK
    let ok = send_proxy_request(
        proxy.port(),
        &format!(
            "GET http://127.0.0.1:{}/ HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n",
            srv_addr.port()
        ),
    )
    .await;
    assert!(ok.starts_with("HTTP/1.1 200") && ok.ends_with("OK"), "expected 200 OK, got {ok}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // 3. Disallowed CIDR -> 403
    let bad_cidr = send_proxy_request(
        proxy.port(),
        &format!("CONNECT 10.20.30.40:443 HTTP/1.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n"),
    )
    .await;
    assert!(bad_cidr.starts_with("HTTP/1.1 403"), "expected 403, got {bad_cidr}");

    // 4. Disallowed domain -> 403
    let bad_dom = send_proxy_request(
        proxy.port(),
        &format!("CONNECT evil.invalid:443 HTTP/1.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n"),
    )
    .await;
    assert!(bad_dom.starts_with("HTTP/1.1 403"), "expected 403, got {bad_dom}");

    // 5. Cloud metadata endpoints -> 403 (even if allowed_cidrs were wider)
    let wide_proxy = ScopedNetProxy::start(ScopedNetworkPolicy {
        allowed_domains: vec!["metadata.google.internal".to_owned()],
        allowed_cidrs: vec!["0.0.0.0/0".parse().unwrap(), "::/0".parse().unwrap()],
        allow_all: false,
        })
    .await
    .unwrap();
    let wide_auth = b64(&format!("qioqio:{}", wide_proxy.token()));
    for target in [
        "169.254.169.254:80",
        "[fe80::1]:80",
        "[::ffff:169.254.169.254]:80",
        "metadata.google.internal:80",
    ] {
        let resp = send_proxy_request(
            wide_proxy.port(),
            &format!("CONNECT {target} HTTP/1.1\r\nProxy-Authorization: Basic {wide_auth}\r\n\r\n"),
        )
        .await;
        assert!(resp.starts_with("HTTP/1.1 403"), "metadata {target} must return 403, got {resp}");
    }

    // 6. CONNECT tunnel to allowed 127.0.0.1 -> 200 + HTTP roundtrip
    let mut s = TcpStream::connect(("127.0.0.1", proxy.port()))
        .await
        .unwrap();
    let connect_req = format!(
        "CONNECT 127.0.0.1:{} HTTP/1.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n",
        srv_addr.port()
    );
    s.write_all(connect_req.as_bytes()).await.unwrap();
    let mut head = [0u8; 64];
    let n = s.read(&mut head).await.unwrap();
    let head_str = String::from_utf8_lossy(&head[..n]);
    assert!(head_str.starts_with("HTTP/1.1 200"), "expected CONNECT 200, got {head_str}");
    s.write_all(b"GET /tunnel HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut tun_body = Vec::new();
    let _ = s.read_to_end(&mut tun_body).await;
    let body_str = String::from_utf8_lossy(&tun_body);
    assert!(body_str.contains("200 OK") && body_str.ends_with("OK"), "tunnel failed: {body_str}");
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn scoped_net_proxy_dynamic_allowlist_once_and_blocked_events() {
    let (srv_addr, hits) = spawn_local_http_server().await;
    let proxy = ScopedNetProxy::start(ScopedNetworkPolicy {
        allowed_domains: vec!["only.allowed.local".to_owned()],
        allowed_cidrs: vec![],
        allow_all: false,
        })
    .await
    .unwrap();
    let auth = b64(&format!("qioqio:{}", proxy.token()));
    let mut blocked_rx = proxy.subscribe_blocked();

    // 1. Blocked request -> 403 + BlockedNetEvent emitted
    let req_http = format!(
        "GET http://127.0.0.1:{}/ HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n",
        srv_addr.port()
    );
    let resp1 = send_proxy_request(proxy.port(), &req_http).await;
    assert!(resp1.starts_with("HTTP/1.1 403"), "expected 403, got {resp1}");
    let ev1 = blocked_rx.recv().await.expect("expected BlockedNetEvent");
    assert_eq!(ev1.target, format!("127.0.0.1:{}", srv_addr.port()));
    assert!(ev1.reason.contains("127.0.0.1"), "unexpected reason: {}", ev1.reason);

    // 2. Allow once -> first succeeds (200), second fails (403) + emits BlockedNetEvent
    proxy.add_allowed_domain_once("127.0.0.1").await;
    let resp2 = send_proxy_request(proxy.port(), &req_http).await;
    assert!(resp2.starts_with("HTTP/1.1 200") && resp2.ends_with("OK"), "expected 200, got {resp2}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let resp3 = send_proxy_request(proxy.port(), &req_http).await;
    assert!(resp3.starts_with("HTTP/1.1 403"), "second request after once should 403, got {resp3}");
    let ev2 = blocked_rx.recv().await.expect("expected second BlockedNetEvent");
    assert_eq!(ev2.target, format!("127.0.0.1:{}", srv_addr.port()));

    // 3. Session-level allow -> multiple requests succeed
    proxy.add_allowed_domain("127.0.0.1").await;
    for _ in 0..2 {
        let ok = send_proxy_request(proxy.port(), &req_http).await;
        assert!(ok.starts_with("HTTP/1.1 200") && ok.ends_with("OK"), "expected 200, got {ok}");
    }
    assert_eq!(hits.load(Ordering::SeqCst), 3);

    // 4. Cloud metadata remains blocked even if passed to add_allowed_domain / add_allowed_domain_once
    proxy.add_allowed_domain("169.254.169.254").await;
    proxy.add_allowed_domain_once("metadata.google.internal").await;
    for target in ["169.254.169.254:80", "metadata.google.internal:80"] {
        let meta_resp = send_proxy_request(
            proxy.port(),
            &format!("CONNECT {target} HTTP/1.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n"),
        )
        .await;
        assert!(meta_resp.starts_with("HTTP/1.1 403"), "metadata {target} must stay blocked, got {meta_resp}");
        let meta_ev = blocked_rx.recv().await.expect("expected metadata BlockedNetEvent");
        assert_eq!(meta_ev.target, target);
    }
}

#[tokio::test]
async fn metadata_bypass_sets_gate_resolve_once_and_session() {
    use qioqio_sandbox::ScopedNetworkPolicy;
    let proxy = ScopedNetProxy::start(ScopedNetworkPolicy {
        allowed_domains: vec![],
        allowed_cidrs: vec![],
        allow_all: true,
    })
    .await
    .unwrap();
    let auth = b64(&format!("qioqio:{}", proxy.token()));
    async fn connect(host: &str, auth: String, port: u16) -> String {
        send_proxy_request(
            port,
            &format!("CONNECT {host}:80 HTTP/1.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n"),
        )
        .await
    }

    // Without approval: metadata target denied even in the allow_all (monitor) posture.
    let denied = connect("169.254.169.254", auth.clone(), proxy.port()).await;
    assert!(denied.starts_with("HTTP/1.1 403"), "metadata blocked pre-approval: {denied}");

    // Allow once: the policy layer passes (the link-local address itself is unreachable on
    // this host, so the proxy answers 502 upstream-failed instead of the policy 403), and
    // the approval is consumed after exactly one connection.
    proxy.add_metadata_bypass_once("169.254.169.254").await;
    let ok = connect("169.254.169.254", auth.clone(), proxy.port()).await;
    assert!(
        !ok.starts_with("HTTP/1.1 403"),
        "once-approved must pass the policy layer: {ok}"
    );
    let denied = connect("169.254.169.254", auth.clone(), proxy.port()).await;
    assert!(denied.starts_with("HTTP/1.1 403"), "once-approval must be consumed");

    // Allow session: policy layer keeps passing repeatedly.
    proxy.add_metadata_bypass("100.100.100.200").await;
    for _ in 0..3 {
        let ok = connect("100.100.100.200", auth.clone(), proxy.port()).await;
        assert!(!ok.starts_with("HTTP/1.1 403"), "session bypass persists: {ok}");
    }
    // Unapproved metadata host stays blocked.
    let denied = connect("[fd00:ec2::254]", auth.clone(), proxy.port()).await;
    assert!(denied.starts_with("HTTP/1.1 403"), "got: {denied}");
}
