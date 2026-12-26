use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    CoreResult, Durability, HarnessPlugin, PluginContext, PluginMetadata, Tool, ToolCallNext,
    ToolCallSpec, ToolContext, ToolOutput,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::state_bridge::FrontierSinkHandle;

use super::surface_seed::{
    DEFAULT_SEED_MAX_FILES, SeedCodeSurfacesTool, SeedDiffSurfacesTool,
    resolve_diff_text_from_args, seed_code_surfaces_via_sink_relative, seed_diff_surfaces,
};
use super::tools::{AstGrepTool, AuditedRgTool};

pub const PLUGIN_ID: &str = "m01_exact_search";

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExactSearchConfig {
    pub rg_binary: PathBuf,
    pub ast_grep_binary: Option<PathBuf>,
    #[serde(default = "default_true")]
    pub enable_ast_grep: bool,
    #[serde(default)]
    pub enable_surface_seed: bool,
    #[serde(default)]
    pub enable_diff_seed: bool,
    pub default_max_results: usize,
    pub timeout_ms: u64,
    pub allow_outside_workdir: bool,
}

impl Default for ExactSearchConfig {
    fn default() -> Self {
        Self {
            rg_binary: PathBuf::from("rg"),
            ast_grep_binary: None,
            enable_ast_grep: true,
            enable_surface_seed: false,
            enable_diff_seed: false,
            default_max_results: 100,
            timeout_ms: 15_000,
            allow_outside_workdir: false,
        }
    }
}

pub struct ExactSearchPlugin {
    meta: PluginMetadata,
    config: ExactSearchConfig,
    frontier_sink: Option<Arc<dyn FrontierSinkHandle>>,
}

impl ExactSearchPlugin {
    pub fn new(config: ExactSearchConfig) -> Self {
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "exact_search".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Audited ripgrep (files_with_matches default, exit 1 vs 2) and zero-index ast-grep wrapper.".to_owned(),
            },
            config,
            frontier_sink: None,
        }
    }

    /// Injects the `M14` [`FrontierSinkHandle`] so `M01` static symbol indexing feeds
    /// `FrontierMatrix` strictly when `M14` is mounted on the active session.
    pub fn with_frontier_sink(mut self, sink: Arc<dyn FrontierSinkHandle>) -> Self {
        self.frontier_sink = Some(sink);
        self
    }

    pub fn config(&self) -> &ExactSearchConfig {
        &self.config
    }
}

impl Default for ExactSearchPlugin {
    fn default() -> Self {
        Self::new(ExactSearchConfig::default())
    }
}

#[async_trait]
impl HarnessPlugin for ExactSearchPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let mut tools: Vec<Arc<dyn Tool>> = vec![Arc::new(AuditedRgTool {
            config: self.config.clone(),
        })];
        if self.config.enable_ast_grep {
            tools.push(Arc::new(AstGrepTool {
                config: self.config.clone(),
            }));
        }
        if self.config.enable_surface_seed && self.frontier_sink.is_some() {
            tools.push(Arc::new(SeedCodeSurfacesTool));
        }
        if self.config.enable_diff_seed && self.frontier_sink.is_some() {
            tools.push(Arc::new(SeedDiffSurfacesTool));
        }
        tools
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        if call.name == "seed_diff_surfaces" {
            let Some(sink) = &self.frontier_sink else {
                return Ok(ToolOutput::err(
                    "seed_diff_surfaces requires a FrontierSinkHandle (M14 or M17) to be mounted on this session",
                ));
            };
            let diff_text = resolve_diff_text_from_args(&call.arguments, &tool_ctx.work_dir).await?;
            let report = seed_diff_surfaces(
                &tool_ctx.work_dir,
                &diff_text,
                sink.as_ref(),
                ctx.blackboard.as_ref(),
                &ctx.agent_id,
            )
            .await?;
            return Ok(ToolOutput::ok(serde_json::to_string_pretty(&report)?));
        }
        if call.name != "seed_code_surfaces" {
            return next.call(call).await;
        }
        let has_diff_arg = call
            .arguments
            .get("diff_text")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
            || call
                .arguments
                .get("diff_ref")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
        let sub = call
            .arguments
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let root = match sub {
            Some(rel) => tool_ctx.work_dir.join(rel),
            None => tool_ctx.work_dir.clone(),
        };
        if !self.config.allow_outside_workdir {
            let canon_wd = std::fs::canonicalize(&tool_ctx.work_dir)
                .unwrap_or_else(|_| tool_ctx.work_dir.clone());
            let Ok(canon_root) = std::fs::canonicalize(&root) else {
                return Ok(ToolOutput::err(format!(
                    "seed_code_surfaces path '{}' does not exist",
                    root.display()
                )));
            };
            if !canon_root.starts_with(&canon_wd) {
                return Ok(ToolOutput::err(format!(
                    "seed_code_surfaces path '{}' escapes work_dir '{}'",
                    root.display(),
                    tool_ctx.work_dir.display()
                )));
            }
        }
        let max_files = call
            .arguments
            .get("max_files")
            .and_then(Value::as_u64)
            .map(|n| usize::try_from(n).unwrap_or(DEFAULT_SEED_MAX_FILES))
            .unwrap_or(DEFAULT_SEED_MAX_FILES);
        let Some(sink) = &self.frontier_sink else {
            return Ok(ToolOutput::err(
                "seed_code_surfaces requires FrontierSinkHandle (M14 or M17) to be mounted on this session",
            ));
        };
        let report = seed_code_surfaces_via_sink_relative(
            ctx.blackboard.as_ref(),
            sink.as_ref(),
            &root,
            &tool_ctx.work_dir,
            max_files,
            Some(call.call_id.as_str()),
            &ctx.agent_id,
        )
        .await?;
        if has_diff_arg {
            let diff_text = resolve_diff_text_from_args(&call.arguments, &tool_ctx.work_dir).await?;
            let diff_report = seed_diff_surfaces(
                &tool_ctx.work_dir,
                &diff_text,
                sink.as_ref(),
                ctx.blackboard.as_ref(),
                &ctx.agent_id,
            )
            .await?;
            return Ok(ToolOutput::ok(serde_json::to_string_pretty(
                &serde_json::json!({
                    "code": report,
                    "diff": diff_report,
                }),
            )?));
        }
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&report)?))
    }
}
