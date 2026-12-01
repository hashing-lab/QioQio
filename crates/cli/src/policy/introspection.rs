//! Active LLM introspection (`harness_status` read-only tool) and passive
//! zero-KV-cache-breakage `<harness_hud ... />` dynamic tail-note plugin.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    ChatMessage, CoreResult, Durability, HarnessPlugin, LlmRequest, LlmResponse, ModelCallNext,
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

/// Passive LLM HUD plugin that attaches a compact `<harness_hud ... />` summary
/// onto the trailing message of each outgoing `LlmRequest` inside `wrap_model_call`.
///
/// Guarantees **zero KV-cache prefix breakage**:
/// - Never mutates `req.static_system_prefix`
/// - Never mutates `req.tools`
/// - Never mutates earlier history messages (`req.messages[..len-1]`)
/// - Never persists the ephemeral HUD tag back into `HarnessEngine`'s history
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
                description: "Appends ephemeral <harness_hud ... /> tail notes to outgoing LLM requests without mutating static_system_prefix.".to_owned(),
            },
            collector,
        }
    }

    pub fn collector(&self) -> &Arc<HarnessTelemetryCollector> {
        &self.collector
    }
}

/// Appends the ephemeral HUD tag onto the trailing message of `req.messages`
/// (preferring an existing trailing `User` or `Tool` message, otherwise pushing
/// a trailing `User` message so providers never hoist it into the system prompt).
pub fn attach_hud_tail_note(req: &mut LlmRequest, hud_note: &str) {
    if hud_note.trim().is_empty() {
        return;
    }
    if let Some(last) = req.messages.last_mut()
        && matches!(last.role, Role::User | Role::Tool)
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

    async fn wrap_model_call<'a>(
        &self,
        _ctx: &PluginContext,
        mut req: LlmRequest,
        next: ModelCallNext<'a>,
    ) -> CoreResult<LlmResponse> {
        if self.collector.is_hud_enabled() {
            let snap = self.collector.collect(Some(&req)).await;
            let hud_note = format_harness_hud_tag(&snap);
            attach_hud_tail_note(&mut req, &hud_note);
        }
        next.call(req).await
    }
}
