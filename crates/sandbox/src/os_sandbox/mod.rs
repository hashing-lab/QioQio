use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use globset::{Glob, GlobSet, GlobSetBuilder};
use ipnet::IpNet;
use qioqio_core::{CoreError, CoreResult, ExecOutput};
use rightkit_sandbox::{
    EnvPolicy, LoopbackPolicy, NetworkPolicy, PinHandle, PtyError, PtySize,
    ResourceAuthority, ResourceProfile, Sandbox, SandboxCommand, SandboxError, SandboxPolicy,
    SeccompMode,
    default_user_dirs, deny_read_enforced, is_interpreter_dir, is_landlock_available,
    read_root_is_too_broad, user_profile_root,
};
use uuid::Uuid;

use crate::local::{DEFAULT_MAX_OUTPUT_BYTES, canonicalize_with_nonexistent_tail};
use crate::net_proxy::{ScopedNetProxy, ScopedNetworkPolicy};

mod exec;
mod policy;
pub use policy::permissive_confinement_mode;
mod pty;
mod streaming;
mod utf8;
#[cfg(target_os = "linux")]
mod linux_bwrap;

pub use exec::{maybe_start_scoped_proxy, run_sandboxed_exec};
pub use policy::{SandboxPolicyInputs, ensure_os_sandbox_supported};
pub use pty::{
    SandboxedPtyOutput, run_local_sandboxed_pty, run_local_unsandboxed_pty,
    should_strip_secret_env_key,
};
pub use streaming::{StreamingExecOutcome, prepare_confined_command, run_confined_streaming};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum OsNetworkMode {
    #[default]
    Offline,
    ScopedWhitelist {
        allowed_domains: Vec<String>,
        allowed_cidrs: Vec<IpNet>,
    },
    Unrestricted,
}

#[derive(Clone, Debug)]
pub struct LocalSandboxConfig {
    pub fail_closed: bool,
    pub network_mode: OsNetworkMode,
    pub force_unsupported_for_test: bool,
    /// Denylist-only `guard` posture: reads, ordinary writes and exec stay open at the
    /// OS layer (no allowlist), and `denied_paths` is interpreted as a **write-only**
    /// blacklist (bubblewrap re-binds those paths read-only on top of a writable host
    /// root). Session write grants subtract entries from that blacklist dynamically.
    /// `false` keeps the historical semantics (fail-closed strict, or the permissive
    /// read-open/write-confined legacy `ws` shape).
    pub deny_write_only: bool,
}

impl Default for LocalSandboxConfig {
    fn default() -> Self {
        Self {
            fail_closed: true,
            network_mode: OsNetworkMode::Offline,
            force_unsupported_for_test: false,
            deny_write_only: false,
        }
    }
}

#[derive(Debug)]
pub struct ScopedSandboxTempDir {
    path: PathBuf,
}

impl ScopedSandboxTempDir {
    pub fn create() -> CoreResult<Self> {
        let dir = std::env::temp_dir().join(format!("qioqio-sb-tmp-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        let canon = std::fs::canonicalize(&dir).unwrap_or(dir);
        Ok(Self { path: canon })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScopedSandboxTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
