use std::collections::{BTreeSet, VecDeque};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use globset::{Glob, GlobSet, GlobSetBuilder};
use qioqio_core::{CoreError, CoreResult, PluginContext, ToolContext};
use serde_json::Value;

const MAX_SYMLINK_HOPS: usize = 40;
pub const STRUCTURED_FILE_TOOLS: &[&str] = &["read", "write", "hashline_edit", "apply_patch", "audited_rg", "ast_grep_wrapper"];
pub const WRITE_FILE_TOOLS: &[&str] = &["write", "hashline_edit", "apply_patch"];

pub fn default_sensitive_file_globs() -> Vec<String> {
    [
        "**/.env", "**/.env.*", "**/*.pem", "**/*.key", "**/*.p12", "**/*.pfx",
        "**/id_rsa", "**/id_rsa.*", "**/id_ed25519", "**/id_ed25519.*", "**/id_ecdsa*",
        "**/.ssh/**", "**/.aws/credentials", "**/.netrc", "**/.npmrc", "**/.pypirc",
        "**/credentials.json", "**/secrets.*", "/etc/shadow", "/etc/sudoers", "/var/run/docker.sock",
    ].into_iter().map(str::to_owned).collect()
}

pub fn build_sensitive_globset(patterns: &[String]) -> GlobSet {
    let mut gsb = GlobSetBuilder::new();
    for pat in patterns.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if let Some(rest) = pat.strip_prefix("~/")
            && let Ok(g) = Glob::new(&format!("**/{rest}")) { gsb.add(g); }
        if let Ok(g) = Glob::new(pat) { gsb.add(g); }
        if !pat.contains('/') && !pat.starts_with("**/")
            && let Ok(g) = Glob::new(&format!("**/{pat}")) { gsb.add(g); }
    }
    gsb.build().unwrap_or_else(|_| GlobSet::empty())
}

pub fn canonicalize_with_nonexistent_tail(path: &Path) -> std::io::Result<PathBuf> {
    let abs = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir()?.join(path) };
    let mut queue: VecDeque<OsString> = abs.components().map(|c| c.as_os_str().to_os_string()).collect();
    let (mut resolved, mut hops) = (PathBuf::new(), 0usize);
    while let Some(seg) = queue.pop_front() {
        let s = seg.to_string_lossy();
        if s == "." { continue; }
        if s == ".." {
            if !resolved.exists() {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "parent traversal through nonexistent path"));
            }
            if resolved.file_name().is_some() { resolved.pop(); }
            continue;
        }
        resolved.push(&seg);
        if let Ok(meta) = std::fs::symlink_metadata(&resolved) && meta.file_type().is_symlink() {
            hops += 1;
            if hops > MAX_SYMLINK_HOPS {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "symlink loop"));
            }
            let target = std::fs::read_link(&resolved)?;
            if target.is_absolute() { resolved.clear(); } else { resolved.pop(); }
            for tc in target.components().rev() { queue.push_front(tc.as_os_str().to_os_string()); }
        }
    }
    Ok(if resolved.as_os_str().is_empty() { PathBuf::from(Component::RootDir.as_os_str()) } else { resolved })
}

fn clean_patch_header(raw: &str, strip_prefix: usize) -> Option<String> {
    let p = raw.split('\t').next().unwrap_or(raw).trim().trim_matches('"');
    if p.is_empty() || p == "/dev/null" { return None; }
    if strip_prefix == 1 && let Some(r) = p.strip_prefix("a/").or_else(|| p.strip_prefix("b/")) { return Some(r.to_owned()); }
    Some(p.to_owned())
}

pub fn extract_structured_tool_paths(tool_name: &str, args: &Value) -> Vec<String> {
    if !STRUCTURED_FILE_TOOLS.contains(&tool_name) { return Vec::new(); }
    let mut out = BTreeSet::new();
    for key in ["path", "file_path", "cwd", "dir"] {
        if let Some(s) = args.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            out.insert(s.strip_prefix("file://localhost").or_else(|| s.strip_prefix("file://")).unwrap_or(s).to_owned());
        }
    }
    if tool_name == "apply_patch" && let Some(patch) = args.get("patch").and_then(Value::as_str) {
        let strip = args.get("strip_prefix").and_then(Value::as_u64).unwrap_or(1) as usize;
        for line in patch.lines() {
            let t = line.trim_start();
            if let Some(r) = line.strip_prefix("--- ").or_else(|| line.strip_prefix("+++ ")) {
                if let Some(c) = clean_patch_header(r, strip) { out.insert(c); }
            } else if let Some(r) = t.strip_prefix("*** Update File: ").or_else(|| t.strip_prefix("*** Add File: "))
                .or_else(|| t.strip_prefix("*** Delete File: ")).or_else(|| t.strip_prefix("*** Move to: "))
                && let Some(c) = clean_patch_header(r, 0) { out.insert(c); }
        }
    }
    out.into_iter().collect()
}

fn resolve_roots(base: &Path, paths: &[PathBuf]) -> CoreResult<Vec<PathBuf>> {
    paths.iter().map(|p| {
        let abs = if p.is_absolute() { p.clone() } else { base.join(p) };
        canonicalize_with_nonexistent_tail(&abs).map_err(CoreError::Io)
    }).collect()
}

#[allow(clippy::too_many_arguments)]
pub fn check_structured_tool_paths(
    ctx: &PluginContext, tool_ctx: &ToolContext, tool_name: &str, args: &Value,
    allowed_paths: &[PathBuf], writable_paths: Option<&[PathBuf]>, allow_work_dir: bool, sensitive_globset: &GlobSet,
) -> CoreResult<()> {
    let candidates = extract_structured_tool_paths(tool_name, args);
    if candidates.is_empty() { return Ok(()); }
    let mut allowed_roots = Vec::new();
    if allow_work_dir {
        allowed_roots.push(canonicalize_with_nonexistent_tail(&tool_ctx.work_dir)?);
        if ctx.workspace_root != tool_ctx.work_dir {
            allowed_roots.push(canonicalize_with_nonexistent_tail(&ctx.workspace_root)?);
        }
    }
    allowed_roots.extend(resolve_roots(&ctx.workspace_root, allowed_paths)?);
    let writable_roots = writable_paths.map(|wps| resolve_roots(&tool_ctx.work_dir, wps)).transpose()?;
    let is_write = WRITE_FILE_TOOLS.contains(&tool_name);

    for raw in &candidates {
        if raw.to_ascii_lowercase().contains("docker.sock") {
            return Err(CoreError::SafetyViolation(format!("docker.sock access forbidden: '{raw}'")));
        }
        let p = Path::new(raw);
        let norm = if p.is_absolute() { p.to_path_buf() } else { tool_ctx.work_dir.join(p) };
        let canon = canonicalize_with_nonexistent_tail(&norm)
            .map_err(|e| CoreError::SafetyViolation(format!("path resolution failed for '{raw}': {e}")))?;
        let rel = canon.strip_prefix(&tool_ctx.work_dir).ok();
        if sensitive_globset.is_match(p) || sensitive_globset.is_match(&norm) || sensitive_globset.is_match(&canon)
            || rel.is_some_and(|r| sensitive_globset.is_match(r))
            || p.file_name().is_some_and(|f| sensitive_globset.is_match(f))
            || canon.file_name().is_some_and(|f| sensitive_globset.is_match(f))
        {
            return Err(CoreError::SafetyViolation(format!("access to sensitive file '{raw}' is forbidden")));
        }
        if !allowed_roots.iter().any(|r| canon.starts_with(r)) {
            return Err(CoreError::SafetyViolation(format!("path '{raw}' (resolved '{}') escapes allowed scope", canon.display())));
        }
        if is_write && let Some(ref w_roots) = writable_roots && !w_roots.iter().any(|r| canon.starts_with(r)) {
            return Err(CoreError::SafetyViolation(format!("write target '{raw}' outside writable_paths")));
        }
    }
    Ok(())
}
