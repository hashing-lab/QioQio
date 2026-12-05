//! Stage 11.4 归因优化与真实 daemon 代理性能基准测试：
//! 1. `MacosSocketProcessResolver` 真回环 socket 合并快照 + 两级缓存 + 零 `/bin/ps` 验证；
//! 2. 真实 `qioqio-daemon` 子进程（独立 PID，触发完整生产归因链路）Keep-Alive 与并发短连接 P50/P95/P99 & req/s 测量。

mod support;

use std::net::{TcpListener as StdTcpListener, TcpStream as StdTcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{Method, Request};
use http_body_util::{BodyExt, Empty};
use hyper_util::rt::TokioIo;
use qioqio_platform::{MacosSocketProcessResolver, SocketProcessResolver};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use support::{cleanup, http_request, temp_home};

struct LiveDaemon {
    child: Child,
    control: u16,
    frontend: u16,
    token: String,
}

impl Drop for LiveDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_live_daemon(home: &std::path::Path) -> LiveDaemon {
    let bin = env!("CARGO_BIN_EXE_qioqio-daemon");
    let mut child = Command::new(bin)
        .args(["serve", "--ephemeral-ports", "--insecure-test-keychain"])
        .env("QIOQIO_HOME", home)
        .env("QIOQIO_LOG_LEVEL", "error")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn live qioqio-daemon");

    let ports_path = home.join("runtime/router/state/runtime-ports.json");
    let tok_path = home.join("runtime/router/state/control-api-token");
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if let (Ok(p_txt), Ok(t_txt)) = (
            std::fs::read_to_string(&ports_path),
            std::fs::read_to_string(&tok_path),
        ) && let Ok(pv) = serde_json::from_str::<serde_json::Value>(&p_txt)
        {
            let control = pv["control"].as_u64().unwrap_or(0) as u16;
            let frontend = pv["frontend"].as_u64().unwrap_or(0) as u16;
            let token = t_txt.trim().to_string();
            if control > 0 && frontend > 0 && !token.is_empty() {
                return LiveDaemon {
                    child,
                    control,
                    frontend,
                    token,
                };
            }
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("qioqio-daemon failed to become ready within 15s");
}

async fn spawn_fast_http_origin() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind fast origin");
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let mut filled = 0usize;
                loop {
                    let Ok(n) = sock.read(&mut buf[filled..]).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    filled += n;
                    if buf[..filled].windows(4).any(|w| w == b"\r\n\r\n") || filled == buf.len() {
                        break;
                    }
                }
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
                let _ = sock.shutdown().await;
            });
        }
    });
    (port, handle)
}

fn percentile_ms(samples: &[f64], p: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let idx = (((sorted.len() - 1) as f64) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

#[test]
fn macos_socket_resolver_coalesced_and_cached_metrics() {
    let self_pid = std::process::id();

    // Part A: 1 条真实回环 socket 连续查询 100 次
    let listener_a = StdTcpListener::bind(("127.0.0.1", 0)).expect("bind listener_a");
    let lport_a = listener_a.local_addr().unwrap().port();
    let cli_a = StdTcpStream::connect(("127.0.0.1", lport_a)).expect("connect cli_a");
    let (_srv_a, _) = listener_a.accept().expect("accept srv_a");
    let cport_a = cli_a.local_addr().unwrap().port();

    let resolver_a = MacosSocketProcessResolver::with_self_pid_for_test(0);
    for iter in 0..100 {
        let resolved = resolver_a
            .resolve_client_port(cport_a, lport_a)
            .unwrap_or_else(|| {
                panic!(
                    "resolve repeated socket failed at iter={iter} self_pid={self_pid} cport_a={cport_a} lport_a={lport_a} metrics={:?}",
                    resolver_a.metrics_snapshot()
                )
            });
        assert_eq!(resolved.pid, self_pid);
    }
    let metrics_a = resolver_a.metrics_snapshot();
    assert_eq!(metrics_a.lookups, 100);
    assert_eq!(metrics_a.ps_calls, 0);
    assert_eq!(metrics_a.netstat_calls, 1);
    assert_eq!(metrics_a.port_cache_hits, 99);

    // Part B: 预热 1 条连接填充 PID 缓存，再对 16 条并发活跃连接同步解析
    let listener_b = StdTcpListener::bind(("127.0.0.1", 0)).expect("bind listener_b");
    let lport_b = listener_b.local_addr().unwrap().port();

    let mut pairs = Vec::with_capacity(17);
    for _ in 0..17 {
        let cli = StdTcpStream::connect(("127.0.0.1", lport_b)).expect("connect cli_b");
        let srv = listener_b.accept().expect("accept srv_b").0;
        let port = cli.local_addr().unwrap().port();
        pairs.push((cli, srv, port));
    }

    let resolver_b = Arc::new(MacosSocketProcessResolver::with_self_pid_for_test(0));
    let warm = resolver_b
        .resolve_client_port(pairs[0].2, lport_b)
        .expect("warm first connection");
    assert_eq!(warm.pid, self_pid);

    std::thread::scope(|scope| {
        for (_, _, port) in &pairs[1..] {
            let resolver = Arc::clone(&resolver_b);
            let client_port = *port;
            scope.spawn(move || {
                let resolved = resolver
                    .resolve_client_port(client_port, lport_b)
                    .expect("resolve concurrent loopback socket");
                assert_eq!(resolved.pid, self_pid);
            });
        }
    });

    let metrics_b = resolver_b.metrics_snapshot();
    assert_eq!(metrics_b.lookups, 17);
    assert_eq!(metrics_b.ps_calls, 0);
    assert!(
        metrics_b.netstat_calls <= 2,
        "expected coalesced snapshot netstat_calls <= 2, got {}",
        metrics_b.netstat_calls
    );
    assert!(
        metrics_b.pid_cache_hits >= 14,
        "expected Tier-2 pid_cache_hits >= 14, got {}",
        metrics_b.pid_cache_hits
    );

    println!("STAGE11_RESOLVER_METRICS part_a={metrics_a:?} part_b={metrics_b:?}");
}

#[tokio::test]
async fn daemon_proxy_keep_alive_and_short_conn_benchmark() {
    let (origin_port, origin_task) = spawn_fast_http_origin().await;
    let home = temp_home("stage11-bench");
    let mut daemon = spawn_live_daemon(&home);

    let health = http_request(daemon.control, "GET", "/api/health", None, None).await;
    assert_eq!(health.status, 200);

    // 1. Keep-Alive benchmark: 4 条持久连接 x 50 请求 = 200 请求
    let ka_started = Instant::now();
    let mut ka_handles = Vec::with_capacity(4);
    for worker in 0..4 {
        let frontend_port = daemon.frontend;
        ka_handles.push(tokio::spawn(async move {
            let stream = TcpStream::connect(("127.0.0.1", frontend_port))
                .await
                .expect("connect frontend keep-alive");
            let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
                .await
                .expect("hyper h1 handshake");
            let conn_task = tokio::spawn(async move {
                let _ = conn.await;
            });

            let mut samples = Vec::with_capacity(50);
            for idx in 0..50 {
                let req = Request::builder()
                    .method(Method::GET)
                    .uri(format!("http://127.0.0.1:{origin_port}/ka/{worker}/{idx}"))
                    .header("host", format!("127.0.0.1:{origin_port}"))
                    .body(Empty::<Bytes>::new())
                    .unwrap();
                let t0 = Instant::now();
                let resp = sender.send_request(req).await.expect("send ka req");
                assert_eq!(resp.status(), 200);
                let body = resp.into_body().collect().await.unwrap().to_bytes();
                assert_eq!(body.as_ref(), b"ok");
                samples.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
            drop(sender);
            let _ = conn_task.await;
            samples
        }));
    }

    let mut ka_latencies = Vec::with_capacity(200);
    for h in ka_handles {
        ka_latencies.extend(h.await.unwrap());
    }
    let ka_elapsed = ka_started.elapsed().as_secs_f64();
    let ka_rps = 200.0 / ka_elapsed.max(0.0001);
    let ka_p50 = percentile_ms(&ka_latencies, 0.50);
    let ka_p95 = percentile_ms(&ka_latencies, 0.95);
    let ka_p99 = percentile_ms(&ka_latencies, 0.99);
    assert_eq!(ka_latencies.len(), 200);
    assert!(
        ka_p50 < 20.0,
        "Keep-Alive P50 latency regression: {ka_p50:.2}ms (expected < 20ms)"
    );

    // 2. Concurrent short connections: 8 workers x 20 fresh TCP connections = 160 requests
    let short_started = Instant::now();
    let mut short_handles = Vec::with_capacity(8);
    for worker in 0..8 {
        let frontend_port = daemon.frontend;
        short_handles.push(tokio::spawn(async move {
            let mut samples = Vec::with_capacity(20);
            let payload = format!(
                "GET http://127.0.0.1:{origin_port}/short/{worker} HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\nConnection: close\r\n\r\n"
            );
            for _ in 0..20 {
                let t0 = Instant::now();
                let mut sock = TcpStream::connect(("127.0.0.1", frontend_port))
                    .await
                    .expect("connect short");
                sock.write_all(payload.as_bytes()).await.unwrap();
                let mut buf = Vec::with_capacity(256);
                sock.read_to_end(&mut buf).await.unwrap();
                let text = String::from_utf8_lossy(&buf);
                assert!(
                    text.starts_with("HTTP/1.1 200"),
                    "short connection non-200: {text}"
                );
                samples.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
            samples
        }));
    }

    let mut short_latencies = Vec::with_capacity(160);
    for h in short_handles {
        short_latencies.extend(h.await.unwrap());
    }
    let short_elapsed = short_started.elapsed().as_secs_f64();
    let short_rps = 160.0 / short_elapsed.max(0.0001);
    let short_p50 = percentile_ms(&short_latencies, 0.50);
    let short_p95 = percentile_ms(&short_latencies, 0.95);
    let short_p99 = percentile_ms(&short_latencies, 0.99);
    assert_eq!(short_latencies.len(), 160);

    println!(
        "STAGE11_BENCH_REPORT keepalive_reqs=200 keepalive_rps={ka_rps:.1} keepalive_p50_ms={ka_p50:.2} keepalive_p95_ms={ka_p95:.2} keepalive_p99_ms={ka_p99:.2} short_reqs=160 short_rps={short_rps:.1} short_p50_ms={short_p50:.2} short_p95_ms={short_p95:.2} short_p99_ms={short_p99:.2}"
    );

    origin_task.abort();
    let shut = http_request(
        daemon.control,
        "POST",
        "/api/shutdown",
        Some(&daemon.token),
        None,
    )
    .await;
    assert_eq!(shut.status, 202);
    let exit_status = daemon.child.wait().unwrap();
    assert_eq!(exit_status.code(), Some(0));
    cleanup(&home);
}
