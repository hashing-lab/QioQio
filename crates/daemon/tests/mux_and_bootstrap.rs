use std::time::Duration;

use qioqio_daemon::{
    MUX_BINARY_PROBE, MUX_MAX_BANNER_BYTES, MuxChannelKind, MuxConnection, MuxOpenMetadata,
    MuxRole, RemoteArch, RemoteHostClient, RemoteInstallStrategy, RemoteOsKind, RemotePath,
    RemoteTargetTriple, SshBootstrapConfig, SshHostSpec, build_proxy_launch_command,
    build_stdin_install_command, encode_powershell_command, install_remote_server_via_stdin,
    parse_probe_output, probe_remote_host, read_mux_preamble, remote_server_cache_dir, sha256_hex,
    write_mux_preamble,
};
use tokio::io::AsyncWriteExt;

#[tokio::test]
async fn mux_skips_motd_banner_and_validates_binary_probe() {
    let (mut server_io, mut client_io) = tokio::io::duplex(4096);
    let nonce = "a1b2c3d4e5f60718";

    let writer = tokio::spawn(async move {
        server_io
            .write_all(b"Welcome to Ubuntu 24.04 LTS\n(conda base activated)\n")
            .await
            .unwrap();
        write_mux_preamble(&mut server_io, nonce).await.unwrap();
    });

    let banner = read_mux_preamble(&mut client_io, nonce, MUX_MAX_BANNER_BYTES)
        .await
        .expect("sentinel and binary probe should succeed");
    writer.await.unwrap();

    assert!(banner.contains("Welcome to Ubuntu"));
    assert!(banner.contains("conda base"));
}

#[tokio::test]
async fn mux_detects_corrupted_crlf_binary_probe() {
    let (mut server_io, mut client_io) = tokio::io::duplex(4096);
    let nonce = "deadbeef12345678";

    let writer = tokio::spawn(async move {
        let mut bad = Vec::new();
        bad.extend_from_slice(b"\x00QIOQIO_MUX_V2 ");
        bad.extend_from_slice(nonce.as_bytes());
        bad.push(b'\n');
        // Simulate CRLF mangling of MUX_BINARY_PROBE[1] (0x0A -> 0x0D 0x0A)
        let mut mangled = MUX_BINARY_PROBE;
        mangled[1] = 0x0D;
        bad.extend_from_slice(&mangled);
        server_io.write_all(&bad).await.unwrap();
        server_io.flush().await.unwrap();
    });

    let err = read_mux_preamble(&mut client_io, nonce, MUX_MAX_BANNER_BYTES)
        .await
        .expect_err("corrupted binary probe must fail closed");
    writer.await.unwrap();

    let msg = err.to_string();
    assert!(
        msg.contains("corrupted binary probe"),
        "unexpected error: {msg}"
    );
}

#[tokio::test]
async fn mux_windowed_flow_control_and_priority_ping_under_heavy_stream() {
    let (client_io, server_io) = tokio::io::duplex(128 * 1024);
    let (c_rd, c_wr) = tokio::io::split(client_io);
    let (s_rd, s_wr) = tokio::io::split(server_io);

    let (client_mux, _client_in) = MuxConnection::start(MuxRole::Client, c_rd, c_wr);
    let (_server_mux, mut server_in) = MuxConnection::start(MuxRole::Server, s_rd, s_wr);

    // Server echoes back total byte count per stream once peer half-closes.
    let server_task = tokio::spawn(async move {
        while let Some(mut stream) = server_in.accept().await {
            tokio::spawn(async move {
                let mut total = 0usize;
                while let Ok(Some(chunk)) = stream.recv_chunk().await {
                    total += chunk.len();
                }
                let _ = stream.write_all(format!("{total}").as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    // Send 600 KiB (> 2x 256 KiB per-stream window) to exercise WindowUpdate replenishment.
    let payload_len = 600 * 1024;
    let payload = vec![0x5Au8; payload_len];
    let mut heavy = client_mux
        .open_stream(MuxChannelKind::Pty, MuxOpenMetadata::default())
        .await
        .unwrap();

    let heavy_task = tokio::spawn(async move {
        heavy.write_all(&payload).await.unwrap();
        heavy.shutdown().await.unwrap();
        let mut resp = Vec::new();
        while let Some(chunk) = heavy.recv_chunk().await.unwrap() {
            resp.extend_from_slice(&chunk);
        }
        String::from_utf8(resp).unwrap()
    });

    // Concurrently send control ping and a second small stream while heavy stream is active.
    let rtt = client_mux
        .ping(Duration::from_secs(3))
        .await
        .expect("priority ping must not stall behind heavy data stream");
    assert!(rtt < Duration::from_secs(2));

    let mut small = client_mux
        .open_stream(MuxChannelKind::Control, MuxOpenMetadata::default())
        .await
        .unwrap();
    small.write_all(b"hello-control").await.unwrap();
    small.shutdown().await.unwrap();
    let small_reply = small.recv_chunk().await.unwrap().unwrap();
    assert_eq!(small_reply, b"13");

    let heavy_reply = heavy_task.await.unwrap();
    assert_eq!(heavy_reply, payload_len.to_string());

    client_mux.close();
    let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;
}

#[test]
fn probe_parsing_and_commands_cover_linux_macos_and_windows() {
    let linux = parse_probe_output(
        "QIOQIO_PROBE_UNIX|Linux|x86_64|/home/dev|/home/dev/.qioqio/server|\n",
    )
    .unwrap();
    assert_eq!(
        linux.target,
        RemoteTargetTriple {
            os: RemoteOsKind::Linux,
            arch: RemoteArch::X86_64
        }
    );
    assert_eq!(linux.target.triple_str(), "x86_64-unknown-linux-musl");
    assert!(linux.needs_install("0.8.0", 2));

    let macos = parse_probe_output(
        "MOTD banner\nQIOQIO_PROBE_UNIX|Darwin|arm64|/Users/alice|/Users/alice/.qioqio/server|/Users/alice/.qioqio/server/current/qioqio-remote-server\n",
    )
    .unwrap();
    assert_eq!(macos.target.triple_str(), "aarch64-apple-darwin");
    assert_eq!(
        macos.existing_binary,
        Some(RemotePath::from(
            "/Users/alice/.qioqio/server/current/qioqio-remote-server"
        ))
    );

    let win = parse_probe_output(
        "QIOQIO_PROBE_WIN|AMD64|C:\\Users\\bob|C:\\Users\\bob\\AppData\\Local\\qioqio\\server|\r\n",
    )
    .unwrap();
    assert_eq!(win.target.triple_str(), "x86_64-pc-windows-msvc");
    assert_eq!(win.target.binary_filename(), "qioqio-remote-server.exe");
    assert_eq!(win.target.archive_filename("0.8.0"), "qioqio-remote-server-v0.8.0-x86_64-pc-windows-msvc.zip");

    let encoded = encode_powershell_command("Write-Output 'ok'");
    assert!(!encoded.is_empty());
    assert!(!encoded.contains(' '));

    let sha = sha256_hex(b"demo-payload");
    let unix_install = build_stdin_install_command(RemoteOsKind::Linux, "0.8.0", &sha, true).unwrap();
    assert!(unix_install.starts_with("sh -c "));
    let win_install = build_stdin_install_command(RemoteOsKind::Windows, "0.8.0", &sha, true).unwrap();
    assert!(win_install.contains("-EncodedCommand"));

    let win_proxy = build_proxy_launch_command(
        RemoteOsKind::Windows,
        r"C:\Users\bob\AppData\Local\qioqio\server\v0.8.0\qioqio-remote-server.exe",
        "default",
        "nonce123",
    )
    .unwrap();
    assert!(win_proxy.starts_with('"'));
    assert!(!win_proxy.contains("powershell"));
}

#[cfg(unix)]
#[tokio::test]
async fn ssh_bootstrap_fake_ssh_proves_windows_probe_and_stdin_upload() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let fake_ssh = dir.path().join("fake-ssh.sh");
    let uploaded_dump = dir.path().join("uploaded.bin");

    // Fake SSH script simulating a Windows OpenSSH target:
    // - rejects `sh -s` (just like Windows cmd.exe),
    // - answers PowerShell `-EncodedCommand` probe with `QIOQIO_PROBE_WIN|AMD64|...`,
    // - captures stdin upload payload and reports `QIOQIO_INSTALL_OK|...`.
    let script = format!(
        "#!/bin/sh\n\
         LAST=\"\"\n\
         for arg in \"$@\"; do LAST=\"$arg\"; done\n\
         case \"$LAST\" in\n\
           'sh -s')\n\
             echo \"'sh' is not recognized as an internal or external command\" >&2\n\
             exit 1\n\
             ;;\n\
           *'-EncodedCommand'*)\n\
             if [ -t 0 ]; then\n\
               echo 'QIOQIO_PROBE_WIN|AMD64|C:\\Users\\winuser|C:\\Users\\winuser\\AppData\\Local\\qioqio\\server|'\n\
               exit 0\n\
             fi\n\
             cat > '{}'\n\
             if [ -s '{}' ]; then\n\
               echo 'QIOQIO_INSTALL_OK|C:\\Users\\winuser\\AppData\\Local\\qioqio\\server\\v0.8.0\\qioqio-remote-server.exe'\n\
             else\n\
               echo 'QIOQIO_PROBE_WIN|AMD64|C:\\Users\\winuser|C:\\Users\\winuser\\AppData\\Local\\qioqio\\server|'\n\
             fi\n\
             exit 0\n\
             ;;\n\
         esac\n\
         exit 1\n",
        uploaded_dump.display(),
        uploaded_dump.display()
    );
    std::fs::write(&fake_ssh, script).unwrap();
    std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();

    let host = SshHostSpec::parse("winuser@win-dev:2222").unwrap();
    let cfg = SshBootstrapConfig {
        ssh_binary: fake_ssh,
        ..SshBootstrapConfig::default()
    };

    let probe = probe_remote_host(&host, &cfg)
        .await
        .expect("Windows fallback probe should succeed when sh fails");
    assert_eq!(probe.target.os, RemoteOsKind::Windows);
    assert_eq!(probe.target.arch, RemoteArch::X86_64);

    let artifact = b"FAKE_REMOTE_SERVER_ZIP_BYTES_123456";
    let digest = sha256_hex(artifact);
    let installed_path = install_remote_server_via_stdin(
        &host,
        &cfg,
        RemoteOsKind::Windows,
        artifact,
        &digest,
        true,
    )
    .await
    .expect("stdin upload should succeed");
    assert!(installed_path.as_str().ends_with("qioqio-remote-server.exe"));
    assert_eq!(std::fs::read(&uploaded_dump).unwrap(), artifact);

    // Tampered digest must fail BEFORE touching SSH.
    let bad = install_remote_server_via_stdin(
        &host,
        &cfg,
        RemoteOsKind::Windows,
        artifact,
        "0000000000000000000000000000000000000000000000000000000000000000",
        true,
    )
    .await;
    assert!(bad.is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn connect_or_bootstrap_auto_installs_and_surfaces_proxy_stderr() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let fake_ssh = dir.path().join("fake-ssh-glibc.sh");
    let uploaded_dump = dir.path().join("uploaded-linux.bin");

    let script = format!(
        "#!/bin/sh\n\
         LAST=\"\"\n\
         for arg in \"$@\"; do LAST=\"$arg\"; done\n\
         case \"$LAST\" in\n\
           'sh -s')\n\
             echo 'QIOQIO_PROBE_UNIX|Linux|x86_64|/home/dev|/home/dev/.qioqio/server|'\n\
             exit 0\n\
             ;;\n\
           'sh -c '*)\n\
             cat > '{}'\n\
             echo 'QIOQIO_INSTALL_OK|/home/dev/.qioqio/server/v0.8.0/qioqio-remote-server'\n\
             exit 0\n\
             ;;\n\
           *' proxy --instance '*)\n\
             echo \"/home/dev/.qioqio/server/v0.8.0/qioqio-remote-server: /lib/x86_64-linux-gnu/libc.so.6: version 'GLIBC_2.39' not found\" >&2\n\
             exit 127\n\
             ;;\n\
         esac\n\
         exit 1\n",
        uploaded_dump.display()
    );
    std::fs::write(&fake_ssh, script).unwrap();
    std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();

    let host = SshHostSpec::parse("dev@linux-box").unwrap();
    let cfg = SshBootstrapConfig {
        ssh_binary: fake_ssh,
        ..SshBootstrapConfig::default()
    };

    let bytes = b"ELF_FAKE_REMOTE_SERVER_PAYLOAD".to_vec();
    let sha = sha256_hex(&bytes);
    let err = match RemoteHostClient::connect_or_bootstrap(
        &host,
        &cfg,
        &RemoteInstallStrategy::PushLocalArtifact {
            bytes: bytes.clone(),
            sha256: sha,
            is_archive: false,
        },
    )
    .await
    {
        Ok(_) => panic!("proxy exit 127 must fail"),
        Err(e) => e,
    };

    assert_eq!(std::fs::read(&uploaded_dump).unwrap(), bytes);
    let msg = err.to_string();
    assert!(
        msg.contains("GLIBC_2.39"),
        "expected remote stderr GLIBC error to be surfaced, got: {msg}"
    );
    assert!(
        remote_server_cache_dir("v0.8.0")
            .ends_with(std::path::Path::new("cache/remote-server/v0.8.0"))
    );
}
