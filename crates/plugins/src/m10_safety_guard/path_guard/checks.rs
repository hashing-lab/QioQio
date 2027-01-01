use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use globset::GlobSet;
use qioqio_core::{CoreError, CoreResult, PluginContext, ToolContext};
use qioqio_sandbox::net_proxy_guard::format_harness_policy_block;
use serde_json::Value;

use super::ai_ignore::AiIgnoreRules;
use super::canonicalize::canonicalize_with_nonexistent_tail;

pub const STRUCTURED_FILE_TOOLS: &[&str] = &[
    "read",
    "write",
    "edit",
    "glob",
    "ls",
    "apply_patch",
    "audited_rg",
    "ast_grep_wrapper",
    "spawn_subagent",
    "asset_write",
];
pub const WRITE_FILE_TOOLS: &[&str] = &["write", "edit", "apply_patch"];

/// Question prefix used by M10 when escalating an out-of-workspace read-only
/// path access to the operator via HITL `ask_user`.
pub const READ_SCOPE_APPROVAL_PREFIX: &str = "Read access outside workspace: ";

/// Parses an M10 out-of-workspace read approval question formatted by
/// `SafetyGuardPlugin`, returning `(tool_name, target_path)`.
pub fn parse_read_scope_approval_question(question: &str) -> Option<(String, String)> {
    let rest = question.strip_prefix(READ_SCOPE_APPROVAL_PREFIX)?;
    let rest = rest.strip_prefix('\'')?;
    let (tool, after_tool) = rest.split_once("' requests read-only access to ")?;
    let target = after_tool.strip_suffix(". Allow?")?;
    if tool.is_empty() || target.is_empty() {
        return None;
    }
    Some((tool.to_owned(), target.to_owned()))
}

/// An ordinary (non-sensitive, non-`docker.sock`) read target that falls outside
/// the workspace's `allowed_roots` and is not yet covered by a session read grant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutOfScopeReadTarget {
    pub raw: String,
    pub canonical: PathBuf,
}

/// A high-risk path access (`docker.sock`, sensitive credential file such as `.env` /
/// `*.pem` / `~/.ssh/*`, `.aiignore` rule, or write outside workspace/`writable_paths`)
/// returned so interactive sessions can escalate it to a High-Risk HITL approval card
/// instead of silently blocking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighRiskPathTarget {
    pub raw: String,
    pub canonical: PathBuf,
    pub is_write: bool,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PathGuardInspection {
    pub out_of_scope_reads: Vec<OutOfScopeReadTarget>,
    pub high_risk_targets: Vec<HighRiskPathTarget>,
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
    for key in [
        "path",
        "file_path",
        "cwd",
        "dir",
        "target",
        "work_dir",
        "source_path",
        "external_path",
    ] {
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

pub(super) fn is_canon_ai_ignored(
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
    let out_of_scope_reads = inspect_structured_tool_paths_with_options(
        ctx,
        tool_ctx,
        tool_name,
        args,
        allowed_paths,
        writable_paths,
        allow_work_dir,
        sensitive_globset,
        enforce_ai_ignore_files,
    )?;
    if let Some(first) = out_of_scope_reads.first() {
        return Err(CoreError::SafetyViolation(format_harness_policy_block(
            &format!(
                "path '{}' (resolved '{}') escapes allowed scope",
                first.raw,
                first.canonical.display()
            ),
        )));
    }
    Ok(())
}

/// Validates structured file-tool path arguments. Hard security rules (`docker.sock`,
/// sensitive files, AI-ignore rules, and write-scope boundaries) fail immediately.
/// Ordinary out-of-workspace read targets that lack an active session grant are
/// returned in `Ok(vec)` so `SafetyGuardPlugin` can escalate them via HITL instead
/// of hard-blocking interactive operators.
#[allow(clippy::too_many_arguments)]
pub fn inspect_structured_tool_paths_with_options(
    ctx: &PluginContext,
    tool_ctx: &ToolContext,
    tool_name: &str,
    args: &Value,
    allowed_paths: &[PathBuf],
    writable_paths: Option<&[PathBuf]>,
    allow_work_dir: bool,
    sensitive_globset: &GlobSet,
    enforce_ai_ignore_files: bool,
) -> CoreResult<Vec<OutOfScopeReadTarget>> {
    let inspection = inspect_structured_tool_paths_detailed(
        ctx,
        tool_ctx,
        tool_name,
        args,
        allowed_paths,
        writable_paths,
        allow_work_dir,
        sensitive_globset,
        enforce_ai_ignore_files,
    )?;
    if let Some(first) = inspection.high_risk_targets.first() {
        return Err(CoreError::SafetyViolation(format_harness_policy_block(
            &first.reason,
        )));
    }
    Ok(inspection.out_of_scope_reads)
}

/// Detailed path inspection returning BOTH ordinary out-of-workspace reads and high-risk
/// path hits (`docker.sock`, sensitive files, `.aiignore`, out-of-scope/non-writable writes)
/// so interactive sessions can ask the operator via HITL instead of silently blocking.
#[allow(clippy::too_many_arguments)]
pub fn inspect_structured_tool_paths_detailed(
    ctx: &PluginContext,
    tool_ctx: &ToolContext,
    tool_name: &str,
    args: &Value,
    allowed_paths: &[PathBuf],
    writable_paths: Option<&[PathBuf]>,
    allow_work_dir: bool,
    sensitive_globset: &GlobSet,
    enforce_ai_ignore_files: bool,
) -> CoreResult<PathGuardInspection> {
    let candidates = extract_structured_tool_paths(tool_name, args);
    if candidates.is_empty() {
        return Ok(PathGuardInspection::default());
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

    let mut out_of_scope_reads = Vec::new();
    let mut high_risk_targets = Vec::new();
    for raw in &candidates {
        let raw_expanded = if !is_write && (raw == "~" || raw.starts_with("~/")) {
            qioqio_tools::explicit_read_grants::expand_tilde_path(raw)
        } else {
            PathBuf::from(raw)
        };
        let p = raw_expanded.as_path();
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
        let approved_one_shot_sensitive_read = !is_write
            && (qioqio_tools::explicit_read_grants::is_sensitive_read_approved(
                &ctx.session_id,
                &canon,
            ) || qioqio_tools::explicit_read_grants::is_sensitive_read_approved(
                &ctx.session_id,
                &norm,
            ));
        let approved_one_shot_write = is_write
            && qioqio_tools::approved_write_scope::is_write_approved(&ctx.session_id, &canon);
        if approved_one_shot_sensitive_read || approved_one_shot_write {
            // Operator already explicitly confirmed this exact path via HITL (e.g. M06).
            continue;
        }
        if raw.to_ascii_lowercase().contains("docker.sock") {
            high_risk_targets.push(HighRiskPathTarget {
                raw: raw.clone(),
                canonical: canon,
                is_write,
                reason: format!("docker.sock access forbidden: '{raw}'"),
            });
            continue;
        }
        // Explicit `@<path>` references grant read-only access for this session
        // (including cross-workspace or sensitive files) while NEVER exempting writes.
        if !is_write
            && (qioqio_tools::explicit_read_grants::is_session_read_granted(
                &ctx.session_id,
                &canon,
            ) || qioqio_tools::explicit_read_grants::is_session_read_granted(
                &ctx.session_id,
                &norm,
            ))
        {
            continue;
        }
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
            high_risk_targets.push(HighRiskPathTarget {
                raw: raw.clone(),
                canonical: canon,
                is_write,
                reason: format!("access to sensitive file '{raw}' is forbidden"),
            });
            continue;
        }
        if is_path_ai_ignored(
            &ai_ignore,
            &canon,
            raw,
            canon_work_dir.as_deref(),
            canon_ws_root.as_deref(),
        ) {
            high_risk_targets.push(HighRiskPathTarget {
                raw: raw.clone(),
                canonical: canon,
                is_write,
                reason: format!("access to AI-ignored path '{raw}' is forbidden"),
            });
            continue;
        }
        let approved_write = is_write
            && (approved_one_shot_write
                || qioqio_tools::approved_write_scope::is_session_writable_root_granted(
                    &ctx.session_id,
                    &canon,
                ));
        let in_allowed_roots = allowed_roots.iter().any(|r| canon.starts_with(r));
        if is_write {
            if !approved_write && !in_allowed_roots {
                high_risk_targets.push(HighRiskPathTarget {
                    raw: raw.clone(),
                    canonical: canon.clone(),
                    is_write: true,
                    reason: format!(
                        "path '{raw}' (resolved '{}') escapes allowed scope",
                        canon.display()
                    ),
                });
                continue;
            }
            if !approved_write
                && let Some(ref w_roots) = writable_roots
                && !w_roots.iter().any(|r| canon.starts_with(r))
            {
                high_risk_targets.push(HighRiskPathTarget {
                    raw: raw.clone(),
                    canonical: canon,
                    is_write: true,
                    reason: format!("write target '{raw}' outside writable_paths"),
                });
                continue;
            }
        } else if !in_allowed_roots
            && !qioqio_tools::explicit_read_grants::is_external_read_scope_allowed(
                &ctx.session_id,
                &canon,
            )
            && !qioqio_tools::explicit_read_grants::is_external_read_scope_allowed(
                &ctx.session_id,
                &norm,
            )
        {
            out_of_scope_reads.push(OutOfScopeReadTarget {
                raw: raw.clone(),
                canonical: canon,
            });
        }
    }
    Ok(PathGuardInspection {
        out_of_scope_reads,
        high_risk_targets,
    })
}
