use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{Durability, HarnessPlugin, PluginMetadata, Tool};
use serde::{Deserialize, Serialize};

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
            default_max_results: 100,
            timeout_ms: 15_000,
            allow_outside_workdir: false,
        }
    }
}

pub struct ExactSearchPlugin {
    meta: PluginMetadata,
    config: ExactSearchConfig,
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
        }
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
        tools
    }
}
