use super::*;

use super::socket_guard::{reject_if_docker_sock_str, validate_docker_args, validate_mount_source_path};

fn validate_container_name(name: &str) -> CoreResult<()> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    {
        return Err(CoreError::InvalidState(format!(
            "invalid container name or id '{name}'"
        )));
    }
    Ok(())
}

fn validate_docker_env(env: &BTreeMap<String, String>) -> CoreResult<()> {
    for (k, v) in env {
        if k.is_empty() || k.contains('=') || k.contains('\0') || v.contains('\0') {
            return Err(CoreError::SafetyViolation(format!(
                "invalid docker environment variable '{k}'"
            )));
        }
        reject_if_docker_sock_str(k, "env key")?;
        reject_if_docker_sock_str(v, &format!("env '{k}'"))?;
    }
    Ok(())
}

fn normalize_path_against_workspace(path: &Path, workspace_root: &Path) -> CoreResult<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        workspace_root.join(path)
    };
    canonicalize_with_nonexistent_tail(&abs)
}

/// Builds and validates `docker run ...` arguments from a `SandboxSpec` and `DockerConfig`.
pub fn build_docker_run_args(
    spec: &SandboxSpec,
    config: &DockerConfig,
    container_name: &str,
) -> CoreResult<Vec<String>> {
    if spec.kind != SandboxKind::Docker {
        return Err(CoreError::InvalidState(format!(
            "build_docker_run_args requires SandboxKind::Docker, got {:?}",
            spec.kind
        )));
    }
    validate_container_name(container_name)?;
    validate_docker_env(&spec.env)?;

    let workspace_str = spec.workspace_root.to_string_lossy().into_owned();
    validate_mount_source_path(&workspace_str, "spec.workspace_root")?;

    let container_wd = config.container_work_dir.to_string_lossy().into_owned();
    if !config.container_work_dir.is_absolute() {
        return Err(CoreError::InvalidState(format!(
            "container_work_dir '{}' must be absolute",
            config.container_work_dir.display()
        )));
    }

    let norm_ws = canonicalize_with_nonexistent_tail(&spec.workspace_root)?;
    let norm_denied: Vec<PathBuf> = spec
        .denied_paths
        .iter()
        .map(|d| normalize_path_against_workspace(d, &norm_ws))
        .collect::<CoreResult<Vec<_>>>()?;

    let mut workspace_is_writable = false;
    let mut extra_writable_mounts: Vec<String> = Vec::new();
    for writable in &spec.writable_paths {
        let w_raw = writable.to_string_lossy();
        validate_mount_source_path(&w_raw, "spec.writable_paths")?;

        let norm_w = normalize_path_against_workspace(writable, &norm_ws)?;
        let w_norm_str = norm_w.to_string_lossy();
        validate_mount_source_path(&w_norm_str, "spec.writable_paths")?;

        if !norm_w.starts_with(&norm_ws) {
            return Err(CoreError::SafetyViolation(format!(
                "writable path '{}' resolves to '{}' outside workspace_root '{}'",
                writable.display(),
                norm_w.display(),
                norm_ws.display()
            )));
        }

        for denied in &norm_denied {
            if norm_w.starts_with(denied) {
                return Err(CoreError::SafetyViolation(format!(
                    "writable path '{}' overlaps denied path '{}'",
                    norm_w.display(),
                    denied.display()
                )));
            }
        }

        if norm_w == norm_ws {
            workspace_is_writable = true;
        } else if let Ok(rel) = norm_w.strip_prefix(&norm_ws)
            && !rel.as_os_str().is_empty()
        {
            let target = config.container_work_dir.join(rel);
            extra_writable_mounts.push(format!("{}:{}:rw", norm_w.display(), target.display()));
        }
    }

    let mut args = vec![
        "run".to_owned(),
        "-d".to_owned(),
        "--name".to_owned(),
        container_name.to_owned(),
        "-w".to_owned(),
        container_wd.clone(),
    ];

    if config.drop_all_caps {
        args.push("--cap-drop=ALL".to_owned());
    }
    if config.no_new_privileges {
        args.push("--security-opt=no-new-privileges".to_owned());
    }
    if spec.read_only_rootfs {
        args.push("--read-only".to_owned());
    }

    let network_arg = match &config.network_policy {
        Some(DockerNetworkPolicy::None) => "none".to_owned(),
        Some(DockerNetworkPolicy::Bridge) => "bridge".to_owned(),
        Some(DockerNetworkPolicy::Custom(name)) => {
            if name.trim().is_empty() {
                return Err(CoreError::InvalidState(
                    "custom docker network name cannot be empty".to_owned(),
                ));
            }
            name.clone()
        }
        None => {
            if spec.network_allowed {
                "bridge".to_owned()
            } else {
                "none".to_owned()
            }
        }
    };
    args.push(format!("--network={network_arg}"));

    if let Some(cpus) = spec.cpu_limit.or(config.default_cpu_limit) {
        if !cpus.is_finite() || cpus <= 0.0 {
            return Err(CoreError::InvalidState(format!(
                "invalid cpu_limit '{cpus}'"
            )));
        }
        args.push(format!("--cpus={cpus}"));
    }

    if let Some(mem_mb) = spec.memory_limit_mb.or(config.default_memory_limit_mb) {
        if mem_mb == 0 {
            return Err(CoreError::InvalidState(
                "memory_limit_mb must be > 0".to_owned(),
            ));
        }
        args.push(format!("--memory={mem_mb}m"));
    }

    if let Some(pids) = config.pids_limit {
        args.push(format!("--pids-limit={pids}"));
    }

    let ws_mode = if workspace_is_writable { "rw" } else { "ro" };
    args.push("-v".to_owned());
    args.push(format!("{workspace_str}:{container_wd}:{ws_mode}"));

    for mount_spec in extra_writable_mounts {
        args.push("-v".to_owned());
        args.push(mount_spec);
    }

    for mount in &config.extra_mounts {
        let src_str = mount.source.to_string_lossy().into_owned();
        validate_mount_source_path(&src_str, "DockerConfig.extra_mounts")?;
        let mode = if mount.read_only { "ro" } else { "rw" };
        args.push("-v".to_owned());
        args.push(format!("{src_str}:{}:{mode}", mount.target.display()));
    }

    for key in &spec.env_allowlist {
        if !key.is_empty()
            && !key.contains('=')
            && !key.contains('\0')
            && let Ok(val) = std::env::var(key)
        {
            reject_if_docker_sock_str(&val, key)?;
            args.push("-e".to_owned());
            args.push(format!("{key}={val}"));
        }
    }

    for (k, v) in &spec.env {
        args.push("-e".to_owned());
        args.push(format!("{k}={v}"));
    }

    args.extend(config.extra_args.iter().cloned());

    let image = spec
        .docker_image
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&config.default_image);
    args.push(image.to_owned());
    args.push("sleep".to_owned());
    args.push("infinity".to_owned());

    validate_docker_args(&args)?;
    Ok(args)
}

fn rel_stays_non_negative(rel: &Path) -> bool {
    let mut depth: usize = 0;
    for comp in rel.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::Normal(_) => depth += 1,
            std::path::Component::ParentDir => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => return false,
        }
    }
    true
}

fn resolve_container_cwd(
    handle: &SandboxHandle,
    req_cwd: Option<&Path>,
    container_work_dir: &Path,
) -> CoreResult<PathBuf> {
    let norm_container_wd = normalize_lexical(container_work_dir);
    let norm_ws = canonicalize_with_nonexistent_tail(&handle.workspace_root)?;
    let lex_ws = normalize_lexical(&handle.workspace_root);

    let resolve_host_rel_to_container = |rel: &Path, display_src: &Path| -> CoreResult<PathBuf> {
        let candidate = if rel.as_os_str().is_empty() {
            norm_ws.clone()
        } else {
            norm_ws.join(rel)
        };
        let host_resolved = canonicalize_with_nonexistent_tail(&candidate)?;
        if let Ok(resolved_rel) = host_resolved.strip_prefix(&norm_ws) {
            Ok(normalize_lexical(&norm_container_wd.join(resolved_rel)))
        } else {
            Err(CoreError::SafetyViolation(format!(
                "cwd '{}' resolves to '{}' outside workspace '{}'",
                display_src.display(),
                host_resolved.display(),
                norm_ws.display()
            )))
        }
    };

    let mapped = match req_cwd {
        None => norm_container_wd.clone(),
        Some(p) if !p.is_absolute() => {
            let container_candidate = normalize_lexical(&norm_container_wd.join(p));
            if !container_candidate.starts_with(&norm_container_wd) {
                container_candidate
            } else {
                resolve_host_rel_to_container(p, p)?
            }
        }
        Some(p) => {
            let lex_p = normalize_lexical(p);
            if let Ok(rel) = lex_p.strip_prefix(&norm_container_wd) {
                let effective_rel = match p.strip_prefix(&norm_container_wd) {
                    Ok(raw_rel) if rel_stays_non_negative(raw_rel) => raw_rel,
                    _ => rel,
                };
                resolve_host_rel_to_container(effective_rel, p)?
            } else {
                let norm_p = canonicalize_with_nonexistent_tail(p)?;
                if let Ok(rel) = norm_p.strip_prefix(&norm_ws) {
                    normalize_lexical(&norm_container_wd.join(rel))
                } else {
                    norm_p
                }
            }
        }
    };

    if !mapped.starts_with(&norm_container_wd) {
        return Err(CoreError::SafetyViolation(format!(
            "container cwd '{}' escapes '{}'",
            mapped.display(),
            norm_container_wd.display()
        )));
    }

    for denied in &handle.denied_paths {
        let mut denied_candidates = Vec::new();
        if !denied.is_absolute() {
            denied_candidates.push(normalize_lexical(&norm_container_wd.join(denied)));
            if let Ok(host_resolved) = canonicalize_with_nonexistent_tail(&norm_ws.join(denied))
                && let Ok(rel) = host_resolved.strip_prefix(&norm_ws)
            {
                denied_candidates.push(normalize_lexical(&norm_container_wd.join(rel)));
            }
        } else {
            let lex_denied = normalize_lexical(denied);
            if let Ok(rel) = lex_denied.strip_prefix(&norm_container_wd) {
                denied_candidates.push(lex_denied.clone());
                if let Ok(host_resolved) = canonicalize_with_nonexistent_tail(&norm_ws.join(rel))
                    && let Ok(resolved_rel) = host_resolved.strip_prefix(&norm_ws)
                {
                    denied_candidates.push(normalize_lexical(&norm_container_wd.join(resolved_rel)));
                }
            }
            if let Ok(rel) = lex_denied.strip_prefix(&lex_ws)
                && let Ok(host_resolved) = canonicalize_with_nonexistent_tail(&norm_ws.join(rel))
                && let Ok(resolved_rel) = host_resolved.strip_prefix(&norm_ws)
            {
                denied_candidates.push(normalize_lexical(&norm_container_wd.join(resolved_rel)));
            }
            if let Ok(norm_denied) = canonicalize_with_nonexistent_tail(denied) {
                if let Ok(rel) = norm_denied.strip_prefix(&norm_ws) {
                    denied_candidates.push(normalize_lexical(&norm_container_wd.join(rel)));
                } else {
                    denied_candidates.push(norm_denied);
                }
            }
        }

        for mapped_denied in denied_candidates {
            if mapped.starts_with(&mapped_denied) {
                return Err(CoreError::SafetyViolation(format!(
                    "container cwd '{}' is inside denied path '{}'",
                    mapped.display(),
                    mapped_denied.display()
                )));
            }
        }
    }

    Ok(mapped)
}

/// Builds and validates `docker exec ...` arguments for an existing `SandboxHandle`.
pub fn build_docker_exec_args(
    handle: &SandboxHandle,
    req: &ExecRequest,
    container_work_dir: &Path,
) -> CoreResult<Vec<String>> {
    if handle.kind != SandboxKind::Docker {
        return Err(CoreError::InvalidState(format!(
            "build_docker_exec_args requires SandboxKind::Docker, got {:?}",
            handle.kind
        )));
    }
    let container_id = handle.container_id.as_deref().ok_or_else(|| {
        CoreError::InvalidState("Docker SandboxHandle missing container_id".to_owned())
    })?;
    validate_container_name(container_id)?;
    validate_docker_env(&req.env)?;

    let cwd = resolve_container_cwd(handle, req.cwd.as_deref(), container_work_dir)?;

    let mut args = vec![
        "exec".to_owned(),
        "-i".to_owned(),
        "-w".to_owned(),
        cwd.to_string_lossy().into_owned(),
    ];

    for (k, v) in &req.env {
        args.push("-e".to_owned());
        args.push(format!("{k}={v}"));
    }

    args.push(container_id.to_owned());
    args.push(req.program.clone());
    args.extend(req.args.iter().cloned());

    validate_docker_args(&args)?;
    Ok(args)
}

/// Builds validated `docker rm -f <container_id>` arguments.
pub fn build_docker_rm_args(container_id: &str) -> CoreResult<Vec<String>> {
    validate_container_name(container_id)?;
    Ok(vec![
        "rm".to_owned(),
        "-f".to_owned(),
        container_id.to_owned(),
    ])
}
