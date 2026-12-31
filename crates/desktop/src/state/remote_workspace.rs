//! Desktop Remote-SSH Workspace pool (`RemoteHostClient`) and embedded Mobile/Browser
//! Remote Hub control handle (`RemoteHubServer` / `RemoteHubState`).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use qioqio_daemon::{
    PairChallengeView, PairedDeviceView, RelayConnectionStatus, RelayHostHandle, RemoteDirEntry,
    RemoteGitStatus, RemoteHostClient, RemoteHubState, RemoteOsKind, RemoteServerInfo,
};

use crate::infra::git::{WorkspaceGitSnapshot, parse_unified_diff};
use crate::state::remote_bridge::DesktopRemoteBridge;

/// Connection lifecycle of a persistent `qioqio-remote-server` host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteHostStatus {
    Disconnected,
    Connecting,
    Connected {
        info: RemoteServerInfo,
        rtt_ms: u64,
    },
    Error(String),
}

/// Interactive state for the GPUI "Open Remote Folder via SSH" modal.
#[derive(Clone, Debug)]
pub struct RemoteSshModalState {
    pub open: bool,
    pub host_spec: String,
    pub current_path: String,
    pub remote_binary: String,
    pub use_local_llm_tunnel: bool,
    pub accept_new_host_key: bool,
    pub remote_os: Option<RemoteOsKind>,
    pub loading: bool,
    pub error: Option<String>,
    pub entries: Vec<RemoteDirEntry>,
    /// Incremented whenever backend updates `current_path` so the modal path input syncs once.
    pub path_sync_rev: u64,
    /// Cached `~/.ssh/config` host entries populated on open/refresh to avoid per-frame disk I/O.
    pub cached_ssh_hosts: Option<Vec<crate::infra::ssh_config::SshConfigHostEntry>>,
}

impl RemoteSshModalState {
    /// Reloads `~/.ssh/config` hosts into the modal cache on demand.
    pub fn refresh_cached_ssh_hosts(&mut self) -> Vec<crate::infra::ssh_config::SshConfigHostEntry> {
        let hosts = crate::infra::ssh_config::discover_ssh_config_hosts();
        self.cached_ssh_hosts = Some(hosts.clone());
        hosts
    }
}

impl Default for RemoteSshModalState {
    fn default() -> Self {
        Self {
            open: false,
            host_spec: String::new(),
            current_path: String::new(),
            remote_binary: String::new(),
            // Default ON: borrow the local loopback Gateway over SSH Mux v2 without writing
            // any API keys or OAuth tokens onto the remote host.
            use_local_llm_tunnel: true,
            accept_new_host_key: false,
            remote_os: None,
            loading: false,
            error: None,
            entries: Vec::new(),
            path_sync_rev: 0,
            cached_ssh_hosts: None,
        }
    }
}

/// Live handle to an optional Desktop-hosted Mobile/Browser [`RemoteHubServer`] + optional
/// outbound E2EE [`RelayHostHandle`] and [`DesktopRemoteBridge`].
#[derive(Clone)]
pub struct DesktopRemoteHubHandle {
    pub listen_addr: SocketAddr,
    pub state: Arc<RemoteHubState>,
    pub bridge: Arc<DesktopRemoteBridge>,
    pub relay_handle: Option<Arc<RelayHostHandle>>,
    pub relay_status: RelayConnectionStatus,
}

/// Detects the host's primary non-loopback LAN IPv4 address using the OS routing table
/// (no external network packets are sent).
#[must_use]
pub fn detect_lan_ipv4() -> Option<std::net::Ipv4Addr> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

impl DesktopRemoteHubHandle {
    #[must_use]
    pub fn is_lan_exposed(&self) -> bool {
        self.listen_addr.ip().is_unspecified() || !self.listen_addr.ip().is_loopback()
    }

    #[must_use]
    pub fn base_http_url(&self) -> String {
        if self.listen_addr.ip().is_unspecified() {
            let host_ip = detect_lan_ipv4()
                .map(|ip| ip.to_string())
                .unwrap_or_else(|| "127.0.0.1".to_owned());
            return format!("http://{host_ip}:{}", self.listen_addr.port());
        }
        format!("http://{}", self.listen_addr)
    }

    /// Returns the public Relay pairing URL (with `#fragment` bootstrap secret) when an E2EE Relay
    /// is attached, otherwise returns the local/LAN `#p=` pairing link.
    #[must_use]
    pub fn pairing_url_for(&self, pair_id: &str) -> String {
        if let Some(ref relay) = self.relay_handle
            && let Some(bs) = self.state.pairing.challenge_bootstrap_secret(pair_id)
            && let Ok(url) = relay.config.build_qr_pairing_url(pair_id, &bs)
        {
            return url;
        }
        format!("{}/#p={pair_id}", self.base_http_url())
    }

    #[must_use]
    pub fn pending_pairings(&self) -> Vec<PairChallengeView> {
        self.state.pairing.list_pending_pairings()
    }

    #[must_use]
    pub fn paired_devices(&self) -> Vec<PairedDeviceView> {
        self.state.pairing.list_devices()
    }
}

/// Pool of connected SSH remote hosts cached inside `DesktopStore`.
#[derive(Default)]
pub struct RemoteWorkspacePool {
    pub clients: HashMap<String, Arc<RemoteHostClient>>,
    pub statuses: HashMap<String, RemoteHostStatus>,
}

/// Converts remote `GitStatus` + unified `GitDiff` RPC responses into Desktop's native
/// [`WorkspaceGitSnapshot`] so the GPUI `DiffPanel` renders remote diffs natively.
#[must_use]
pub fn remote_git_to_snapshot(status: &RemoteGitStatus, diff_text: &str) -> WorkspaceGitSnapshot {
    let files = parse_unified_diff(diff_text);
    let total_added: usize = files.iter().map(|f| f.added).sum();
    let total_removed: usize = files.iter().map(|f| f.removed).sum();
    WorkspaceGitSnapshot {
        is_git_repo: status.is_git_repo,
        branch: status
            .branch
            .clone()
            .unwrap_or_else(|| "main".to_owned()),
        files,
        total_added,
        total_removed,
    }
}

/// Computes the parent directory of an opaque remote path using the remote host's OS conventions
/// (supporting Unix `/` and Windows drive roots `C:\` -> `\`).
#[must_use]
pub fn parent_remote_path(current: &str, os: Option<RemoteOsKind>) -> String {
    let trimmed = current.trim();
    if trimmed.is_empty() || trimmed == "~" {
        return match os {
            Some(RemoteOsKind::Windows) => "\\".to_owned(),
            _ => "/".to_owned(),
        };
    }
    let is_windows = matches!(os, Some(RemoteOsKind::Windows))
        || (trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':');
    if is_windows {
        let stripped = trimmed.trim_end_matches(['\\', '/']);
        if stripped.is_empty() || stripped.ends_with(':') {
            return "\\".to_owned();
        }
        match stripped.rfind(['\\', '/']) {
            Some(idx) => {
                let prefix = &stripped[..idx];
                if prefix.ends_with(':') {
                    format!("{prefix}\\")
                } else if prefix.is_empty() {
                    "\\".to_owned()
                } else {
                    prefix.to_owned()
                }
            }
            None => "\\".to_owned(),
        }
    } else {
        let stripped = trimmed.trim_end_matches('/');
        if stripped.is_empty() {
            return "/".to_owned();
        }
        match stripped.rfind('/') {
            Some(0) | None => "/".to_owned(),
            Some(idx) => stripped[..idx].to_owned(),
        }
    }
}

/// Derives a concise display name from an opaque remote directory path.
#[must_use]
pub fn remote_project_display_name(remote_path: &str, host_spec: &str) -> String {
    let trimmed = remote_path.trim().trim_end_matches(['/', '\\']);
    let leaf = trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty() && !s.ends_with(':'));
    match leaf {
        Some(name) => name.to_owned(),
        None => host_spec.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_remote_path_handles_unix_and_windows_roots() {
        assert_eq!(parent_remote_path("/home/dev/repo", Some(RemoteOsKind::Linux)), "/home/dev");
        assert_eq!(parent_remote_path("/home", Some(RemoteOsKind::Linux)), "/");
        assert_eq!(parent_remote_path("/", Some(RemoteOsKind::Linux)), "/");

        assert_eq!(
            parent_remote_path(r"C:\Users\dev\repo", Some(RemoteOsKind::Windows)),
            r"C:\Users\dev"
        );
        assert_eq!(
            parent_remote_path(r"C:\Users", Some(RemoteOsKind::Windows)),
            r"C:\"
        );
        assert_eq!(
            parent_remote_path(r"C:\", Some(RemoteOsKind::Windows)),
            r"\"
        );
    }

    #[test]
    fn remote_git_to_snapshot_populates_native_diff_files() {
        let status = RemoteGitStatus {
            is_git_repo: true,
            branch: Some("feat/remote-ssh".to_owned()),
            ..RemoteGitStatus::default()
        };
        let diff = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,2 +1,3 @@
 fn a() {}
-fn old() {}
+fn new_one() {}
+fn extra() {}
";
        let snap = remote_git_to_snapshot(&status, diff);
        assert!(snap.is_git_repo);
        assert_eq!(snap.branch, "feat/remote-ssh");
        assert_eq!(snap.files.len(), 1);
        assert_eq!(snap.files[0].path, "src/lib.rs");
        assert_eq!(snap.total_added, 2);
        assert_eq!(snap.total_removed, 1);
    }
}
