use super::*;
use rightkit_sandbox::ConfinementMode;

/// Confinement mode for the permissive (non-strict) posture.
///
/// * macOS Seatbelt: `ConfinementMode::WriteOnly` — a default-allow profile that denies
///   every write outside the granted roots (rightkit realpath-resolves them, so
///   `/tmp` -> `/private/tmp` and TMPDIR under `/private/var/folders` keep working) and
///   leaves Mach-lookup, sysctl-read and DNS untouched. A `(deny default)` Strict profile
///   would NOT read `$HOME`: its `(allow file-read* (literal "/"))` does not recurse.
/// * Linux Landlock: `Strict` (the default) plus a read grant on `/` — Landlock handles
///   READ access, so without that grant every unlisted path is kernel-denied. rightkit
///   refuses `WriteOnly` on Linux, hence the split.
#[must_use]
pub fn permissive_confinement_mode() -> ConfinementMode {
    if cfg!(target_os = "macos") {
        ConfinementMode::WriteOnly
    } else {
        ConfinementMode::Strict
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

pub(crate) fn map_sandbox_error(err: SandboxError, fail_closed: bool, program: &str) -> CoreError {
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
    // rustup's own defaults when the env vars are unset (the Arch/Manjaro layout is
    // exactly this: shim at /usr/bin/rustup, toolchain + settings under $HOME).
    // Without this fallback a fail-closed read-confining tier would EACCES on
    // `$HOME/.rustup/settings.toml` for every rustup user who never exports the vars.
    if let Some(home) = user_profile_root() {
        for rel in [".cargo", ".rustup"] {
            candidate_dirs.push(home.join(rel));
            candidate_dirs.push(home.join(rel).join("bin"));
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

pub(crate) fn is_glob_pattern(s: &str) -> bool {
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

pub(crate) struct PreparedPolicy {
    pub(crate) policy: SandboxPolicy,
    pub(crate) pins: Vec<PinHandle>,
    pub(crate) read_roots: Vec<PathBuf>,
    pub(crate) write_roots: Vec<PathBuf>,
}

pub(crate) fn build_policy_and_pins(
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
            OsNetworkMode::ScopedWhitelist { .. } => {
                if inputs.cfg.fail_closed {
                    NetworkPolicy::Deny
                } else {
                    NetworkPolicy::Allow
                }
            }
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

    // Permissive posture (non fail-closed), Codex-style: reads and execution unrestricted,
    // writes confined to the granted roots. The two kernels need different shapes — see
    // `permissive_confinement_mode`.
    if !inputs.cfg.fail_closed {
        policy = policy.mode(permissive_confinement_mode());
        #[cfg(not(target_os = "macos"))]
        {
            policy = policy.allow_read(Path::new("/"));
        }
        // Denylist-only `guard` posture: the whole host stays writable (and executable
        // on Landlock, which would otherwise confine exec to the granted roots) so no
        // toolchain can hit an allowlist miss. The deny-write blacklist itself is
        // enforced by the bubblewrap read-only re-binds (see `wrap_guard_denywrite`);
        // this wide grant is the no-bwrap fallback and the macOS WriteOnly shape.
        if inputs.cfg.deny_write_only {
            policy = policy.allow_write(Path::new("/"));
            #[cfg(not(target_os = "macos"))]
            {
                policy = policy.allow_exec(Path::new("/"));
            }
        }
    }

    if canon_wd != canon_ws {
        policy = policy.allow_read(&canon_wd).allow_exec(&canon_wd);
    }
    if matches!(
        inputs.cfg.network_mode,
        OsNetworkMode::ScopedWhitelist { .. }
    ) && inputs.network_allowed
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

    // Guard mode keeps every read open (`~/.ssh` included) so `git push/fetch`, `ssh`,
    // `scp` and package managers work untouched; its deny-write blacklist never reaches
    // the seatbelt deny_read machinery (which denies reads too).
    if deny_read_enforced() && !inputs.cfg.deny_write_only {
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
