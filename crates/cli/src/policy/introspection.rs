//! Active LLM introspection (`harness_status` read-only tool) and passive
//! zero-KV-cache-breakage `<harness_hud ... />` dynamic tail-note plugin.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    ChatMessage, CoreResult, Durability, HarnessPlugin, HookDecision, LlmRequest, ModelHookContext,
    PluginContext, PluginMetadata, Role, Tool, ToolContext, ToolOutput, ToolSpec,
};
use serde_json::{Value, json};

use super::telemetry::{HarnessTelemetryCollector, format_harness_hud_tag};

/// Zero-side-effect read-only tool giving the LLM structured introspection into
/// live context budget, active/disabled modules, visible tools & MCP servers,
/// and loaded/available skills.
pub struct HarnessStatusTool {
    collector: Arc<HarnessTelemetryCollector>,
}

impl HarnessStatusTool {
    pub fn new(collector: Arc<HarnessTelemetryCollector>) -> Self {
        Self { collector }
    }
}

#[async_trait]
impl Tool for HarnessStatusTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert(
            "properties".to_owned(),
            json!({
                "section": {
                    "type": "string",
                    "enum": ["all", "context", "modules", "tools_mcp", "skills"],
                    "description": "Which telemetry section to inspect (defaults to 'all')."
                }
            }),
        );
        schema.insert("additionalProperties".to_owned(), json!(false));

        ToolSpec::new(
            "harness_status",
            "Read-only harness self-introspection tool returning live context token breakdown, enabled/disabled modules, visible tools & MCP servers, and loaded/available skills as structured JSON.",
            schema,
        )
        .with_read_only(true)
        .with_tags(vec![
            "introspection".to_owned(),
            "readonly".to_owned(),
            "telemetry".to_owned(),
        ])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let section = args
            .get("section")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("all")
            .to_ascii_lowercase();

        let snap = self.collector.collect(None).await;
        let payload = match section.as_str() {
            "all" => json!({
                "context": snap.context,
                "modules": snap.modules,
                "tools_and_mcp": snap.tools_and_mcp,
                "skills": snap.skills,
            }),
            "context" => json!({ "context": snap.context }),
            "modules" => json!({ "modules": snap.modules }),
            "tools_mcp" | "tools_and_mcp" => json!({ "tools_and_mcp": snap.tools_and_mcp }),
            "skills" => json!({ "skills": snap.skills }),
            other => {
                return Ok(ToolOutput::err(format!(
                    "invalid section '{other}': expected one of all, context, modules, tools_mcp, skills"
                )));
            }
        };

        let rendered = serde_json::to_string_pretty(&payload)?;
        Ok(ToolOutput::ok(rendered))
    }
}

/// Passive LLM HUD plugin that appends a compact `<harness_hud ... />` summary as an
/// append-only [`ChatMessage::plugin_context`] message during `before_model`.
///
/// Guarantees **zero KV-cache prefix breakage** (including DeepSeek Sliding Window Attention
/// whole-unit prefix caching):
/// - Never mutates `static_system_prefix` or `tools`
/// - Never mutates earlier history messages (`messages[..len]`) in place
/// - Persists cleanly via `HarnessEngine` so Turn `k` stays a byte-identical prefix of Turn `k+1`
pub struct HarnessIntrospectionPlugin {
    meta: PluginMetadata,
    collector: Arc<HarnessTelemetryCollector>,
}

impl HarnessIntrospectionPlugin {
    pub fn new(collector: Arc<HarnessTelemetryCollector>) -> Self {
        Self {
            meta: PluginMetadata {
                id: "cli_harness_introspection".to_owned(),
                name: "cli_harness_introspection".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Appends append-only <harness_hud ... /> context notes during before_model without mutating static_system_prefix or prior messages.".to_owned(),
            },
            collector,
        }
    }

    pub fn collector(&self) -> &Arc<HarnessTelemetryCollector> {
        &self.collector
    }
}

/// Appends a HUD tag onto the trailing message of `req.messages` (retained for direct helpers).
pub fn attach_hud_tail_note(req: &mut LlmRequest, hud_note: &str) {
    if hud_note.trim().is_empty() {
        return;
    }
    if let Some(last) = req.messages.last_mut()
        && matches!(last.role, Role::User | Role::Tool)
        && last.plugin_context_source().is_none()
    {
        if last.content.contains("<harness_hud ") {
            return;
        }
        if !last.content.is_empty() {
            last.content.push_str("\n\n");
        }
        last.content.push_str(hud_note);
    } else {
        req.messages.push(ChatMessage::user(hud_note.to_owned()));
    }
}

#[async_trait]
impl HarnessPlugin for HarnessIntrospectionPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn before_model(
        &self,
        _ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        if self.collector.is_hud_enabled() {
            let req_view = LlmRequest {
                model: String::new(),
                static_system_prefix: model_ctx.static_system_prefix.to_owned(),
                messages: model_ctx.messages.clone(),
                tools: model_ctx.tools.to_vec(),
                visible_tool_mask: model_ctx.visible_tool_mask.clone(),
                reasoning_effort: None,
                cache_hint: None,
                temperature: None,
                max_tokens: None,
                timeout_ms: None,
            };
            let snap = self.collector.collect(Some(&req_view)).await;
            let hud_note = format_harness_hud_tag(&snap);
            if !hud_note.trim().is_empty() {
                model_ctx.messages.push(ChatMessage::plugin_context(
                    "cli_harness_introspection",
                    hud_note,
                ));
            }
        }
        Ok(HookDecision::Continue)
    }
}
