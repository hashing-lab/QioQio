//! Headless cross-platform persistent remote server (`serve`) and SSH stdio bridge (`proxy`)
//! for `qioqio-desktop` and `qioqio-cli` across Linux, macOS, and Windows.

pub mod proxy;
pub mod pty;
pub mod server;
pub mod session_artifacts;
pub mod session_host;
pub mod workspace;

use qioqio_daemon::{
    PROTOCOL_VERSION, REMOTE_PROTOCOL_VERSION, RemoteArch, RemoteOsKind, RemotePath,
    RemoteServerInfo, RemoteTargetTriple,
};

/// Collects machine-readable identity for `qioqio-remote-server info --json` and `HostInfo`.
#[must_use]
pub fn collect_server_info(instance_id: &str, uptime_secs: u64) -> RemoteServerInfo {
    let target = RemoteTargetTriple::current();
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| {
            if cfg!(windows) {
                "C:\\".to_owned()
            } else {
                "/".to_owned()
            }
        });
    let hostname = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "unknown-host".to_owned());
    let binary_path = std::env::current_exe()
        .ok()
        .map(|p| p.display().to_string());

    RemoteServerInfo {
        server_version: env!("CARGO_PKG_VERSION").to_owned(),
        protocol_version: REMOTE_PROTOCOL_VERSION,
        harness_protocol_version: PROTOCOL_VERSION,
        os: RemoteOsKind::current(),
        arch: RemoteArch::current(),
        target_triple: target.triple_str().to_owned(),
        hostname,
        home_dir: RemotePath::from(home),
        default_shell: workspace::detect_default_shell(),
        path_sep: RemoteOsKind::current().path_sep().to_owned(),
        pid: std::process::id(),
        instance_id: instance_id.to_owned(),
        uptime_secs,
        binary_path,
    }
}
