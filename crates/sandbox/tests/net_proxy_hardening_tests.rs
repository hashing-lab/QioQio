use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use qioqio_sandbox::net_proxy::{
    HARNESS_POLICY_BLOCK_NOTE, HARNESS_POLICY_BLOCK_PREFIX, ScopedNetProxy, ScopedNetProxyConfig,
    ScopedNetworkPolicy,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn b64(s: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let b = s.as_bytes();
    let mut out = String::new();
    for chunk in b.chunks(3) {
        let (b0, b1, b2) = (chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0));
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(b2 & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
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

fn split_http_response(resp: &str) -> (&str, &str) {
    resp.split_once("\r\n\r\n").unwrap_or((resp, ""))
}

async fn spawn_toggleable_http_server(
    return_502: Arc<AtomicBool>,
) -> (SocketAddr, Arc<AtomicUsize>, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let captured = Arc::new(Mutex::new(Vec::new()));
    let hits_bg = Arc::clone(&hits);
    let captured_bg = Arc::clone(&captured);

    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            hits_bg.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            if let Ok(mut guard) = captured_bg.lock() {
                guard.push(req);
            }
            if return_502.load(Ordering::SeqCst) {
                let _ = s
                    .write_all(
                        b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 3\r\nConnection: close\r\n\r\nBAD",
                    )
                    .await;
            } else {
                let _ = s
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
                    )
                    .await;
            }
        }
    });

    (addr, hits, captured)
}

#[tokio::test]
async fn policy_block_prefix_in_403_and_blocked_event() {
    let proxy = ScopedNetProxy::start(ScopedNetworkPolicy {
        allowed_domains: vec!["allowed.local".to_owned()],
        allowed_cidrs: vec!["0.0.0.0/0".parse().unwrap()],
        allow_all: false,
        })
    .await
    .unwrap();
    let auth = b64(&format!("qioqio:{}", proxy.token()));
    let mut blocked_rx = proxy.subscribe_blocked();

    // 1. Disallowed domain
    let resp_dom = send_proxy_request(
        proxy.port(),
        &format!("CONNECT evil.invalid:443 HTTP/1.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n"),
    )
    .await;
    let (head_dom, body_dom) = split_http_response(&resp_dom);
    assert!(head_dom.starts_with("HTTP/1.1 403"), "got {resp_dom}");
    assert!(body_dom.starts_with(HARNESS_POLICY_BLOCK_PREFIX), "got {body_dom}");
    assert!(body_dom.contains(HARNESS_POLICY_BLOCK_NOTE), "got {body_dom}");
    assert!(body_dom.contains("Reason:"), "got {body_dom}");

    let ev_dom = blocked_rx.recv().await.unwrap();
    assert_eq!(ev_dom.target, "evil.invalid:443");
    assert!(ev_dom.reason.starts_with(HARNESS_POLICY_BLOCK_PREFIX));
    assert!(ev_dom.reason.contains(HARNESS_POLICY_BLOCK_NOTE));

    // 2. Cloud metadata blocked with same semantic prefix
    let resp_meta = send_proxy_request(
        proxy.port(),
        &format!(
            "GET http://169.254.169.254/latest/meta-data HTTP/1.1\r\nHost: 169.254.169.254\r\nProxy-Authorization: Basic {auth}\r\n\r\n"
        ),
    )
    .await;
    let (head_meta, body_meta) = split_http_response(&resp_meta);
    assert!(head_meta.starts_with("HTTP/1.1 403"), "got {resp_meta}");
    assert!(body_meta.starts_with(HARNESS_POLICY_BLOCK_PREFIX));
    assert!(body_meta.contains(HARNESS_POLICY_BLOCK_NOTE));

    let ev_meta = blocked_rx.recv().await.unwrap();
    assert_eq!(ev_meta.target, "169.254.169.254:80");
    assert!(ev_meta.reason.starts_with(HARNESS_POLICY_BLOCK_PREFIX));

    // 3. Disallowed CIDR
    let strict_proxy = ScopedNetProxy::start(ScopedNetworkPolicy {
        allowed_domains: vec![],
        allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
        allow_all: false,
        })
    .await
    .unwrap();
    let strict_auth = b64(&format!("qioqio:{}", strict_proxy.token()));
    let mut strict_rx = strict_proxy.subscribe_blocked();
    let resp_cidr = send_proxy_request(
        strict_proxy.port(),
        &format!(
            "CONNECT 10.20.30.40:443 HTTP/1.1\r\nProxy-Authorization: Basic {strict_auth}\r\n\r\n"
        ),
    )
    .await;
    let (head_cidr, body_cidr) = split_http_response(&resp_cidr);
    assert!(head_cidr.starts_with("HTTP/1.1 403"), "got {resp_cidr}");
    assert!(body_cidr.starts_with(HARNESS_POLICY_BLOCK_PREFIX));
    assert!(body_cidr.contains(HARNESS_POLICY_BLOCK_NOTE));
    let ev_cidr = strict_rx.recv().await.unwrap();
    assert_eq!(ev_cidr.target, "10.20.30.40:443");
    assert!(ev_cidr.reason.starts_with(HARNESS_POLICY_BLOCK_PREFIX));
}

#[tokio::test]
async fn per_domain_qps_rate_shaping_http_and_connect_and_429_backlog_cap() {
    let flag = Arc::new(AtomicBool::new(false));
    let (srv_addr, hits, _) = spawn_toggleable_http_server(flag.clone()).await;

    let proxy = ScopedNetProxy::start_with_config(
        ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
            allow_all: false,
        },
        ScopedNetProxyConfig::default()
            .with_qps_limit(5.0)
            .with_qps_burst(2),
    )
    .await
    .unwrap();
    let auth = b64(&format!("qioqio:{}", proxy.token()));

    // First 2 burst HTTP requests + 3 shaped requests (mix of HTTP and CONNECT)
    let started = Instant::now();
    for i in 0..5 {
        if i % 2 == 0 {
            let resp = send_proxy_request(
                proxy.port(),
                &format!(
                    "GET http://127.0.0.1:{}/p{i} HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n",
                    srv_addr.port()
                ),
            )
            .await;
            assert!(resp.starts_with("HTTP/1.1 200"), "req {i} failed: {resp}");
        } else {
            let mut s = TcpStream::connect(("127.0.0.1", proxy.port()))
                .await
                .unwrap();
            s.write_all(
                format!(
                    "CONNECT 127.0.0.1:{} HTTP/1.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n",
                    srv_addr.port()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
            let mut head = [0u8; 64];
            let n = s.read(&mut head).await.unwrap();
            assert!(String::from_utf8_lossy(&head[..n]).starts_with("HTTP/1.1 200"));
            s.write_all(b"GET /t HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            let mut body = Vec::new();
            let _ = s.read_to_end(&mut body).await;
            assert!(String::from_utf8_lossy(&body).ends_with("OK"));
        }
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(500),
        "expected QPS shaping >= 500ms for 5 reqs at 5 QPS burst 2, got {elapsed:?}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 5);

    // Explicit 429 when backlog wait exceeds bounded cap (0.02 QPS = 50s/token > 30s cap)
    let tight_proxy = ScopedNetProxy::start_with_config(
        ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
            allow_all: false,
        },
        ScopedNetProxyConfig::default()
            .with_qps_limit(0.02)
            .with_qps_burst(1),
    )
    .await
    .unwrap();
    let tight_auth = b64(&format!("qioqio:{}", tight_proxy.token()));
    let req = format!(
        "GET http://127.0.0.1:{}/ HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Basic {tight_auth}\r\n\r\n",
        srv_addr.port()
    );
    let r1 = send_proxy_request(tight_proxy.port(), &req).await;
    assert!(r1.starts_with("HTTP/1.1 200"), "first burst must succeed: {r1}");
    let r2 = send_proxy_request(tight_proxy.port(), &req).await;
    assert!(r2.starts_with("HTTP/1.1 429"), "expected 429, got {r2}");
    assert!(r2.contains("Retry-After:"), "expected Retry-After header: {r2}");
}

#[tokio::test]
async fn circuit_breaker_trips_on_connect_errors_and_502_fails_fast_503_and_resets() {
    // Subcase A: closed local port -> consecutive connect errors trip breaker -> 503 fast fail
    let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = dead_listener.local_addr().unwrap().port();
    drop(dead_listener);

    let proxy_a = ScopedNetProxy::start_with_config(
        ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
            allow_all: false,
        },
        ScopedNetProxyConfig::default()
            .with_circuit_breaker(2, 500)
            .with_connect_timeout_ms(200),
    )
    .await
    .unwrap();
    let auth_a = b64(&format!("qioqio:{}", proxy_a.token()));
    let mut rx_a = proxy_a.subscribe_blocked();
    let connect_req = format!(
        "CONNECT 127.0.0.1:{dead_port} HTTP/1.1\r\nProxy-Authorization: Basic {auth_a}\r\n\r\n"
    );

    let r1 = send_proxy_request(proxy_a.port(), &connect_req).await;
    assert!(r1.starts_with("HTTP/1.1 502"), "got {r1}");
    let r2 = send_proxy_request(proxy_a.port(), &connect_req).await;
    assert!(r2.starts_with("HTTP/1.1 502"), "got {r2}");
    let trip_ev = rx_a.recv().await.unwrap();
    assert_eq!(trip_ev.target, format!("127.0.0.1:{dead_port}"));
    assert!(trip_ev.reason.contains("[HARNESS_CIRCUIT_BREAKER_OPEN]"));

    let r3 = send_proxy_request(proxy_a.port(), &connect_req).await;
    assert!(r3.starts_with("HTTP/1.1 503"), "expected 503 fast-fail, got {r3}");
    assert!(r3.contains("[HARNESS_CIRCUIT_BREAKER_OPEN]"));
    let ff_ev = rx_a.recv().await.unwrap();
    assert!(ff_ev.reason.contains("[HARNESS_CIRCUIT_BREAKER_OPEN]"));

    // Subcase B: upstream HTTP 502 trips breaker, fails fast with 503 (hits unchanged), resets on 200 after cooldown
    let return_502 = Arc::new(AtomicBool::new(true));
    let (srv_addr, hits, _) = spawn_toggleable_http_server(Arc::clone(&return_502)).await;
    let proxy_b = ScopedNetProxy::start_with_config(
        ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
            allow_all: false,
        },
        ScopedNetProxyConfig::default().with_circuit_breaker(2, 120),
    )
    .await
    .unwrap();
    let auth_b = b64(&format!("qioqio:{}", proxy_b.token()));
    let mut rx_b = proxy_b.subscribe_blocked();
    let http_req = format!(
        "GET http://127.0.0.1:{}/ HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Basic {auth_b}\r\n\r\n",
        srv_addr.port()
    );

    assert!(send_proxy_request(proxy_b.port(), &http_req).await.starts_with("HTTP/1.1 502"));
    assert!(send_proxy_request(proxy_b.port(), &http_req).await.starts_with("HTTP/1.1 502"));
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    let trip_502 = rx_b.recv().await.unwrap();
    assert!(trip_502.reason.contains("502"));

    let fast_fail = send_proxy_request(proxy_b.port(), &http_req).await;
    assert!(fast_fail.starts_with("HTTP/1.1 503"), "got {fast_fail}");
    assert_eq!(hits.load(Ordering::SeqCst), 2, "fast-fail must not hit upstream");

    return_502.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(150)).await;
    let recovered = send_proxy_request(proxy_b.port(), &http_req).await;
    assert!(recovered.starts_with("HTTP/1.1 200"), "expected 200 recovery, got {recovered}");
    assert_eq!(hits.load(Ordering::SeqCst), 3);

    // After recovery, failure counter is back to 0 so 1 single 502 does not re-trip (threshold=2)
    return_502.store(true, Ordering::SeqCst);
    assert!(send_proxy_request(proxy_b.port(), &http_req).await.starts_with("HTTP/1.1 502"));
    assert!(send_proxy_request(proxy_b.port(), &http_req).await.starts_with("HTTP/1.1 502"));
    assert_eq!(hits.load(Ordering::SeqCst), 5);
}

#[tokio::test]
async fn session_header_injection_and_crlf_sanitization() {
    let flag = Arc::new(AtomicBool::new(false));
    let (srv_addr, _, captured) = spawn_toggleable_http_server(flag).await;

    let proxy = ScopedNetProxy::start_with_config(
        ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
            allow_all: false,
        },
        ScopedNetProxyConfig::default().with_session_header("sess-abc\r\nX-Injected: evil\0"),
    )
    .await
    .unwrap();
    let auth = b64(&format!("qioqio:{}", proxy.token()));

    let resp = send_proxy_request(
        proxy.port(),
        &format!(
            "GET http://127.0.0.1:{}/check HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Harness-Session: spoofed\r\nProxy-Authorization: Basic {auth}\r\n\r\n",
            srv_addr.port()
        ),
    )
    .await;
    assert!(resp.starts_with("HTTP/1.1 200"), "got {resp}");

    let raw = captured.lock().unwrap()[0].clone();
    let lines: Vec<&str> = raw.split("\r\n").collect();
    let session_lines: Vec<&&str> = lines
        .iter()
        .filter(|l| l.to_ascii_lowercase().starts_with("x-harness-session:"))
        .collect();
    assert_eq!(session_lines.len(), 1, "expected single header, got {raw}");
    assert_eq!(
        *session_lines[0],
        "X-Harness-Session: sess-abcX-Injected: evil"
    );
    assert!(
        !lines
            .iter()
            .any(|l| l.to_ascii_lowercase().starts_with("x-injected:")),
        "CRLF injection must not create new header line: {raw}"
    );

    // Default config omits X-Harness-Session
    let plain_proxy = ScopedNetProxy::start(ScopedNetworkPolicy {
        allowed_domains: vec![],
        allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
        allow_all: false,
        })
    .await
    .unwrap();
    let plain_auth = b64(&format!("qioqio:{}", plain_proxy.token()));
    let resp2 = send_proxy_request(
        plain_proxy.port(),
        &format!(
            "GET http://127.0.0.1:{}/plain HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Basic {plain_auth}\r\n\r\n",
            srv_addr.port()
        ),
    )
    .await;
    assert!(resp2.starts_with("HTTP/1.1 200"));
    let raw2 = captured.lock().unwrap()[1].clone();
    assert!(!raw2.to_ascii_lowercase().contains("x-harness-session:"));
}

#[tokio::test]
async fn no_auto_scope_creep_on_upstream_redirects_and_links() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let srv_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut s, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await;
            let _ = s
                .write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: http://evil.invalid/steal\r\nLink: <http://127.0.0.1:9999/>; rel=next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
        }
    });

    let proxy = ScopedNetProxy::start(ScopedNetworkPolicy {
        allowed_domains: vec![],
        allowed_cidrs: vec!["127.0.0.1/32".parse().unwrap()],
        allow_all: false,
        })
    .await
    .unwrap();
    let auth = b64(&format!("qioqio:{}", proxy.token()));
    let mut blocked_rx = proxy.subscribe_blocked();

    let r1 = send_proxy_request(
        proxy.port(),
        &format!(
            "GET http://127.0.0.1:{}/redir HTTP/1.1\r\nHost: 127.0.0.1\r\nProxy-Authorization: Basic {auth}\r\n\r\n",
            srv_addr.port()
        ),
    )
    .await;
    assert!(r1.starts_with("HTTP/1.1 302"), "got {r1}");

    let r2 = send_proxy_request(
        proxy.port(),
        &format!(
            "GET http://evil.invalid/steal HTTP/1.1\r\nHost: evil.invalid\r\nProxy-Authorization: Basic {auth}\r\n\r\n"
        ),
    )
    .await;
    let (head2, body2) = split_http_response(&r2);
    assert!(head2.starts_with("HTTP/1.1 403"), "expected 403, got {r2}");
    assert!(body2.starts_with(HARNESS_POLICY_BLOCK_PREFIX));
    let ev = blocked_rx.recv().await.unwrap();
    assert_eq!(ev.target, "evil.invalid:80");
    assert!(ev.reason.starts_with(HARNESS_POLICY_BLOCK_PREFIX));
}

#[tokio::test]
async fn unrestricted_proxy_returns_502_on_dns_failure_without_policy_block_event() {
    let proxy = ScopedNetProxy::start(ScopedNetworkPolicy {
        allowed_domains: vec![],
        allowed_cidrs: vec![],
        allow_all: true,
    })
    .await
    .expect("start unrestricted proxy");
    let auth = b64(&format!("qioqio:{}", proxy.token()));
    let mut blocked_rx = proxy.subscribe_blocked();

    // RFC 2606 `.invalid` TLD is guaranteed non-existent (NXDOMAIN).
    let resp = send_proxy_request(
        proxy.port(),
        &format!(
            "CONNECT nonexistent-host-check.invalid:443 HTTP/1.1\r\nHost: nonexistent-host-check.invalid:443\r\nProxy-Authorization: Basic {auth}\r\n\r\n"
        ),
    )
    .await;
    let (head, body) = split_http_response(&resp);
    assert!(
        head.starts_with("HTTP/1.1 502"),
        "DNS resolution failure should return 502 Bad Gateway, got: {resp}"
    );
    assert!(
        !body.contains(HARNESS_POLICY_BLOCK_PREFIX),
        "DNS failure must not be mislabeled as a harness policy block: {body}"
    );
    assert!(
        matches!(
            blocked_rx.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ),
        "DNS failure must not emit a BlockedNetEvent policy alert"
    );
}
