use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    CoreError, CoreResult, Tool, ToolContext, ToolOutput, ToolSpec, canonicalize_json_value,
};
use serde_json::{Value, json};
use tokio::sync::RwLock;

use super::plugin::{DeferredToolState, DeferredToolsConfig};

pub struct ToolSearchTool {
    pub(super) config: DeferredToolsConfig,
    pub(super) state: Arc<RwLock<DeferredToolState>>,
}

fn tool_search_schema() -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    map.insert("type".to_owned(), json!("object"));
    map.insert(
        "properties".to_owned(),
        json!({
            "query": { "type": "string", "description": "Keyword search query across deferred tool names, descriptions, and tags" },
            "limit": { "type": "integer", "minimum": 1, "maximum": 32 },
            "activate": { "type": "boolean", "description": "Whether to activate matched deferred tools in visible_tool_mask (default: true)" }
        }),
    );
    map.insert("required".to_owned(), json!(["query"]));
    map
}

#[async_trait]
impl Tool for ToolSearchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "tool_search",
            "Searches deferred tools by keyword and activates matched tools in visible_tool_mask without mutating static_system_prefix.",
            tool_search_schema(),
        )
        .with_read_only(true)
        .with_tags(vec![
            "tools".to_owned(),
            "search".to_owned(),
            "deferred".to_owned(),
        ])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::tool("tool_search", "missing required string 'query'"))?;
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(self.config.default_search_limit)
            .clamp(1, self.config.max_search_limit.max(1));
        let activate = args
            .get("activate")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        let tokens: Vec<String> = query
            .split_whitespace()
            .map(str::to_lowercase)
            .filter(|t| !t.is_empty())
            .collect();

        let mut guard = self.state.write().await;
        let matches: Vec<ToolSpec> = guard
            .catalog
            .iter()
            .filter(|spec| spec.deferred)
            .filter(|spec| {
                if tokens.is_empty() {
                    return true;
                }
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
            .cloned()
            .collect();

        let mut activated = Vec::new();
        if activate {
            let session_set = guard
                .activated_by_session
                .entry(ctx.session_id.clone())
                .or_default();
            for spec in &matches {
                session_set.insert(spec.name.clone());
                activated.push(spec.name.clone());
            }
        }

        let summary_items: Vec<Value> = matches
            .iter()
            .map(|s| {
                json!({
                    "name": s.name,
                    "description": s.description,
                    "read_only": s.read_only,
                    "tags": s.tags,
                    "parameters_schema": canonicalize_json_value(&json!(s.parameters_schema)),
                })
            })
            .collect();

        let payload = json!({
            "query": query,
            "count": summary_items.len(),
            "activated": activated,
            "tools": summary_items,
        });

        Ok(ToolOutput::ok(serde_json::to_string_pretty(&payload)?)
            .with_metadata("activated_count", json!(activated.len()))
            .with_metadata("activated", json!(activated)))
    }
}
