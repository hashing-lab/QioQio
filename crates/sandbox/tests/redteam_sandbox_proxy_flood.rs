//! Red-team regression suite: `ScopedNetProxy` token bucket, circuit breaker and config bounds
//! under concurrent floods. Loopback-only; every boundary below is currently defended:
//! the shaper never deadlocks and always answers `200`/`429` inside its 30 s cap, the breaker
//! fails fast and half-open recovers, and degenerate limits never panic the accept path.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use ipnet::IpNet;
use qioqio_sandbox::net_proxy::{
    ScopedNetProxy, ScopedNetProxyConfig, ScopedNetworkPolicy,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

const FAST: Duration = Duration::from_secs(5);

fn b64(s: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = s.as_bytes();
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let (b0, b1, b2) = (chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0));
        out.push(TABLE[usize::from(b0 >> 2)] as char);
        out.push(TABLE[usize::from((b0 & 0x03) << 4 | b1 >> 4)] as char);
        out.push(if chunk.len() > 1 {
            TABLE[usize::from((b1 & 0x0f) << 2 | b2 >> 6)] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[usize::from(b2 & 0x3f)] as char
        } else {
            '='
        });
    }
    out
}

fn cidr(s: &str) -> IpNet {
    s.parse().expect("cidr")
}

async fn start_with(policy: ScopedNetworkPolicy, config: ScopedNetProxyConfig) -> ScopedNetProxy {
    ScopedNetProxy::start_with_config(policy, config)
        .await
        .expect("proxy starts")
}

async fn spawn_echo() -> SocketAddr {
    spawn_echo_on("127.0.0.1").await
}

fn connect_req(proxy: &ScopedNetProxy, target: &str) -> Vec<u8> {
    let auth = b64(&format!("qioqio:{}", proxy.token()));
    format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nProxy-Authorization: Basic {auth}\r\n\r\n")
        .into_bytes()
}

async fn exchange(port: u16, payload: &[u8], budget: Duration) -> Vec<u8> {
    let mut stream = timeout(FAST, TcpStream::connect(("127.0.0.1", port)))
        .await
        .expect("connect to proxy")
        .expect("proxy socket");
    stream.write_all(payload).await.expect("write");
    let _ = stream.shutdown().await;
    let mut out = Vec::new();
    let _ = timeout(budget, stream.read_to_end(&mut out)).await;
    out
}

fn status_line(resp: &[u8]) -> String {
    String::from_utf8_lossy(resp)
        .split("\r\n")
        .next()
        .unwrap_or("")
        .to_owned()
}

fn body_of(resp: &[u8]) -> String {
    let text = String::from_utf8_lossy(resp);
    text.split_once("\r\n\r\n").map_or("", |(_, b)| b).to_owned()
}

/// Echo server bound on one loopback address; returns whatever the peer sent.
async fn spawn_echo_on(host: &str) -> SocketAddr {
    let listener = TcpListener::bind((host, 0)).await.expect("bind echo");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut rd, mut wr) = socket.into_split();
                let mut buf = [0u8; 8192];
                loop {
                    let n = rd.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    if wr.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
                let _ = wr.shutdown().await;
            });
        }
    });
    addr
}

/// Runs futures concurrently on the runtime and collects their outputs in submission order.
async fn run_concurrently<T, F>(futs: Vec<F>) -> Vec<T>
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let mut handles = Vec::with_capacity(futs.len());
    for f in futs {
        handles.push(tokio::spawn(f));
    }
    let mut out = Vec::with_capacity(handles.len());
    for h in handles {
        out.push(h.await.expect("task joins"));
    }
    out
}

/// A loopback port with nothing listening (connection refused).
async fn dead_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    listener.local_addr().expect("addr").port()
}

// ---------------------------------------------------------------------------------------------
// Token bucket under concurrent bursts
// ---------------------------------------------------------------------------------------------

// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn qps_token_bucket_shapes_a_concurrent_burst_without_deadlock_or_429_storm() {
    let proxy = start_with(
        ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec![cidr("127.0.0.0/8")],
            allow_all: false,
        },
        ScopedNetProxyConfig::default()
            .with_qps_limit(20.0)
            .with_qps_burst(2)
            .with_connect_timeout_ms(2_000),
    )
    .await;
    let port = proxy.port();
    let echo = spawn_echo().await;
    let target = format!("127.0.0.1:{}", echo.port());
    let alias = spawn_echo_on("127.0.0.3").await;

    let mut clients = Vec::new();
    for _ in 0..80 {
        let req = connect_req(&proxy, &target);
        clients.push(async move {
            let t0 = Instant::now();
            let resp = exchange(port, &req, Duration::from_secs(35)).await;
            (status_line(&resp), t0.elapsed())
        });
    }
    let t0 = Instant::now();
    let results = run_concurrently(clients).await;
    assert_eq!(results.len(), 80);
    let ok = results.iter().filter(|(s, _)| s.starts_with("HTTP/1.1 200")).count();
    assert_eq!(ok, 80, "80 requests @20qps (burst 2) all fit inside the 30 s wait cap");
    assert!(
        t0.elapsed() >= Duration::from_millis(2_500),
        "bucket must actually shape the burst (took {:?})",
        t0.elapsed()
    );
    assert!(t0.elapsed() < Duration::from_secs(20), "shaping must stay bounded");
    // Buckets are per host: the second host is not throttled by the first one's debt.
    let other = connect_req(&proxy, &format!("127.0.0.3:{}", alias.port()));
    let t1 = Instant::now();
    let resp = exchange(port, &other, FAST).await;
    assert!(status_line(&resp).starts_with("HTTP/1.1 200"), "{:?}", status_line(&resp));
    assert!(t1.elapsed() < Duration::from_millis(500), "fresh host has a fresh bucket");

    // Wait cap: with 0.5 qps every request beyond the burst needs > 30 s and gets an instant 429.
    let slow = start_with(
        ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec![cidr("127.0.0.0/8")],
            allow_all: false,
        },
        ScopedNetProxyConfig::default().with_qps_limit(0.5).with_qps_burst(1),
    )
    .await;
    let slow_port = slow.port();
    let slow_alias = spawn_echo_on("127.0.0.4").await;
    let slow_target = format!("127.0.0.4:{}", slow_alias.port());
    let mut clients = Vec::new();
    for _ in 0..60 {
        let req = connect_req(&slow, &slow_target);
        clients.push(async move { exchange(slow_port, &req, Duration::from_secs(3)).await });
    }
    let t2 = Instant::now();
    let responses = run_concurrently(clients).await;
    assert!(t2.elapsed() < Duration::from_secs(6), "429s must be immediate");
    let limited = responses
        .iter()
        .filter(|r| status_line(r).starts_with("HTTP/1.1 429"))
        .count();
    assert!(limited >= 40, "requests needing > 30 s wait are refused: {limited}");
    for r in &responses {
        // Clients whose shaper sleep outlives the 3 s read budget come back empty: fine.
        if r.is_empty() {
            continue;
        }
        let s = status_line(r);
        assert!(s.starts_with("HTTP/1.1 429") || s.starts_with("HTTP/1.1 200"), "{s:?}");
        if s.starts_with("HTTP/1.1 429") {
            assert!(body_of(r).contains("rate limit exceeded") && body_of(r).contains("retry after"), "{:?}", body_of(r));
            assert!(String::from_utf8_lossy(r).contains("Retry-After: "), "{:?}", String::from_utf8_lossy(r));
        }
    }
}

#[tokio::test]
async fn circuit_breaker_trips_fails_fast_and_half_open_recovers_under_concurrency() {
    let proxy = start_with(
        ScopedNetworkPolicy {
            allowed_domains: vec![],
            allowed_cidrs: vec![cidr("127.0.0.0/8")],
            allow_all: false,
        },
        ScopedNetProxyConfig::default()
            .with_circuit_breaker(3, 400)
            .with_connect_timeout_ms(500),
    )
    .await;
    let port = proxy.port();
    let mut blocked = proxy.subscribe_blocked();
    let dead = dead_port().await;
    let target = format!("127.0.0.1:{dead}");

    // 30 concurrent dials to a refused port: every answer is a failure, none hang.
    let mut clients = Vec::new();
    for _ in 0..30 {
        let req = connect_req(&proxy, &target);
        clients.push(async move { exchange(port, &req, Duration::from_secs(10)).await });
    }
    let responses = run_concurrently(clients).await;
    assert_eq!(responses.len(), 30);
    for r in &responses {
        let s = status_line(r);
        assert!(
            s.starts_with("HTTP/1.1 502") || s.starts_with("HTTP/1.1 503"),
            "no request may succeed or dangle: {s:?}"
        );
        if s.starts_with("HTTP/1.1 503") {
            assert!(body_of(r).contains("HARNESS_CIRCUIT_BREAKER_OPEN"), "{:?}", body_of(r));
        }
    }
    // Open: fail fast (no upstream dial attempt, i.e. instant 503).
    let t0 = Instant::now();
    let resp = exchange(port, &connect_req(&proxy, &target), FAST).await;
    assert!(status_line(&resp).starts_with("HTTP/1.1 503"), "{:?}", status_line(&resp));
    assert!(t0.elapsed() < Duration::from_millis(300), "fail-fast must not wait on the dial");
    let mut alerts = 0;
    while let Ok(Ok(ev)) = timeout(Duration::from_millis(200), blocked.recv()).await {
        assert!(ev.reason.contains("HARNESS_CIRCUIT_BREAKER_OPEN"), "{:?}", ev.reason);
        assert_eq!(ev.target, format!("127.0.0.1:{dead}"));
        alerts += 1;
    }
    assert!(alerts >= 3, "trip + fail-fast alerts are published: {alerts}");

    // Cooldown elapses: exactly one half-open probe is allowed through; it fails and re-trips.
    tokio::time::sleep(Duration::from_millis(450)).await;
    let resp = exchange(port, &connect_req(&proxy, &target), FAST).await;
    assert!(
        status_line(&resp).starts_with("HTTP/1.1 502") || status_line(&resp).starts_with("HTTP/1.1 503"),
        "{:?}",
        status_line(&resp)
    );
    // A different (healthy) target on the same host is unaffected by the open circuit.
    let echo = spawn_echo().await;
    let resp = exchange(port, &connect_req(&proxy, &format!("127.0.0.1:{}", echo.port())), FAST).await;
    assert!(status_line(&resp).starts_with("HTTP/1.1 200"), "{:?}", status_line(&resp));
}

#[tokio::test]
async fn degenerate_rate_limit_and_breaker_config_never_panics_the_proxy() {
    let policy = ScopedNetworkPolicy {
        allowed_domains: vec![],
        allowed_cidrs: vec![cidr("127.0.0.0/8")],
        allow_all: false,
        };
    let echo = spawn_echo().await;
    let target = format!("127.0.0.1:{}", echo.port());
    let configs = [
        ScopedNetProxyConfig::default().with_qps_limit(f64::NAN),
        ScopedNetProxyConfig::default().with_qps_limit(0.0),
        ScopedNetProxyConfig::default().with_qps_limit(-1.0),
        ScopedNetProxyConfig::default().with_qps_limit(f64::INFINITY),
        ScopedNetProxyConfig::default().with_qps_limit(f64::MAX),
        ScopedNetProxyConfig::default().with_qps_limit(f64::MIN_POSITIVE),
        ScopedNetProxyConfig::default().with_qps_burst(0),
        ScopedNetProxyConfig::default().with_qps_burst(u32::MAX),
        ScopedNetProxyConfig::default().with_circuit_breaker(0, 0),
        ScopedNetProxyConfig::default().with_circuit_breaker(1, u64::MAX),
        ScopedNetProxyConfig::default().with_connect_timeout_ms(0),
        ScopedNetProxyConfig::default().with_connect_timeout_ms(u64::MAX),
        ScopedNetProxyConfig::default()
            .with_qps_limit(1e-9)
            .with_qps_burst(1)
            .with_session_header("s\x1b]52;c;QUJD\x07\r\ninjected: x\r\n")
            .with_connect_timeout_ms(1_000),
    ];
    for config in configs {
        let proxy = start_with(policy.clone(), config).await;
        for _ in 0..4 {
            let resp = exchange(proxy.port(), &connect_req(&proxy, &target), Duration::from_secs(12)).await;
            let s = status_line(&resp);
            assert!(
                s.starts_with("HTTP/1.1 200") || s.starts_with("HTTP/1.1 429"),
                "degenerate config must still answer cleanly, got {s:?}"
            );
            if s.starts_with("HTTP/1.1 200") {
                assert!(resp.starts_with(b"HTTP/1.1 200 Connection Established\r\n\r\n"));
            }
        }
    }
}
