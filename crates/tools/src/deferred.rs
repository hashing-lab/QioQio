use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use qioqio_core::{
    CoreError, CoreResult, SessionId, Tool, ToolContext, ToolOutput, ToolRegistry, ToolSpec,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::ToolError;
use crate::fs_tools::build_object_schema;

const DEFAULT_SEARCH_LIMIT: usize = 10;
const MAX_SEARCH_LIMIT: usize = 50;

#[derive(Debug, Default)]
pub struct DeferredToolMask {
    unlocked_by_session: RwLock<BTreeMap<SessionId, BTreeSet<String>>>,
}

impl DeferredToolMask {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn unlock(&self, session_id: &SessionId, names: impl IntoIterator<Item = String>) {
        let mut guard = self
            .unlocked_by_session
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let set = guard.entry(session_id.clone()).or_default();
        set.extend(names);
    }

    pub fn unlocked_for(&self, session_id: &SessionId) -> BTreeSet<String> {
        let guard = self
            .unlocked_by_session
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(session_id).cloned().unwrap_or_default()
    }

    pub fn clear_session(&self, session_id: &SessionId) {
        let mut guard = self
            .unlocked_by_session
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(session_id);
    }

    pub fn compute_mask(
        &self,
        session_id: &SessionId,
        all_tools: &[ToolSpec],
    ) -> Option<BTreeSet<String>> {
        let unlocked = self.unlocked_for(session_id);
        if unlocked.is_empty() {
            return None;
        }
        let allowed = all_tools
            .iter()
            .filter(|spec| !spec.deferred || unlocked.contains(&spec.name))
            .map(|spec| spec.name.clone())
            .collect();
        Some(allowed)
    }

    pub fn apply_to_hook_mask(
        &self,
        session_id: &SessionId,
        all_tools: &[ToolSpec],
        visible_tool_mask: &mut Option<BTreeSet<String>>,
    ) {
        let unlocked = self.unlocked_for(session_id);
        if unlocked.is_empty() {
            return;
        }
        match visible_tool_mask {
            None => {
                *visible_tool_mask = self.compute_mask(session_id, all_tools);
            }
            Some(existing) => {
                for spec in all_tools {
                    if unlocked.contains(&spec.name) {
                        existing.insert(spec.name.clone());
                    }
                }
            }
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct ToolSearchArgs {
    query: String,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default = "default_true")]
    activate: bool,
}

#[derive(Clone)]
pub struct ToolSearchTool {
    registry: Arc<RwLock<ToolRegistry>>,
    mask: Arc<DeferredToolMask>,
    default_limit: usize,
}

impl ToolSearchTool {
    pub fn new(registry: Arc<RwLock<ToolRegistry>>, mask: Arc<DeferredToolMask>) -> Self {
        Self {
            registry,
            mask,
            default_limit: DEFAULT_SEARCH_LIMIT,
        }
    }

    pub fn with_default_limit(mut self, limit: usize) -> Self {
        self.default_limit = limit.clamp(1, MAX_SEARCH_LIMIT);
        self
    }

    pub fn mask(&self) -> &Arc<DeferredToolMask> {
        &self.mask
    }
}

#[async_trait]
impl Tool for ToolSearchTool {
    fn spec(&self) -> ToolSpec {
        let schema = build_object_schema(
            vec![
                (
                    "activate",
                    json!({
                        "type": "boolean",
                        "default": true,
                        "description": "Unlock matched deferred tools in the session's DeferredToolMask."
                    }),
                ),
                (
                    "limit",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_SEARCH_LIMIT,
                        "default": self.default_limit,
                        "description": "Maximum number of deferred tool specs to return."
                    }),
                ),
                (
                    "query",
                    json!({
                        "type": "string",
                        "description": "Case-insensitive keyword or tag to search deferred tools (empty matches all)."
                    }),
                ),
            ],
            &["query"],
        );
        ToolSpec::new(
            "tool_search",
            "Search deferred tools by keyword or tag and optionally activate them in the session tool mask without mutating the static prompt prefix.",
            schema,
        )
        .with_read_only(true)
        .with_tags(vec!["meta".to_owned(), "discovery".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled.into());
        }

        let parsed: ToolSearchArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidInput {
                tool: "tool_search".to_owned(),
                message: e.to_string(),
            })?;

        let raw_limit = parsed.limit.unwrap_or(self.default_limit);
        if raw_limit == 0 {
            return Err(ToolError::InvalidInput {
                tool: "tool_search".to_owned(),
                message: "limit must be >= 1".to_owned(),
            }
            .into());
        }
        let limit = raw_limit.min(MAX_SEARCH_LIMIT);

        let (matches, all_specs) = {
            let guard = self
                .registry
                .read()
                .map_err(|_| CoreError::InvalidState("tool registry lock poisoned".to_owned()))?;
            let matches = guard.search_deferred(&parsed.query, limit);
            let all_specs = guard.all_specs();
            (matches, all_specs)
        };

        let matched_names: Vec<String> = matches.iter().map(|s| s.name.clone()).collect();
        if parsed.activate && !matched_names.is_empty() {
            self.mask.unlock(&ctx.session_id, matched_names.clone());
        }

        let effective_mask = self.mask.compute_mask(&ctx.session_id, &all_specs);
        let visible_count = match &effective_mask {
            Some(m) => all_specs.iter().filter(|s| m.contains(&s.name)).count(),
            None => all_specs.iter().filter(|s| !s.deferred).count(),
        };

        let payload = json!({
            "query": parsed.query,
            "count": matches.len(),
            "activated": parsed.activate,
            "unlocked_tools": self.mask.unlocked_for(&ctx.session_id),
            "visible_count": visible_count,
            "tools": matches,
        });

        Ok(ToolOutput::ok(payload.to_string())
            .with_metadata("matched_tools", json!(matched_names))
            .with_metadata("activated", json!(parsed.activate))
            .with_metadata("visible_count", json!(visible_count)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{AgentId, ChatMessage, LlmRequest};
    use std::path::PathBuf;

    struct DummyTool(ToolSpec);

    #[async_trait]
    impl Tool for DummyTool {
        fn spec(&self) -> ToolSpec {
            self.0.clone()
        }

        async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
            Ok(ToolOutput::ok("ok"))
        }
    }

    fn setup_registry() -> (Arc<RwLock<ToolRegistry>>, Arc<DeferredToolMask>) {
        let mut reg = ToolRegistry::new();
        let shared_reg = Arc::new(RwLock::new(ToolRegistry::new()));
        let mask = Arc::new(DeferredToolMask::new());
        let search_tool = Arc::new(ToolSearchTool::new(shared_reg.clone(), mask.clone()));

        reg.register(search_tool.clone()).unwrap();
        reg.register(Arc::new(DummyTool(
            ToolSpec::new("read", "Read file", BTreeMap::new()).with_read_only(true),
        )))
        .unwrap();
        reg.register(Arc::new(DummyTool(
            ToolSpec::new("mcp_nmap", "Port scanner via nmap", BTreeMap::new())
                .with_deferred(true)
                .with_tags(vec!["pentest".to_owned(), "network".to_owned()]),
        )))
        .unwrap();
        reg.register(Arc::new(DummyTool(
            ToolSpec::new("mcp_sql", "Run SQL query", BTreeMap::new())
                .with_deferred(true)
                .with_tags(vec!["database".to_owned()]),
        )))
        .unwrap();

        *shared_reg.write().unwrap() = reg;
        (shared_reg, mask)
    }

    #[tokio::test]
    async fn tool_search_unlocks_deferred_tools_preserving_core_and_prefix_hash() {
        let (reg, mask) = setup_registry();
        let search = ToolSearchTool::new(reg.clone(), mask.clone());
        let sess_a = SessionId::new();
        let sess_b = SessionId::new();
        let ctx_a = ToolContext::new(sess_a.clone(), AgentId::new(), PathBuf::from("."));

        let all_specs = reg.read().unwrap().all_specs();
        let mut req = LlmRequest {
            model: "mock".to_owned(),
            static_system_prefix: "Static immutable system prompt.".to_owned(),
            messages: vec![ChatMessage::user("scan")],
            tools: all_specs.clone(),
            visible_tool_mask: None,
            reasoning_effort: None,
            cache_hint: None,
            temperature: None,
            max_tokens: None,
            timeout_ms: None,
        };
        let hash_before = req.prefix_hash();
        let names_before: Vec<&str> = req
            .effective_tools()
            .into_iter()
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(names_before, vec!["read", "tool_search"]);

        // activate = false returns results without mutating mask
        let dry = search
            .execute(json!({"query": "database", "activate": false}), &ctx_a)
            .await
            .unwrap();
        assert!(!dry.is_error);
        assert_eq!(dry.metadata["matched_tools"], json!(["mcp_sql"]));
        assert!(mask.unlocked_for(&sess_a).is_empty());

        // activate = true by tag unlocks mcp_nmap while keeping non-deferred tools and hiding mcp_sql
        let out = search
            .execute(json!({"query": "PENTEST"}), &ctx_a)
            .await
            .unwrap();
        assert!(!out.is_error);
        assert_eq!(out.metadata["matched_tools"], json!(["mcp_nmap"]));
        assert_eq!(out.metadata["visible_count"], json!(3));

        mask.apply_to_hook_mask(&sess_a, &all_specs, &mut req.visible_tool_mask);
        let hash_after = req.prefix_hash();
        assert_eq!(hash_before, hash_after);

        let names_after: Vec<&str> = req
            .effective_tools()
            .into_iter()
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(names_after, vec!["mcp_nmap", "read", "tool_search"]);

        // Session B remains unaffected
        assert!(mask.unlocked_for(&sess_b).is_empty());
        assert!(mask.compute_mask(&sess_b, &all_specs).is_none());

        // Empty query returns all deferred tools up to limit
        let all_def = search
            .execute(json!({"query": "", "limit": 10, "activate": false}), &ctx_a)
            .await
            .unwrap();
        assert_eq!(all_def.metadata["matched_tools"], json!(["mcp_nmap", "mcp_sql"]));

        // limit = 0 rejected
        assert!(
            search
                .execute(json!({"query": "sql", "limit": 0}), &ctx_a)
                .await
                .is_err()
        );
    }
}
