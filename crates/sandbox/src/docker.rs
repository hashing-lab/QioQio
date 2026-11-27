use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use qioqio_core::{
    CoreError, CoreResult, ExecOutput, ExecRequest, SandboxHandle, SandboxKind, SandboxProvider,
    SandboxSpec,
};

use crate::local::{
    canonicalize_with_nonexistent_tail, normalize_lexical, run_command_with_limits,
};

const META_CONTAINER_WORK_DIR: &str = "qioqio.container_work_dir";
const META_DOCKER_BINARY: &str = "qioqio.docker_binary";

/// Docker container network mode policy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", content = "network", rename_all = "snake_case")]
pub enum DockerNetworkPolicy {
    None,
    Bridge,
    Custom(String),
}

/// Additional bind mount specification for [`DockerConfig`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DockerMount {
    pub source: PathBuf,
    pub target: PathBuf,
    pub read_only: bool,
}

/// Configuration for [`DockerProvider`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DockerConfig {
    pub default_image: String,
    pub network_policy: Option<DockerNetworkPolicy>,
    pub pids_limit: Option<u64>,
    pub default_cpu_limit: Option<f32>,
    pub default_memory_limit_mb: Option<u64>,
    pub extra_mounts: Vec<DockerMount>,
    pub extra_args: Vec<String>,
    pub container_work_dir: PathBuf,
    pub drop_all_caps: bool,
    pub no_new_privileges: bool,
    pub docker_binary: String,
}

impl Default for DockerConfig {
    fn default() -> Self {
        Self {
            default_image: "ubuntu:24.04".to_owned(),
            network_policy: None,
            pids_limit: Some(256),
            default_cpu_limit: None,
            default_memory_limit_mb: None,
            extra_mounts: Vec::new(),
            extra_args: Vec::new(),
            container_work_dir: PathBuf::from("/workspace"),
            drop_all_caps: true,
            no_new_privileges: true,
            docker_binary: "docker".to_owned(),
        }
    }
}

#[derive(Clone, Debug)]
struct ProvisionedDockerState {
    container_work_dir: PathBuf,
    docker_binary: String,
}

/// Docker-backed sandbox provider that constructs validated `docker run` / `docker exec` / `docker rm`
/// invocations while strictly forbidding any host `docker.sock` exposure.
#[derive(Debug, Clone)]
pub struct DockerProvider {
    config: DockerConfig,
    default_timeout_ms: Option<u64>,
    default_max_output_bytes: Option<usize>,
    provisioned: Arc<RwLock<BTreeMap<String, ProvisionedDockerState>>>,
}

impl Default for DockerProvider {
    fn default() -> Self {
        Self::new(DockerConfig::default())
    }
}

impl DockerProvider {
    pub fn new(config: DockerConfig) -> Self {
        Self {
            config,
            default_timeout_ms: None,
            default_max_output_bytes: None,
            provisioned: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    pub fn config(&self) -> &DockerConfig {
        &self.config
    }

    pub fn with_default_timeout_ms(mut self, timeout_ms: Option<u64>) -> Self {
        self.default_timeout_ms = timeout_ms;
        self
    }

    pub fn with_default_max_output_bytes(mut self, max_bytes: Option<usize>) -> Self {
        self.default_max_output_bytes = max_bytes;
        self
    }
}

const MAX_PERCENT_DECODE_PASSES: usize = 16;
const KNOWN_DOCKER_SOCKET_PATHS: [&str; 2] = ["/var/run/docker.sock", "/run/docker.sock"];

fn percent_decode_once(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn percent_decode_recursive(raw: &str) -> (String, bool) {
    let mut decoded = raw.to_owned();
    for _ in 0..MAX_PERCENT_DECODE_PASSES {
        let next = percent_decode_once(&decoded);
        if next == decoded {
            return (decoded, true);
        }
        decoded = next;
    }
    let stabilized = percent_decode_once(&decoded) == decoded;
    (decoded, stabilized)
}

fn normalize_for_socket_check(raw: &str) -> String {
    let (decoded, _) = percent_decode_recursive(raw);
    let lowered = decoded.replace('\\', "/").to_ascii_lowercase();
    let normalized = normalize_lexical(Path::new(&lowered));
    normalized.to_string_lossy().into_owned()
}

fn reject_if_docker_sock_str(raw: &str, context: &str) -> CoreResult<()> {
    let (decoded, stabilized) = percent_decode_recursive(raw);
    if !stabilized {
        return Err(CoreError::SafetyViolation(format!(
            "excessive nested percent-encoding in {context}: '{raw}'"
        )));
    }
    let lowered = decoded.replace('\\', "/").to_ascii_lowercase();
    let norm = normalize_lexical(Path::new(&lowered))
        .to_string_lossy()
        .into_owned();
    let raw_lower = raw.to_ascii_lowercase();
    if norm.contains("docker.sock") || raw_lower.contains("docker.sock") {
        return Err(CoreError::SafetyViolation(format!(
            "forbidden docker.sock reference in {context}: '{raw}'"
        )));
    }
    Ok(())
}

fn is_forbidden_socket_ancestor(path: &Path) -> bool {
    let norm = normalize_lexical(path);
    if !norm.is_absolute() {
        return false;
    }
    let lower = PathBuf::from(norm.to_string_lossy().to_ascii_lowercase());
    KNOWN_DOCKER_SOCKET_PATHS.iter().any(|sock| {
        let sock_path = Path::new(sock);
        sock_path.starts_with(&norm)
            || sock_path.starts_with(&lower)
            || norm.starts_with(sock_path)
            || lower.starts_with(sock_path)
    })
}

fn validate_mount_source_path(src_str: &str, context: &str) -> CoreResult<()> {
    reject_if_docker_sock_str(src_str, context)?;

    let norm = normalize_for_socket_check(src_str);
    let norm_path = Path::new(&norm);
    if is_forbidden_socket_ancestor(norm_path) {
        return Err(CoreError::SafetyViolation(format!(
            "forbidden parent mount source '{src_str}' in {context} could expose host docker.sock"
        )));
    }

    let src_path = Path::new(src_str);
    if src_path.is_absolute()
        || src_str.starts_with('.')
        || src_str.contains('/')
        || std::fs::symlink_metadata(src_path).is_ok()
    {
        match canonicalize_with_nonexistent_tail(src_path) {
            Ok(resolved) => {
                let resolved_str = resolved.to_string_lossy();
                reject_if_docker_sock_str(&resolved_str, context)?;
                if is_forbidden_socket_ancestor(&resolved) {
                    return Err(CoreError::SafetyViolation(format!(
                        "mount source '{src_str}' resolves to forbidden host path '{}'",
                        resolved.display()
                    )));
                }
                if resolved.is_dir()
                    && std::fs::symlink_metadata(resolved.join("docker.sock")).is_ok()
                {
                    return Err(CoreError::SafetyViolation(format!(
                        "directory mount source '{}' contains docker.sock",
                        resolved.display()
                    )));
                }
            }
            Err(err @ CoreError::SafetyViolation(_)) => return Err(err),
            Err(_) => {}
        }
    }

    if let Ok(meta) = std::fs::symlink_metadata(src_path)
        && meta.file_type().is_symlink()
        && let Ok(link_target) = std::fs::read_link(src_path)
    {
        reject_if_docker_sock_str(&link_target.to_string_lossy(), context)?;
    }

    Ok(())
}

fn unquote_csv_token(token: &str) -> String {
    let trimmed = token.trim();
    let mut out = String::with_capacity(trimmed.len());
    let mut quote: Option<char> = None;
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => {
                if ch == q {
                    if q == '"' && chars.peek() == Some(&'"') {
                        chars.next();
                        out.push('"');
                    } else {
                        quote = None;
                    }
                } else {
                    out.push(ch);
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                _ => out.push(ch),
            },
        }
    }
    out
}

fn split_csv_fields_raw(input: &str) -> CoreResult<Vec<String>> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        current.push(ch);
        match quote {
            Some(q) => {
                if ch == q {
                    if q == '"' && chars.peek() == Some(&'"') {
                        if let Some(next_ch) = chars.next() {
                            current.push(next_ch);
                        }
                    } else {
                        quote = None;
                    }
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                ',' => {
                    current.pop();
                    fields.push(std::mem::take(&mut current));
                }
                _ => {}
            },
        }
    }

    if quote.is_some() {
        return Err(CoreError::SafetyViolation(format!(
            "unterminated quote in --mount specification: '{input}'"
        )));
    }
    fields.push(current);
    Ok(fields)
}

fn find_unquoted_eq(field: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    let mut chars = field.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        match quote {
            Some(q) => {
                if ch == q {
                    if q == '"' && chars.peek().is_some_and(|(_, next_ch)| *next_ch == '"') {
                        chars.next();
                    } else {
                        quote = None;
                    }
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                '=' => return Some(idx),
                _ => {}
            },
        }
    }
    None
}

fn extract_volume_sources(spec: &str) -> Vec<String> {
    // Handle `src:dst[:opts]` including quoted volume source tokens.
    let mut candidates = Vec::new();
    let raw_src = spec.split(':').next().unwrap_or(spec);
    candidates.push(raw_src.to_owned());

    let unquoted_raw_src = unquote_csv_token(raw_src);
    if !candidates.contains(&unquoted_raw_src) {
        candidates.push(unquoted_raw_src);
    }

    let unquoted_spec = unquote_csv_token(spec);
    if unquoted_spec != spec {
        let from_unquoted = unquoted_spec.split(':').next().unwrap_or(&unquoted_spec);
        let from_unquoted_clean = unquote_csv_token(from_unquoted);
        if !candidates.contains(&from_unquoted_clean) {
            candidates.push(from_unquoted_clean);
        }
    }

    candidates
}

fn extract_mount_sources(mount_spec: &str) -> CoreResult<Vec<String>> {
    let mut sources = Vec::new();
    for raw_field in split_csv_fields_raw(mount_spec)? {
        let trimmed = raw_field.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed = if let Some(eq_idx) = find_unquoted_eq(trimmed) {
            let key = unquote_csv_token(&trimmed[..eq_idx])
                .trim()
                .to_ascii_lowercase();
            let val = unquote_csv_token(&trimmed[eq_idx + 1..]);
            Some((key, val))
        } else {
            let unquoted = unquote_csv_token(trimmed);
            unquoted
                .split_once('=')
                .map(|(k, v)| (k.trim().to_ascii_lowercase(), unquote_csv_token(v)))
        };
        if let Some((key, val)) = parsed
            && (key == "src" || key == "source")
        {
            sources.push(val);
        }
    }
    Ok(sources)
}

/// Parses a short-flag token (`-v`, `-dv`, `-dv/src:/dst`, `-dv=/src:/dst`, etc.)
/// to detect volume mounts while avoiding value-taking short flags whose values happen to contain `'v'`.
fn parse_short_volume_flag(arg: &str) -> Option<Option<&str>> {
    let rest = arg.strip_prefix('-')?;
    if rest.is_empty() || rest.starts_with('-') {
        return None;
    }
    for (offset, ch) in rest.char_indices() {
        if ch == 'v' {
            let after = &rest[offset + ch.len_utf8()..];
            if after.is_empty() {
                return Some(None);
            }
            let spec = after.strip_prefix('=').unwrap_or(after);
            return Some(Some(spec));
        }
        if matches!(ch, 'e' | 'w' | 'u' | 'p' | 'l' | 'm' | 'h' | 'a' | 'c') {
            return None;
        }
    }
    None
}

/// Validates a full `docker` CLI argument vector, failing closed with `CoreError::SafetyViolation`
/// if any flag, volume, `--mount`, environment setting, or host symlink exposes `docker.sock`.
pub fn validate_docker_args(args: &[String]) -> CoreResult<()> {
    let mut idx = 0;
    while idx < args.len() {
        let arg = &args[idx];
        reject_if_docker_sock_str(arg, "docker arg")?;

        if arg == "--volume" {
            if let Some(val) = args.get(idx + 1) {
                for src in extract_volume_sources(val) {
                    validate_mount_source_path(&src, arg)?;
                }
                idx += 2;
                continue;
            }
        } else if let Some(val) = arg.strip_prefix("--volume=") {
            for src in extract_volume_sources(val) {
                validate_mount_source_path(&src, "--volume")?;
            }
        } else if let Some(attached_spec) = parse_short_volume_flag(arg) {
            if let Some(val) = attached_spec {
                for src in extract_volume_sources(val) {
                    validate_mount_source_path(&src, arg)?;
                }
            } else if let Some(val) = args.get(idx + 1) {
                for src in extract_volume_sources(val) {
                    validate_mount_source_path(&src, arg)?;
                }
                idx += 2;
                continue;
            }
        } else if arg == "--mount" {
            if let Some(val) = args.get(idx + 1) {
                reject_if_docker_sock_str(val, "--mount")?;
                for src in extract_mount_sources(val)? {
                    validate_mount_source_path(&src, "--mount")?;
                }
                idx += 2;
                continue;
            }
        } else if let Some(val) = arg.strip_prefix("--mount=") {
            reject_if_docker_sock_str(val, "--mount")?;
            for src in extract_mount_sources(val)? {
                validate_mount_source_path(&src, "--mount")?;
            }
        } else if (arg == "-e" || arg == "--env")
            && let Some(val) = args.get(idx + 1)
        {
            reject_if_docker_sock_str(val, arg)?;
            idx += 2;
            continue;
        }

        idx += 1;
    }
    Ok(())
}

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

fn minimal_docker_host_env() -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for key in ["PATH", "HOME", "DOCKER_HOST", "DOCKER_CONTEXT", "DOCKER_CONFIG"] {
        if let Ok(val) = std::env::var(key) {
            env.insert(key.to_owned(), val);
        }
    }
    env
}

#[async_trait]
impl SandboxProvider for DockerProvider {
    fn kind(&self) -> SandboxKind {
        SandboxKind::Docker
    }

    async fn provision(&self, spec: &SandboxSpec) -> CoreResult<SandboxHandle> {
        let id = Uuid::new_v4().simple().to_string();
        let container_name = format!("qioqio-{id}");
        let args = build_docker_run_args(spec, &self.config, &container_name)?;

        let host_env = minimal_docker_host_env();
        if let Some(docker_host) = host_env.get("DOCKER_HOST") {
            reject_if_docker_sock_str(docker_host, "host DOCKER_HOST")?;
        }

        let cwd = if spec.workspace_root.is_dir() {
            spec.workspace_root.clone()
        } else {
            std::env::current_dir()?
        };

        let out = run_command_with_limits(
            &self.config.docker_binary,
            &args,
            &cwd,
            &host_env,
            None,
            self.default_timeout_ms,
            self.default_max_output_bytes,
        )
        .await?;

        if out.timed_out || out.exit_code != 0 {
            return Err(CoreError::Sandbox(format!(
                "docker run failed (exit={}, timed_out={}): {}",
                out.exit_code, out.timed_out, out.stderr
            )));
        }

        let container_id = {
            let trimmed = out.stdout.trim();
            if trimmed.is_empty() {
                container_name
            } else {
                trimmed.to_owned()
            }
        };

        {
            let mut guard = self.provisioned.write().map_err(|_| {
                CoreError::InvalidState("DockerProvider state lock poisoned".to_owned())
            })?;
            guard.insert(
                id.clone(),
                ProvisionedDockerState {
                    container_work_dir: self.config.container_work_dir.clone(),
                    docker_binary: self.config.docker_binary.clone(),
                },
            );
        }

        let mut metadata = BTreeMap::new();
        metadata.insert(
            META_CONTAINER_WORK_DIR.to_owned(),
            json!(self.config.container_work_dir.to_string_lossy()),
        );
        metadata.insert(
            META_DOCKER_BINARY.to_owned(),
            json!(self.config.docker_binary),
        );
        metadata.insert(
            "qioqio.read_only_rootfs".to_owned(),
            json!(spec.read_only_rootfs),
        );

        Ok(SandboxHandle {
            id,
            kind: SandboxKind::Docker,
            workspace_root: spec.workspace_root.clone(),
            work_dir: self.config.container_work_dir.clone(),
            branch: None,
            container_id: Some(container_id),
            writable_paths: spec.writable_paths.clone(),
            denied_paths: spec.denied_paths.clone(),
            network_allowed: spec.network_allowed,
            metadata,
        })
    }

    async fn exec(&self, handle: &SandboxHandle, req: ExecRequest) -> CoreResult<ExecOutput> {
        let (container_work_dir, docker_binary) = {
            let guard = self.provisioned.read().map_err(|_| {
                CoreError::InvalidState("DockerProvider state lock poisoned".to_owned())
            })?;
            if let Some(state) = guard.get(&handle.id) {
                (state.container_work_dir.clone(), state.docker_binary.clone())
            } else {
                let wd = handle
                    .metadata
                    .get(META_CONTAINER_WORK_DIR)
                    .and_then(|v| v.as_str())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| self.config.container_work_dir.clone());
                let bin = handle
                    .metadata
                    .get(META_DOCKER_BINARY)
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| self.config.docker_binary.clone());
                (wd, bin)
            }
        };

        let args = build_docker_exec_args(handle, &req, &container_work_dir)?;
        let host_env = minimal_docker_host_env();
        let cwd = std::env::current_dir()?;
        let timeout_ms = req.timeout_ms.or(self.default_timeout_ms);
        let max_output_bytes = req.max_output_bytes.or(self.default_max_output_bytes);

        run_command_with_limits(
            &docker_binary,
            &args,
            &cwd,
            &host_env,
            req.stdin.as_deref(),
            timeout_ms,
            max_output_bytes,
        )
        .await
    }

    async fn teardown(&self, handle: &SandboxHandle) -> CoreResult<()> {
        if handle.kind != SandboxKind::Docker {
            return Err(CoreError::InvalidState(format!(
                "DockerProvider cannot teardown handle kind {:?}",
                handle.kind
            )));
        }

        let docker_binary = {
            let mut guard = self.provisioned.write().map_err(|_| {
                CoreError::InvalidState("DockerProvider state lock poisoned".to_owned())
            })?;
            guard
                .remove(&handle.id)
                .map(|s| s.docker_binary)
                .or_else(|| {
                    handle
                        .metadata
                        .get(META_DOCKER_BINARY)
                        .and_then(|v| v.as_str())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| self.config.docker_binary.clone())
        };

        if let Some(cid) = &handle.container_id {
            let args = build_docker_rm_args(cid)?;
            let host_env = minimal_docker_host_env();
            let cwd = std::env::current_dir()?;
            let _ = run_command_with_limits(
                &docker_binary,
                &args,
                &cwd,
                &host_env,
                None,
                self.default_timeout_ms,
                self.default_max_output_bytes,
            )
            .await;
        }
        Ok(())
    }
}
