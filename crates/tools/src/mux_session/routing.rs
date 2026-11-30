//! Host backend detection, `Auto` routing order, and scope-private socket
//! allocation shared by the tmux / rmux / builtin backends.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{ToolError, ToolsResult};

use super::MuxBackendKind;

const MAX_UNIX_SOCK_BYTES: usize = 96;

pub(super) static MUX_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn detect_tmux(binary: &Path) -> bool {
    detect_executable(binary)
}

/// `true` when the `rmux` multiplexer binary is usable on this host.
pub fn detect_rmux(binary: &Path) -> bool {
    detect_executable(binary)
}

/// `true` when either the `rmux` client or the `rmux-daemon` runtime exists.
pub fn rmux_host_available(rmux_binary: &Path) -> bool {
    detect_rmux(rmux_binary) || detect_rmux(Path::new("rmux-daemon"))
}

fn detect_executable(binary: &Path) -> bool {
    if binary.as_os_str().is_empty() {
        return false;
    }
    let is_executable = |p: &Path| -> bool {
        if !p.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::metadata(p)
                .map(|m| m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        }
        #[cfg(not(unix))]
        {
            true
        }
    };

    if binary.is_absolute() || binary.components().count() > 1 {
        return is_executable(binary);
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| is_executable(&dir.join(binary)))
}

/// Resolves the configured backend selection against host availability.
pub fn resolve_backend_kind(config: &super::MuxConfig) -> MuxBackendKind {
    let tmux_ok = || detect_tmux(&config.tmux_binary);
    let rmux_ok = || rmux_host_available(&config.rmux_binary);
    match config.backend {
        MuxBackendKind::Builtin => MuxBackendKind::Builtin,
        MuxBackendKind::Tmux => {
            if tmux_ok() {
                MuxBackendKind::Tmux
            } else {
                tracing::warn!("tmux backend requested but tmux is unavailable; using builtin");
                MuxBackendKind::Builtin
            }
        }
        MuxBackendKind::Rmux => {
            if rmux_ok() {
                MuxBackendKind::Rmux
            } else {
                tracing::warn!("rmux backend requested but rmux is unavailable; using builtin");
                MuxBackendKind::Builtin
            }
        }
        MuxBackendKind::Auto => {
            if config.force_builtin {
                MuxBackendKind::Builtin
            } else if cfg!(unix) {
                if config.prefer_tmux && tmux_ok() {
                    MuxBackendKind::Tmux
                } else if rmux_ok() {
                    MuxBackendKind::Rmux
                } else {
                    MuxBackendKind::Builtin
                }
            } else if rmux_ok() {
                MuxBackendKind::Rmux
            } else if config.prefer_tmux && tmux_ok() {
                MuxBackendKind::Tmux
            } else {
                MuxBackendKind::Builtin
            }
        }
    }
}

/// Human-readable active backend description for `/doctor` and `/setup`.
pub fn describe_active_backend(kind: MuxBackendKind) -> &'static str {
    match kind {
        MuxBackendKind::Tmux => "tmux",
        MuxBackendKind::Rmux => "rmux (sdk)",
        MuxBackendKind::Builtin => "builtin (vt100)",
        MuxBackendKind::Auto => "auto",
    }
}

pub(super) fn create_private_dir(dir: &Path) -> ToolsResult<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Allocates the per-scope private socket directory and the tmux / rmux
/// socket paths inside it, honouring the Unix `sun_path` length limit.
pub(super) fn allocate_scope_sockets(
    config: &super::MuxConfig,
    scope_root: &Path,
) -> ToolsResult<(PathBuf, PathBuf, Option<PathBuf>)> {
    let seq = MUX_SEQ.fetch_add(1, Ordering::Relaxed);
    if let Some(dir) = &config.socket_dir {
        let candidate = dir.join("mux.sock");
        if candidate.as_os_str().len() <= MAX_UNIX_SOCK_BYTES {
            create_private_dir(dir)?;
            return Ok((candidate, dir.join("rmux.sock"), None));
        }
    } else {
        let preferred_dir = scope_root.join(".qioqio").join("mux").join(format!("s-{seq}"));
        let candidate = preferred_dir.join("mux.sock");
        if candidate.as_os_str().len() <= MAX_UNIX_SOCK_BYTES {
            create_private_dir(&preferred_dir)?;
            return Ok((candidate, preferred_dir.join("rmux.sock"), Some(preferred_dir)));
        }
    }

    let short_dir = std::env::temp_dir().join(format!("qmux-{}-{seq}", std::process::id()));
    let sock = short_dir.join("mux.sock");
    if sock.as_os_str().len() > MAX_UNIX_SOCK_BYTES {
        return Err(ToolError::InvalidInput {
            tool: "mux_session".to_owned(),
            message: format!(
                "mux socket path '{}' exceeds {MAX_UNIX_SOCK_BYTES}-byte Unix sun_path limit",
                sock.display()
            ),
        });
    }
    create_private_dir(&short_dir)?;
    Ok((sock, short_dir.join("rmux.sock"), Some(short_dir)))
}
