use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use uuid::Uuid;

use qioqio_core::{
    CoreError, CoreResult, ExecOutput, ExecRequest, SandboxHandle, SandboxKind, SandboxProvider,
    SandboxSpec,
};

use crate::net_proxy::ScopedNetProxy;
use crate::os_sandbox::{
    LocalSandboxConfig, OsNetworkMode, SandboxPolicyInputs, ScopedSandboxTempDir,
    ensure_os_sandbox_supported, maybe_start_scoped_proxy, run_sandboxed_exec,
};

mod env;
mod exec;
mod paths;

pub(crate) use env::{allowlist_from_metadata, build_sanitized_env};
pub(crate) use exec::run_command_with_limits;
pub(crate) use paths::{canonicalize_with_nonexistent_tail, normalize_lexical, resolve_confined_path};

pub(crate) const DEFAULT_MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const MAX_SYMLINK_HOPS: usize = 40;
const DRAIN_GRACE_MS: u64 = 50;
pub(crate) const META_ENV_ALLOWLIST_KEY: &str = "qioqio.env_allowlist";

#[derive(Clone, Debug)]
struct ProvisionedLocalState {
    env: BTreeMap<String, String>,
    env_allowlist: Vec<String>,
    read_only_rootfs: bool,
    tmp_dir: Arc<ScopedSandboxTempDir>,
    proxy: Option<Arc<ScopedNetProxy>>,
}

/// Host-local process sandbox enforcing OS-native confinement (`rightkit-sandbox`:
/// Seatbelt on macOS, Landlock + seccomp on Linux, AppContainer + Job Object on Windows),
/// strict workspace boundary confinement, environment sanitization, timeouts, and bounded output.
#[derive(Debug, Clone)]
pub struct LocalProcessProvider {
    baseline_allowlist: Vec<String>,
    default_timeout_ms: Option<u64>,
    default_max_output_bytes: usize,
    sandbox_config: LocalSandboxConfig,
    provisioned: Arc<RwLock<BTreeMap<String, ProvisionedLocalState>>>,
}

impl Default for LocalProcessProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalProcessProvider {
    pub fn new() -> Self {
        Self {
            baseline_allowlist: vec!["PATH".to_owned()],
            default_timeout_ms: None,
            default_max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            sandbox_config: LocalSandboxConfig::default(),
            provisioned: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    pub fn with_baseline_allowlist(mut self, allowlist: Vec<String>) -> Self {
        self.baseline_allowlist = allowlist;
        self
    }

    pub fn with_default_timeout_ms(mut self, timeout_ms: Option<u64>) -> Self {
        self.default_timeout_ms = timeout_ms;
        self
    }

    pub fn with_default_max_output_bytes(mut self, max_bytes: usize) -> Self {
        self.default_max_output_bytes = max_bytes;
        self
    }

    pub fn with_sandbox_config(mut self, cfg: LocalSandboxConfig) -> Self {
        self.sandbox_config = cfg;
        self
    }

    pub fn with_fail_closed(mut self, fail_closed: bool) -> Self {
        self.sandbox_config.fail_closed = fail_closed;
        self
    }

    pub fn with_network_mode(mut self, network_mode: OsNetworkMode) -> Self {
        self.sandbox_config.network_mode = network_mode;
        self
    }

    pub fn proxy_for_handle(&self, handle_id: &str) -> Option<Arc<ScopedNetProxy>> {
        self.provisioned
            .read()
            .ok()
            .and_then(|guard| guard.get(handle_id).and_then(|st| st.proxy.clone()))
    }
}

#[async_trait]
impl SandboxProvider for LocalProcessProvider {
    fn kind(&self) -> SandboxKind {
        SandboxKind::Local
    }

    async fn provision(&self, spec: &SandboxSpec) -> CoreResult<SandboxHandle> {
        if spec.kind != SandboxKind::Local {
            return Err(CoreError::InvalidState(format!(
                "LocalProcessProvider cannot provision sandbox kind {:?}",
                spec.kind
            )));
        }

        ensure_os_sandbox_supported(&self.sandbox_config)?;

        if !spec.workspace_root.exists() {
            return Err(CoreError::NotFound(format!(
                "workspace_root '{}' does not exist",
                spec.workspace_root.display()
            )));
        }
        if !spec.workspace_root.is_dir() {
            return Err(CoreError::Sandbox(format!(
                "workspace_root '{}' is not a directory",
                spec.workspace_root.display()
            )));
        }

        let canon_root = std::fs::canonicalize(&spec.workspace_root)?;
        let id = Uuid::new_v4().to_string();
        let tmp_dir = Arc::new(ScopedSandboxTempDir::create()?);
        let proxy = maybe_start_scoped_proxy(spec.network_allowed, &self.sandbox_config)
            .await?
            .map(Arc::new);

        let state = ProvisionedLocalState {
            env: spec.env.clone(),
            env_allowlist: spec.env_allowlist.clone(),
            read_only_rootfs: spec.read_only_rootfs,
            tmp_dir,
            proxy,
        };
        {
            let mut guard = self.provisioned.write().map_err(|_| {
                CoreError::InvalidState("LocalProcessProvider state lock poisoned".to_owned())
            })?;
            guard.insert(id.clone(), state);
        }

        let mut metadata = BTreeMap::new();
        metadata.insert(META_ENV_ALLOWLIST_KEY.to_owned(), json!(spec.env_allowlist));
        metadata.insert(
            "qioqio.read_only_rootfs".to_owned(),
            json!(spec.read_only_rootfs),
        );

        Ok(SandboxHandle {
            id,
            kind: SandboxKind::Local,
            workspace_root: canon_root.clone(),
            work_dir: canon_root,
            branch: None,
            container_id: None,
            writable_paths: spec.writable_paths.clone(),
            denied_paths: spec.denied_paths.clone(),
            network_allowed: spec.network_allowed,
            metadata,
        })
    }

    async fn exec(&self, handle: &SandboxHandle, req: ExecRequest) -> CoreResult<ExecOutput> {
        if handle.kind != SandboxKind::Local {
            return Err(CoreError::InvalidState(format!(
                "LocalProcessProvider cannot execute handle kind {:?}",
                handle.kind
            )));
        }

        let cwd = resolve_confined_path(
            &handle.workspace_root,
            &handle.work_dir,
            req.cwd.as_deref(),
            &handle.denied_paths,
        )?;

        let (spec_env, spec_allowlist, read_only_rootfs, tmp_dir, proxy) = {
            let guard = self.provisioned.read().map_err(|_| {
                CoreError::InvalidState("LocalProcessProvider state lock poisoned".to_owned())
            })?;
            if let Some(state) = guard.get(&handle.id) {
                (
                    state.env.clone(),
                    state.env_allowlist.clone(),
                    state.read_only_rootfs,
                    Some(Arc::clone(&state.tmp_dir)),
                    state.proxy.clone(),
                )
            } else {
                let ro = handle
                    .metadata
                    .get("qioqio.read_only_rootfs")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                (
                    BTreeMap::new(),
                    allowlist_from_metadata(&handle.metadata),
                    ro,
                    None,
                    None,
                )
            }
        };

        let env_map = build_sanitized_env(
            &self.baseline_allowlist,
            &spec_allowlist,
            &spec_env,
            &req.env,
        )?;

        let timeout_ms = req.timeout_ms.or(self.default_timeout_ms);
        let max_output_bytes = req
            .max_output_bytes
            .or(Some(self.default_max_output_bytes));

        // HITL "allow for session / allow once" grants extend the live policy: each root
        // gains read + write without reprovisioning (see toolchain_caches).
        let granted_roots = crate::toolchain_caches::lookup_session_roots(&handle.id);
        let mut writable = handle.writable_paths.clone();
        writable.extend(granted_roots.iter().cloned());

        // In the denylist-only `guard` posture a session grant dynamically subtracts the
        // granted roots from the OS deny-write blacklist ("Allow for this session" on an
        // OS-denied target stops re-denying subsequent child processes).
        let guard_denied: Vec<PathBuf> = if self.sandbox_config.deny_write_only {
            handle
                .denied_paths
                .iter()
                .filter(|d| {
                    let canon_d = std::fs::canonicalize(d).unwrap_or_else(|_| d.to_path_buf());
                    !granted_roots
                        .iter()
                        .any(|g| d.starts_with(g) || canon_d.starts_with(g))
                })
                .cloned()
                .collect()
        } else {
            handle.denied_paths.clone()
        };

        let inputs = SandboxPolicyInputs {
            workspace_root: &handle.workspace_root,
            work_dir: &handle.work_dir,
            writable_paths: &writable,
            denied_paths: &guard_denied,
            extra_read_paths: &granted_roots,
            network_allowed: handle.network_allowed,
            read_only_rootfs,
            tmp_dir: tmp_dir.as_deref().map(ScopedSandboxTempDir::path),
            cfg: &self.sandbox_config,
        };

        run_sandboxed_exec(
            &req.program,
            &req.args,
            &cwd,
            &env_map,
            req.stdin.as_deref(),
            timeout_ms,
            max_output_bytes,
            &inputs,
            proxy.as_deref(),
        )
        .await
    }

    async fn teardown(&self, handle: &SandboxHandle) -> CoreResult<()> {
        if handle.kind != SandboxKind::Local {
            return Err(CoreError::InvalidState(format!(
                "LocalProcessProvider cannot teardown handle kind {:?}",
                handle.kind
            )));
        }
        let mut guard = self.provisioned.write().map_err(|_| {
            CoreError::InvalidState("LocalProcessProvider state lock poisoned".to_owned())
        })?;
        guard.remove(&handle.id);
        drop(guard);
        crate::toolchain_caches::clear_session_roots(&handle.id);
        Ok(())
    }
}
