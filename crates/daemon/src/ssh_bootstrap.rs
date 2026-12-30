//! Cross-platform (Linux / macOS / Windows) OpenSSH host probe, auto-deployment bootstrapper,
//! Stdio Proxy launcher, and [`RemoteHostClient`] over Mux v2.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use base64::Engine as _;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use uuid::Uuid;

use crate::client::{AttachedSession, DaemonClient};
use crate::error::{DaemonError, DaemonResult};
use crate::ipc::sanitize_identifier;
use crate::mux::{
    MUX_MAX_BANNER_BYTES, MuxConnection, MuxIncoming, MuxRole, MuxStream, read_mux_preamble,
};
use crate::remote_protocol::{
    MuxChannelKind, MuxOpenMetadata, PtyOpenRequest, REMOTE_PROTOCOL_VERSION, RemoteArch,
    RemoteControlRequest, RemoteControlResponse, RemoteDesktopSessionSpec, RemoteOsKind,
    RemotePath, RemoteServerInfo, RemoteTargetTriple, sha256_hex, verify_sha256_hex,
};
use crate::ssh_tunnel::{SshTarget, posix_shell_quote};
use crate::AttachOptions;

const PROBE_UNIX_MARKER: &str = "QIOQIO_PROBE_UNIX|";
const PROBE_WIN_MARKER: &str = "QIOQIO_PROBE_WIN|";
const PROBE_INFO_MARKER: &str = "QIOQIO_PROBE_INFO|";
const INSTALL_OK_MARKER: &str = "QIOQIO_INSTALL_OK|";

/// Encodes a PowerShell script as UTF-16LE Base64 for `powershell.exe -EncodedCommand`.
///
/// Works identically whether Windows OpenSSH `DefaultShell` is `cmd.exe`, `powershell.exe`,
/// or `pwsh.exe`, eliminating all shell quoting and metacharacter injection pitfalls.
#[must_use]
pub fn encode_powershell_command(script: &str) -> String {
    let mut utf16_le = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        utf16_le.extend_from_slice(&unit.to_le_bytes());
    }
    base64::engine::general_purpose::STANDARD.encode(utf16_le)
}

/// Validates a host/user destination without requiring a path (for host-level SSH connections).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshHostSpec {
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
}

impl SshHostSpec {
    /// Parses `[user@]host[:port]` or `ssh://[user@]host[:port][/optional/path]`.
    pub fn parse(raw: &str) -> DaemonResult<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(DaemonError::InvalidTarget("SSH host must not be empty".to_owned()));
        }
        if trimmed.starts_with("ssh://") {
            let parsed = url::Url::parse(trimmed)
                .map_err(|e| DaemonError::InvalidTarget(format!("invalid ssh URI '{trimmed}': {e}")))?;
            let host = parsed
                .host_str()
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .ok_or_else(|| DaemonError::InvalidTarget("ssh URI missing host".to_owned()))?
                .to_owned();
            validate_ssh_token("host", &host)?;
            let user = if parsed.username().is_empty() {
                None
            } else {
                let u = parsed.username().to_owned();
                validate_ssh_token("username", &u)?;
                Some(u)
            };
            return Ok(Self {
                user,
                host,
                port: parsed.port(),
            });
        }

        let (user, host_port) = match trimmed.rsplit_once('@') {
            Some((u, hp)) => {
                validate_ssh_token("username", u)?;
                (Some(u.to_owned()), hp)
            }
            None => (None, trimmed),
        };
        let (host, port) = if let Some((h, p)) = host_port.rsplit_once(':')
            && !h.contains(':')
            && p.chars().all(|c| c.is_ascii_digit())
            && !p.is_empty()
        {
            let port_num: u16 = p
                .parse()
                .map_err(|_| DaemonError::InvalidTarget(format!("invalid SSH port '{p}'")))?;
            (h.to_owned(), Some(port_num))
        } else {
            (host_port.to_owned(), None)
        };
        validate_ssh_token("host", &host)?;
        Ok(Self { user, host, port })
    }

    #[must_use]
    pub fn from_ssh_target(target: &SshTarget) -> Self {
        Self {
            user: target.user.clone(),
            host: target.host.clone(),
            port: target.port,
        }
    }

    #[must_use]
    pub fn destination(&self) -> String {
        match &self.user {
            Some(u) => format!("{u}@{}", self.host),
            None => self.host.clone(),
        }
    }

    /// Formats `[user@]host[:port]` preserving any explicit port so pool keys and persisted
    /// projects keep custom SSH ports intact across reconnects.
    #[must_use]
    pub fn canonical_spec(&self) -> String {
        let base = self.destination();
        match self.port {
            Some(port) => format!("{base}:{port}"),
            None => base,
        }
    }
}

fn validate_ssh_token(kind: &str, value: &str) -> DaemonResult<()> {
    if value.is_empty()
        || value.starts_with('-')
        || value.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(DaemonError::InvalidTarget(format!("unsafe SSH {kind} '{value}'")));
    }
    Ok(())
}

/// Resolved local `qioqio-remote-server` payload ready to push over SSH stdin.
#[derive(Clone, Debug)]
pub struct ResolvedLocalArtifact {
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub is_archive: bool,
    pub source_label: String,
}

/// Resolves a local `qioqio-remote-server` archive or binary matching `target` and `version`:
/// 1. Explicit `QIOQIO_REMOTE_SERVER_ARCHIVE` / `QIOQIO_REMOTE_SERVER_BIN` env overrides
/// 2. Versioned cache under `$QIOQIO_HOME/cache/remote-server/v<ver>/` (supports all 6 targets)
/// 3. Cross-compiled `target/<triple>/release|debug/<bin>` relative to current executable
/// 4. Same-OS/arch `target/release/<bin>`, sibling of current executable, or `PATH`
#[must_use]
pub fn resolve_local_remote_server_artifact(
    target: RemoteTargetTriple,
    version: &str,
) -> Option<ResolvedLocalArtifact> {
    let clean_ver = version.trim_start_matches('v');
    let archive_name = target.archive_filename(clean_ver);
    let bin_name = target.binary_filename();
    let triple = target.triple_str();

    let load = |path: &std::path::Path, is_archive: bool| -> Option<ResolvedLocalArtifact> {
        if !path.is_file() {
            return None;
        }
        let bytes = std::fs::read(path).ok()?;
        if bytes.is_empty() {
            return None;
        }
        let sha256 = sha256_hex(&bytes);
        Some(ResolvedLocalArtifact {
            bytes,
            sha256,
            is_archive,
            source_label: path.display().to_string(),
        })
    };

    // 1. Explicit env overrides
    if let Ok(p) = std::env::var("QIOQIO_REMOTE_SERVER_ARCHIVE")
        && let Some(found) = load(std::path::Path::new(p.trim()), true)
    {
        return Some(found);
    }
    if let Ok(p) = std::env::var("QIOQIO_REMOTE_SERVER_BIN")
        && let Some(found) = load(std::path::Path::new(p.trim()), false)
    {
        return Some(found);
    }

    // 2. Local versioned cache (`$QIOQIO_HOME/cache/remote-server/v<ver>/`)
    let cache_dir = remote_server_cache_dir(clean_ver);
    if let Some(found) = load(&cache_dir.join(&archive_name), true) {
        return Some(found);
    }
    if let Some(found) = load(&cache_dir.join(triple).join(bin_name), false) {
        return Some(found);
    }

    // Collect candidate Cargo target directories (CARGO_TARGET_DIR, exe ancestors, cwd/target).
    let mut target_roots: Vec<PathBuf> = Vec::new();
    if let Ok(td) = std::env::var("CARGO_TARGET_DIR")
        && !td.trim().is_empty()
    {
        target_roots.push(PathBuf::from(td.trim()));
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().take(4) {
            target_roots.push(ancestor.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        for ancestor in cwd.ancestors().take(3) {
            let candidate = ancestor.join("target");
            if candidate.is_dir() && !target_roots.contains(&candidate) {
                target_roots.push(candidate);
            }
        }
    }

    // 3. Cross-compiled target/<triple>/release|debug/<bin> (prefers portable static musl builds)
    for root in &target_roots {
        if let Some(found) = load(&root.join(triple).join("release").join(bin_name), false) {
            return Some(found);
        }
        if let Some(found) = load(&root.join(triple).join("debug").join(bin_name), false) {
            return Some(found);
        }
    }

    // 4. Same-OS/same-arch local binary (prefer release build over debug build for speed/size)
    if target == RemoteTargetTriple::current() {
        for root in &target_roots {
            if let Some(found) = load(&root.join("release").join(bin_name), false) {
                return Some(found);
            }
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
            && let Some(found) = load(&dir.join(bin_name), false)
        {
            return Some(found);
        }
        for root in &target_roots {
            if let Some(found) = load(&root.join("debug").join(bin_name), false) {
                return Some(found);
            }
        }
        if let Some(path_var) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_var) {
                if let Some(found) = load(&dir.join(bin_name), false) {
                    return Some(found);
                }
            }
        }
    }

    None
}

/// Returns the local cache directory for downloaded remote-server release packages:
/// `$QIOQIO_HOME/cache/remote-server/v<version>` (or `$HOME/.qioqio/cache/remote-server/v<version>`).
#[must_use]
pub fn remote_server_cache_dir(version: &str) -> PathBuf {
    let base = if let Ok(dir) = std::env::var("QIOQIO_HOME")
        && !dir.trim().is_empty()
    {
        PathBuf::from(dir.trim())
    } else if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE"))
        && !home.trim().is_empty()
    {
        PathBuf::from(home.trim()).join(".qioqio")
    } else {
        std::env::temp_dir().join("qioqio")
    };
    base.join("cache")
        .join("remote-server")
        .join(format!("v{}", version.trim_start_matches('v')))
}
/// Strategy used when the remote host lacks a matching `qioqio-remote-server` binary.
#[derive(Clone, Debug)]
pub enum RemoteInstallStrategy {
    /// Automatically resolve a local matching binary/archive (cache, `target/<triple>`, sibling)
    /// and push it over `ssh -T` stdin with SHA-256 verification.
    AutoPushLocal,
    /// Push a locally verified archive (`.tar.gz` / `.zip`) or raw binary over `ssh -T` stdin.
    /// Works on air-gapped servers without `curl`, `sftp`, or outbound internet access.
    PushLocalArtifact {
        bytes: Vec<u8>,
        sha256: String,
        is_archive: bool,
    },
    /// Require the remote server binary to already be installed (no automatic download/upload).
    RequirePreinstalled,
}

/// Configuration for probing, auto-deploying, and connecting to a remote `qioqio-remote-server`.
#[derive(Clone, Debug)]
pub struct SshBootstrapConfig {
    pub ssh_binary: PathBuf,
    pub extra_ssh_args: Vec<String>,
    pub instance_id: String,
    pub desired_version: String,
    pub desired_protocol_version: u32,
    pub batch_mode: bool,
    /// When `true`, passes `-o StrictHostKeyChecking=accept-new` (trusts previously unseen host
    /// keys on first connect while still rejecting changed/MITM host keys).
    pub accept_new_host_key: bool,
    pub askpass_program: Option<PathBuf>,
    pub remote_binary_override: Option<String>,
    /// Optional local loopback Gateway address enabling reverse `LlmTunnel` streams so remote
    /// agents can borrow the local Gateway without writing API keys onto the remote host.
    pub local_llm_gateway_addr: Option<std::net::SocketAddr>,
    pub probe_timeout: Duration,
    pub connect_timeout: Duration,
}

impl Default for SshBootstrapConfig {
    fn default() -> Self {
        Self {
            ssh_binary: PathBuf::from("ssh"),
            extra_ssh_args: Vec::new(),
            instance_id: "default".to_owned(),
            desired_version: env!("CARGO_PKG_VERSION").to_owned(),
            desired_protocol_version: REMOTE_PROTOCOL_VERSION,
            batch_mode: true,
            accept_new_host_key: false,
            askpass_program: None,
            remote_binary_override: None,
            local_llm_gateway_addr: None,
            probe_timeout: Duration::from_secs(20),
            connect_timeout: Duration::from_secs(25),
        }
    }
}

/// Result of probing an SSH host's OS, CPU architecture, and existing remote server installation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteProbeResult {
    pub target: RemoteTargetTriple,
    pub home_dir: RemotePath,
    pub install_root: RemotePath,
    pub existing_binary: Option<RemotePath>,
    pub existing_info: Option<RemoteServerInfo>,
}

impl RemoteProbeResult {
    /// Returns `true` when the remote binary is absent or protocol/version incompatible.
    #[must_use]
    pub fn needs_install(&self, desired_version: &str, desired_protocol: u32) -> bool {
        let Some(info) = &self.existing_info else {
            return true;
        };
        if info.protocol_version != desired_protocol {
            return true;
        }
        info.server_version.trim_start_matches('v') != desired_version.trim_start_matches('v')
    }
}

fn build_base_ssh_command(host: &SshHostSpec, config: &SshBootstrapConfig) -> Command {
    let mut cmd = Command::new(&config.ssh_binary);
    cmd.arg("-T")
        .arg("-o")
        .arg("ServerAliveInterval=15")
        .arg("-o")
        .arg("ServerAliveCountMax=3");
    if config.batch_mode && config.askpass_program.is_none() {
        cmd.arg("-o").arg("BatchMode=yes");
    }
    if config.accept_new_host_key {
        cmd.arg("-o").arg("StrictHostKeyChecking=accept-new");
    }
    if let Some(port) = host.port {
        cmd.arg("-p").arg(port.to_string());
    }
    for extra in &config.extra_ssh_args {
        cmd.arg(extra);
    }
    if let Some(askpass) = &config.askpass_program {
        cmd.env("SSH_ASKPASS", askpass);
        cmd.env("SSH_ASKPASS_REQUIRE", "force");
    }
    cmd.arg(host.destination());
    cmd
}

/// Builds the POSIX `sh` probe script executed via `sh -s` on Linux/macOS targets.
#[must_use]
pub fn unix_probe_script() -> &'static str {
    concat!(
        "OS=$(uname -s 2>/dev/null || echo unknown)\n",
        "ARCH=$(uname -m 2>/dev/null || echo unknown)\n",
        "BASE=\"${QIOQIO_HOME:-$HOME/.qioqio}\"\n",
        "ROOT=\"$BASE/server\"\n",
        "CUR=\"$ROOT/current/qioqio-remote-server\"\n",
        "FOUND=\"\"\n",
        "INFO=\"\"\n",
        "if [ -x \"$CUR\" ]; then\n",
        "  FOUND=\"$CUR\"\n",
        "  INFO=$(\"$CUR\" info --json 2>/dev/null || true)\n",
        "fi\n",
        "printf 'QIOQIO_PROBE_UNIX|%s|%s|%s|%s|%s\\n' \"$OS\" \"$ARCH\" \"$HOME\" \"$ROOT\" \"$FOUND\"\n",
        "if [ -n \"$INFO\" ]; then\n",
        "  printf 'QIOQIO_PROBE_INFO|%s\\n' \"$INFO\"\n",
        "fi\n",
    )
}

/// Builds the Windows PowerShell probe script executed via `-EncodedCommand`.
#[must_use]
pub fn windows_probe_script() -> &'static str {
    concat!(
        "$ErrorActionPreference = 'SilentlyContinue'\n",
        "$arch = $env:PROCESSOR_ARCHITECTURE\n",
        "if ($env:PROCESSOR_ARCHITEW6432) { $arch = $env:PROCESSOR_ARCHITEW6432 }\n",
        "$homeDir = $env:USERPROFILE\n",
        "$base = if ($env:QIOQIO_HOME) { $env:QIOQIO_HOME } elseif ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA 'qioqio' } else { Join-Path $homeDir '.qioqio' }\n",
        "$root = Join-Path $base 'server'\n",
        "$ptr = Join-Path $root 'current.txt'\n",
        "$found = ''\n",
        "$info = ''\n",
        "if (Test-Path $ptr) {\n",
        "  $cand = (Get-Content -Raw $ptr).Trim()\n",
        "  if ($cand -and (Test-Path $cand)) {\n",
        "    $found = $cand\n",
        "    $info = (& $cand info --json 2>$null | Out-String).Trim()\n",
        "  }\n",
        "}\n",
        "Write-Output (\"QIOQIO_PROBE_WIN|{0}|{1}|{2}|{3}\" -f $arch, $homeDir, $root, $found)\n",
        "if ($info) { Write-Output (\"QIOQIO_PROBE_INFO|{0}\" -f $info) }\n",
    )
}

/// Parses stdout from either [`unix_probe_script`] or [`windows_probe_script`].
pub fn parse_probe_output(stdout: &str) -> DaemonResult<RemoteProbeResult> {
    let mut parsed_info: Option<RemoteServerInfo> = None;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(json_str) = trimmed.strip_prefix(PROBE_INFO_MARKER)
            && let Ok(info) = serde_json::from_str::<RemoteServerInfo>(json_str.trim())
        {
            parsed_info = Some(info);
        }
    }

    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(PROBE_UNIX_MARKER) {
            let parts: Vec<&str> = rest.splitn(5, '|').collect();
            if parts.len() == 5 {
                let os = RemoteOsKind::parse_os(parts[0]).ok_or_else(|| {
                    DaemonError::Unsupported(format!("unsupported remote Unix OS '{}'", parts[0]))
                })?;
                let arch = RemoteArch::parse_arch(parts[1]).ok_or_else(|| {
                    DaemonError::Unsupported(format!(
                        "unsupported remote CPU arch '{}'",
                        parts[1]
                    ))
                })?;
                let existing = (!parts[4].trim().is_empty()).then(|| RemotePath::from(parts[4].trim()));
                return Ok(RemoteProbeResult {
                    target: RemoteTargetTriple { os, arch },
                    home_dir: RemotePath::from(parts[2].trim()),
                    install_root: RemotePath::from(parts[3].trim()),
                    existing_binary: existing,
                    existing_info: parsed_info,
                });
            }
        }
        if let Some(rest) = trimmed.strip_prefix(PROBE_WIN_MARKER) {
            let parts: Vec<&str> = rest.splitn(4, '|').collect();
            if parts.len() == 4 {
                let arch = RemoteArch::parse_arch(parts[0]).ok_or_else(|| {
                    DaemonError::Unsupported(format!(
                        "unsupported remote Windows arch '{}'",
                        parts[0]
                    ))
                })?;
                let existing = (!parts[3].trim().is_empty()).then(|| RemotePath::from(parts[3].trim()));
                return Ok(RemoteProbeResult {
                    target: RemoteTargetTriple {
                        os: RemoteOsKind::Windows,
                        arch,
                    },
                    home_dir: RemotePath::from(parts[1].trim()),
                    install_root: RemotePath::from(parts[2].trim()),
                    existing_binary: existing,
                    existing_info: parsed_info,
                });
            }
        }
    }

    Err(DaemonError::Protocol(format!(
        "remote SSH probe did not return a recognized OS marker (stdout: {:?})",
        stdout.trim()
    )))
}

/// Probes an SSH target across Linux, macOS, and Windows (handling `sh`, `fish`, `cmd.exe`,
/// `powershell.exe`, and `pwsh.exe`).
pub async fn probe_remote_host(
    host: &SshHostSpec,
    config: &SshBootstrapConfig,
) -> DaemonResult<RemoteProbeResult> {
    // Pass 1: POSIX sh -s (works on Linux/macOS regardless of login shell: bash/zsh/fish/csh).
    let unix_out = run_ssh_capture(
        host,
        config,
        "sh -s",
        Some(unix_probe_script().as_bytes()),
        config.probe_timeout,
    )
    .await;
    if let Ok((stdout, _stderr)) = &unix_out
        && let Ok(parsed) = parse_probe_output(stdout)
    {
        return Ok(parsed);
    }

    // Pass 2: Windows PowerShell -EncodedCommand (works identically under cmd.exe / powershell / pwsh).
    let encoded = encode_powershell_command(windows_probe_script());
    let win_cmd = format!(
        "powershell.exe -NoLogo -NoProfile -NonInteractive -EncodedCommand {encoded}"
    );
    let (win_stdout, win_stderr) =
        run_ssh_capture(host, config, &win_cmd, None, config.probe_timeout).await?;
    parse_probe_output(&win_stdout).map_err(|err| {
        DaemonError::Protocol(format!(
            "{err} (stderr: {:?})",
            win_stderr.trim()
        ))
    })
}

/// Builds the remote installation command for pushing raw artifact bytes via `ssh -T` stdin.
///
/// - Unix: uses `sh -c '...'` with stdin piped directly into a temp file, verifies SHA-256,
///   extracts `.tar.gz` (or copies raw binary), sets `0700`, and atomically switches `current`.
/// - Windows: uses `powershell.exe -EncodedCommand <b64>` reading raw bytes from
///   `[Console]::OpenStandardInput()`, verifies SHA-256 via `Get-FileHash`, extracts `.zip`
///   (or copies raw `.exe`), and writes `current.txt` (no admin symlink privileges required).
pub fn build_stdin_install_command(
    os: RemoteOsKind,
    version: &str,
    sha256: &str,
    is_archive: bool,
) -> DaemonResult<String> {
    let clean_ver = version.trim_start_matches('v');
    let clean_sha = sha256.trim().to_ascii_lowercase();
    if clean_sha.len() != 64 || !clean_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DaemonError::InvalidTarget(format!(
            "invalid SHA-256 '{sha256}'"
        )));
    }
    let dir_tag = sanitize_identifier(&format!("v{clean_ver}-{}", &clean_sha[..8]))?;

    match os {
        RemoteOsKind::Linux | RemoteOsKind::MacOs => {
            let unpack = if is_archive {
                "tar -xzf \"$TMP\" -C \"$STAGE\""
            } else {
                "cp \"$TMP\" \"$STAGE/qioqio-remote-server\""
            };
            let script = format!(
                "set -eu\n\
                 BASE=\"${{QIOQIO_HOME:-$HOME/.qioqio}}\"\n\
                 ROOT=\"$BASE/server\"\n\
                 mkdir -p \"$ROOT\" && chmod 700 \"$ROOT\"\n\
                 TMP=\"$ROOT/.upload.$$.tmp\"\n\
                 STAGE=\"$ROOT/.stage.$$\"\n\
                 TARGET=\"$ROOT/{dir_tag}\"\n\
                 trap 'rm -rf \"$TMP\" \"$STAGE\"' EXIT\n\
                 cat > \"$TMP\"\n\
                 if command -v sha256sum >/dev/null 2>&1; then\n\
                   GOT=$(sha256sum \"$TMP\" | awk '{{print $1}}')\n\
                 elif command -v shasum >/dev/null 2>&1; then\n\
                   GOT=$(shasum -a 256 \"$TMP\" | awk '{{print $1}}')\n\
                 else\n\
                   echo 'missing sha256sum/shasum on remote host' >&2; exit 2\n\
                 fi\n\
                 if [ \"$GOT\" != \"{clean_sha}\" ]; then\n\
                   echo \"sha256 mismatch: expected {clean_sha}, got $GOT\" >&2; exit 3\n\
                 fi\n\
                 mkdir -p \"$STAGE\"\n\
                 {unpack}\n\
                 BIN=$(find \"$STAGE\" -maxdepth 2 -type f -name 'qioqio-remote-server' | head -n 1)\n\
                 if [ -z \"$BIN\" ]; then echo 'qioqio-remote-server binary missing from payload' >&2; exit 4; fi\n\
                 chmod 700 \"$BIN\"\n\
                 rm -rf \"$TARGET\"\n\
                 mkdir -p \"$TARGET\"\n\
                 mv \"$BIN\" \"$TARGET/qioqio-remote-server\"\n\
                 ln -sfn \"$TARGET\" \"$ROOT/current.tmp.$$\"\n\
                 mv -Tf \"$ROOT/current.tmp.$$\" \"$ROOT/current\" 2>/dev/null || (rm -rf \"$ROOT/current\" && mv \"$ROOT/current.tmp.$$\" \"$ROOT/current\")\n\
                 printf 'QIOQIO_INSTALL_OK|%s\\n' \"$TARGET/qioqio-remote-server\"\n"
            );
            Ok(format!("sh -c {}", posix_shell_quote(&script)))
        }
        RemoteOsKind::Windows => {
            let unpack = if is_archive {
                "Expand-Archive -Path $tmp -DestinationPath $stage -Force"
            } else {
                "Copy-Item -Path $tmp -Destination (Join-Path $stage 'qioqio-remote-server.exe') -Force"
            };
            let ps_script = format!(
                "$ErrorActionPreference = 'Stop'\n\
                 $base = if ($env:QIOQIO_HOME) {{ $env:QIOQIO_HOME }} elseif ($env:LOCALAPPDATA) {{ Join-Path $env:LOCALAPPDATA 'qioqio' }} else {{ Join-Path $env:USERPROFILE '.qioqio' }}\n\
                 $root = Join-Path $base 'server'\n\
                 New-Item -ItemType Directory -Force -Path $root | Out-Null\n\
                 $tmp = Join-Path $root (\".upload.\" + $PID + \".tmp\")\n\
                 $stage = Join-Path $root (\".stage.\" + $PID)\n\
                 $target = Join-Path $root '{dir_tag}'\n\
                 try {{\n\
                   $in = [Console]::OpenStandardInput()\n\
                   $fs = [System.IO.File]::Create($tmp)\n\
                   try {{ $in.CopyTo($fs) }} finally {{ $fs.Dispose() }}\n\
                   $got = (Get-FileHash -Algorithm SHA256 -Path $tmp).Hash.ToLowerInvariant()\n\
                   if ($got -ne '{clean_sha}') {{ throw \"sha256 mismatch: expected {clean_sha}, got $got\" }}\n\
                   New-Item -ItemType Directory -Force -Path $stage | Out-Null\n\
                   {unpack}\n\
                   $bin = Get-ChildItem -Path $stage -Recurse -Filter 'qioqio-remote-server.exe' | Select-Object -First 1\n\
                   if (-not $bin) {{ throw 'qioqio-remote-server.exe missing from payload' }}\n\
                   New-Item -ItemType Directory -Force -Path $target | Out-Null\n\
                   $destExe = Join-Path $target 'qioqio-remote-server.exe'\n\
                   Move-Item -Force -Path $bin.FullName -Destination $destExe\n\
                   $ptrTmp = Join-Path $root (\".current.\" + $PID + \".tmp\")\n\
                   Set-Content -Path $ptrTmp -Value $destExe -NoNewline\n\
                   Move-Item -Force -Path $ptrTmp -Destination (Join-Path $root 'current.txt')\n\
                   Write-Output (\"QIOQIO_INSTALL_OK|{{0}}\" -f $destExe)\n\
                 }} finally {{\n\
                   Remove-Item -Force -ErrorAction SilentlyContinue $tmp\n\
                   Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $stage\n\
                 }}\n"
            );
            let encoded = encode_powershell_command(&ps_script);
            Ok(format!(
                "powershell.exe -NoLogo -NoProfile -NonInteractive -EncodedCommand {encoded}"
            ))
        }
    }
}

/// Pushes a verified artifact over `ssh -T` stdin and installs it into the remote host's
/// versioned server directory, returning the resolved remote executable path.
pub async fn install_remote_server_via_stdin(
    host: &SshHostSpec,
    config: &SshBootstrapConfig,
    os: RemoteOsKind,
    bytes: &[u8],
    sha256: &str,
    is_archive: bool,
) -> DaemonResult<RemotePath> {
    verify_sha256_hex(bytes, sha256)?;
    let cmd = build_stdin_install_command(os, &config.desired_version, sha256, is_archive)?;
    let (stdout, stderr) =
        run_ssh_capture(host, config, &cmd, Some(bytes), Duration::from_secs(120)).await?;
    for line in stdout.lines() {
        if let Some(path) = line.trim().strip_prefix(INSTALL_OK_MARKER) {
            let clean = path.trim();
            if !clean.is_empty() {
                return Ok(RemotePath::from(clean));
            }
        }
    }
    Err(DaemonError::Backend(format!(
        "remote server install did not report success (stdout: {:?}, stderr: {:?})",
        stdout.trim(),
        stderr.trim()
    )))
}

/// Formats the direct, binary-clean `proxy` launch command (without PowerShell wrapping on Windows).
pub fn build_proxy_launch_command(
    os: RemoteOsKind,
    remote_binary: &str,
    instance_id: &str,
    nonce: &str,
) -> DaemonResult<String> {
    let safe_instance = sanitize_identifier(instance_id)?;
    if remote_binary.trim().is_empty() || remote_binary.chars().any(char::is_control) {
        return Err(DaemonError::InvalidTarget(format!(
            "unsafe remote server binary path '{remote_binary}'"
        )));
    }
    match os {
        RemoteOsKind::Linux | RemoteOsKind::MacOs => Ok(format!(
            "{} proxy --instance {} --nonce {}",
            posix_shell_quote(remote_binary),
            posix_shell_quote(&safe_instance),
            posix_shell_quote(nonce),
        )),
        RemoteOsKind::Windows => {
            if remote_binary.contains('"') {
                return Err(DaemonError::InvalidTarget(format!(
                    "unsafe quotes in Windows remote binary path '{remote_binary}'"
                )));
            }
            // Direct .exe invocation avoids PowerShell object pipeline CRLF/encoding corruption.
            Ok(format!(
                "\"{remote_binary}\" proxy --instance {safe_instance} --nonce {nonce}"
            ))
        }
    }
}

/// Connected client to a persistent remote `qioqio-remote-server` over a single SSH Stdio Proxy.
pub struct RemoteHostClient {
    mux: MuxConnection,
    _incoming: Option<MuxIncoming>,
    _llm_tunnel_task: Option<tokio::task::JoinHandle<()>>,
    _child: Child,
    pub remote_os: RemoteOsKind,
    pub remote_binary: RemotePath,
    pub captured_banner: String,
}

impl RemoteHostClient {
    /// Connects by probing the SSH host, optionally auto-deploying the remote server binary,
    /// spawning `proxy`, validating the Mux v2 sentinel + 8-byte binary probe, and returning a
    /// multiplexed [`RemoteHostClient`].
    pub async fn connect_or_bootstrap(
        host: &SshHostSpec,
        config: &SshBootstrapConfig,
        install_strategy: &RemoteInstallStrategy,
    ) -> DaemonResult<Self> {
        let (os, remote_bin) = if let Some(explicit_bin) = &config.remote_binary_override {
            let probe = probe_remote_host(host, config).await;
            let os = probe
                .as_ref()
                .map(|p| p.target.os)
                .unwrap_or_else(|_| {
                    if explicit_bin.to_ascii_lowercase().ends_with(".exe") {
                        RemoteOsKind::Windows
                    } else {
                        RemoteOsKind::Linux
                    }
                });
            (os, RemotePath::from(explicit_bin.as_str()))
        } else {
            let probe = probe_remote_host(host, config).await?;
            let bin = if probe
                .needs_install(&config.desired_version, config.desired_protocol_version)
            {
                match install_strategy {
                    RemoteInstallStrategy::AutoPushLocal => {
                        let artifact = resolve_local_remote_server_artifact(
                            probe.target,
                            &config.desired_version,
                        )
                        .ok_or_else(|| {
                            DaemonError::Backend(format!(
                                "qioqio-remote-server ({}, protocol v{}) is not installed on {} and no local package found in {}",
                                probe.target,
                                config.desired_protocol_version,
                                host.destination(),
                                remote_server_cache_dir(&config.desired_version).display()
                            ))
                        })?;
                        install_remote_server_via_stdin(
                            host,
                            config,
                            probe.target.os,
                            &artifact.bytes,
                            &artifact.sha256,
                            artifact.is_archive,
                        )
                        .await?
                    }
                    RemoteInstallStrategy::PushLocalArtifact {
                        bytes,
                        sha256,
                        is_archive,
                    } => {
                        install_remote_server_via_stdin(
                            host,
                            config,
                            probe.target.os,
                            bytes,
                            sha256,
                            *is_archive,
                        )
                        .await?
                    }
                    RemoteInstallStrategy::RequirePreinstalled => {
                        return Err(DaemonError::Backend(format!(
                            "qioqio-remote-server ({}, protocol v{}) is not installed on {}",
                            probe.target,
                            config.desired_protocol_version,
                            host.destination()
                        )));
                    }
                }
            } else {
                probe.existing_binary.ok_or_else(|| {
                    DaemonError::Backend("probe reported info without binary path".to_owned())
                })?
            };
            (probe.target.os, bin)
        };

        Self::connect_proxy(host, config, os, remote_bin).await
    }

    /// Launches `qioqio-remote-server proxy` over `ssh -T` and completes the Mux v2 handshake.
    pub async fn connect_proxy(
        host: &SshHostSpec,
        config: &SshBootstrapConfig,
        os: RemoteOsKind,
        remote_binary: RemotePath,
    ) -> DaemonResult<Self> {
        let nonce = Uuid::new_v4().simple().to_string();
        let remote_cmd =
            build_proxy_launch_command(os, remote_binary.as_str(), &config.instance_id, &nonce)?;

        let mut cmd = build_base_ssh_command(host, config);
        cmd.arg(&remote_cmd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| {
            DaemonError::Io(std::io::Error::new(
                e.kind(),
                format!("failed to spawn SSH proxy '{}': {e}", config.ssh_binary.display()),
            ))
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| DaemonError::Backend("SSH proxy missing stdin".to_owned()))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| DaemonError::Backend("SSH proxy missing stdout".to_owned()))?;
        let mut stderr = child.stderr.take();

        let preamble_res = tokio::time::timeout(
            config.connect_timeout,
            read_mux_preamble(&mut stdout, &nonce, MUX_MAX_BANNER_BYTES),
        )
        .await;
        let banner = match preamble_res {
            Ok(Ok(banner)) => banner,
            Ok(Err(err)) => {
                let mut err_text = String::new();
                if let Some(mut se) = stderr.take() {
                    let mut buf = vec![0u8; 4096];
                    if let Ok(Ok(n)) = tokio::time::timeout(
                        Duration::from_millis(500),
                        tokio::io::AsyncReadExt::read(&mut se, &mut buf),
                    )
                    .await
                    {
                        err_text = String::from_utf8_lossy(&buf[..n]).trim().to_owned();
                    }
                }
                if err_text.is_empty() {
                    return Err(err);
                }
                return Err(DaemonError::Backend(format!(
                    "{err}; remote stderr: {err_text}"
                )));
            }
            Err(_) => {
                return Err(DaemonError::Timeout(format!(
                    "timed out waiting for remote proxy Mux v2 sentinel on {}",
                    host.destination()
                )));
            }
        };

        let (mux, incoming) = MuxConnection::start(MuxRole::Client, stdout, stdin);
        let (retained_incoming, llm_tunnel_task) = if let Some(gw_addr) = config.local_llm_gateway_addr {
            let policy = std::sync::Arc::new(crate::llm_tunnel::LlmTunnelClientPolicy::loopback_gateway(gw_addr)?);
            let task = crate::llm_tunnel::spawn_local_llm_tunnel_dispatcher(incoming, policy);
            (None, Some(task))
        } else {
            (Some(incoming), None)
        };
        Ok(Self {
            mux,
            _incoming: retained_incoming,
            _llm_tunnel_task: llm_tunnel_task,
            _child: child,
            remote_os: os,
            remote_binary,
            captured_banner: banner,
        })
    }

    /// Wraps an already-established [`MuxConnection`] (useful for in-process / mock tests).
    #[must_use]
    pub fn from_mux(
        mux: MuxConnection,
        incoming: MuxIncoming,
        child: Child,
        remote_os: RemoteOsKind,
        remote_binary: RemotePath,
        captured_banner: String,
    ) -> Self {
        Self {
            mux,
            _incoming: Some(incoming),
            _llm_tunnel_task: None,
            _child: child,
            remote_os,
            remote_binary,
            captured_banner,
        }
    }

    #[must_use]
    pub fn mux(&self) -> &MuxConnection {
        &self.mux
    }

    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.mux.is_closed()
    }

    #[must_use]
    pub fn has_llm_tunnel(&self) -> bool {
        self._llm_tunnel_task.is_some()
    }

    /// Sends a single [`RemoteControlRequest`] over a fresh `Control` stream and reads its reply.
    pub async fn control_request(
        &self,
        req: RemoteControlRequest,
    ) -> DaemonResult<RemoteControlResponse> {
        let mut stream = self
            .mux
            .open_stream(MuxChannelKind::Control, MuxOpenMetadata::default())
            .await?;
        stream.write_json_line(&req).await?;
        stream.shutdown().await?;

        let io = stream.into_async_io();
        let mut reader = BufReader::new(io);
        let mut line = String::new();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Err(DaemonError::TransportClosed);
        }
        Ok(serde_json::from_str(line.trim())?)
    }

    /// Queries [`RemoteServerInfo`] from the persistent remote server.
    pub async fn host_info(&self) -> DaemonResult<RemoteServerInfo> {
        match self.control_request(RemoteControlRequest::HostInfo).await? {
            RemoteControlResponse::HostInfo { info } => Ok(info),
            RemoteControlResponse::Error { code, message } => {
                Err(DaemonError::Backend(format!("{code}: {message}")))
            }
            other => Err(DaemonError::Protocol(format!(
                "unexpected HostInfo response: {other:?}"
            ))),
        }
    }

    /// Opens a remote PTY stream (`MuxChannelKind::Pty`) using `rightkit-pty` on the remote host.
    pub async fn open_pty(&self, req: PtyOpenRequest) -> DaemonResult<MuxStream> {
        self.mux
            .open_stream(
                MuxChannelKind::Pty,
                MuxOpenMetadata {
                    pty: Some(req),
                    ..MuxOpenMetadata::default()
                },
            )
            .await
    }

    /// Opens a remote Desktop `qioqio-harness chat --ui desktop-stdio` session stream
    /// over `MuxChannelKind::Session`.
    pub async fn open_desktop_session(
        &self,
        spec: RemoteDesktopSessionSpec,
    ) -> DaemonResult<MuxStream> {
        self.mux
            .open_stream(
                MuxChannelKind::Session,
                MuxOpenMetadata {
                    workdir: Some(spec.workdir.clone()),
                    profile: spec.profile.clone(),
                    desktop_session: Some(spec),
                    ..MuxOpenMetadata::default()
                },
            )
            .await
    }

    /// Attaches to a hosted Harness session on the remote server over `MuxChannelKind::Session`.
    pub async fn attach_remote_session(
        &self,
        session_id: Option<String>,
        workdir: Option<RemotePath>,
        options: AttachOptions,
    ) -> DaemonResult<AttachedSession> {
        let stream = self
            .mux
            .open_stream(
                MuxChannelKind::Session,
                MuxOpenMetadata {
                    session_id,
                    workdir,
                    ..MuxOpenMetadata::default()
                },
            )
            .await?;
        let io = stream.into_async_io();
        let (rd, wr) = tokio::io::split(io);
        let mut client = DaemonClient::from_stream(rd, wr);
        let welcome = client
            .handshake(
                options.auth_token,
                options.client_os,
                options.subscribe_from_seq,
            )
            .await?;
        Ok(AttachedSession::from_parts(
            welcome,
            options.subscribe_from_seq,
            client,
        ))
    }

    /// Measures round-trip keepalive latency over the active Mux v2 channel.
    pub async fn ping(&self, timeout: Duration) -> DaemonResult<Duration> {
        self.mux.ping(timeout).await
    }

    /// Cleanly closes the local SSH proxy connection without stopping the remote server.
    pub fn disconnect(&self) {
        self.mux.close();
    }
}

async fn run_ssh_capture(
    host: &SshHostSpec,
    config: &SshBootstrapConfig,
    remote_cmd: &str,
    stdin_payload: Option<&[u8]>,
    timeout: Duration,
) -> DaemonResult<(String, String)> {
    let mut cmd = build_base_ssh_command(host, config);
    cmd.arg(remote_cmd)
        .stdin(if stdin_payload.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd.spawn().map_err(|e| {
        DaemonError::Io(std::io::Error::new(
            e.kind(),
            format!("failed to spawn SSH command '{}': {e}", config.ssh_binary.display()),
        ))
    })?;

    if let Some(payload) = stdin_payload
        && let Some(mut stdin) = child.stdin.take()
    {
        stdin.write_all(payload).await?;
        stdin.shutdown().await?;
    }

    let output = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .map_err(|_| {
            DaemonError::Timeout(format!(
                "SSH command timed out after {}s on {}",
                timeout.as_secs(),
                host.destination()
            ))
        })??;

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() && stdout.trim().is_empty() {
        return Err(DaemonError::Backend(format!(
            "SSH command exited with {}: {}",
            output.status,
            stderr.trim()
        )));
    }
    Ok((stdout, stderr))
}
