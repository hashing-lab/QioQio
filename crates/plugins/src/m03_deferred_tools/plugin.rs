use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock as StdRwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentRunOutcome, AgentStartContext, CoreResult, Durability, HarnessPlugin, HookDecision,
    ModelHookContext, PluginContext, PluginMetadata, SessionId, Tool, ToolCallNext, ToolCallSpec,
    ToolContext, ToolOutput, ToolRegistry, ToolSpec,
};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use super::code_mode::{CodeModeBatchTool, execute_code_mode_batch};
use super::search::ToolSearchTool;

pub const PLUGIN_ID: &str = "m03_deferred_tools";

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeferredToolsConfig {
    pub default_search_limit: usize,
    pub max_search_limit: usize,
    pub max_batch_steps: usize,
    pub default_step_output_chars: usize,
    #[serde(default = "default_true")]
    pub enable_codemode: bool,
}

impl Default for DeferredToolsConfig {
    fn default() -> Self {
        Self {
            default_search_limit: 8,
            max_search_limit: 32,
            max_batch_steps: 16,
            default_step_output_chars: 2_000,
            enable_codemode: true,
        }
    }
}

#[derive(Default)]
pub(super) struct DeferredToolState {
    pub(super) catalog: Vec<ToolSpec>,
    pub(super) activated_by_session: BTreeMap<SessionId, BTreeSet<String>>,
}

pub struct DeferredToolsPlugin {
    meta: PluginMetadata,
    config: DeferredToolsConfig,
    state: Arc<RwLock<DeferredToolState>>,
    fallback_registry: Option<Arc<StdRwLock<ToolRegistry>>>,
}

impl DeferredToolsPlugin {
    pub fn new(config: DeferredToolsConfig) -> Self {
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "deferred_tools".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Deferred tool catalog indexing, visible_tool_mask expansion via tool_search, and CodeMode batch aggregation.".to_owned(),
            },
            config,
            state: Arc::new(RwLock::new(DeferredToolState::default())),
            fallback_registry: None,
        }
    }

    pub fn with_tool_registry(mut self, registry: Arc<StdRwLock<ToolRegistry>>) -> Self {
        self.fallback_registry = Some(registry);
        self
    }

    pub async fn seed_catalog(&self, specs: Vec<ToolSpec>) {
        self.state.write().await.catalog = specs;
    }

    pub fn config(&self) -> &DeferredToolsConfig {
        &self.config
    }
}

impl Default for DeferredToolsPlugin {
    fn default() -> Self {
        Self::new(DeferredToolsConfig::default())
    }
}

#[async_trait]
impl HarnessPlugin for DeferredToolsPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let mut tools: Vec<Arc<dyn Tool>> = vec![Arc::new(ToolSearchTool {
            config: self.config.clone(),
            state: Arc::clone(&self.state),
        })];
        if self.config.enable_codemode {
            tools.push(Arc::new(CodeModeBatchTool {
                config: self.config.clone(),
                fallback_registry: self.fallback_registry.clone(),
            }));
        }
        tools
    }

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        _start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        let mut guard = self.state.write().await;
        guard
            .activated_by_session
            .entry(ctx.session_id.clone())
            .or_default();
        Ok(HookDecision::Continue)
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        let mut guard = self.state.write().await;
        guard.catalog = model_ctx.tools.to_vec();

        let activated = guard.activated_by_session.get(&ctx.session_id).cloned();
        let has_deferred = model_ctx.tools.iter().any(|t| t.deferred);
        let has_activated = activated.as_ref().is_some_and(|s| !s.is_empty());

        if has_deferred || has_activated {
            let available_names: BTreeSet<String> =
                model_ctx.tools.iter().map(|t| t.name.clone()).collect();
            match model_ctx.visible_tool_mask {
                None => {
                    let mut mask: BTreeSet<String> = model_ctx
                        .tools
                        .iter()
                        .filter(|t| !t.deferred)
                        .map(|t| t.name.clone())
                        .collect();
                    if let Some(act) = activated {
                        for name in act {
                            if available_names.contains(&name) {
                                mask.insert(name);
                            }
                        }
                    }
                    *model_ctx.visible_tool_mask = Some(mask);
                }
                Some(mask) => {
                    if let Some(act) = activated {
                        for name in act {
                            if available_names.contains(&name) {
                                mask.insert(name);
                            }
                        }
                    }
                }
            }
        }

        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        _ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        if call.name != "code_mode_batch" {
            return next.call(call).await;
        }
        if let Some(runner) = tool_ctx.tool_runner.clone() {
            let ctx_owned = tool_ctx.clone();
            execute_code_mode_batch(&call.arguments, &self.config, move |sub_call| {
                let runner = Arc::clone(&runner);
                let ctx_c = ctx_owned.clone();
                Box::pin(async move { runner.run_tool(sub_call, &ctx_c).await })
            })
            .await
        } else {
            execute_code_mode_batch(&call.arguments, &self.config, |sub_call| {
                let next_clone = next.clone();
                Box::pin(async move { next_clone.call(sub_call).await })
            })
            .await
        }
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        _outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        let mut guard = self.state.write().await;
        guard.activated_by_session.remove(&ctx.session_id);
        Ok(())
    }
}
