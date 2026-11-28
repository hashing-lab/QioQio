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

        let inputs = SandboxPolicyInputs {
            workspace_root: &handle.workspace_root,
            work_dir: &handle.work_dir,
            writable_paths: &handle.writable_paths,
            denied_paths: &handle.denied_paths,
            extra_read_paths: &[],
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
        Ok(())
    }
}

pub(crate) fn allowlist_from_metadata(metadata: &BTreeMap<String, Value>) -> Vec<String> {
    metadata
        .get(META_ENV_ALLOWLIST_KEY)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn normalize_lexical(path: &Path) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                Some(Component::ParentDir) | None => {
                    stack.push(comp);
                }
                Some(Component::CurDir) => {}
            },
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        PathBuf::from(".")
    } else {
        stack.into_iter().collect()
    }
}

#[derive(Clone, Debug)]
enum OwnedComponent {
    Prefix(OsString),
    RootDir,
    CurDir,
    ParentDir,
    Normal(OsString),
}

impl From<Component<'_>> for OwnedComponent {
    fn from(comp: Component<'_>) -> Self {
        match comp {
            Component::Prefix(p) => Self::Prefix(p.as_os_str().to_os_string()),
            Component::RootDir => Self::RootDir,
            Component::CurDir => Self::CurDir,
            Component::ParentDir => Self::ParentDir,
            Component::Normal(s) => Self::Normal(s.to_os_string()),
        }
    }
}

/// Resolves a path left-to-right component-by-component, following symlinks
/// (including dangling symlinks and symlinks discovered after collapsing `..`
/// over non-existent segments) while keeping non-existent suffixes lexically resolved.
pub(crate) fn canonicalize_with_nonexistent_tail(path: &Path) -> CoreResult<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };

    let mut queue: VecDeque<OwnedComponent> = abs.components().map(OwnedComponent::from).collect();
    let mut resolved = PathBuf::new();
    let mut hops: usize = 0;

    while let Some(comp) = queue.pop_front() {
        match comp {
            OwnedComponent::Prefix(p) => resolved.push(p),
            OwnedComponent::RootDir => resolved.push(Component::RootDir.as_os_str()),
            OwnedComponent::CurDir => {}
            OwnedComponent::ParentDir => {
                if resolved.file_name().is_some() {
                    resolved.pop();
                }
            }
            OwnedComponent::Normal(seg) => {
                resolved.push(seg);
                match std::fs::symlink_metadata(&resolved) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        hops += 1;
                        if hops > MAX_SYMLINK_HOPS {
                            return Err(CoreError::SafetyViolation(format!(
                                "symlink resolution exceeded {MAX_SYMLINK_HOPS} hops for '{}'",
                                path.display()
                            )));
                        }
                        let target = std::fs::read_link(&resolved)?;
                        if target.is_absolute() {
                            resolved.clear();
                        } else {
                            resolved.pop();
                        }
                        for target_comp in target.components().rev() {
                            queue.push_front(OwnedComponent::from(target_comp));
                        }
                    }
                    Ok(_) => {}
                    Err(err)
                        if matches!(
                            err.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                        ) => {}
                    Err(err) => return Err(CoreError::Io(err)),
                }
            }
        }
    }

    if resolved.as_os_str().is_empty() {
        Ok(PathBuf::from(Component::RootDir.as_os_str()))
    } else {
        Ok(resolved)
    }
}

/// Strictly confines `req_cwd` inside `boundary_root` and rejects any `denied_paths`.
/// Escapes (via `..`, symlinks, or dangling symlinks) and denied paths fail with
/// `CoreError::SafetyViolation`; in-bounds missing directories fail with `CoreError::NotFound`.
pub(crate) fn resolve_confined_path(
    boundary_root: &Path,
    default_work_dir: &Path,
    req_cwd: Option<&Path>,
    denied_paths: &[PathBuf],
) -> CoreResult<PathBuf> {
    let canon_boundary = std::fs::canonicalize(boundary_root).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            CoreError::NotFound(format!(
                "sandbox boundary '{}' does not exist",
                boundary_root.display()
            ))
        } else {
            CoreError::Io(err)
        }
    })?;

    let raw_target = match req_cwd {
        None => default_work_dir.to_path_buf(),
        Some(p) if p.is_absolute() => p.to_path_buf(),
        Some(p) => default_work_dir.join(p),
    };

    let resolved = canonicalize_with_nonexistent_tail(&raw_target)?;
    if !resolved.starts_with(&canon_boundary) {
        return Err(CoreError::SafetyViolation(format!(
            "cwd '{}' resolves to '{}' outside sandbox boundary '{}'",
            raw_target.display(),
            resolved.display(),
            canon_boundary.display()
        )));
    }

    for denied in denied_paths {
        let abs_denied = if denied.is_absolute() {
            denied.clone()
        } else {
            canon_boundary.join(denied)
        };
        let resolved_denied = canonicalize_with_nonexistent_tail(&abs_denied)?;
        if resolved.starts_with(&resolved_denied) {
            return Err(CoreError::SafetyViolation(format!(
                "cwd '{}' is inside denied path '{}'",
                resolved.display(),
                resolved_denied.display()
            )));
        }
    }

    if !resolved.exists() {
        return Err(CoreError::NotFound(format!(
            "cwd '{}' does not exist",
            resolved.display()
        )));
    }
    if !resolved.is_dir() {
        return Err(CoreError::Sandbox(format!(
            "cwd '{}' is not a directory",
            resolved.display()
        )));
    }

    Ok(resolved)
}

fn validate_env_pair(key: &str, value: &str) -> CoreResult<()> {
    if key.is_empty() || key.contains('=') || key.contains('\0') {
        return Err(CoreError::SafetyViolation(format!(
            "invalid environment variable key '{key}'"
        )));
    }
    if value.contains('\0') {
        return Err(CoreError::SafetyViolation(format!(
            "environment variable '{key}' contains NUL byte"
        )));
    }
    Ok(())
}

pub(crate) fn build_sanitized_env(
    baseline_allowlist: &[String],
    spec_allowlist: &[String],
    spec_env: &BTreeMap<String, String>,
    req_env: &BTreeMap<String, String>,
) -> CoreResult<BTreeMap<String, String>> {
    let mut env_map = BTreeMap::new();
    let allowed: BTreeSet<&str> = baseline_allowlist
        .iter()
        .chain(spec_allowlist.iter())
        .map(String::as_str)
        .collect();

    for key in allowed {
        if key.is_empty() || key.contains('=') || key.contains('\0') {
            continue;
        }
        if let Some(val) = std::env::var_os(key) {
            let val_str = val.to_string_lossy().into_owned();
            if !val_str.contains('\0') {
                env_map.insert(key.to_owned(), val_str);
            }
        }
    }

    for (k, v) in spec_env {
        validate_env_pair(k, v)?;
        env_map.insert(k.clone(), v.clone());
    }

    for (k, v) in req_env {
        validate_env_pair(k, v)?;
        env_map.insert(k.clone(), v.clone());
    }

    Ok(env_map)
}

fn trim_trailing_incomplete_utf8(buf: &mut Vec<u8>) {
    let len = buf.len();
    let mut cont_count = 0usize;
    while cont_count < 3 && cont_count < len && (buf[len - 1 - cont_count] & 0xC0) == 0x80 {
        cont_count += 1;
    }
    if cont_count == len {
        return;
    }
    let lead_idx = len - 1 - cont_count;
    let lead = buf[lead_idx];
    let expected_len = match lead {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return,
    };
    let tail = &buf[lead_idx..];
    if tail.len() >= expected_len {
        return;
    }
    if let Some(&b1) = tail.get(1) {
        let valid_b1 = match lead {
            0xE0 => (0xA0..=0xBF).contains(&b1),
            0xED => (0x80..=0x9F).contains(&b1),
            0xF0 => (0x90..=0xBF).contains(&b1),
            0xF4 => (0x80..=0x8F).contains(&b1),
            _ => (0x80..=0xBF).contains(&b1),
        };
        if !valid_b1 {
            return;
        }
    }
    buf.truncate(lead_idx);
}

async fn drain_bounded_stream<R>(
    mut reader: R,
    capture_cap: usize,
) -> std::io::Result<(Vec<u8>, bool)>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut buf = Vec::new();
    let mut truncated = false;
    let mut chunk = [0u8; 8192];

    loop {
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        if buf.len() < capture_cap {
            let remaining = capture_cap - buf.len();
            let take = remaining.min(n);
            buf.extend_from_slice(&chunk[..take]);
            if take < n {
                truncated = true;
            }
        } else {
            truncated = true;
        }
    }

    if truncated {
        trim_trailing_incomplete_utf8(&mut buf);
    }

    Ok((buf, truncated))
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn truncate_combined_utf8(
    raw_stdout: Vec<u8>,
    stdout_stream_truncated: bool,
    raw_stderr: Vec<u8>,
    stderr_stream_truncated: bool,
    max_output_bytes: Option<usize>,
) -> (String, String, bool) {
    let mut stdout = String::from_utf8_lossy(&raw_stdout).into_owned();
    let mut stderr = String::from_utf8_lossy(&raw_stderr).into_owned();
    let mut truncated = stdout_stream_truncated || stderr_stream_truncated;

    if let Some(limit) = max_output_bytes
        && stdout.len() + stderr.len() > limit
    {
        truncated = true;
        let stdout_keep = floor_char_boundary(&stdout, limit);
        stdout.truncate(stdout_keep);
        let remaining = limit.saturating_sub(stdout.len());
        let stderr_keep = floor_char_boundary(&stderr, remaining);
        stderr.truncate(stderr_keep);
    }

    (stdout, stderr, truncated)
}

async fn collect_reader_task(
    mut handle: tokio::task::JoinHandle<std::io::Result<(Vec<u8>, bool)>>,
    grace_on_timeout: bool,
) -> (Vec<u8>, bool) {
    if grace_on_timeout {
        match tokio::time::timeout(Duration::from_millis(DRAIN_GRACE_MS), &mut handle).await {
            Ok(Ok(Ok(res))) => res,
            Ok(_) => (Vec::new(), false),
            Err(_) => {
                handle.abort();
                (Vec::new(), true)
            }
        }
    } else {
        match handle.await {
            Ok(Ok(res)) => res,
            _ => (Vec::new(), false),
        }
    }
}

pub(crate) async fn run_command_with_limits(
    program: &str,
    args: &[String],
    cwd: &Path,
    env_map: &BTreeMap<String, String>,
    stdin_data: Option<&str>,
    timeout_ms: Option<u64>,
    max_output_bytes: Option<usize>,
) -> CoreResult<ExecOutput> {
    let started = Instant::now();
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(env_map)
        .kill_on_drop(true)
        .stdin(if stdin_data.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            CoreError::NotFound(format!("program '{program}' not found"))
        } else {
            CoreError::Io(err)
        }
    })?;

    if let Some(input) = stdin_data
        && let Some(mut child_stdin) = child.stdin.take()
    {
        let payload = input.as_bytes().to_vec();
        tokio::spawn(async move {
            let _ = child_stdin.write_all(&payload).await;
            let _ = child_stdin.shutdown().await;
        });
    }

    let capture_cap = max_output_bytes.unwrap_or(DEFAULT_MAX_OUTPUT_BYTES);
    let stdout_reader = child
        .stdout
        .take()
        .map(|out| tokio::spawn(drain_bounded_stream(out, capture_cap)));
    let stderr_reader = child
        .stderr
        .take()
        .map(|err| tokio::spawn(drain_bounded_stream(err, capture_cap)));

    let (exit_code, timed_out) = match timeout_ms {
        Some(ms) => match tokio::time::timeout(Duration::from_millis(ms), child.wait()).await {
            Ok(wait_res) => {
                let status = wait_res?;
                (status.code().unwrap_or(-1), false)
            }
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                (-1, true)
            }
        },
        None => {
            let status = child.wait().await?;
            (status.code().unwrap_or(-1), false)
        }
    };

    let (raw_stdout, stdout_trunc) = match stdout_reader {
        Some(h) => collect_reader_task(h, timed_out).await,
        None => (Vec::new(), false),
    };
    let (raw_stderr, stderr_trunc) = match stderr_reader {
        Some(h) => collect_reader_task(h, timed_out).await,
        None => (Vec::new(), false),
    };

    let (stdout, stderr, truncated) = truncate_combined_utf8(
        raw_stdout,
        stdout_trunc,
        raw_stderr,
        stderr_trunc,
        max_output_bytes,
    );

    Ok(ExecOutput {
        exit_code,
        stdout,
        stderr,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        timed_out,
        truncated,
    })
}
