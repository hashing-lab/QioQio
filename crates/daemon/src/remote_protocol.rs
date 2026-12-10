//! Cross-platform Remote Server domain types, target triples, manifest verification,
//! and Control / Workspace / PTY RPC protocol definitions (Mux v2).

use std::fmt;

use qioqio_core::SessionStatus;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{DaemonError, DaemonResult};
use crate::protocol::OutboundRedactor;

/// Wire protocol version for the multiplexed Remote Server (`qioqio-remote-server`) control plane.
pub const REMOTE_PROTOCOL_VERSION: u32 = 2;

/// Logical channel kind carried inside a [`crate::mux::MuxConnection`] `Open` frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum MuxChannelKind {
    Control = 1,
    Session = 2,
    Workspace = 3,
    Pty = 4,
    LlmTunnel = 5,
}

impl MuxChannelKind {
    #[must_use]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::Control),
            2 => Some(Self::Session),
            3 => Some(Self::Workspace),
            4 => Some(Self::Pty),
            5 => Some(Self::LlmTunnel),
            _ => None,
        }
    }
}

/// Optional JSON metadata attached to a [`MuxChannelKind`] stream open handshake.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MuxOpenMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<RemotePath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pty: Option<PtyOpenRequest>,
}

/// Operating system family of a remote SSH host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteOsKind {
    Linux,
    MacOs,
    Windows,
}

impl RemoteOsKind {
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else {
            Self::Linux
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::MacOs => "macos",
            Self::Windows => "windows",
        }
    }

    #[must_use]
    pub const fn path_sep(self) -> &'static str {
        match self {
            Self::Windows => "\\",
            Self::Linux | Self::MacOs => "/",
        }
    }

    #[must_use]
    pub const fn binary_filename(self) -> &'static str {
        match self {
            Self::Windows => "qioqio-remote-server.exe",
            Self::Linux | Self::MacOs => "qioqio-remote-server",
        }
    }

    #[must_use]
    pub const fn archive_ext(self) -> &'static str {
        match self {
            Self::Windows => "zip",
            Self::Linux | Self::MacOs => "tar.gz",
        }
    }

    #[must_use]
    pub fn parse_os(raw: &str) -> Option<Self> {
        let norm = raw.trim().to_ascii_lowercase();
        match norm.as_str() {
            "linux" => Some(Self::Linux),
            "darwin" | "macos" | "osx" => Some(Self::MacOs),
            "windows" | "windows_nt" | "win32" | "win64" => Some(Self::Windows),
            _ if norm.starts_with("mingw") || norm.starts_with("msys") || norm.starts_with("cygwin") => {
                Some(Self::Windows)
            }
            _ => None,
        }
    }
}

/// CPU architecture of a remote SSH host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteArch {
    X86_64,
    Aarch64,
}

impl RemoteArch {
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(target_arch = "aarch64") {
            Self::Aarch64
        } else {
            Self::X86_64
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
        }
    }

    #[must_use]
    pub fn parse_arch(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "x86_64" | "amd64" | "x64" => Some(Self::X86_64),
            "aarch64" | "arm64" => Some(Self::Aarch64),
            _ => None,
        }
    }
}

/// Canonical `(os, arch)` pair mapped to QioQio's 6 cross-platform remote server artifacts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RemoteTargetTriple {
    pub os: RemoteOsKind,
    pub arch: RemoteArch,
}

impl RemoteTargetTriple {
    #[must_use]
    pub const fn current() -> Self {
        Self {
            os: RemoteOsKind::current(),
            arch: RemoteArch::current(),
        }
    }

    #[must_use]
    pub const fn triple_str(self) -> &'static str {
        match (self.os, self.arch) {
            (RemoteOsKind::Linux, RemoteArch::X86_64) => "x86_64-unknown-linux-musl",
            (RemoteOsKind::Linux, RemoteArch::Aarch64) => "aarch64-unknown-linux-musl",
            (RemoteOsKind::MacOs, RemoteArch::Aarch64) => "aarch64-apple-darwin",
            (RemoteOsKind::MacOs, RemoteArch::X86_64) => "x86_64-apple-darwin",
            (RemoteOsKind::Windows, RemoteArch::X86_64) => "x86_64-pc-windows-msvc",
            (RemoteOsKind::Windows, RemoteArch::Aarch64) => "aarch64-pc-windows-msvc",
        }
    }

    #[must_use]
    pub fn archive_filename(self, version: &str) -> String {
        format!(
            "qioqio-remote-server-v{}-{}.{}",
            version.trim_start_matches('v'),
            self.triple_str(),
            self.os.archive_ext()
        )
    }

    #[must_use]
    pub const fn binary_filename(self) -> &'static str {
        self.os.binary_filename()
    }
}

impl fmt::Display for RemoteTargetTriple {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.triple_str())
    }
}

/// Opaque filesystem path interpreted strictly using the remote host's OS rules.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RemotePath(pub String);

impl RemotePath {
    #[must_use]
    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl From<String> for RemotePath {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for RemotePath {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// Machine-readable build & runtime identity reported by `qioqio-remote-server info --json`
/// and `RemoteControlRequest::HostInfo`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteServerInfo {
    pub server_version: String,
    pub protocol_version: u32,
    pub harness_protocol_version: u32,
    pub os: RemoteOsKind,
    pub arch: RemoteArch,
    pub target_triple: String,
    pub hostname: String,
    pub home_dir: RemotePath,
    pub default_shell: String,
    pub path_sep: String,
    pub pid: u32,
    pub instance_id: String,
    pub uptime_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
}

/// Directory entry returned by `RemoteControlRequest::ListDir`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteDirEntry {
    pub name: String,
    pub path: RemotePath,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size_bytes: u64,
}

/// Single file entry in `RemoteGitStatus`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteGitFileEntry {
    pub path: String,
    pub status: String,
}

/// Structured Git workspace summary computed directly on the remote host.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteGitStatus {
    pub is_git_repo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    #[serde(default)]
    pub staged: Vec<RemoteGitFileEntry>,
    #[serde(default)]
    pub unstaged: Vec<RemoteGitFileEntry>,
    #[serde(default)]
    pub untracked: Vec<String>,
}

/// Hosted session descriptor managed by `qioqio-remote-server`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSessionSummary {
    pub session_id: String,
    pub workdir: RemotePath,
    pub status: SessionStatus,
    pub head_seq: u64,
    pub attached_clients: usize,
    pub pending_hitl_count: usize,
}

/// Initial parameters for opening a remote PTY (`MuxChannelKind::Pty`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtyOpenRequest {
    pub cwd: RemotePath,
    pub cols: u16,
    pub rows: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
}

/// Framed messages exchanged over a `MuxChannelKind::Pty` logical stream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PtyFrame {
    Input { data_b64: String },
    Resize { cols: u16, rows: u16 },
    Output { data_b64: String },
    Exit { code: Option<i32> },
    Error { message: String },
}

/// Request sent by client over `MuxChannelKind::Control` or `MuxChannelKind::Workspace`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RemoteControlRequest {
    HostInfo,
    ListDir {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<RemotePath>,
        #[serde(default)]
        include_hidden: bool,
    },
    ReadFileRange {
        path: RemotePath,
        #[serde(default)]
        offset: u64,
        #[serde(default = "default_read_max_bytes")]
        max_bytes: usize,
    },
    GitStatus {
        workdir: RemotePath,
    },
    GitDiff {
        workdir: RemotePath,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default)]
        staged: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_bytes: Option<usize>,
    },
    ListSessions,
    OpenSession {
        workdir: RemotePath,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    Ping {
        ts_ms: u64,
    },
    ShutdownServer,
}

const fn default_read_max_bytes() -> usize {
    128 * 1024
}

/// Response returned by `qioqio-remote-server` for a [`RemoteControlRequest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RemoteControlResponse {
    HostInfo {
        info: RemoteServerInfo,
    },
    ListDir {
        resolved_path: RemotePath,
        entries: Vec<RemoteDirEntry>,
    },
    ReadFileRange {
        resolved_path: RemotePath,
        content: String,
        truncated: bool,
        total_bytes: u64,
        is_binary: bool,
    },
    GitStatus {
        status: RemoteGitStatus,
    },
    GitDiff {
        diff: String,
        truncated: bool,
    },
    ListSessions {
        sessions: Vec<RemoteSessionSummary>,
    },
    OpenSession {
        session: RemoteSessionSummary,
    },
    Pong {
        ts_ms: u64,
        server_pid: u32,
    },
    ShuttingDown,
    Error {
        code: String,
        message: String,
    },
}

impl RemoteControlResponse {
    /// Applies mandatory [`OutboundRedactor`] scrubbing before sending over the wire.
    pub fn redact_with(&self, redactor: &dyn OutboundRedactor) -> DaemonResult<Self> {
        let mut val = serde_json::to_value(self)?;
        redactor.redact_value(&mut val);
        Ok(serde_json::from_value(val)?)
    }
}

/// Single downloadable target entry inside `remote-server-manifest.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteServerAsset {
    pub target: String,
    pub filename: String,
    pub sha256: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
}

/// Release integrity manifest for all 6 cross-platform `qioqio-remote-server` binaries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteServerManifest {
    pub version: String,
    pub protocol_version: u32,
    #[serde(default)]
    pub assets: Vec<RemoteServerAsset>,
}

impl RemoteServerManifest {
    /// Looks up the release asset matching `target`.
    #[must_use]
    pub fn find_asset(&self, target: RemoteTargetTriple) -> Option<&RemoteServerAsset> {
        let needle = target.triple_str();
        self.assets.iter().find(|a| a.target == needle)
    }
}

/// Computes lowercase hex SHA-256 for artifact integrity checks.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Verifies `bytes` against an expected lowercase/uppercase hex SHA-256 digest.
pub fn verify_sha256_hex(bytes: &[u8], expected_hex: &str) -> DaemonResult<()> {
    let expected = expected_hex.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DaemonError::Protocol(format!(
            "invalid expected SHA-256 digest '{expected_hex}'"
        )));
    }
    let actual = sha256_hex(bytes);
    if !crate::protocol::constant_time_eq(actual.as_bytes(), expected.as_bytes()) {
        return Err(DaemonError::Unauthorized(format!(
            "SHA-256 mismatch: expected {expected}, got {actual}"
        )));
    }
    Ok(())
}
