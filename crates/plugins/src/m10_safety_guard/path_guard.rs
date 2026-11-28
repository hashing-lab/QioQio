use std::collections::{BTreeSet, VecDeque};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use globset::{Glob, GlobSet, GlobSetBuilder};
use qioqio_core::{CoreError, CoreResult, PluginContext, ToolContext, ToolOutput};
use qioqio_sandbox::net_proxy_guard::format_harness_policy_block;
use serde_json::{Value, json};

const MAX_SYMLINK_HOPS: usize = 40;
pub const STRUCTURED_FILE_TOOLS: &[&str] = &[
    "read",
    "write",
    "hashline_edit",
    "apply_patch",
    "audited_rg",
    "ast_grep_wrapper",
];
pub const WRITE_FILE_TOOLS: &[&str] = &["write", "hashline_edit", "apply_patch"];
pub const AI_IGNORE_FILES: &[&str] = &[
    ".aiignore",
    ".claudeignore",
    ".cursorignore",
    ".aiderignore",
];

#[derive(Clone, Debug)]
struct AiIgnoreRule {
    negated: bool,
    matcher: GlobSet,
}

#[derive(Clone, Debug, Default)]
pub struct AiIgnoreRules {
    rules: Vec<AiIgnoreRule>,
}

impl AiIgnoreRules {
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn load_from_roots(roots: &[&Path]) -> Self {
        let mut combined = Self::default();
        let mut seen_canon = BTreeSet::new();
        for root in roots {
            let Ok(canon_root) = std::fs::canonicalize(root) else {
                continue;
            };
            for filename in AI_IGNORE_FILES {
                let candidate = root.join(filename);
                let Ok(canon_file) = std::fs::canonicalize(&candidate) else {
                    continue;
                };
                if !canon_file.starts_with(&canon_root) || !canon_file.is_file() {
                    continue;
                }
                if !seen_canon.insert(canon_file.clone()) {
                    continue;
                }
                if let Ok(raw) = std::fs::read_to_string(&canon_file) {
                    combined.extend_from_str(&raw);
                }
            }
        }
        combined
    }

    pub fn parse(raw: &str) -> Self {
        let mut rules = Self::default();
        rules.extend_from_str(raw);
        rules
    }

    pub fn extend_from_str(&mut self, raw: &str) {
        for raw_line in raw.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let (negated, mut pat) = if let Some(rest) = trimmed.strip_prefix('!') {
                (true, rest.trim().to_owned())
            } else if let Some(rest) = trimmed.strip_prefix(r"\#") {
                (false, format!("#{rest}"))
            } else if let Some(rest) = trimmed.strip_prefix(r"\!") {
                (false, format!("!{rest}"))
            } else {
                (false, trimmed.to_owned())
            };

            pat = pat.replace('\\', "/");
            while let Some(stripped) = pat.strip_prefix("./") {
                pat = stripped.to_owned();
            }
            let anchored = pat.starts_with('/');
            while let Some(stripped) = pat.strip_prefix('/') {
                pat = stripped.to_owned();
            }
            let dir_only = pat.ends_with('/');
            let core = pat.trim_end_matches('/').trim();
            if core.is_empty() {
                continue;
            }

            let mut candidates = Vec::new();
            let has_slash = core.contains('/');
            if anchored || has_slash {
                candidates.push(core.to_owned());
                candidates.push(format!("{core}/**"));
                if !anchored && dir_only {
                    candidates.push(format!("**/{core}"));
                    candidates.push(format!("**/{core}/**"));
                }
            } else {
                candidates.push(core.to_owned());
                candidates.push(format!("{core}/**"));
                candidates.push(format!("**/{core}"));
                candidates.push(format!("**/{core}/**"));
            }

            let mut gsb = GlobSetBuilder::new();
            for c in candidates {
                if let Ok(g) = Glob::new(&c) {
                    gsb.add(g);
                }
            }
            if let Ok(matcher) = gsb.build() {
                self.rules.push(AiIgnoreRule { negated, matcher });
            }
        }
    }

    pub fn is_ignored(&self, rel_path: &Path) -> bool {
        if self.rules.is_empty() {
            return false;
        }
        let norm = rel_path
            .to_string_lossy()
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_start_matches('/')
            .to_owned();
        if norm.is_empty() {
            return false;
        }
        let mut ignored = false;
        for rule in &self.rules {
            if rule.matcher.is_match(&norm) {
                ignored = !rule.negated;
            }
        }
        ignored
    }
}

pub fn default_sensitive_file_globs() -> Vec<String> {
    [
        "**/.env",
        "**/.env.*",
        "**/*.pem",
        "**/*.key",
        "**/*.p12",
        "**/*.pfx",
        "**/id_rsa",
        "**/id_rsa.*",
        "**/id_ed25519",
        "**/id_ed25519.*",
        "**/id_ecdsa*",
        "**/.ssh/**",
        "**/.aws/credentials",
        "**/.netrc",
        "**/.npmrc",
        "**/.pypirc",
        "**/credentials.json",
        "**/secrets.*",
        "/etc/shadow",
        "/etc/sudoers",
        "/var/run/docker.sock",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

pub fn build_sensitive_globset(patterns: &[String]) -> GlobSet {
    let mut gsb = GlobSetBuilder::new();
    for pat in patterns.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if let Some(rest) = pat.strip_prefix("~/")
            && let Ok(g) = Glob::new(&format!("**/{rest}"))
        {
            gsb.add(g);
        }
        if let Ok(g) = Glob::new(pat) {
            gsb.add(g);
        }
        if !pat.contains('/')
            && !pat.starts_with("**/")
            && let Ok(g) = Glob::new(&format!("**/{pat}"))
        {
            gsb.add(g);
        }
    }
    gsb.build().unwrap_or_else(|_| GlobSet::empty())
}

pub fn canonicalize_with_nonexistent_tail(path: &Path) -> std::io::Result<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut queue: VecDeque<OsString> = abs
        .components()
        .map(|c| c.as_os_str().to_os_string())
        .collect();
    let (mut resolved, mut hops) = (PathBuf::new(), 0usize);
    while let Some(seg) = queue.pop_front() {
        let s = seg.to_string_lossy();
        if s == "." {
            continue;
        }
        if s == ".." {
            if !resolved.exists() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "parent traversal through nonexistent path",
                ));
            }
            if resolved.file_name().is_some() {
                resolved.pop();
            }
            continue;
        }
        resolved.push(&seg);
        if let Ok(meta) = std::fs::symlink_metadata(&resolved)
            && meta.file_type().is_symlink()
        {
            hops += 1;
            if hops > MAX_SYMLINK_HOPS {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "symlink loop",
                ));
            }
            let target = std::fs::read_link(&resolved)?;
            if target.is_absolute() {
                resolved.clear();
            } else {
                resolved.pop();
            }
            for tc in target.components().rev() {
                queue.push_front(tc.as_os_str().to_os_string());
            }
        }
    }
    Ok(if resolved.as_os_str().is_empty() {
        PathBuf::from(Component::RootDir.as_os_str())
    } else {
        resolved
    })
}

fn clean_patch_header(raw: &str, strip_prefix: usize) -> Option<String> {
    let p = raw.split('\t').next().unwrap_or(raw).trim().trim_matches('"');
    if p.is_empty() || p == "/dev/null" {
        return None;
    }
    if strip_prefix == 1
        && let Some(r) = p.strip_prefix("a/").or_else(|| p.strip_prefix("b/"))
    {
        return Some(r.to_owned());
    }
    Some(p.to_owned())
}

pub fn extract_structured_tool_paths(tool_name: &str, args: &Value) -> Vec<String> {
    if !STRUCTURED_FILE_TOOLS.contains(&tool_name) {
        return Vec::new();
    }
    let mut out = BTreeSet::new();
    for key in ["path", "file_path", "cwd", "dir", "target"] {
        if let Some(s) = args
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.insert(
                s.strip_prefix("file://localhost")
                    .or_else(|| s.strip_prefix("file://"))
                    .unwrap_or(s)
                    .to_owned(),
            );
        }
    }
    if let Some(arr) = args.get("paths").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                out.insert(
                    s.strip_prefix("file://localhost")
                        .or_else(|| s.strip_prefix("file://"))
                        .unwrap_or(s)
                        .to_owned(),
                );
            }
        }
    }
    if tool_name == "apply_patch"
        && let Some(patch) = args
            .get("patch")
            .or_else(|| args.get("diff"))
            .and_then(Value::as_str)
    {
        let strip = args
            .get("strip_prefix")
            .and_then(Value::as_u64)
            .unwrap_or(1) as usize;
        for line in patch.lines() {
            let t = line.trim_start();
            if let Some(r) = line.strip_prefix("--- ").or_else(|| line.strip_prefix("+++ ")) {
                if let Some(c) = clean_patch_header(r, strip) {
                    out.insert(c);
                }
            } else if let Some(r) = t
                .strip_prefix("*** Update File: ")
                .or_else(|| t.strip_prefix("*** Add File: "))
                .or_else(|| t.strip_prefix("*** Delete File: "))
                .or_else(|| t.strip_prefix("*** Move to: "))
                && let Some(c) = clean_patch_header(r, 0)
            {
                out.insert(c);
            }
        }
    }
    out.into_iter().collect()
}

fn resolve_roots(base: &Path, paths: &[PathBuf]) -> CoreResult<Vec<PathBuf>> {
    paths
        .iter()
        .map(|p| {
            let abs = if p.is_absolute() {
                p.clone()
            } else {
                base.join(p)
            };
            canonicalize_with_nonexistent_tail(&abs).map_err(CoreError::Io)
        })
        .collect()
}

fn is_canon_ai_ignored(
    ai_ignore: &AiIgnoreRules,
    canon: &Path,
    canon_work_dir: Option<&Path>,
    canon_ws_root: Option<&Path>,
) -> Option<bool> {
    let mut matched_root = false;
    if let Some(wd) = canon_work_dir
        && let Ok(rel) = canon.strip_prefix(wd)
    {
        matched_root = true;
        if ai_ignore.is_ignored(rel) {
            return Some(true);
        }
    }
    if let Some(ws) = canon_ws_root
        && let Ok(rel) = canon.strip_prefix(ws)
    {
        matched_root = true;
        if ai_ignore.is_ignored(rel) {
            return Some(true);
        }
    }
    matched_root.then_some(false)
}

fn is_path_ai_ignored(
    ai_ignore: &AiIgnoreRules,
    canon: &Path,
    raw: &str,
    canon_work_dir: Option<&Path>,
    canon_ws_root: Option<&Path>,
) -> bool {
    if ai_ignore.is_empty() {
        return false;
    }
    if is_canon_ai_ignored(ai_ignore, canon, canon_work_dir, canon_ws_root) == Some(true) {
        return true;
    }
    let raw_p = Path::new(raw);
    !raw_p.is_absolute() && ai_ignore.is_ignored(raw_p)
}

#[allow(clippy::too_many_arguments)]
pub fn check_structured_tool_paths(
    ctx: &PluginContext,
    tool_ctx: &ToolContext,
    tool_name: &str,
    args: &Value,
    allowed_paths: &[PathBuf],
    writable_paths: Option<&[PathBuf]>,
    allow_work_dir: bool,
    sensitive_globset: &GlobSet,
) -> CoreResult<()> {
    check_structured_tool_paths_with_options(
        ctx,
        tool_ctx,
        tool_name,
        args,
        allowed_paths,
        writable_paths,
        allow_work_dir,
        sensitive_globset,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn check_structured_tool_paths_with_options(
    ctx: &PluginContext,
    tool_ctx: &ToolContext,
    tool_name: &str,
    args: &Value,
    allowed_paths: &[PathBuf],
    writable_paths: Option<&[PathBuf]>,
    allow_work_dir: bool,
    sensitive_globset: &GlobSet,
    enforce_ai_ignore_files: bool,
) -> CoreResult<()> {
    let candidates = extract_structured_tool_paths(tool_name, args);
    if candidates.is_empty() {
        return Ok(());
    }
    let canon_work_dir = canonicalize_with_nonexistent_tail(&tool_ctx.work_dir).ok();
    let canon_ws_root = canonicalize_with_nonexistent_tail(&ctx.workspace_root).ok();

    let mut allowed_roots = Vec::new();
    if allow_work_dir {
        allowed_roots.push(canonicalize_with_nonexistent_tail(&tool_ctx.work_dir)?);
        if ctx.workspace_root != tool_ctx.work_dir {
            allowed_roots.push(canonicalize_with_nonexistent_tail(&ctx.workspace_root)?);
        }
    }
    allowed_roots.extend(resolve_roots(&ctx.workspace_root, allowed_paths)?);
    let writable_roots = writable_paths
        .map(|wps| resolve_roots(&tool_ctx.work_dir, wps))
        .transpose()?;
    let is_write = WRITE_FILE_TOOLS.contains(&tool_name);

    let ai_ignore = if enforce_ai_ignore_files {
        AiIgnoreRules::load_from_roots(&[&tool_ctx.work_dir, &ctx.workspace_root])
    } else {
        AiIgnoreRules::default()
    };

    for raw in &candidates {
        if raw.to_ascii_lowercase().contains("docker.sock") {
            return Err(CoreError::SafetyViolation(format_harness_policy_block(
                &format!("docker.sock access forbidden: '{raw}'"),
            )));
        }
        let p = Path::new(raw);
        let norm = if p.is_absolute() {
            p.to_path_buf()
        } else {
            tool_ctx.work_dir.join(p)
        };
        let canon = canonicalize_with_nonexistent_tail(&norm).map_err(|e| {
            CoreError::SafetyViolation(format_harness_policy_block(&format!(
                "path resolution failed for '{raw}': {e}"
            )))
        })?;
        let rel = canon.strip_prefix(&tool_ctx.work_dir).ok();
        if sensitive_globset.is_match(p)
            || sensitive_globset.is_match(&norm)
            || sensitive_globset.is_match(&canon)
            || rel.is_some_and(|r| sensitive_globset.is_match(r))
            || p.file_name().is_some_and(|f| sensitive_globset.is_match(f))
            || canon
                .file_name()
                .is_some_and(|f| sensitive_globset.is_match(f))
        {
            return Err(CoreError::SafetyViolation(format_harness_policy_block(
                &format!("access to sensitive file '{raw}' is forbidden"),
            )));
        }
        if !allowed_roots.iter().any(|r| canon.starts_with(r)) {
            return Err(CoreError::SafetyViolation(format_harness_policy_block(
                &format!(
                    "path '{raw}' (resolved '{}') escapes allowed scope",
                    canon.display()
                ),
            )));
        }
        if is_path_ai_ignored(
            &ai_ignore,
            &canon,
            raw,
            canon_work_dir.as_deref(),
            canon_ws_root.as_deref(),
        ) {
            return Err(CoreError::SafetyViolation(format_harness_policy_block(
                &format!("access to AI-ignored path '{raw}' is forbidden"),
            )));
        }
        if is_write
            && let Some(ref w_roots) = writable_roots
            && !w_roots.iter().any(|r| canon.starts_with(r))
        {
            return Err(CoreError::SafetyViolation(format_harness_policy_block(
                &format!("write target '{raw}' outside writable_paths"),
            )));
        }
    }
    Ok(())
}

fn strip_file_uri(raw: &str) -> &str {
    raw.strip_prefix("file://localhost")
        .or_else(|| raw.strip_prefix("file://"))
        .unwrap_or(raw)
}

fn resolve_search_base_dirs(
    tool_ctx: &ToolContext,
    args: &Value,
    canon_wd: Option<&Path>,
    canon_ws: Option<&Path>,
) -> Vec<PathBuf> {
    let mut raw_candidates: Vec<&str> = Vec::new();
    for key in ["path", "file_path", "cwd", "dir", "target"] {
        if let Some(s) = args
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            raw_candidates.push(strip_file_uri(s));
        }
    }
    if let Some(arr) = args.get("paths").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                raw_candidates.push(strip_file_uri(s));
            }
        }
    }
    let mut dirs = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in raw_candidates {
        if raw == "." {
            continue;
        }
        let p = Path::new(raw);
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else {
            tool_ctx.work_dir.join(p)
        };
        let Ok(canon) = canonicalize_with_nonexistent_tail(&abs) else {
            continue;
        };
        let inside_scope = canon_wd.is_some_and(|w| canon.starts_with(w))
            || canon_ws.is_some_and(|w| canon.starts_with(w));
        if inside_scope && (canon.is_dir() || !canon.exists()) && seen.insert(canon.clone()) {
            dirs.push(canon);
        }
    }
    dirs
}

pub fn filter_search_output_ai_ignore(
    ctx: &PluginContext,
    tool_ctx: &ToolContext,
    tool_name: &str,
    out: &mut ToolOutput,
) {
    filter_search_output_ai_ignore_with_args(ctx, tool_ctx, tool_name, &Value::Null, out);
}

pub fn filter_search_output_ai_ignore_with_args(
    ctx: &PluginContext,
    tool_ctx: &ToolContext,
    tool_name: &str,
    args: &Value,
    out: &mut ToolOutput,
) {
    if out.is_error || !matches!(tool_name, "audited_rg" | "ast_grep_wrapper") {
        return;
    }
    let ai_ignore = AiIgnoreRules::load_from_roots(&[&tool_ctx.work_dir, &ctx.workspace_root]);
    if ai_ignore.is_empty() {
        return;
    }
    let canon_wd = canonicalize_with_nonexistent_tail(&tool_ctx.work_dir).ok();
    let canon_ws = canonicalize_with_nonexistent_tail(&ctx.workspace_root).ok();
    let search_dirs =
        resolve_search_base_dirs(tool_ctx, args, canon_wd.as_deref(), canon_ws.as_deref());
    let wd_base = canon_wd.as_deref().unwrap_or(&tool_ctx.work_dir);
    let ws_base = canon_ws.as_deref().unwrap_or(&ctx.workspace_root);

    let check_candidate = |abs: PathBuf, raw_fallback: &str| -> bool {
        let canon = canonicalize_with_nonexistent_tail(&abs).unwrap_or(abs);
        if let Some(ignored) =
            is_canon_ai_ignored(&ai_ignore, &canon, canon_wd.as_deref(), canon_ws.as_deref())
        {
            return ignored;
        }
        let raw_p = Path::new(raw_fallback);
        !raw_p.is_absolute() && ai_ignore.is_ignored(raw_p)
    };

    let is_raw_ignored = |raw_path: &str| -> bool {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            return false;
        }
        let p = Path::new(trimmed);
        if p.is_absolute() {
            return check_candidate(p.to_path_buf(), trimmed);
        }
        if !search_dirs.is_empty() {
            let mut matched_existing = false;
            for dir in &search_dirs {
                let cand = dir.join(p);
                if cand.exists() || std::fs::symlink_metadata(&cand).is_ok() {
                    matched_existing = true;
                    if check_candidate(cand, trimmed) {
                        return true;
                    }
                }
            }
            if matched_existing {
                return false;
            }
            for base in [wd_base, ws_base] {
                let cand = base.join(p);
                if cand.exists() || std::fs::symlink_metadata(&cand).is_ok() {
                    matched_existing = true;
                    if check_candidate(cand, trimmed) {
                        return true;
                    }
                }
            }
            if matched_existing {
                return false;
            }
            return search_dirs
                .iter()
                .map(|dir| dir.join(p))
                .chain([wd_base.join(p), ws_base.join(p)])
                .any(|cand| check_candidate(cand, trimmed));
        }
        let cand_wd = wd_base.join(p);
        if cand_wd.exists() || std::fs::symlink_metadata(&cand_wd).is_ok() || ws_base == wd_base {
            check_candidate(cand_wd, trimmed)
        } else {
            let cand_ws = ws_base.join(p);
            if cand_ws.exists() || std::fs::symlink_metadata(&cand_ws).is_ok() {
                check_candidate(cand_ws, trimmed)
            } else {
                check_candidate(cand_wd, trimmed) || check_candidate(cand_ws, trimmed)
            }
        }
    };

    if tool_name == "audited_rg" {
        if out.content.trim() == "No matches found." || out.content.trim().is_empty() {
            return;
        }
        let mode = out
            .metadata
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("files_with_matches");
        let kept: Vec<&str> = out
            .content
            .lines()
            .filter(|line| {
                if line.trim().is_empty() {
                    return false;
                }
                let path_part = match mode {
                    "files_with_matches" => *line,
                    _ => line.split(':').next().unwrap_or(line),
                };
                !is_raw_ignored(path_part)
            })
            .collect();
        if kept.is_empty() {
            out.content = "No matches found.".to_owned();
            if out.metadata.contains_key("match_count") {
                out.metadata.insert("match_count".to_owned(), json!(0));
            }
        } else {
            let count = kept.len();
            out.content = kept.join("\n");
            if out.metadata.contains_key("match_count") {
                out.metadata.insert("match_count".to_owned(), json!(count));
            }
        }
    } else if tool_name == "ast_grep_wrapper" {
        if out.content.trim() == "No structural AST matches found." || out.content.trim().is_empty()
        {
            return;
        }
        if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(out.content.trim()) {
            if arr.is_empty() {
                return;
            }
            let kept: Vec<Value> = arr
                .into_iter()
                .filter(|item| {
                    item.get("file")
                        .or_else(|| item.get("path"))
                        .and_then(Value::as_str)
                        .is_none_or(|f| !is_raw_ignored(f))
                })
                .collect();
            if kept.is_empty() {
                out.content = "No structural AST matches found.".to_owned();
                if out.metadata.contains_key("match_count") {
                    out.metadata.insert("match_count".to_owned(), json!(0));
                }
            } else {
                let count = kept.len();
                out.content = serde_json::to_string_pretty(&kept).unwrap_or_default();
                if out.metadata.contains_key("match_count") {
                    out.metadata.insert("match_count".to_owned(), json!(count));
                }
            }
        } else {
            let kept: Vec<&str> = out
                .content
                .lines()
                .filter(|line| {
                    if let Ok(v) = serde_json::from_str::<Value>(line)
                        && let Some(f) = v
                            .get("file")
                            .or_else(|| v.get("path"))
                            .and_then(Value::as_str)
                    {
                        return !is_raw_ignored(f);
                    }
                    let path_part = line.split(':').next().unwrap_or(line);
                    !is_raw_ignored(path_part)
                })
                .collect();
            if kept.is_empty() {
                out.content = "No structural AST matches found.".to_owned();
                if out.metadata.contains_key("match_count") {
                    out.metadata.insert("match_count".to_owned(), json!(0));
                }
            } else {
                out.content = kept.join("\n");
            }
        }
    }
}
