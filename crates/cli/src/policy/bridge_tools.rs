use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use globset::{Glob, GlobSet, GlobSetBuilder};
use qioqio_core::{
    CoreError, CoreResult, SandboxHandle, Tool, ToolContext, ToolOutput, ToolRegistry, ToolSpec,
    canonicalize_json_value,
};
use qioqio_profiles::ProfileConfig;
use serde_json::{Value, json};

pub struct DeferredToolWrapper {
    inner: Arc<dyn Tool>,
}

impl DeferredToolWrapper {
    pub fn new(inner: Arc<dyn Tool>) -> Self {
        Self { inner }
    }
}

#[async_trait]
impl Tool for DeferredToolWrapper {
    fn spec(&self) -> ToolSpec {
        self.inner.spec().with_deferred(true)
    }

    fn is_concurrency_safe(&self) -> bool {
        self.inner.is_concurrency_safe()
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        self.inner.execute(args, ctx).await
    }
}

/// Wraps `tool_search` (`M03` or `qioqio_tools::ToolSearchTool`) so deferred tool discovery runs
/// unchanged, while non-empty queries that match zero deferred tools can still return matching
/// already-visible specs (e.g., `edit`) without mutating `visible_tool_mask` or `prefix_hash`.
pub struct ToolSearchBridgeTool {
    inner: Arc<dyn Tool>,
    registry: Arc<RwLock<ToolRegistry>>,
}

impl ToolSearchBridgeTool {
    pub fn new(inner: Arc<dyn Tool>, registry: Arc<RwLock<ToolRegistry>>) -> Self {
        Self { inner, registry }
    }
}

#[async_trait]
impl Tool for ToolSearchBridgeTool {
    fn spec(&self) -> ToolSpec {
        self.inner.spec()
    }

    fn is_concurrency_safe(&self) -> bool {
        self.inner.is_concurrency_safe()
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let mut out = self.inner.execute(args.clone(), ctx).await?;
        if out.is_error {
            return Ok(out);
        }
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if query.is_empty() {
            return Ok(out);
        }

        let Ok(mut payload) = serde_json::from_str::<Value>(&out.content) else {
            return Ok(out);
        };
        let existing_count = payload.get("count").and_then(Value::as_u64).unwrap_or(0);
        if existing_count > 0 {
            return Ok(out);
        }

        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(8)
            .clamp(1, 32);
        let tokens: Vec<String> = query
            .split_whitespace()
            .map(str::to_lowercase)
            .filter(|t| !t.is_empty())
            .collect();
        if tokens.is_empty() {
            return Ok(out);
        }

        let all_specs = {
            let guard = self
                .registry
                .read()
                .map_err(|_| CoreError::InvalidState("tool registry lock poisoned".to_owned()))?;
            guard.all_specs()
        };
        let matches: Vec<Value> = all_specs
            .into_iter()
            .filter(|spec| !spec.deferred)
            .filter(|spec| {
                let name_l = spec.name.to_lowercase();
                let desc_l = spec.description.to_lowercase();
                let tags_l: Vec<String> = spec.tags.iter().map(|t| t.to_lowercase()).collect();
                tokens.iter().all(|tok| {
                    name_l.contains(tok)
                        || desc_l.contains(tok)
                        || tags_l.iter().any(|tg| tg.contains(tok))
                })
            })
            .take(limit)
            .map(|s| {
                json!({
                    "name": s.name,
                    "description": s.description,
                    "read_only": s.read_only,
                    "tags": s.tags,
                    "already_visible": true,
                    "parameters_schema": canonicalize_json_value(&json!(s.parameters_schema)),
                })
            })
            .collect();

        if matches.is_empty() {
            return Ok(out);
        }

        if let Some(obj) = payload.as_object_mut() {
            obj.insert("count".to_owned(), json!(matches.len()));
            obj.insert("tools".to_owned(), Value::Array(matches));
        }
        out.content = serde_json::to_string_pretty(&payload)?;
        Ok(out)
    }
}

/// Bridges `qioqio_tools::AuditedRgTool` (which enforces `SandboxPathChecker` and distinguishes
/// exit 1 vs exit 2) with M01's `"matches"` mode alias and profile-level `denied_paths` filtering.
pub struct AuditedRgBridgeTool {
    inner: qioqio_tools::AuditedRgTool,
    denied_globs: GlobSet,
    denied_literals: Vec<String>,
}

impl AuditedRgBridgeTool {
    pub fn new(profile: &ProfileConfig) -> Self {
        let mut gsb = GlobSetBuilder::new();
        let mut denied_literals = Vec::new();
        for pat in profile
            .safety
            .denied_paths
            .iter()
            .chain(profile.sandbox.denied_paths.iter())
        {
            denied_literals.push(pat.clone());
            if let Ok(g) = Glob::new(pat) {
                gsb.add(g);
            }
            if !pat.contains('/')
                && let Ok(g) = Glob::new(&format!("**/{pat}"))
            {
                gsb.add(g);
            }
        }
        Self {
            inner: qioqio_tools::AuditedRgTool::new(),
            denied_globs: gsb.build().unwrap_or_else(|_| GlobSet::empty()),
            denied_literals,
        }
    }

    fn is_denied_path_str(&self, candidate: &str) -> bool {
        let trimmed = candidate.trim().trim_start_matches("./");
        if trimmed.is_empty() {
            return false;
        }
        if self.denied_globs.is_match(trimmed) {
            return true;
        }
        self.denied_literals.iter().any(|lit| {
            let l = lit.trim_start_matches("./");
            trimmed == l || trimmed.ends_with(&format!("/{l}"))
        })
    }
}

#[async_trait]
impl Tool for AuditedRgBridgeTool {
    fn spec(&self) -> ToolSpec {
        let mut spec = self.inner.spec();
        if let Some(Value::Object(props)) = spec.parameters_schema.get_mut("properties")
            && let Some(Value::Object(mode_obj)) = props.get_mut("mode")
        {
            mode_obj.insert(
                "enum".to_owned(),
                serde_json::json!(["files_with_matches", "matches", "content", "count"]),
            );
        }
        spec
    }

    fn is_concurrency_safe(&self) -> bool {
        self.inner.is_concurrency_safe()
    }

    async fn execute(&self, mut args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if let Some(obj) = args.as_object_mut()
            && obj.get("mode").and_then(Value::as_str) == Some("matches")
        {
            obj.insert("mode".to_owned(), Value::String("content".to_owned()));
        }
        let is_read_granted = |raw_path: &str| -> bool {
            let expanded = qioqio_tools::explicit_read_grants::expand_tilde_path(raw_path);
            let candidate = if expanded.is_absolute() {
                expanded
            } else {
                ctx.work_dir.join(expanded)
            };
            qioqio_tools::explicit_read_grants::is_session_read_granted(&ctx.session_id, &candidate)
                || qioqio_tools::explicit_read_grants::is_sensitive_read_approved(
                    &ctx.session_id,
                    &candidate,
                )
        };
        if let Some(path_arg) = args.get("path").and_then(Value::as_str)
            && self.is_denied_path_str(path_arg)
            && !is_read_granted(path_arg)
        {
            return Ok(ToolOutput::err(format!(
                "audited_rg denied access to protected path '{path_arg}'"
            )));
        }

        // Synthesize a temporary sandbox handle carrying denied_paths if M06 is disabled (e.g. code-audit)
        let mut effective_ctx = ctx.clone();
        if effective_ctx.sandbox_handle.is_none() && !self.denied_literals.is_empty() {
            effective_ctx.sandbox_handle = Some(SandboxHandle {
                id: "rg-policy".to_owned(),
                kind: qioqio_core::SandboxKind::Local,
                workspace_root: ctx.workspace_root.clone(),
                work_dir: ctx.work_dir.clone(),
                branch: None,
                container_id: None,
                writable_paths: Vec::new(),
                denied_paths: self.denied_literals.iter().map(PathBuf::from).collect(),
                network_allowed: false,
                metadata: BTreeMap::new(),
            });
        }

        let mut out = self.inner.execute(args, &effective_ctx).await?;
        if !out.is_error && !out.content.is_empty() {
            let filtered: Vec<&str> = out
                .content
                .lines()
                .filter(|line| {
                    let path_part = line.split(':').next().unwrap_or(line);
                    !self.is_denied_path_str(path_part) || is_read_granted(path_part)
                })
                .collect();
            if filtered.len() != out.content.lines().count() {
                out.content = if filtered.is_empty() {
                    "No matches found.".to_owned()
                } else {
                    filtered.join("\n")
                };
            }
        }
        Ok(out)
    }
}
