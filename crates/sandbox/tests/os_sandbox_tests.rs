use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ipnet::IpNet;
use qioqio_core::{CoreError, ExecRequest, SandboxProvider, SandboxSpec};
use qioqio_sandbox::os_sandbox::{LocalSandboxConfig, OsNetworkMode};
use qioqio_sandbox::LocalProcessProvider;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn spawn_local_http_server() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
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
    (port, hits)
}

#[tokio::test]
async fn os_sandbox_blocks_out_of_workspace_write_and_read() {
    let parent = TempDir::new().unwrap();
    let ws = parent.path().join("ws");
    let outside_dir = parent.path().join("outside");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();
    let outside_secret = outside_dir.join("secret.txt");
    let outside_write = outside_dir.join("pwn.txt");
    std::fs::write(&outside_secret, "TOP_SECRET_OUTSIDE_OS\n").unwrap();

    let provider = LocalProcessProvider::new();
    let handle = provider.provision(&SandboxSpec::local(&ws)).await.unwrap();

    let out_w = provider
        .exec(
            &handle,
            ExecRequest::new(
                "sh",
                vec![
                    "-c".to_owned(),
                    format!("echo pwn > {}", outside_write.display()),
                ],
            ),
        )
        .await
        .unwrap();
    assert_ne!(out_w.exit_code, 0, "outside write must fail physically");
    assert!(!outside_write.exists());

    let out_r = provider
        .exec(
            &handle,
            ExecRequest::new(
                "sh",
                vec!["-c".to_owned(), format!("cat {}", outside_secret.display())],
            ),
        )
        .await
        .unwrap();
    assert_ne!(out_r.exit_code, 0, "outside read must fail physically");
    assert!(!out_r.stdout.contains("TOP_SECRET_OUTSIDE_OS"));

    provider.teardown(&handle).await.unwrap();
}

#[tokio::test]
async fn os_sandbox_offline_blocks_socket_and_scoped_whitelist_enforces_proxy() {
    let ws = TempDir::new().unwrap();
    let (srv_port, hits) = spawn_local_http_server().await;

    // 1. Offline mode physically blocks socket creation/connection
    let offline_provider = LocalProcessProvider::new();
    let offline_handle = offline_provider
        .provision(&SandboxSpec::local(ws.path()))
        .await
        .unwrap();
    let py_sock = format!(
        "import socket; socket.create_connection(('127.0.0.1', {srv_port}), timeout=1)"
    );
    let offline_res = offline_provider
        .exec(
            &offline_handle,
            ExecRequest::new("python3", vec!["-c".to_owned(), py_sock]),
        )
        .await
        .unwrap();
    assert_ne!(offline_res.exit_code, 0, "offline sandbox must block socket connect");
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    offline_provider.teardown(&offline_handle).await.unwrap();

    // 2. ScopedWhitelist allows whitelisted 127.0.0.1/32 via proxy and returns 403 for disallowed CIDR/domain
    let cidr: IpNet = "127.0.0.1/32".parse().unwrap();
    let whitelist_provider = LocalProcessProvider::new().with_sandbox_config(LocalSandboxConfig {
        fail_closed: true,
        network_mode: OsNetworkMode::ScopedWhitelist {
            allowed_domains: vec!["target.local".to_owned()],
            allowed_cidrs: vec![cidr],
        },
        force_unsupported_for_test: false,
        deny_write_only: false,
    });
    let mut spec = SandboxSpec::local(ws.path());
    spec.network_allowed = true;
    let wl_handle = whitelist_provider.provision(&spec).await.unwrap();

    let py_allow = format!(
        "import urllib.request; print(urllib.request.urlopen('http://127.0.0.1:{srv_port}/').read().decode())"
    );
    let ok = whitelist_provider
        .exec(&wl_handle, ExecRequest::new("python3", vec!["-c".to_owned(), py_allow]))
        .await
        .unwrap();
    assert_eq!(ok.exit_code, 0, "whitelisted proxy fetch failed: {}", ok.stderr);
    assert!(ok.stdout.contains("OK"));
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let py_deny = "import urllib.request, urllib.error\ntry:\n  urllib.request.urlopen('http://disallowed.invalid/')\nexcept urllib.error.HTTPError as e:\n  print(e.code)\n";
    let deny = whitelist_provider
        .exec(&wl_handle, ExecRequest::new("python3", vec!["-c".to_owned(), py_deny.to_owned()]))
        .await
        .unwrap();
    assert_eq!(deny.exit_code, 0, "stderr={}", deny.stderr);
    assert!(deny.stdout.contains("403"), "expected 403 from proxy, got {}", deny.stdout);
    whitelist_provider.teardown(&wl_handle).await.unwrap();
}

#[tokio::test]
async fn os_sandbox_fail_closed_refuses_when_unsupported() {
    let ws = TempDir::new().unwrap();
    let provider = LocalProcessProvider::new().with_sandbox_config(LocalSandboxConfig {
        fail_closed: true,
        network_mode: OsNetworkMode::Offline,
        force_unsupported_for_test: true,
        deny_write_only: false,
    });
    let err = provider.provision(&SandboxSpec::local(ws.path())).await.unwrap_err();
    assert!(matches!(err, CoreError::SafetyViolation(_)), "expected SafetyViolation, got {err:?}");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn os_sandbox_linux_bwrap_masks_workspace_dotenv_with_dev_null() {
    let ws = TempDir::new().unwrap();
    std::fs::write(ws.path().join(".env"), "API_KEY=SUPER_SECRET_BWRAP_1234\n").unwrap();
    let provider = LocalProcessProvider::new();
    let mut spec = SandboxSpec::local(ws.path());
    spec.denied_paths = vec![".env".into()];
    let handle = provider.provision(&spec).await.unwrap();

    let out = provider
        .exec(&handle, ExecRequest::new("cat", vec![".env".to_owned()]))
        .await
        .unwrap();
    assert!(!out.stdout.contains("SUPER_SECRET_BWRAP_1234"));
    provider.teardown(&handle).await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn guard_mode_keeps_toolchain_home_readable() {
    // Regression lock for the field report: cargo (rustup shim) must be able to read
    // `$HOME/.rustup/settings.toml` under the denylist-only `guard` posture, even when
    // RUSTUP_HOME is unset (Arch-style shim layout at /usr/lib/rustup/bin). Reads stay
    // open everywhere; only the narrow deny-write blacklist is re-bound read-only.
    let ws = TempDir::new().unwrap();
    let provider = LocalProcessProvider::new().with_sandbox_config(LocalSandboxConfig {
        fail_closed: false,
        network_mode: OsNetworkMode::Unrestricted,
        force_unsupported_for_test: false,
        deny_write_only: true,
    });
    let mut spec = SandboxSpec::local(ws.path());
    // Mirror the m06 wiring: the profile env_allowlist transparently passes HOME, and
    // the OS deny list is the guard write-only blacklist.
    spec.env_allowlist = vec!["PATH".to_owned(), "HOME".to_owned()];
    spec.denied_paths = qioqio_sandbox::guard_deny_write_paths(
        &std::path::PathBuf::from(
            std::env::var("HOME").unwrap_or_else(|_| "/root".to_owned()),
        ),
        ws.path(),
    );
    let handle = provider.provision(&spec).await.unwrap();

    let out = provider
        .exec(
            &handle,
            ExecRequest::new(
                "sh",
                vec!["-c".to_owned(), "cat $HOME/.rustup/settings.toml".to_owned()],
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        out.exit_code, 0,
        "guard must keep $HOME/.rustup/settings.toml readable: {}",
        out.stderr
    );

    // ...and an ordinary write outside the deny-write list goes through (zero false
    // positives), while a deny-write target stays blocked.
    let ok = provider
        .exec(
            &handle,
            ExecRequest::new(
                "sh",
                vec!["-c".to_owned(), "echo hi > $HOME/.bun-custom-cache-probe".to_owned()],
            ),
        )
        .await
        .unwrap();
    assert_eq!(ok.exit_code, 0, "undeclared cache writes stay allowed: {}", ok.stderr);
    let _ = std::fs::remove_file(std::env::var("HOME").unwrap().to_owned() + "/.bun-custom-cache-probe");

    let blocked = provider
        .exec(
            &handle,
            ExecRequest::new(
                "sh",
                vec!["-c".to_owned(), "echo pwn >> $HOME/.bashrc && tail -1 $HOME/.bashrc".to_owned()],
            ),
        )
        .await
        .unwrap();
    assert_ne!(
        blocked.exit_code, 0,
        "deny-write blacklist (.bashrc) must stay OS-enforced"
    );

    provider.teardown(&handle).await.unwrap();
}
