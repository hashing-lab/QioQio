use std::fs;
use std::path::{Component, Path, PathBuf};

use qioqio_core::{SandboxKind, SessionId, ToolContext};
use serde_json::Value;

use crate::error::{ToolError, ToolsResult};
use crate::explicit_read_grants::{
    expand_tilde_path, is_external_read_scope_allowed, is_sensitive_read_approved,
    is_session_read_granted,
};

fn canonicalize_nearest_existing(path: &Path) -> std::io::Result<PathBuf> {
    if path.exists() {
        return fs::canonicalize(path);
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path;
    while !cur.exists() {
        match (cur.file_name(), cur.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name.to_os_string());
                cur = parent;
            }
            _ => break,
        }
    }
    let mut base = if cur.exists() {
        fs::canonicalize(cur)?
    } else {
        cur.to_path_buf()
    };
    for seg in tail.into_iter().rev() {
        base.push(seg);
    }
    Ok(base)
}

fn lexical_sandbox_rule_path(rule: &Path, effective_root: &Path) -> PathBuf {
    let joined = if rule.is_absolute() {
        rule.to_path_buf()
    } else {
        effective_root.join(rule)
    };
    let mut lexical = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::Prefix(p) => lexical.push(p.as_os_str()),
            Component::RootDir => lexical.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                lexical.pop();
            }
            Component::Normal(s) => lexical.push(s),
        }
    }
    lexical
}

fn normalize_sandbox_rule_path(rule: &Path, effective_root: &Path) -> PathBuf {
    let lexical = lexical_sandbox_rule_path(rule, effective_root);
    canonicalize_nearest_existing(&lexical).unwrap_or(lexical)
}

fn resolve_effective_roots(tool: &str, ctx: &ToolContext) -> ToolsResult<(PathBuf, PathBuf)> {
    let canon_ws = fs::canonicalize(&ctx.workspace_root).map_err(|e| ToolError::InvalidInput {
        tool: tool.to_owned(),
        message: format!(
            "workspace_root '{}' is inaccessible: {e}",
            ctx.workspace_root.display()
        ),
    })?;

    let canon_wd = if !ctx.work_dir.as_os_str().is_empty() && ctx.work_dir.exists() {
        fs::canonicalize(&ctx.work_dir).unwrap_or_else(|_| canon_ws.clone())
    } else {
        canon_ws.clone()
    };

    let effective_root = if canon_wd.starts_with(&canon_ws) {
        canon_ws
    } else {
        canon_wd.clone()
    };

    Ok((effective_root, canon_wd))
}

fn resolve_candidate_lex_and_canon(cand: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut lex = PathBuf::new();
    let mut walk = PathBuf::new();
    for comp in cand.components() {
        match comp {
            Component::Prefix(p) => {
                lex.push(p.as_os_str());
                walk.push(p.as_os_str());
            }
            Component::RootDir => {
                lex.push(Component::RootDir.as_os_str());
                walk.push(Component::RootDir.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                lex.pop();
                if fs::symlink_metadata(&walk).is_ok() {
                    walk = fs::canonicalize(&walk).ok()?;
                }
                if !walk.pop() {
                    return None;
                }
            }
            Component::Normal(seg) => {
                lex.push(seg);
                walk.push(seg);
                if let Ok(meta) = fs::symlink_metadata(&walk)
                    && meta.file_type().is_symlink()
                {
                    walk = fs::canonicalize(&walk).ok()?;
                }
            }
        }
    }
    let canon = canonicalize_nearest_existing(&walk).ok()?;
    Some((lex, canon))
}

pub(crate) struct SandboxPathChecker {
    session_id: SessionId,
    effective_root: PathBuf,
    canon_wd: PathBuf,
    denied_canonical: Vec<PathBuf>,
    denied_lexical: Vec<PathBuf>,
}

impl SandboxPathChecker {
    pub(crate) fn new(tool: &str, ctx: &ToolContext) -> ToolsResult<Self> {
        let (effective_root, canon_wd) = resolve_effective_roots(tool, ctx)?;
        let mut denied_canonical = Vec::new();
        let mut denied_lexical = Vec::new();
        if let Some(handle) = &ctx.sandbox_handle {
            for denied in &handle.denied_paths {
                let lex = lexical_sandbox_rule_path(denied, &effective_root);
                let canon = canonicalize_nearest_existing(&lex).unwrap_or_else(|_| lex.clone());
                denied_lexical.push(lex);
                denied_canonical.push(canon);
            }
        }
        Ok(Self {
            session_id: ctx.session_id.clone(),
            effective_root,
            canon_wd,
            denied_canonical,
            denied_lexical,
        })
    }

    pub(crate) fn denied_globs_for_dir(&self, resolved_dir: &Path) -> Vec<String> {
        let mut globs = Vec::new();
        for denied in self.denied_canonical.iter().chain(&self.denied_lexical) {
            if is_session_read_granted(&self.session_id, denied)
                || is_sensitive_read_approved(&self.session_id, denied)
            {
                continue;
            }
            if let Ok(rel) = denied.strip_prefix(resolved_dir)
                && !rel.as_os_str().is_empty()
            {
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                let trimmed = rel_str.trim_matches('/');
                if !trimmed.is_empty() {
                    let exact = format!("!/{trimmed}");
                    let tree = format!("!/{trimmed}/**");
                    if !globs.contains(&exact) {
                        globs.push(exact);
                    }
                    if !globs.contains(&tree) {
                        globs.push(tree);
                    }
                }
            }
        }
        globs
    }

    fn path_matches_denied(&self, p: &Path) -> bool {
        self.denied_canonical.iter().any(|d| p.starts_with(d))
            || self.denied_lexical.iter().any(|d| p.starts_with(d))
    }

    pub(crate) fn is_matched_path_allowed(&self, raw_matched: &str, target_path: &Path) -> bool {
        if raw_matched.is_empty() || raw_matched.contains('\0') {
            return false;
        }
        let p = Path::new(raw_matched);
        let candidates: Vec<PathBuf> = if p.is_absolute() {
            vec![p.to_path_buf()]
        } else if target_path.is_file() {
            vec![target_path.to_path_buf()]
        } else {
            let p1 = target_path.join(p);
            let p2 = self.canon_wd.join(p);
            if p1.exists() || fs::symlink_metadata(&p1).is_ok() {
                vec![p1]
            } else if p2.exists() || fs::symlink_metadata(&p2).is_ok() {
                vec![p2]
            } else if p1 == p2 {
                vec![p1]
            } else {
                vec![p1, p2]
            }
        };

        for cand in candidates {
            let Some((lex, canon)) = resolve_candidate_lex_and_canon(&cand) else {
                return false;
            };
            if is_session_read_granted(&self.session_id, &canon)
                || is_session_read_granted(&self.session_id, &lex)
                || is_sensitive_read_approved(&self.session_id, &canon)
                || is_sensitive_read_approved(&self.session_id, &lex)
            {
                continue;
            }
            let external_read_allowed = is_external_read_scope_allowed(&self.session_id, &canon)
                || is_external_read_scope_allowed(&self.session_id, &lex);
            if !external_read_allowed && !canon.starts_with(&self.effective_root) {
                return false;
            }
            if self.path_matches_denied(&canon) || self.path_matches_denied(&lex) {
                return false;
            }
        }
        true
    }
}

pub fn resolve_workspace_path(
    tool: &str,
    raw_path: &str,
    ctx: &ToolContext,
    allow_nonexistent: bool,
    is_write: bool,
) -> ToolsResult<PathBuf> {
    if raw_path.is_empty() || raw_path.contains('\0') {
        return Err(ToolError::InvalidInput {
            tool: tool.to_owned(),
            message: "path must be non-empty and must not contain NUL bytes".to_owned(),
        });
    }

    let (effective_root, canon_wd) = resolve_effective_roots(tool, ctx)?;

    let expanded = if !is_write && (raw_path == "~" || raw_path.starts_with("~/")) {
        expand_tilde_path(raw_path)
    } else {
        PathBuf::from(raw_path)
    };
    let candidate = if expanded.is_absolute() {
        expanded
    } else {
        canon_wd.join(expanded)
    };

    let mut cur = PathBuf::new();
    for comp in candidate.components() {
        match comp {
            Component::Prefix(p) => cur.push(p.as_os_str()),
            Component::RootDir => cur.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if fs::symlink_metadata(&cur).is_ok() {
                    cur = fs::canonicalize(&cur).map_err(|e| ToolError::PathTraversal {
                        tool: tool.to_owned(),
                        path: PathBuf::from(raw_path),
                        reason: format!("dangling or unreadable symlink in prefix: {e}"),
                    })?;
                }
                if !cur.pop() {
                    return Err(ToolError::PathTraversal {
                        tool: tool.to_owned(),
                        path: PathBuf::from(raw_path),
                        reason: "parent directory traversal escapes filesystem root".to_owned(),
                    });
                }
            }
            Component::Normal(seg) => {
                cur.push(seg);
                if let Ok(meta) = fs::symlink_metadata(&cur)
                    && meta.file_type().is_symlink()
                {
                    cur = fs::canonicalize(&cur).map_err(|e| ToolError::PathTraversal {
                        tool: tool.to_owned(),
                        path: PathBuf::from(raw_path),
                        reason: format!("dangling or unreadable symlink: {e}"),
                    })?;
                }
            }
        }
    }

    if !allow_nonexistent && !cur.exists() {
        return Err(ToolError::NotFound {
            tool: tool.to_owned(),
            target: raw_path.to_owned(),
        });
    }

    let resolved = canonicalize_nearest_existing(&cur)?;
    let session_writable =
        crate::approved_write_scope::is_session_writable_root_granted(&ctx.session_id, &resolved);
    let explicit_denied_read_exempt = !is_write
        && (is_session_read_granted(&ctx.session_id, &resolved)
            || is_sensitive_read_approved(&ctx.session_id, &resolved));
    let explicit_read_exempt = explicit_denied_read_exempt || (!is_write && session_writable);
    let is_read_only_tool = !is_write && !matches!(tool, "bash_pty" | "mux_session");
    let external_read_allowed =
        is_read_only_tool && is_external_read_scope_allowed(&ctx.session_id, &resolved);
    let explicit_write_approved =
        is_write && crate::approved_write_scope::is_write_approved(&ctx.session_id, &resolved);
    let approved_write = explicit_write_approved || (is_write && session_writable);
    let write_boundary = if is_write
        && ctx
            .sandbox_handle
            .as_ref()
            .is_some_and(|h| h.kind == SandboxKind::GitWorktree)
    {
        &canon_wd
    } else {
        &effective_root
    };
    if !explicit_read_exempt
        && !external_read_allowed
        && !approved_write
        && !resolved.starts_with(write_boundary)
    {
        return Err(ToolError::PathTraversal {
            tool: tool.to_owned(),
            path: PathBuf::from(raw_path),
            reason: format!("escapes workspace root '{}'", write_boundary.display()),
        });
    }

    if let Some(handle) = &ctx.sandbox_handle {
        let rule_base = if handle.kind == SandboxKind::GitWorktree {
            &canon_wd
        } else {
            &effective_root
        };
        if !explicit_denied_read_exempt && !explicit_write_approved {
            for denied in &handle.denied_paths {
                let denied_resolved = normalize_sandbox_rule_path(denied, rule_base);
                if resolved.starts_with(&denied_resolved) {
                    return Err(ToolError::PathTraversal {
                        tool: tool.to_owned(),
                        path: PathBuf::from(raw_path),
                        reason: format!(
                            "blocked by sandbox denied_paths ('{}')",
                            denied.display()
                        ),
                    });
                }
            }
        }
        if is_write
            && handle
                .metadata
                .get("qioqio.read_only_rootfs")
                .and_then(Value::as_bool)
                == Some(true)
            && handle.writable_paths.is_empty()
        {
            return Err(ToolError::ContextReadOnlyViolation {
                tool: tool.to_owned(),
                action: "write inside read-only sandbox".to_owned(),
            });
        }
        if is_write && !approved_write && !handle.writable_paths.is_empty() {
            let allowed = handle.writable_paths.iter().any(|wp| {
                let wp_resolved = normalize_sandbox_rule_path(wp, rule_base);
                resolved.starts_with(&wp_resolved)
            });
            if !allowed {
                return Err(ToolError::PathTraversal {
                    tool: tool.to_owned(),
                    path: PathBuf::from(raw_path),
                    reason: "outside sandbox writable_paths".to_owned(),
                });
            }
        }
    }

    Ok(resolved)
}
