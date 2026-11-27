use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use globset::{Glob, GlobSet, GlobSetBuilder};
use ipnet::IpNet;
use qioqio_core::{CoreError, CoreResult, ExecOutput};
use rightkit_sandbox::{
    EnvPolicy, LoopbackPolicy, NetworkPolicy, PinHandle, PtyError, PtySize, ResourceAuthority,
    ResourceProfile, Sandbox, SandboxCommand, SandboxError, SandboxPolicy, SeccompMode,
    default_user_dirs, deny_read_enforced, is_interpreter_dir, is_landlock_available,
    read_root_is_too_broad, user_profile_root,
};
use uuid::Uuid;

use crate::local::{DEFAULT_MAX_OUTPUT_BYTES, canonicalize_with_nonexistent_tail};
use crate::net_proxy::{ScopedNetProxy, ScopedNetworkPolicy};

const DEFAULT_EXEC_TIMEOUT_SECS: u64 = 3600;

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
}

impl Default for LocalSandboxConfig {
    fn default() -> Self {
        Self {
            fail_closed: true,
            network_mode: OsNetworkMode::Offline,
            force_unsupported_for_test: false,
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

fn sandbox_denial_err(fail_closed: bool, msg: String) -> CoreError {
    if fail_closed {
        CoreError::SafetyViolation(msg)
    } else {
        CoreError::Sandbox(msg)
    }
}

pub fn ensure_os_sandbox_supported(cfg: &LocalSandboxConfig) -> CoreResult<()> {
    if cfg.force_unsupported_for_test {
        return Err(sandbox_denial_err(
            cfg.fail_closed,
            "fail-closed: host OS sandbox confinement is unavailable".to_owned(),
        ));
    }
    #[cfg(target_os = "linux")]
    if !is_landlock_available() {
        return Err(sandbox_denial_err(
            cfg.fail_closed,
            "fail-closed: Linux Landlock is unavailable on this kernel; refusing unsandboxed execution"
                .to_owned(),
        ));
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        return Err(sandbox_denial_err(
            cfg.fail_closed,
            "fail-closed: OS native sandbox is not supported on this platform".to_owned(),
        ));
    }
    Ok(())
}

fn map_sandbox_error(err: SandboxError, fail_closed: bool, program: &str) -> CoreError {
    match err {
        SandboxError::Unsupported(msg) => sandbox_denial_err(fail_closed, msg),
        SandboxError::InvalidPolicy(msg) => CoreError::SafetyViolation(msg),
        SandboxError::ResourceDenied(msg) => CoreError::Sandbox(msg.to_string()),
        #[cfg(windows)]
        SandboxError::AncestorAccess { path, win32_error } => CoreError::Sandbox(format!(
            "AppContainer ancestor access failed on {}: Win32 error {win32_error}",
            path.display()
        )),
        SandboxError::Io(io_err) => {
            if io_err.kind() == std::io::ErrorKind::NotFound {
                CoreError::NotFound(format!("program '{program}' not found"))
            } else {
                CoreError::Io(io_err)
            }
        }
    }
}

fn strip_windows_verbatim(p: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = p.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    p
}

fn canonicalize_existing_or_nearest(path: &Path) -> Option<PathBuf> {
    if path.exists() {
        std::fs::canonicalize(path).ok().map(strip_windows_verbatim)
    } else {
        canonicalize_with_nonexistent_tail(path)
            .ok()
            .map(strip_windows_verbatim)
    }
}

fn discover_toolchain_roots(env_map: &BTreeMap<String, String>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let user_dirs = default_user_dirs();
    let mut exec_roots = BTreeSet::new();
    let mut interp_roots = BTreeSet::new();

    let mut candidate_dirs: Vec<PathBuf> = Vec::new();
    if let Some(path_val) = env_map
        .get("PATH")
        .cloned()
        .or_else(|| std::env::var("PATH").ok())
    {
        candidate_dirs.extend(std::env::split_paths(&path_val));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        candidate_dirs.push(parent.to_path_buf());
    }
    for var in ["CARGO_HOME", "RUSTUP_HOME"] {
        if let Some(val) = env_map.get(var).cloned().or_else(|| std::env::var(var).ok()) {
            let p = PathBuf::from(val);
            candidate_dirs.push(p.join("bin"));
            candidate_dirs.push(p);
        }
    }

    for dir in candidate_dirs {
        if !dir.is_dir() {
            continue;
        }
        let Some(canon) = canonicalize_existing_or_nearest(&dir) else {
            continue;
        };
        if read_root_is_too_broad(&canon, &user_dirs) {
            continue;
        }
        exec_roots.insert(canon.clone());
        if is_interpreter_dir(&canon) {
            interp_roots.insert(canon);
        }
    }

    (
        exec_roots.into_iter().collect(),
        interp_roots.into_iter().collect(),
    )
}

fn is_glob_pattern(s: &str) -> bool {
    s.contains('*') || s.contains('?') || s.contains('[')
}

fn expand_tilde_path(raw: &str) -> Option<PathBuf> {
    if let Some(rest) = raw.strip_prefix("~/") {
        user_profile_root().map(|home| home.join(rest))
    } else if raw == "~" {
        user_profile_root()
    } else {
        Some(PathBuf::from(raw))
    }
}

#[derive(Clone, Debug)]
pub struct SandboxPolicyInputs<'a> {
    pub workspace_root: &'a Path,
    pub work_dir: &'a Path,
    pub writable_paths: &'a [PathBuf],
    pub denied_paths: &'a [PathBuf],
    pub extra_read_paths: &'a [PathBuf],
    pub network_allowed: bool,
    pub read_only_rootfs: bool,
    pub tmp_dir: Option<&'a Path>,
    pub cfg: &'a LocalSandboxConfig,
}

struct PreparedPolicy {
    policy: SandboxPolicy,
    pins: Vec<PinHandle>,
    read_roots: Vec<PathBuf>,
    write_roots: Vec<PathBuf>,
}

fn build_policy_and_pins(
    sandbox: &Sandbox,
    inputs: &SandboxPolicyInputs<'_>,
    env_map: &BTreeMap<String, String>,
) -> CoreResult<PreparedPolicy> {
    ensure_os_sandbox_supported(inputs.cfg)?;

    let canon_ws = canonicalize_existing_or_nearest(inputs.workspace_root).ok_or_else(|| {
        CoreError::NotFound(format!(
            "workspace_root '{}' could not be resolved",
            inputs.workspace_root.display()
        ))
    })?;
    let canon_wd =
        canonicalize_existing_or_nearest(inputs.work_dir).unwrap_or_else(|| canon_ws.clone());

    let net_policy = if !inputs.network_allowed {
        NetworkPolicy::Deny
    } else {
        match &inputs.cfg.network_mode {
            OsNetworkMode::Offline => NetworkPolicy::Deny,
            OsNetworkMode::ScopedWhitelist { .. } => NetworkPolicy::Allow,
            OsNetworkMode::Unrestricted => {
                if inputs.cfg.fail_closed {
                    return Err(CoreError::SafetyViolation(
                        "fail-closed forbids network_mode = 'unrestricted'".to_owned(),
                    ));
                }
                NetworkPolicy::Allow
            }
        }
    };

    let mut policy = SandboxPolicy::new()
        .network(net_policy)
        .seccomp(SeccompMode::NetworkOnly)
        .allow_read(&canon_ws)
        .allow_exec(&canon_ws);

    if canon_wd != canon_ws {
        policy = policy.allow_read(&canon_wd).allow_exec(&canon_wd);
    }
    if matches!(
        inputs.cfg.network_mode,
        OsNetworkMode::ScopedWhitelist { .. }
    ) && net_policy == NetworkPolicy::Allow
    {
        policy = policy.loopback(LoopbackPolicy::Exempt);
    }

    let mut granted_read_dirs = vec![canon_ws.clone()];
    if canon_wd != canon_ws {
        granted_read_dirs.push(canon_wd.clone());
    }
    for extra in inputs.extra_read_paths {
        let abs = if extra.is_absolute() {
            extra.clone()
        } else {
            canon_ws.join(extra)
        };
        if abs.exists()
            && let Some(canon) = canonicalize_existing_or_nearest(&abs)
        {
            policy = policy.allow_read(&canon);
            granted_read_dirs.push(canon);
        }
    }

    let mut granted_write_dirs = Vec::new();
    if !(inputs.read_only_rootfs && inputs.writable_paths.is_empty()) {
        let effective_writable: Vec<PathBuf> = if inputs.writable_paths.is_empty() {
            vec![canon_wd.clone()]
        } else {
            inputs.writable_paths.to_vec()
        };
        for wp in effective_writable {
            let abs = if wp == Path::new(".") {
                canon_wd.clone()
            } else if wp.is_absolute() {
                wp
            } else {
                canon_wd.join(wp)
            };
            if let Some(canon) = canonicalize_existing_or_nearest(&abs) {
                policy = policy.allow_write(&canon);
                granted_write_dirs.push(canon);
            }
        }
    }

    if let Some(tmp) = inputs.tmp_dir
        && let Some(canon_tmp) = canonicalize_existing_or_nearest(tmp)
    {
        policy = policy.allow_write(&canon_tmp);
        granted_write_dirs.push(canon_tmp);
    }

    let (toolchain_roots, interp_roots) = discover_toolchain_roots(env_map);
    for root in toolchain_roots {
        policy = policy.allow_read(&root).allow_exec(&root);
        if !granted_read_dirs.contains(&root) {
            granted_read_dirs.push(root);
        }
    }

    let mut pins = Vec::new();
    if !interp_roots.is_empty()
        && let Ok(handle) = sandbox.pin_read_roots(&interp_roots)
    {
        pins.push(handle);
    }

    if deny_read_enforced() {
        for denied in inputs.denied_paths {
            let raw = denied.to_string_lossy();
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if is_glob_pattern(trimmed) {
                if let Some(rest) = trimmed.strip_prefix("~/") {
                    if let Some(home) = user_profile_root() {
                        policy = policy.deny_read_glob(format!("{}/{rest}", home.display()));
                    }
                } else if Path::new(trimmed).is_absolute() {
                    policy = policy.deny_read_glob(trimmed.to_owned());
                } else {
                    policy = policy.deny_read_glob(format!("{}/{trimmed}", canon_ws.display()));
                    if canon_wd != canon_ws {
                        policy =
                            policy.deny_read_glob(format!("{}/{trimmed}", canon_wd.display()));
                    }
                }
            } else if let Some(expanded) = expand_tilde_path(trimmed) {
                let abs = if expanded.is_absolute() {
                    expanded
                } else {
                    canon_ws.join(&expanded)
                };
                if let Some(canon_d) = canonicalize_existing_or_nearest(&abs) {
                    policy = policy.deny_read(canon_d);
                }
                if !Path::new(trimmed).is_absolute()
                    && !trimmed.starts_with('~')
                    && canon_wd != canon_ws
                    && let Some(canon_wd_d) = canonicalize_existing_or_nearest(&canon_wd.join(trimmed))
                {
                    policy = policy.deny_read(canon_wd_d);
                }
            }
        }
    }

    policy = policy.env(EnvPolicy {
        inherit: false,
        keep: Vec::new(),
        set: BTreeMap::new(),
    });

    Ok(PreparedPolicy {
        policy,
        pins,
        read_roots: granted_read_dirs,
        write_roots: granted_write_dirs,
    })
}

#[cfg(target_os = "linux")]
mod linux_bwrap {
    use super::*;
    use std::sync::OnceLock;

    static BWRAP_PROBE: OnceLock<Option<PathBuf>> = OnceLock::new();

    fn find_bwrap() -> Option<PathBuf> {
        let path_var = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join("bwrap");
            if cand.is_file() {
                return Some(cand);
            }
        }
        None
    }

    pub fn probe_bwrap() -> Option<&'static PathBuf> {
        BWRAP_PROBE
            .get_or_init(|| {
                let bwrap = find_bwrap()?;
                let mut cmd = std::process::Command::new(&bwrap);
                for sys in ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc"] {
                    if Path::new(sys).exists() {
                        cmd.args(["--ro-bind", sys, sys]);
                    }
                }
                cmd.args([
                    "--dev",
                    "/dev",
                    "--proc",
                    "/proc",
                    "--unshare-net",
                    "--die-with-parent",
                    "--",
                    "/bin/true",
                ]);
                let out = cmd.output().ok()?;
                out.status.success().then_some(bwrap)
            })
            .as_ref()
    }

    pub fn collect_denied_files(
        roots: &[PathBuf],
        denied_paths: &[PathBuf],
    ) -> Vec<PathBuf> {
        if denied_paths.is_empty() {
            return Vec::new();
        }
        let mut gsb = GlobSetBuilder::new();
        let mut exact_paths = Vec::new();
        for d in denied_paths {
            let raw = d.to_string_lossy();
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.starts_with("~/") || Path::new(trimmed).is_absolute() {
                if Path::new(trimmed).is_absolute() && !is_glob_pattern(trimmed) {
                    exact_paths.push(PathBuf::from(trimmed));
                }
                continue;
            }
            if let Ok(g) = Glob::new(trimmed) {
                gsb.add(g);
            }
            if !trimmed.contains('/')
                && let Ok(g) = Glob::new(&format!("**/{trimmed}"))
            {
                gsb.add(g);
            }
        }
        let Ok(globset) = gsb.build() else {
            return Vec::new();
        };
        let mut hits = BTreeSet::new();
        for root in roots {
            for exact in &exact_paths {
                if exact.starts_with(root) && exact.is_file() {
                    hits.insert(exact.clone());
                }
            }
            scan_dir_for_denied(root, root, &globset, &mut hits, 0);
        }
        hits.into_iter().collect()
    }

    fn scan_dir_for_denied(
        base: &Path,
        dir: &Path,
        globset: &GlobSet,
        hits: &mut BTreeSet<PathBuf>,
        depth: usize,
    ) {
        if depth > 6 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if name == ".git" || name == "target" || name == "node_modules" {
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                scan_dir_for_denied(base, &path, globset, hits, depth + 1);
            } else if ft.is_file() {
                let rel = path.strip_prefix(base).unwrap_or(&path);
                if globset.is_match(rel)
                    || path.file_name().is_some_and(|f| globset.is_match(f))
                {
                    hits.insert(path);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn wrap_with_bwrap(
        program: &str,
        args: &[String],
        cwd: &Path,
        read_roots: &[PathBuf],
        write_roots: &[PathBuf],
        denied_files: &[PathBuf],
        offline: bool,
    ) -> Option<(String, Vec<String>)> {
        let bwrap = probe_bwrap()?;
        if denied_files.is_empty() {
            return None;
        }
        let mut bwrap_args: Vec<String> = Vec::new();
        bwrap_args.push("--die-with-parent".to_owned());
        if offline {
            bwrap_args.push("--unshare-net".to_owned());
        }
        for sys in ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc"] {
            if Path::new(sys).exists() {
                bwrap_args.extend(["--ro-bind".to_owned(), sys.to_owned(), sys.to_owned()]);
            }
        }
        bwrap_args.extend(["--dev".to_owned(), "/dev".to_owned(), "--proc".to_owned(), "/proc".to_owned()]);
        for r in read_roots {
            let s = r.to_string_lossy();
            let covered_by_sys = ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc"]
                .iter()
                .any(|sys| s == *sys || s.starts_with(&format!("{sys}/")));
            if r.exists() && !covered_by_sys && !write_roots.iter().any(|w| w == r) {
                let owned = s.into_owned();
                bwrap_args.extend(["--ro-bind".to_owned(), owned.clone(), owned]);
            }
        }
        for w in write_roots {
            if w.exists() {
                let s = w.to_string_lossy().into_owned();
                bwrap_args.extend(["--bind".to_owned(), s.clone(), s]);
            }
        }
        for f in denied_files {
            if f.exists() {
                let s = f.to_string_lossy().into_owned();
                bwrap_args.extend(["--ro-bind".to_owned(), "/dev/null".to_owned(), s]);
            }
        }
        bwrap_args.extend([
            "--chdir".to_owned(),
            cwd.to_string_lossy().into_owned(),
            "--".to_owned(),
            program.to_owned(),
        ]);
        bwrap_args.extend(args.iter().cloned());
        Some((bwrap.to_string_lossy().into_owned(), bwrap_args))
    }
}

fn prepare_command(
    program: &str,
    args: &[String],
    cwd: &Path,
    env_map: &BTreeMap<String, String>,
) -> SandboxCommand {
    let mut cmd = SandboxCommand::new(program).args(args.to_vec()).cwd(cwd);
    for (k, v) in env_map {
        cmd = cmd.env(k.clone(), v.clone());
    }
    cmd
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
async fn run_bwrap_exec(
    bwrap_prog: &str,
    bwrap_args: &[String],
    cwd: &Path,
    env_map: &BTreeMap<String, String>,
    stdin_data: Option<&str>,
    timeout_ms: Option<u64>,
    max_output_bytes: Option<usize>,
) -> CoreResult<ExecOutput> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let started = Instant::now();
    let mut cmd = tokio::process::Command::new(bwrap_prog);
    cmd.args(bwrap_args)
        .current_dir(cwd)
        .env_clear()
        .envs(env_map)
        .stdin(if stdin_data.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let mut child = cmd.spawn().map_err(CoreError::Io)?;
    if let Some(input) = stdin_data
        && let Some(mut stdin_writer) = child.stdin.take()
    {
        let _ = stdin_writer.write_all(input.as_bytes()).await;
    }

    let cap = max_output_bytes.unwrap_or(DEFAULT_MAX_OUTPUT_BYTES);
    let read_cap = if max_output_bytes.is_some() {
        cap.saturating_add(8)
    } else {
        cap
    };
    let timeout = timeout_ms
        .map(Duration::from_millis)
        .unwrap_or_else(|| Duration::from_secs(DEFAULT_EXEC_TIMEOUT_SECS));

    let mut stdout_pipe = child.stdout.take().expect("piped stdout");
    let mut stderr_pipe = child.stderr.take().expect("piped stderr");

    let wait_res = tokio::time::timeout(timeout, async {
        let out_fut = async {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut trunc = false;
            while let Ok(n) = stdout_pipe.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                let room = read_cap.saturating_sub(buf.len());
                if room > 0 {
                    let take = room.min(n);
                    buf.extend_from_slice(&chunk[..take]);
                    if take < n {
                        trunc = true;
                    }
                } else {
                    trunc = true;
                }
            }
            (buf, trunc)
        };
        let err_fut = async {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut trunc = false;
            while let Ok(n) = stderr_pipe.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                let room = read_cap.saturating_sub(buf.len());
                if room > 0 {
                    let take = room.min(n);
                    buf.extend_from_slice(&chunk[..take]);
                    if take < n {
                        trunc = true;
                    }
                } else {
                    trunc = true;
                }
            }
            (buf, trunc)
        };
        tokio::join!(child.wait(), out_fut, err_fut)
    })
    .await;

    match wait_res {
        Ok((status_res, (raw_out, out_trunc), (raw_err, err_trunc))) => {
            let status = status_res.map_err(CoreError::Io)?;
            let (stdout, stderr, truncated) =
                truncate_combined_utf8(raw_out, raw_err, out_trunc || err_trunc, max_output_bytes);
            Ok(ExecOutput {
                exit_code: status.code().unwrap_or(-1),
                stdout,
                stderr,
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                timed_out: false,
                truncated,
            })
        }
        Err(_) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            Ok(ExecOutput {
                exit_code: -1,
                stdout: String::new(),
                stderr: "command timed out".to_owned(),
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                timed_out: true,
                truncated: false,
            })
        }
    }
}

fn prepare_env_with_tmp(
    base_env: &BTreeMap<String, String>,
    tmp_dir: &Path,
    proxy: Option<&ScopedNetProxy>,
) -> BTreeMap<String, String> {
    let mut env = base_env.clone();
    for key in ["PATH", "LANG", "LC_ALL", "TERM"] {
        if !env.contains_key(key)
            && let Ok(val) = std::env::var(key)
        {
            env.insert(key.to_owned(), val);
        }
    }
    let tmp_str = tmp_dir.to_string_lossy().into_owned();
    for k in ["TMPDIR", "TEMP", "TMP"] {
        env.entry(k.to_owned()).or_insert_with(|| tmp_str.clone());
    }
    if let Some(p) = proxy {
        env.extend(p.env_vars());
    }
    env
}

pub async fn maybe_start_scoped_proxy(
    network_allowed: bool,
    cfg: &LocalSandboxConfig,
) -> CoreResult<Option<ScopedNetProxy>> {
    if !network_allowed {
        return Ok(None);
    }
    match &cfg.network_mode {
        OsNetworkMode::ScopedWhitelist {
            allowed_domains,
            allowed_cidrs,
        } => {
            if cfg.fail_closed && allowed_domains.is_empty() && allowed_cidrs.is_empty() {
                return Err(CoreError::SafetyViolation(
                    "fail-closed requires allowed_domains or allowed_cidrs for scoped_whitelist"
                        .to_owned(),
                ));
            }
            let proxy = ScopedNetProxy::start(ScopedNetworkPolicy {
                allowed_domains: allowed_domains.clone(),
                allowed_cidrs: allowed_cidrs.clone(),
            })
            .await?;
            Ok(Some(proxy))
        }
        OsNetworkMode::Offline => Ok(None),
        OsNetworkMode::Unrestricted => {
            if cfg.fail_closed {
                return Err(CoreError::SafetyViolation(
                    "fail-closed forbids network_mode = 'unrestricted'".to_owned(),
                ));
            }
            Ok(None)
        }
    }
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

fn strip_trailing_incomplete_utf8(bytes: &[u8]) -> &[u8] {
    if bytes.is_empty() {
        return bytes;
    }
    let len = bytes.len();
    let mut i = len.saturating_sub(1);
    let min = len.saturating_sub(4);
    while i >= min {
        let b = bytes[i];
        if (b & 0xC0) != 0x80 {
            let expected = if b < 0x80 {
                1
            } else if (b & 0xE0) == 0xC0 {
                2
            } else if (b & 0xF0) == 0xE0 {
                3
            } else if (b & 0xF8) == 0xF0 {
                4
            } else {
                return bytes;
            };
            if len - i < expected {
                return &bytes[..i];
            }
            return bytes;
        }
        if i == 0 {
            break;
        }
        i -= 1;
    }
    bytes
}

pub(crate) fn truncate_combined_utf8(
    raw_stdout: Vec<u8>,
    raw_stderr: Vec<u8>,
    stream_truncated: bool,
    max_output_bytes: Option<usize>,
) -> (String, String, bool) {
    let stdout_slice = if stream_truncated {
        strip_trailing_incomplete_utf8(&raw_stdout)
    } else {
        raw_stdout.as_slice()
    };
    let stderr_slice = if stream_truncated {
        strip_trailing_incomplete_utf8(&raw_stderr)
    } else {
        raw_stderr.as_slice()
    };
    let mut stdout = String::from_utf8_lossy(stdout_slice).into_owned();
    let mut stderr = String::from_utf8_lossy(stderr_slice).into_owned();
    let mut truncated = stream_truncated;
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

#[allow(clippy::too_many_arguments)]
pub async fn run_sandboxed_exec(
    program: &str,
    args: &[String],
    cwd: &Path,
    env_map: &BTreeMap<String, String>,
    stdin_data: Option<&str>,
    timeout_ms: Option<u64>,
    max_output_bytes: Option<usize>,
    inputs: &SandboxPolicyInputs<'_>,
    existing_proxy: Option<&ScopedNetProxy>,
) -> CoreResult<ExecOutput> {
    let owned_tmp = if inputs.tmp_dir.is_none() {
        Some(ScopedSandboxTempDir::create()?)
    } else {
        None
    };
    let tmp_path = inputs
        .tmp_dir
        .or_else(|| owned_tmp.as_ref().map(ScopedSandboxTempDir::path))
        .expect("tmp_dir resolved");

    let owned_proxy = if existing_proxy.is_none() {
        maybe_start_scoped_proxy(inputs.network_allowed, inputs.cfg).await?
    } else {
        None
    };
    let active_proxy = existing_proxy.or(owned_proxy.as_ref());
    let eff_env = prepare_env_with_tmp(env_map, tmp_path, active_proxy);

    let sandbox = Sandbox::new(ResourceAuthority::new(ResourceProfile::Expanded));
    let mut eff_inputs = inputs.clone();
    eff_inputs.tmp_dir = Some(tmp_path);
    let PreparedPolicy {
        policy,
        pins,
        read_roots,
        write_roots,
    } = build_policy_and_pins(&sandbox, &eff_inputs, &eff_env)?;

    #[cfg(target_os = "linux")]
    {
        let mut scan_roots = read_roots.clone();
        for w in &write_roots {
            if !scan_roots.contains(w) {
                scan_roots.push(w.clone());
            }
        }
        let denied_files = linux_bwrap::collect_denied_files(&scan_roots, inputs.denied_paths);
        let offline = !inputs.network_allowed
            || matches!(inputs.cfg.network_mode, OsNetworkMode::Offline);
        if !denied_files.is_empty()
            && let Some((bwrap_prog, bwrap_args)) = linux_bwrap::wrap_with_bwrap(
                program,
                args,
                cwd,
                &read_roots,
                &write_roots,
                &denied_files,
                offline,
            )
        {
            return run_bwrap_exec(
                &bwrap_prog,
                &bwrap_args,
                cwd,
                &eff_env,
                stdin_data,
                timeout_ms,
                max_output_bytes,
            )
            .await;
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (&read_roots, &write_roots);

    let cmd = prepare_command(program, args, cwd, &eff_env);
    let fail_closed = inputs.cfg.fail_closed;
    let prog_owned = program.to_owned();
    let stdin_owned = stdin_data.map(str::to_owned);
    let cap = max_output_bytes.unwrap_or(DEFAULT_MAX_OUTPUT_BYTES);
    let read_cap = if max_output_bytes.is_some() {
        cap.saturating_add(8)
    } else {
        cap
    };
    let timeout = timeout_ms
        .map(Duration::from_millis)
        .unwrap_or_else(|| Duration::from_secs(DEFAULT_EXEC_TIMEOUT_SECS));

    let started = Instant::now();
    let out = tokio::task::spawn_blocking(move || -> CoreResult<_> {
        let _pins = pins;
        let mut child = if stdin_owned.is_some() {
            sandbox.spawn_piped(&policy, cmd)
        } else {
            sandbox.spawn(&policy, cmd)
        }
        .map_err(|e| map_sandbox_error(e, fail_closed, &prog_owned))?;

        if let Some(input) = stdin_owned
            && let Some(mut stdin_writer) = child.take_stdin()
        {
            let _ = stdin_writer.write_all(input.as_bytes());
            drop(stdin_writer);
        }

        child
            .wait_with_output_capped(timeout, read_cap)
            .map_err(CoreError::Io)
    })
    .await
    .map_err(|e| CoreError::Sandbox(format!("sandboxed exec task failed: {e}")))??;

    let (stdout, stderr, truncated) =
        truncate_combined_utf8(out.stdout, out.stderr, out.truncated, max_output_bytes);
    let exit_code = out.status.and_then(|s| s.code()).unwrap_or(-1);

    Ok(ExecOutput {
        exit_code,
        stdout,
        stderr,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        timed_out: out.timed_out,
        truncated,
    })
}

#[derive(Debug, Clone)]
pub struct SandboxedPtyOutput {
    pub exit_code: i32,
    pub output: String,
    pub timed_out: bool,
    pub cancelled: bool,
    pub truncated: bool,
    pub duration_ms: u64,
}

#[allow(clippy::too_many_arguments)]
pub async fn run_local_sandboxed_pty(
    command: String,
    workspace_root: PathBuf,
    work_dir: PathBuf,
    cwd: PathBuf,
    env_map: BTreeMap<String, String>,
    timeout_ms: u64,
    max_output_bytes: usize,
    cancel: Option<tokio::sync::watch::Receiver<bool>>,
    cfg: LocalSandboxConfig,
) -> CoreResult<SandboxedPtyOutput> {
    let owned_tmp = ScopedSandboxTempDir::create()?;
    let owned_proxy = maybe_start_scoped_proxy(false, &cfg).await?;
    let eff_env = prepare_env_with_tmp(&env_map, owned_tmp.path(), owned_proxy.as_ref());

    let sandbox = Sandbox::new(ResourceAuthority::new(ResourceProfile::Expanded));
    let writable = [work_dir.clone()];
    let inputs = SandboxPolicyInputs {
        workspace_root: &workspace_root,
        work_dir: &work_dir,
        writable_paths: &writable,
        denied_paths: &[],
        extra_read_paths: &[],
        network_allowed: false,
        read_only_rootfs: false,
        tmp_dir: Some(owned_tmp.path()),
        cfg: &cfg,
    };
    let PreparedPolicy {
        policy,
        pins,
        read_roots: _,
        write_roots: _,
    } = build_policy_and_pins(&sandbox, &inputs, &eff_env)?;
    let args = vec!["-c".to_owned(), command];
    let cmd = prepare_command("bash", &args, &cwd, &eff_env);
    let fail_closed = cfg.fail_closed;

    tokio::task::spawn_blocking(move || -> CoreResult<SandboxedPtyOutput> {
        let _tmp = owned_tmp;
        let _pins = pins;
        let start = Instant::now();
        let timeout = Duration::from_millis(timeout_ms);

        match sandbox.spawn_pty(Some(&policy), cmd.clone(), PtySize { rows: 24, cols: 120 }) {
            Ok(session) => {
                let mut timed_out = false;
                let mut cancelled = false;
                let exit_status = loop {
                    if cancel.as_ref().is_some_and(|rx| *rx.borrow()) {
                        cancelled = true;
                        let _ = session.kill_tree();
                        break None;
                    }
                    if let Some(st) = session.wait_exit(Duration::from_millis(15)).map_err(CoreError::Io)? {
                        break Some(st);
                    }
                    if start.elapsed() >= timeout {
                        timed_out = true;
                        let _ = session.kill_tree();
                        break None;
                    }
                };
                if !cancelled && !timed_out {
                    std::thread::sleep(Duration::from_millis(20));
                }
                let raw = session.output();
                drop(session);

                let truncated = raw.len() > max_output_bytes;
                let kept = if truncated {
                    strip_trailing_incomplete_utf8(&raw[..max_output_bytes])
                } else {
                    &raw
                };
                let mut output = String::from_utf8_lossy(kept).into_owned();
                if truncated
                    && let Some(last) = output.char_indices().next_back()
                    && last.1 == '\u{FFFD}'
                {
                    output.truncate(last.0);
                }
                Ok(SandboxedPtyOutput {
                    exit_code: exit_status.and_then(|s| s.code()).unwrap_or(1),
                    output,
                    timed_out,
                    cancelled,
                    truncated,
                    duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
                })
            }
            // Cross-platform Windows fallback: AppContainer PTY unsupported -> spawn confined piped child
            Err(PtyError::Sandbox(SandboxError::Unsupported(_))) => {
                let child = sandbox
                    .spawn(&policy, cmd)
                    .map_err(|e| map_sandbox_error(e, fail_closed, "bash"))?;
                let out = child
                    .wait_with_output_capped(timeout, max_output_bytes)
                    .map_err(CoreError::Io)?;
                let (stdout, stderr, truncated) =
                    truncate_combined_utf8(out.stdout, out.stderr, out.truncated, Some(max_output_bytes));
                let mut output = stdout;
                if !stderr.is_empty() {
                    if !output.is_empty() && !output.ends_with('\n') {
                        output.push('\n');
                    }
                    output.push_str(&stderr);
                }
                Ok(SandboxedPtyOutput {
                    exit_code: out.status.and_then(|s| s.code()).unwrap_or(1),
                    output,
                    timed_out: out.timed_out,
                    cancelled: cancel.as_ref().is_some_and(|rx| *rx.borrow()),
                    truncated,
                    duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
                })
            }
            Err(PtyError::Sandbox(e)) => Err(map_sandbox_error(e, fail_closed, "bash")),
            Err(PtyError::Io(e)) => Err(CoreError::Io(e)),
            Err(other) => Err(CoreError::Sandbox(other.to_string())),
        }
    })
    .await
    .map_err(|e| CoreError::Sandbox(format!("sandboxed PTY task failed: {e}")))?
}

/// Prepares a confined `SandboxPolicy`, private temp dir, optional proxy, and `SandboxCommand`
/// for external streaming CLIs (`GenericCliAdapter`).
pub async fn prepare_confined_command(
    program: &str,
    args: &[String],
    cwd: &Path,
    env_map: &BTreeMap<String, String>,
    inputs: &SandboxPolicyInputs<'_>,
) -> CoreResult<(
    Sandbox,
    SandboxPolicy,
    SandboxCommand,
    Vec<PinHandle>,
    ScopedSandboxTempDir,
    Option<ScopedNetProxy>,
)> {
    let tmp = ScopedSandboxTempDir::create()?;
    let proxy = maybe_start_scoped_proxy(inputs.network_allowed, inputs.cfg).await?;
    let eff_env = prepare_env_with_tmp(env_map, tmp.path(), proxy.as_ref());
    let sandbox = Sandbox::new(ResourceAuthority::new(ResourceProfile::Expanded));
    let mut eff_inputs = inputs.clone();
    eff_inputs.tmp_dir = Some(tmp.path());
    let PreparedPolicy {
        policy,
        pins,
        read_roots: _,
        write_roots: _,
    } = build_policy_and_pins(&sandbox, &eff_inputs, &eff_env)?;
    let cmd = prepare_command(program, args, cwd, &eff_env);
    Ok((sandbox, policy, cmd, pins, tmp, proxy))
}

#[derive(Debug, Clone)]
pub struct StreamingExecOutcome {
    pub exit_code: i32,
    pub stdout: String,
    pub timed_out: bool,
    pub cancelled: bool,
}

/// Runs a command under the OS native sandbox, streaming stdout/stderr lines via `line_tx`
/// while supporting stdin prompt delivery, cancellation, and wall-clock timeout.
#[allow(clippy::too_many_arguments)]
pub async fn run_confined_streaming(
    program: &str,
    args: &[String],
    cwd: &Path,
    env_map: &BTreeMap<String, String>,
    stdin_data: Option<String>,
    max_wall_secs: u64,
    cancel_rx: tokio::sync::watch::Receiver<bool>,
    line_tx: tokio::sync::mpsc::UnboundedSender<(String, String)>,
    inputs: &SandboxPolicyInputs<'_>,
) -> CoreResult<StreamingExecOutcome> {
    let (sandbox, policy, cmd, pins, tmp, proxy) =
        prepare_confined_command(program, args, cwd, env_map, inputs).await?;
    let fail_closed = inputs.cfg.fail_closed;
    let prog_owned = program.to_owned();

    tokio::task::spawn_blocking(move || -> CoreResult<StreamingExecOutcome> {
        let _pins = pins;
        let _tmp = tmp;
        let _proxy = proxy;

        let mut child = if stdin_data.is_some() {
            sandbox.spawn_piped(&policy, cmd)
        } else {
            sandbox.spawn(&policy, cmd)
        }
        .map_err(|e| map_sandbox_error(e, fail_closed, &prog_owned))?;

        if let Some(input) = stdin_data
            && let Some(mut stdin_writer) = child.take_stdin()
        {
            std::thread::spawn(move || {
                let _ = stdin_writer.write_all(input.as_bytes());
                let _ = stdin_writer.flush();
                drop(stdin_writer);
            });
        }

        let stdout = child.take_stdout();
        let stderr = child.take_stderr();

        let tx_out = line_tx.clone();
        let out_thread = std::thread::spawn(move || {
            let mut collected = String::new();
            if let Some(r) = stdout {
                use std::io::BufRead;
                for line in std::io::BufReader::new(r).lines().map_while(Result::ok) {
                    if !collected.is_empty() {
                        collected.push('\n');
                    }
                    collected.push_str(&line);
                    let _ = tx_out.send(("stdout".to_owned(), line));
                }
            }
            collected
        });

        let tx_err = line_tx;
        let err_thread = std::thread::spawn(move || {
            if let Some(r) = stderr {
                use std::io::BufRead;
                for line in std::io::BufReader::new(r).lines().map_while(Result::ok) {
                    let _ = tx_err.send(("stderr".to_owned(), line));
                }
            }
        });

        let started = Instant::now();
        let deadline = (max_wall_secs > 0).then(|| Duration::from_secs(max_wall_secs));
        let mut cancelled = false;
        let mut timed_out = false;

        loop {
            if *cancel_rx.borrow() {
                cancelled = true;
                let _ = child.terminate_tree_bounded(Duration::from_millis(500));
                break;
            }
            if let Some(limit) = deadline
                && started.elapsed() >= limit
            {
                timed_out = true;
                let _ = child.terminate_tree_bounded(Duration::from_millis(500));
                break;
            }
            if child.has_exited().unwrap_or(false) {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        let exit_code = if cancelled || timed_out {
            -1
        } else {
            child
                .wait_with_output(Duration::from_millis(500))
                .ok()
                .and_then(|o| o.status)
                .and_then(|s| s.code())
                .unwrap_or(-1)
        };

        let stdout_str = out_thread.join().unwrap_or_default();
        let _ = err_thread.join();

        Ok(StreamingExecOutcome {
            exit_code,
            stdout: stdout_str,
            timed_out,
            cancelled,
        })
    })
    .await
    .map_err(|e| CoreError::Sandbox(format!("confined streaming task failed: {e}")))?
}
