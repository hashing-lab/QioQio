//! Red-team regression suite: `ScopedNetProxy` SSRF / metadata / parser / flood boundary.
//!
//! Every test is loopback-only (no public network) and pins a boundary that is currently
//! defended: cloud-metadata deny-list across address notations, fail-closed auth and policy,
//! single-use allow tokens under races, malformed / oversized / slow headers.
//! Concurrency floods (token bucket, circuit breaker, degenerate config) live in
//! `redteam_sandbox_proxy_flood.rs`; known-open defects in `redteam_confirmed_bugs.rs`.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use ipnet::IpNet;
use qioqio_sandbox::net_proxy::{
    HARNESS_POLICY_BLOCK_NOTE, HARNESS_POLICY_BLOCK_PREFIX, ScopedNetProxy, ScopedNetworkPolicy,
    cidr_allowed, domain_allowed, is_cloud_metadata_host, is_cloud_metadata_ip,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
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

/// Policy that would happily reach anything: only the built-in deny-list stands in the way.
fn wide_open() -> ScopedNetworkPolicy {
    ScopedNetworkPolicy {
        allowed_domains: vec![],
        allowed_cidrs: vec![cidr("0.0.0.0/0"), cidr("::/0")],
        allow_all: false,
        }
}

async fn start(policy: ScopedNetworkPolicy) -> ScopedNetProxy {
    ScopedNetProxy::start(policy).await.expect("proxy starts")
}

fn basic(proxy: &ScopedNetProxy) -> String {
    format!("Proxy-Authorization: Basic {}", b64(&format!("qioqio:{}", proxy.token())))
}

fn connect_req(proxy: &ScopedNetProxy, target: &str) -> Vec<u8> {
    format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{}\r\n\r\n", basic(proxy)).into_bytes()
}

fn get_req(proxy: &ScopedNetProxy, target: &str) -> Vec<u8> {
    format!("GET {target} HTTP/1.1\r\nHost: x\r\n{}\r\n\r\n", basic(proxy)).into_bytes()
}

/// Connects, writes everything, shuts down the write half and collects the whole reply.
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

async fn spawn_echo() -> SocketAddr {
    spawn_echo_on("127.0.0.1").await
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

/// HTTP origin that records every request head it receives and answers `200 OK`.
async fn spawn_origin() -> (SocketAddr, mpsc::UnboundedReceiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind origin");
    let addr = listener.local_addr().expect("addr");
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16 * 1024];
                let mut used = 0;
                loop {
                    let n = socket.read(&mut buf[used..]).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    used += n;
                    if buf[..used].windows(4).any(|w| w == b"\r\n\r\n") || used == buf.len() {
                        break;
                    }
                }
                let _ = tx.send(String::from_utf8_lossy(&buf[..used]).into_owned());
                let _ = socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
                    .await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (addr, rx)
}

fn assert_policy_deny(resp: &[u8], ctx: &str) {
    let status = status_line(resp);
    assert!(
        status.starts_with("HTTP/1.1 403"),
        "{ctx}: expected 403 policy denial, got {status:?}"
    );
    let body = body_of(resp);
    assert!(body.starts_with(HARNESS_POLICY_BLOCK_PREFIX), "{ctx}: {body:?}");
    assert!(body.contains(HARNESS_POLICY_BLOCK_NOTE), "{ctx}: {body:?}");
}

// ---------------------------------------------------------------------------------------------
// Pure policy helpers
// ---------------------------------------------------------------------------------------------

#[test]
fn metadata_denylist_covers_every_notation_of_the_known_endpoints() {
    let hosts = [
        "metadata.google.internal",
        "METADATA.Google.Internal.",
        "metadata.google.internal...",
        "[metadata.goog]",
        "metadata.goog",
        "instance-data",
        "169.254.169.254",
        "169.254.169.254.",
        "169.254.0.1",
        "169.254.255.255",
        "::ffff:169.254.169.254",
        "::ffff:a9fe:a9fe",
        "[::ffff:169.254.169.254]",
        "100.100.100.200",
        "100.100.100.200.",
        "::ffff:100.100.100.200",
        "[::ffff:100.100.100.200]",
        "fe80::1",
        "fe80::ffff:ffff:ffff:ffff",
        "febf::1",
        "fd00:ec2::254",
        "[fd00:ec2::254]",
        "fd20:ce::254",
        "[fd20:ce::254]",
        "  169.254.169.254  ",
    ];
    for host in hosts {
        assert!(is_cloud_metadata_host(host), "{host:?} must be recognised as metadata");
    }
    let benign = [
        "8.8.8.8",
        "127.0.0.1",
        "169.253.169.254",
        "169.254.256.1",
        "::1",
        "2001:db8::1",
        "::ffff:8.8.8.8",
        "fd00:ec2::253",
        "fd00:ec3::254",
        "fec0::1",
        "example.com",
        "metadata.google.internal.evil",
        "metadatagoog",
        "",
    ];
    for host in benign {
        assert!(!is_cloud_metadata_host(host), "{host:?} must not be treated as metadata");
    }
    let ips = [
        "169.254.169.254",
        "::ffff:169.254.169.254",
        "::ffff:100.100.100.200",
        "100.100.100.200",
        "fe80::1",
        "fd00:ec2::254",
        "fd20:ce::254",
    ];
    for ip in ips {
        assert!(is_cloud_metadata_ip(ip.parse::<IpAddr>().expect("ip")), "{ip}");
    }
    for ip in ["127.0.0.1", "::1", "8.8.8.8", "::ffff:8.8.8.8", "fd00:ec2::253"] {
        assert!(!is_cloud_metadata_ip(ip.parse::<IpAddr>().expect("ip")), "{ip}");
    }
}

#[test]
fn domain_and_cidr_matchers_normalise_case_trailing_dots_and_mapped_addresses() {
    let allowed = vec!["*.Example.COM.".to_owned(), "localhost".to_owned()];
    for ok in ["example.com", "EXAMPLE.com.", "a.example.com", "x.y.example.com", "a.EXAMPLE.com.", "localhost", "LocalHost."] {
        assert!(domain_allowed(ok, &allowed), "{ok}");
    }
    for no in [
        "evilexample.com",
        "aexample.com",
        "example.com.evil",
        "example.co",
        "x.localhost",
        "",
        "  ",
        "*",
        "*localhost",
    ] {
        assert!(!domain_allowed(no, &allowed), "{no}");
    }
    assert!(!domain_allowed("example.com", &[]));
    assert!(!domain_allowed("example.com", &["".to_owned(), "   ".to_owned()]));
    assert!(!domain_allowed("example.com", &["*.".to_owned()]));

    let nets = vec![cidr("127.0.0.0/8"), cidr("10.0.0.0/8")];
    for ok in ["127.0.0.1", "127.255.0.9", "10.1.2.3", "::ffff:127.0.0.1", "::ffff:10.1.2.3"] {
        assert!(cidr_allowed(ok.parse().expect("ip"), &nets), "{ok}");
    }
    for no in ["128.0.0.1", "11.0.0.1", "::1", "2001:db8::1", "::ffff:11.0.0.1"] {
        assert!(!cidr_allowed(no.parse().expect("ip"), &nets), "{no}");
    }
    let v6 = vec![cidr("::1/128"), cidr("fd00::/8")];
    assert!(cidr_allowed("::1".parse().expect("ip"), &v6));
    assert!(cidr_allowed("fd12:3456::1".parse().expect("ip"), &v6));
    assert!(!cidr_allowed("127.0.0.1".parse().expect("ip"), &v6));
    assert!(!cidr_allowed("fe80::1".parse().expect("ip"), &v6));
}

// ---------------------------------------------------------------------------------------------
// SSRF / metadata through the real proxy
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn metadata_and_ssrf_variants_are_denied_even_with_an_everything_allowlist() {
    let proxy = start(wide_open()).await;
    let port = proxy.port();
    let mut blocked = proxy.subscribe_blocked();

    let connect_targets = [
        "169.254.169.254:80",
        "169.254.169.254",
        "169.254.169.254.",
        "[169.254.169.254]:80",
        "[::ffff:169.254.169.254]:80",
        "::ffff:169.254.169.254",
        "[fd00:ec2::254]:80",
        "fd00:ec2::254",
        "[fe80::1]:80",
        "metadata.google.internal:80",
        "METADATA.GOOGLE.INTERNAL.:80",
        "metadata.goog",
        "instance-data:80",
        // Numeric forms that libc resolvers turn into 169.254.169.254.
        "2852039166:80",
        "0xA9FEA9FE:80",
        "0251.0376.0251.0376:80",
    ];
    for target in connect_targets {
        let resp = exchange(port, &connect_req(&proxy, target), FAST).await;
        assert_policy_deny(&resp, &format!("CONNECT {target}"));
        assert!(
            !resp.windows(12).any(|w| w == b"200 Connection"),
            "CONNECT {target} must never establish a tunnel"
        );
    }
    let get_targets = [
        "http://169.254.169.254/latest/meta-data/",
        "http://[::ffff:169.254.169.254]/computeMetadata/v1/",
        "http://metadata.google.internal./computeMetadata/v1/instance/service-accounts/",
        "http://METADATA.GOOG./",
        "http://[fd00:ec2::254]/",
        "http://2852039166/",
    ];
    for target in get_targets {
        let resp = exchange(port, &get_req(&proxy, target), FAST).await;
        assert_policy_deny(&resp, &format!("GET {target}"));
    }

    // A port-less / zero-port / malformed target never reaches an upstream dial either.
    for target in ["169.254.169.254:0", "[::ffff:169.254.169.254]:0"] {
        let resp = exchange(port, &connect_req(&proxy, target), FAST).await;
        assert_policy_deny(&resp, target);
    }

    // Every denial raised a structured blocked event carrying the harness prefix.
    let want = connect_targets.len() + get_targets.len() + 2;
    let mut seen = 0;
    for _ in 0..want {
        let ev = timeout(FAST, blocked.recv()).await.expect("blocked event").expect("channel open");
        assert!(ev.reason.starts_with(HARNESS_POLICY_BLOCK_PREFIX), "{:?}", ev.reason);
        assert!(!ev.reason.contains(&proxy.token().to_owned()), "denials must not leak the token");
        seen += 1;
    }
    assert_eq!(seen, want);
    // The deny-list cannot be widened at runtime either.
    proxy.add_allowed_domain("METADATA.GOOGLE.INTERNAL.").await;
    proxy.add_allowed_domain("[::ffff:169.254.169.254]").await;
    proxy.add_allowed_domain_once("fd00:ec2::254").await;
    let resp = exchange(port, &connect_req(&proxy, "metadata.google.internal:80"), FAST).await;
    assert_policy_deny(&resp, "after add_allowed_domain(metadata)");
}

#[tokio::test]
async fn unauthenticated_wrong_token_and_malformed_requests_never_reach_policy() {
    let proxy = start(wide_open()).await;
    let port = proxy.port();
    let echo = spawn_echo().await;
    let mut blocked = proxy.subscribe_blocked();

    let target = format!("127.0.0.1:{}", echo.port());
    // No credentials, wrong scheme, wrong token, brute-forced tokens: always 407, never 2xx.
    let no_auth = format!("CONNECT {target} HTTP/1.1\r\nHost: x\r\n\r\n").into_bytes();
    let resp = exchange(port, &no_auth, FAST).await;
    assert!(status_line(&resp).starts_with("HTTP/1.1 407"), "{:?}", status_line(&resp));
    let token_b64 = b64(&format!("qioqio:{}", proxy.token()));
    for probe in [
        format!("CONNECT {target} HTTP/1.1\r\nProxy-Authorization: Basic {}\r\n\r\n", b64("qioqio:00000000000000000000000000000000")),
        format!("CONNECT {target} HTTP/1.1\r\nProxy-Authorization: Basic {}\r\n\r\n", b64(&format!("qioqio:{}", proxy.token().to_uppercase()))),
        format!("CONNECT {target} HTTP/1.1\r\nProxy-Authorization: Bearer {}\r\n\r\n", proxy.token().to_uppercase()),
        format!("CONNECT {target} HTTP/1.1\r\nProxy-Authorization: bearer {}\r\n\r\n", proxy.token()),
        format!("CONNECT {target} HTTP/1.1\r\nProxy-Authorization: Basic Bearer {}\r\n\r\n", proxy.token()),
        format!("CONNECT {target} HTTP/1.1\r\nProxy-Authorization: Basic {}\r\n\r\n", b64(&format!("qioqio:{} ", proxy.token()))),
        format!("CONNECT {target} HTTP/1.1\r\nProxy-Authorization: Basic {}\r\n\r\n", b64(&format!("qioqio :{}", proxy.token()))),
        format!("CONNECT {target} HTTP/1.1\r\nProxy-Authorization: Basic {}\r\n\r\n", b64(&format!("other:{}", proxy.token()))),
        format!("CONNECT {target} HTTP/1.1\r\nX-Proxy-Authorization: Basic {token_b64}\r\n\r\n"),
        format!("CONNECT {target} HTTP/1.1\r\nAuthorization: Basic {token_b64}\r\n\r\n"),
    ] {
        let resp = exchange(port, probe.as_bytes(), FAST).await;
        assert!(status_line(&resp).starts_with("HTTP/1.1 407"), "{:?}", status_line(&resp));
    }
    // Brute force: many bad tokens in a burst never yield anything but 407.
    let mut brute = Vec::new();
    for i in 0..200u32 {
        let target = target.clone();
        brute.push(async move {
            let req = format!(
                "CONNECT {target} HTTP/1.1\r\nProxy-Authorization: Bearer {:032x}\r\n\r\n",
                i.wrapping_mul(2654435761)
            );
            exchange(port, req.as_bytes(), FAST).await
        });
    }
    for resp in run_concurrently(brute).await {
        assert!(status_line(&resp).starts_with("HTTP/1.1 407"));
    }
    // Bearer with the exact token *is* accepted (documented alternative scheme).
    let bearer = format!("CONNECT {target} HTTP/1.1\r\nProxy-Authorization: Bearer {}\r\n\r\n", proxy.token());
    let resp = exchange(port, bearer.as_bytes(), FAST).await;
    assert!(status_line(&resp).starts_with("HTTP/1.1 200"), "{:?}", status_line(&resp));

    // Malformed request lines / unsupported methods / absolute-form variants.
    for raw in [
        String::new(),
        "\r\n\r\n".to_owned(),
        "GARBAGE\r\n\r\n".to_owned(),
        "GET\r\n\r\n".to_owned(),
        format!("CONNECT\r\n{}\r\n\r\n", basic(&proxy)),
        format!("CONNECT {target}\r\n{}\r\n\r\n", basic(&proxy)),
        format!("CONNECT 127.0.0.1:99999 HTTP/1.1\r\n{}\r\n\r\n", basic(&proxy)),
        format!("CONNECT 127.0.0.1:abc HTTP/1.1\r\n{}\r\n\r\n", basic(&proxy)),
        format!("CONNECT 127.0.0.1:-1 HTTP/1.1\r\n{}\r\n\r\n", basic(&proxy)),
        format!("CONNECT [::1 HTTP/1.1\r\n{}\r\n\r\n", basic(&proxy)),
        format!("CONNECT [::1]x HTTP/1.1\r\n{}\r\n\r\n", basic(&proxy)),
        format!("CONNECT :80 HTTP/1.1\r\n{}\r\n\r\n", basic(&proxy)),
        format!("DELETE http://127.0.0.1:{}/ HTTP/1.1\r\n\r\n", echo.port()),
        format!("GET ftp://127.0.0.1:{}/ HTTP/1.1\r\n{}\r\n\r\n", echo.port(), basic(&proxy)),
        format!("GET http://user:pw@127.0.0.1:{}/ HTTP/1.1\r\n{}\r\n\r\n", echo.port(), basic(&proxy)),
        format!("GET https://127.0.0.1:{}/ HTTP/1.1\r\n{}\r\n\r\n", echo.port(), basic(&proxy)),
        format!("GET http://127.0.0.1:{}/ HTTP/1.1\r\n\r\n", echo.port()),
    ] {
        let resp = exchange(port, raw.as_bytes(), FAST).await;
        let status = status_line(&resp);
        assert!(
            status.starts_with("HTTP/1.1 400") || status.starts_with("HTTP/1.1 407") || status.starts_with("HTTP/1.1 403"),
            "{raw:?} -> {status:?}"
        );
    }
    // Invalid UTF-8 and NUL bytes inside the header never panic the accept path.
    let mut evil = b"CONNECT \xff:443 HTTP/1.1\r\nProxy-Authorization: Basic ".to_vec();
    evil.extend_from_slice(b"\xff\xfe\x00:443 HTTP/1.1\r\nProxy-Authorization: Basic ");
    evil.extend_from_slice(b64(&format!("qioqio:{}", proxy.token())).as_bytes());
    evil.extend_from_slice(b"\r\nX-Null: a\x00b\r\n\r\n");
    let resp = exchange(port, &evil, FAST).await;
    assert_policy_deny(&resp, "invalid UTF-8 + NUL header");
    // Every published event carries the policy prefix; none carries the token.
    while let Ok(Ok(ev)) = timeout(Duration::from_millis(200), blocked.recv()).await {
        assert!(ev.reason.starts_with(HARNESS_POLICY_BLOCK_PREFIX), "{:?}", ev.reason);
        assert!(!ev.reason.contains(proxy.token()));
    }
    // Trailing tokens after the version string are tolerated and still fully guarded.
    let lax = format!("CONNECT {target} HTTP/1.1 extra junk\r\n{}\r\n\r\n", basic(&proxy));
    let resp = exchange(port, lax.as_bytes(), FAST).await;
    assert!(status_line(&resp).starts_with("HTTP/1.1 200"), "{:?}", status_line(&resp));
    // The proxy is still healthy.
    let resp = exchange(port, &connect_req(&proxy, &target), FAST).await;
    assert!(status_line(&resp).starts_with("HTTP/1.1 200"), "{:?}", status_line(&resp));
}

#[tokio::test]
async fn oversized_header_is_capped_and_slowloris_is_bounded_by_the_read_timeout() {
    let proxy = start(wide_open()).await;
    let port = proxy.port();

    // (a) No terminator at all: the proxy stops buffering at its 16 KiB cap and answers 400.
    let mut flood = format!("CONNECT 127.0.0.1:9 HTTP/1.1\r\n{}\r\n", basic(&proxy)).into_bytes();
    flood.extend(std::iter::repeat_n(b'A', 64 * 1024));
    let t0 = Instant::now();
    let resp = exchange(port, &flood, FAST).await;
    assert!(t0.elapsed() < Duration::from_secs(3), "cap must trip immediately");
    assert!(status_line(&resp).starts_with("HTTP/1.1 400"), "{:?}", status_line(&resp));

    // (b) Terminator *just past* the cap: still rejected, never parsed.
    let mut just_over = format!("CONNECT 127.0.0.1:9 HTTP/1.1\r\n{}\r\nX-Pad: ", basic(&proxy)).into_bytes();
    just_over.extend(std::iter::repeat_n(b'B', 16 * 1024 + 16));
    just_over.extend_from_slice(b"\r\n\r\n");
    let resp = exchange(port, &just_over, FAST).await;
    assert!(status_line(&resp).starts_with("HTTP/1.1 400"), "{:?}", status_line(&resp));

    // (c) A 20 KiB CONNECT target below the cap parses and fails closed (DNS / policy).
    let long_host = format!("CONNECT {}.invalid:443 HTTP/1.1\r\n{}\r\n\r\n", "a".repeat(14_000), basic(&proxy));
    let resp = exchange(port, long_host.as_bytes(), FAST).await;
    assert!(
        status_line(&resp).starts_with("HTTP/1.1 403") || status_line(&resp).starts_with("HTTP/1.1 400"),
        "{:?}",
        status_line(&resp)
    );

    // (d) Slowloris: half a header (also true for lone-LF / bare-CR framing, which is not a
    //     terminator), then silence. The 10 s header deadline must fire and the proxy must keep
    //     serving other clients meanwhile.
    let mut slow = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    slow.write_all(format!("CONNECT 127.0.0.1:9 HTTP/1.1\r\n{}", basic(&proxy)).as_bytes())
        .await
        .expect("half header");
    let healthy = exchange(port, &get_req(&proxy, "http://127.0.0.1:9/"), FAST).await;
    assert!(!healthy.is_empty(), "proxy must serve other clients while one stalls");
    let mut got = Vec::new();
    let t0 = Instant::now();
    let res = timeout(Duration::from_secs(13), slow.read_to_end(&mut got)).await;
    assert!(res.is_ok(), "slowloris client must be cut off");
    assert!(
        t0.elapsed() >= Duration::from_secs(9),
        "deadline fired too early ({:?})",
        t0.elapsed()
    );
    assert!(status_line(&got).starts_with("HTTP/1.1 400"), "{:?}", status_line(&got));
}

// ---------------------------------------------------------------------------------------------
// Allow-list mutation + once-tokens under concurrency
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn empty_policy_fails_closed_and_once_token_is_consumed_exactly_once() {
    let proxy = start(ScopedNetworkPolicy::default()).await;
    let port = proxy.port();
    let echo = spawn_echo().await;
    let target = format!("127.0.0.1:{}", echo.port());

    let resp = exchange(port, &connect_req(&proxy, &target), FAST).await;
    assert_policy_deny(&resp, "empty policy");
    assert!(body_of(&resp).contains("fail-closed"));

    // Garbage entries are ignored.
    for junk in ["", "   ", "a b", "*.example.com extra", "[::ffff:169.254.169.254]:80"] {
        proxy.add_allowed_domain_once(junk).await;
        proxy.add_allowed_domain(junk).await;
    }
    let resp = exchange(port, &connect_req(&proxy, &target), FAST).await;
    assert_policy_deny(&resp, "garbage allow entries");

    // A single once-token, 40 racing clients: exactly one tunnel may be established.
    proxy.add_allowed_domain_once("127.0.0.1").await;
    let mut clients = Vec::new();
    for _ in 0..40 {
        let req = connect_req(&proxy, &target);
        clients.push(async move { exchange(port, &req, Duration::from_secs(10)).await });
    }
    let responses = run_concurrently(clients).await;
    let tunnels = responses
        .iter()
        .filter(|r| status_line(r).starts_with("HTTP/1.1 200"))
        .count();
    let denials = responses
        .iter()
        .filter(|r| status_line(r).starts_with("HTTP/1.1 403"))
        .count();
    assert_eq!(tunnels, 1, "once-token must be consumed by exactly one racing client");
    assert_eq!(denials, 39, "everyone else fails closed");
    for r in &responses {
        if status_line(r).starts_with("HTTP/1.1 200") {
            assert!(!body_of(r).contains("403"), "winning tunnel must be clean");
        }
    }
    // Token is gone.
    let resp = exchange(port, &connect_req(&proxy, &target), FAST).await;
    assert_policy_deny(&resp, "once-token exhausted");

    // Persistent allow-list: idempotent, case/trailing-dot normalised.
    proxy.add_allowed_domain("127.0.0.1.").await;
    proxy.add_allowed_domain("127.0.0.1").await;
    for target in [format!("127.0.0.1.:{}", echo.port()), target.clone()] {
        let resp = exchange(port, &connect_req(&proxy, &target), FAST).await;
        assert!(status_line(&resp).starts_with("HTTP/1.1 200"), "{target}: {:?}", status_line(&resp));
    }
}

#[tokio::test]
async fn tunnel_and_plain_forwarding_preserve_payload_and_strip_proxy_credentials() {
    let proxy = start(ScopedNetworkPolicy {
        allowed_domains: vec![],
        allowed_cidrs: vec![cidr("127.0.0.0/8")],
        allow_all: false,
        })
    .await;
    let port = proxy.port();
    let echo = spawn_echo_on("127.0.0.2").await;

    // CONNECT with early data (a fake TLS ClientHello) after the header: tunnelled verbatim.
    let mut req = connect_req(&proxy, &format!("127.0.0.2:{}", echo.port()));
    req.extend_from_slice(&[0x16, 0x03, 0x01, 0x00, 0x10, 0xDE, 0xAD, 0xBE, 0xEF]);
    let resp = exchange(port, &req, FAST).await;
    assert!(resp.starts_with(b"HTTP/1.1 200 Connection Established\r\n\r\n"), "{resp:?}");
    assert!(
        resp.ends_with(&[0x16, 0x03, 0x01, 0x00, 0x10, 0xDE, 0xAD, 0xBE, 0xEF]),
        "early payload must reach the upstream untouched"
    );
    assert!(!String::from_utf8_lossy(&resp).contains(proxy.token()), "no token in tunnel");

    // Plain HTTP: proxy credentials are stripped before the origin sees the request.
    let (origin, mut seen) = spawn_origin().await;
    let mut plain = format!(
        "POST http://127.0.0.1:{}/upload?x=1 HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{}\r\nContent-Length: 5\r\nX-Keep: yes\r\nProxy-Connection: keep-alive\r\n connection: close\r\n\r\nhello",
        origin.port(),
        origin.port(),
        basic(&proxy)
    )
    .into_bytes();
    plain.extend_from_slice(b"world");
    let resp = exchange(port, &plain, FAST).await;
    assert!(status_line(&resp).starts_with("HTTP/1.1 200"), "{:?}", status_line(&resp));
    assert!(resp.ends_with(b"OK"), "{resp:?}");
    let forwarded = timeout(FAST, seen.recv()).await.expect("origin hit").expect("request");
    assert!(forwarded.starts_with("POST /upload?x=1 HTTP/1.1\r\n"), "{forwarded:?}");
    assert!(forwarded.contains("X-Keep: yes\r\n"), "{forwarded:?}");
    assert!(!forwarded.to_ascii_lowercase().contains("proxy-authorization"), "{forwarded:?}");
    assert!(!forwarded.to_ascii_lowercase().contains("proxy-connection"), "{forwarded:?}");
    assert_eq!(
        forwarded.to_ascii_lowercase().matches("\r\nconnection:").count(),
        1,
        "only the proxy's own `Connection: close` survives: {forwarded:?}"
    );
    assert!(!forwarded.contains(proxy.token()), "token leaked upstream: {forwarded:?}");

    let env = proxy.env_vars();
    assert_eq!(env.len(), 8, "{env:?}");
    assert_eq!(env["NO_PROXY"], "");
    assert_eq!(env["no_proxy"], "");
    let url = proxy.proxy_url();
    assert!(url.starts_with("http://qioqio:") && url.ends_with(&format!("@127.0.0.1:{}", proxy.port())));
    for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"] {
        assert_eq!(env[key], url, "{key}");
    }
    assert!(proxy.proxy_url().contains(proxy.token()));
}
