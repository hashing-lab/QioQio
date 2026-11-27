use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use qioqio_core::{
    ChatMessage, CompactContext, CoreResult, Durability, EventId, EventPayload, HarnessPlugin,
    HookDecision, PluginContext, PluginMetadata, Role, SessionState, ToolCallNext, ToolCallSpec,
    ToolContext, ToolOutput,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;

pub const PLUGIN_ID: &str = "m05_context_hygiene";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextHygieneConfig {
    pub l1_spill_threshold_bytes: usize,
    pub l1_spill_threshold_lines: usize,
    pub l1_preview_head_chars: usize,
    pub l1_preview_tail_chars: usize,
    pub spill_dir: Option<PathBuf>,
    pub policy_constraint_patterns: Vec<String>,
    pub max_summary_chars: usize,
}

impl Default for ContextHygieneConfig {
    fn default() -> Self {
        Self {
            l1_spill_threshold_bytes: 16_384,
            l1_spill_threshold_lines: 250,
            l1_preview_head_chars: 1_500,
            l1_preview_tail_chars: 1_000,
            spill_dir: None,
            policy_constraint_patterns: vec![
                r"(?i)^\s*(never|must not|do not|don't|forbidden|prohibited|scope)\b".to_owned(),
            ],
            max_summary_chars: 8_000,
        }
    }
}

pub struct ContextHygienePlugin {
    meta: PluginMetadata,
    config: ContextHygieneConfig,
    compiled_patterns: Vec<Regex>,
    spill_seq: AtomicU64,
}

impl ContextHygienePlugin {
    pub fn new(config: ContextHygieneConfig) -> Self {
        let compiled_patterns = config
            .policy_constraint_patterns
            .iter()
            .filter_map(|p| match Regex::new(p) {
                Ok(re) => Some(re),
                Err(err) => {
                    tracing::warn!(pattern = %p, error = %err, "ignoring invalid policy_constraint_pattern");
                    None
                }
            })
            .collect();
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "context_hygiene".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Capability,
                description: "L1 tool output spill-to-disk, L2 policy-pinned compaction, and L3 state reset / tree rollback helper.".to_owned(),
            },
            config,
            compiled_patterns,
            spill_seq: AtomicU64::new(0),
        }
    }

    pub fn config(&self) -> &ContextHygieneConfig {
        &self.config
    }
}

impl Default for ContextHygienePlugin {
    fn default() -> Self {
        Self::new(ContextHygieneConfig::default())
    }
}

fn sanitize_filename_segment(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect()
}

fn head_chars_safe(s: &str, count: usize) -> String {
    s.chars().take(count).collect()
}

fn tail_chars_safe(s: &str, count: usize) -> String {
    let total = s.chars().count();
    if total <= count {
        return s.to_owned();
    }
    s.chars().skip(total - count).collect()
}

fn build_spill_preview(
    content: &str,
    spill_path: &Path,
    head_chars: usize,
    tail_chars: usize,
) -> String {
    let bytes = content.len();
    let lines = content.lines().count();
    let total_chars = content.chars().count();
    if total_chars <= head_chars.saturating_add(tail_chars) {
        return format!(
            "[L1 offloaded {bytes} bytes / {lines} lines to '{}']\nUse read tool on '{}' to inspect full output.\n\n{}",
            spill_path.display(),
            spill_path.display(),
            content
        );
    }
    let head = head_chars_safe(content, head_chars);
    let tail = tail_chars_safe(content, tail_chars);
    let omitted = total_chars.saturating_sub(head_chars.saturating_add(tail_chars));
    format!(
        "[L1 offloaded {bytes} bytes / {lines} lines to '{}']\nUse read tool on '{}' to inspect full output.\n\n--- HEAD ({head_chars} chars) ---\n{head}\n\n... [{omitted} chars omitted; full output at '{}'] ...\n\n--- TAIL ({tail_chars} chars) ---\n{tail}",
        spill_path.display(),
        spill_path.display(),
        spill_path.display(),
    )
}

#[async_trait]
impl HarnessPlugin for ContextHygienePlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        let mut out = next.call(call.clone()).await?;
        if out.offloaded_path.is_some() {
            return Ok(out);
        }

        let byte_len = out.content.len();
        let line_count = out.content.lines().count();
        if byte_len <= self.config.l1_spill_threshold_bytes
            && line_count <= self.config.l1_spill_threshold_lines
        {
            return Ok(out);
        }

        let spill_root = match &self.config.spill_dir {
            Some(dir) => dir.clone(),
            None => tool_ctx
                .work_dir
                .join(".qioqio/spill")
                .join(sanitize_filename_segment(ctx.session_id.as_str())),
        };
        tokio::fs::create_dir_all(&spill_root).await?;

        let seq = self.spill_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let call_seg = sanitize_filename_segment(call.call_id.as_str());
        let tool_seg = sanitize_filename_segment(&call.name);
        let file_name = format!("{seq:04}_{call_seg}_{tool_seg}.txt");
        let spill_path = spill_root.join(file_name);

        tokio::fs::write(&spill_path, out.content.as_bytes()).await?;

        let preview = build_spill_preview(
            &out.content,
            &spill_path,
            self.config.l1_preview_head_chars,
            self.config.l1_preview_tail_chars,
        );
        out.content = preview;
        out.offloaded_path = Some(spill_path);
        out.metadata.insert("offloaded_bytes".to_owned(), json!(byte_len));
        out.metadata
            .insert("offloaded_lines".to_owned(), json!(line_count));
        Ok(out)
    }

    async fn pre_compact(
        &self,
        ctx: &PluginContext,
        compact_ctx: &mut CompactContext,
    ) -> CoreResult<HookDecision> {
        let mut existing: BTreeSet<String> = compact_ctx.pinned_constraints.iter().cloned().collect();

        for msg in &compact_ctx.messages {
            if !matches!(msg.role, Role::System | Role::User) {
                continue;
            }
            for raw_line in msg.content.lines() {
                let line = raw_line.trim();
                if line.is_empty() {
                    continue;
                }
                let matched_marker = line.starts_with("[PINNED]")
                    || self.compiled_patterns.iter().any(|re| re.is_match(line));
                if matched_marker && existing.insert(line.to_owned()) {
                    compact_ctx.pinned_constraints.push(line.to_owned());
                    ctx.session.pin_constraint(line.to_owned()).await?;
                }
            }
        }

        let primary_prompt = compact_ctx
            .messages
            .iter()
            .find(|m| m.role == Role::User)
            .map(|m| head_chars_safe(m.content.trim(), 300))
            .unwrap_or_else(|| "(none)".to_owned());

        let mut tool_digest = Vec::new();
        let mut assistant_findings = Vec::new();
        for msg in &compact_ctx.messages {
            match msg.role {
                Role::Tool => {
                    let name = msg.tool_name.as_deref().unwrap_or("tool");
                    let offloaded_hint = msg
                        .content
                        .lines()
                        .find(|l| l.contains("[L1 offloaded"))
                        .map(|l| format!(" {l}"))
                        .unwrap_or_default();
                    tool_digest.push(format!("- {name}{offloaded_hint}"));
                }
                Role::Assistant => {
                    let snippet = head_chars_safe(msg.content.trim(), 160);
                    if !snippet.is_empty() {
                        assistant_findings.push(format!("- {snippet}"));
                    }
                }
                Role::System | Role::User => {}
            }
        }

        let tools_section = if tool_digest.is_empty() {
            "(none)".to_owned()
        } else {
            tool_digest
                .into_iter()
                .rev()
                .take(12)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n")
        };

        let findings_section = if assistant_findings.is_empty() {
            "(none)".to_owned()
        } else {
            assistant_findings
                .into_iter()
                .rev()
                .take(6)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n")
        };

        let raw_summary = format!(
            "Compacted {} messages | Active pinned constraints: {}\n\n[Primary Task]\n{}\n\n[Executed Tools & Offloaded Paths]\n{}\n\n[Latest Assistant Findings]\n{}",
            compact_ctx.messages.len(),
            compact_ctx.pinned_constraints.len(),
            primary_prompt,
            tools_section,
            findings_section,
        );

        let budget_chars = self
            .config
            .max_summary_chars
            .min(compact_ctx.target_token_budget.saturating_mul(4))
            .max(128);
        let bounded = head_chars_safe(&raw_summary, budget_chars);
        compact_ctx.compacted_summary = Some(bounded);

        Ok(HookDecision::Continue)
    }
}

pub struct TreeRollbackHelper;

fn push_rebuilt_message_from_payload(payload: &EventPayload, rebuilt: &mut Vec<ChatMessage>) {
    match payload {
        EventPayload::UserInput { content, .. } => {
            rebuilt.push(ChatMessage::user(content.clone()));
        }
        EventPayload::SteeringInject { content, .. } => {
            rebuilt.push(ChatMessage::user(content.clone()));
        }
        EventPayload::ModelResponse {
            content,
            tool_calls,
            ..
        } => {
            if tool_calls.is_empty() {
                rebuilt.push(ChatMessage::assistant(content.clone()));
            } else {
                rebuilt.push(ChatMessage::assistant_tool_calls(
                    content.clone(),
                    tool_calls.clone(),
                ));
            }
        }
        EventPayload::ToolResult {
            call_id,
            tool_name,
            output,
            ..
        } => {
            rebuilt.push(ChatMessage::tool_result(
                call_id.clone(),
                tool_name.clone(),
                output.content.clone(),
            ));
        }
        _ => {}
    }
}

impl TreeRollbackHelper {
    pub async fn rollback_and_rebuild_messages(
        session: &dyn SessionState,
        target_event_id: &EventId,
    ) -> CoreResult<Vec<ChatMessage>> {
        session.rollback_to(target_event_id).await?;
        let lineage = session.event_log().lineage(target_event_id).await?;
        let mut rebuilt = Vec::new();

        for (idx, env) in lineage.iter().enumerate() {
            match &env.payload {
                EventPayload::CompactionCheckpoint {
                    summary,
                    pruned_up_to,
                    kept_messages,
                    ..
                } => {
                    rebuilt.clear();
                    rebuilt.push(ChatMessage::system(format!(
                        "Compaction summary:\n{summary}"
                    )));
                    if !kept_messages.is_empty() {
                        rebuilt.extend(kept_messages.iter().cloned());
                    } else if let Some(pruned_idx) =
                        lineage[..idx].iter().position(|e| &e.id == pruned_up_to)
                    {
                        for kept_env in &lineage[pruned_idx + 1..idx] {
                            push_rebuilt_message_from_payload(&kept_env.payload, &mut rebuilt);
                        }
                    }
                }
                other => push_rebuilt_message_from_payload(other, &mut rebuilt),
            }
        }

        let pinned = session.pinned_constraints().await;
        if !pinned.is_empty() {
            rebuilt.insert(
                0,
                ChatMessage::system(format!("Pinned constraints:\n{}", pinned.join("\n"))),
            );
        }

        Ok(rebuilt)
    }

    pub async fn reset_session_context(
        session: &dyn SessionState,
        anchor_event_id: Option<&EventId>,
    ) -> CoreResult<Vec<ChatMessage>> {
        let _ = session.drain_steering().await?;
        let target = match anchor_event_id {
            Some(id) => Some(id.clone()),
            None => session
                .event_log()
                .all_events()
                .await?
                .into_iter()
                .find(|e| e.parent_id.is_none())
                .map(|e| e.id),
        };

        if let Some(eid) = target {
            Self::rollback_and_rebuild_messages(session, &eid).await
        } else {
            let pinned = session.pinned_constraints().await;
            let mut msgs = Vec::new();
            if !pinned.is_empty() {
                msgs.push(ChatMessage::system(format!(
                    "Pinned constraints:\n{}",
                    pinned.join("\n")
                )));
            }
            Ok(msgs)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{
        AgentId, BudgetLimits, DefaultSessionState, EventEnvelope, ExecutorKind, FinishReason,
        HarnessEngine, InMemoryBlackboardStore, InMemoryEventLog, JsonlTreeEventLog, LlmProvider,
        LlmRequest, LlmResponse, PluginManager, SessionId, TokenUsage, Tool, ToolCallId,
        ToolRegistry, ToolSpec,
    };
    use std::collections::BTreeMap;
    use std::sync::{Arc, RwLock as StdRwLock};
    use tempfile::TempDir;

    struct NoopLlm;

    #[async_trait]
    impl LlmProvider for NoopLlm {
        fn provider_id(&self) -> &str {
            "noop"
        }

        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            Ok(LlmResponse {
                model: request.model,
                content: "ok".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }

    struct VerboseTool {
        payload: String,
    }

    #[async_trait]
    impl Tool for VerboseTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("verbose", "Outputs large text", BTreeMap::new()).with_read_only(true)
        }

        async fn execute(&self, _args: serde_json::Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
            Ok(ToolOutput::ok(self.payload.clone()))
        }
    }

    fn make_plugin_ctx(dir: &Path, session: Arc<dyn SessionState>) -> PluginContext {
        PluginContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("a1"),
            executor_kind: ExecutorKind::Native,
            workspace_root: dir.to_path_buf(),
            work_dir: dir.to_path_buf(),
            event_log: session.event_log(),
            session,
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        }
    }

    #[tokio::test]
    async fn m05_l1_spill_utf8_safety_and_passthrough() {
        let dir = TempDir::new().unwrap();
        let cfg = ContextHygieneConfig {
            l1_spill_threshold_bytes: 120,
            l1_spill_threshold_lines: 10,
            l1_preview_head_chars: 25,
            l1_preview_tail_chars: 25,
            ..Default::default()
        };
        let plugin = Arc::new(ContextHygienePlugin::new(cfg));
        let pm = PluginManager::new(2);
        let mut reg = ToolRegistry::new();
        pm.mount(plugin, &mut reg).unwrap();

        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log,
            BudgetLimits::default(),
            Vec::new(),
        ));
        let pctx = make_plugin_ctx(dir.path(), session);
        let tctx = ToolContext::new(
            pctx.session_id.clone(),
            pctx.agent_id.clone(),
            dir.path().to_path_buf(),
        );

        // Small output passes through untouched
        let small = pm
            .dispatch_tool_call(
                &pctx,
                &tctx,
                ToolCallSpec::new(ToolCallId::from_string("c1"), "small", json!({})),
                |_| Box::pin(async { Ok(ToolOutput::ok("short ok")) }),
            )
            .await
            .unwrap();
        assert!(small.offloaded_path.is_none());
        assert_eq!(small.content, "short ok");

        // Large multi-byte UTF-8 output spills cleanly without boundary panic
        let large_text = "中".repeat(100) + &"尾".repeat(100);
        let spilled = pm
            .dispatch_tool_call(
                &pctx,
                &tctx,
                ToolCallSpec::new(ToolCallId::from_string("c2"), "verbose", json!({})),
                |_| {
                    let s = large_text.clone();
                    Box::pin(async move { Ok(ToolOutput::ok(s)) })
                },
            )
            .await
            .unwrap();
        let path = spilled.offloaded_path.expect("expected offloaded_path");
        assert!(path.is_file());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), large_text);
        assert!(spilled.content.contains("L1 offloaded"));
        assert!(spilled.content.contains(&path.display().to_string()));
        assert_eq!(
            spilled.metadata.get("offloaded_bytes"),
            Some(&json!(large_text.len()))
        );
        let _ = VerboseTool {
            payload: String::new(),
        };
    }

    #[tokio::test]
    async fn m05_l2_policy_pinned_compaction_and_l3_tree_rollback() {
        let dir = TempDir::new().unwrap();
        let log_path = dir.path().join("events.jsonl");
        let log = Arc::new(JsonlTreeEventLog::open(&log_path).unwrap());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            vec!["FORBIDDEN: never modify /etc".to_owned()],
        ));

        let plugin = Arc::new(ContextHygienePlugin::default());
        let pm = Arc::new(PluginManager::new(2));
        let mut reg = ToolRegistry::new();
        pm.mount(plugin, &mut reg).unwrap();

        let engine = HarnessEngine::with_default_dispatcher(
            Arc::new(NoopLlm),
            pm,
            Arc::new(StdRwLock::new(reg)),
        )
        .with_config(qioqio_core::EngineConfig {
            compaction_keep_recent: 2,
            ..Default::default()
        });

        let pctx = make_plugin_ctx(dir.path(), session.clone());
        let mut msgs = vec![
            ChatMessage::user("NEVER exfiltrate .env secrets\nBuild module"),
            ChatMessage::assistant("Reading files"),
            ChatMessage::tool_result(
                ToolCallId::from_string("t1"),
                "read",
                "[L1 offloaded 20000 bytes to '.qioqio/spill/0001.txt']",
            ),
            ChatMessage::assistant("Recent step A"),
            ChatMessage::user("Recent step B"),
        ];

        engine
            .compact_messages(&pctx, session.as_ref(), &mut msgs)
            .await
            .unwrap();

        let pinned = session.pinned_constraints().await;
        assert!(pinned.contains(&"FORBIDDEN: never modify /etc".to_owned()));
        assert!(pinned.contains(&"NEVER exfiltrate .env secrets".to_owned()));
        assert_eq!(msgs[0].role, Role::System);
        assert!(msgs[0].content.contains("FORBIDDEN: never modify /etc"));
        assert!(msgs[0].content.contains("NEVER exfiltrate .env secrets"));
        assert!(msgs[1].content.contains(".qioqio/spill/0001.txt"));

        // L3 TreeRollbackHelper across forked branches
        let e1 = session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string("a1"),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: "branch root".to_owned(),
                    metadata: BTreeMap::new(),
                },
            ))
            .await
            .unwrap();
        let _e2_discarded = session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string("a1"),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "m".to_owned(),
                    content: "wrong branch".to_owned(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                },
            ))
            .await
            .unwrap();

        let rebuilt = TreeRollbackHelper::rollback_and_rebuild_messages(session.as_ref(), &e1)
            .await
            .unwrap();
        let joined: String = rebuilt
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("branch root"));
        assert!(joined.contains("FORBIDDEN: never modify /etc"));
        assert!(!joined.contains("wrong branch"));
    }

    #[tokio::test]
    async fn m05_rollback_at_compaction_checkpoint_preserves_kept_recent_messages() {
        let dir = TempDir::new().unwrap();
        let log_path = dir.path().join("events.jsonl");
        let log = Arc::new(JsonlTreeEventLog::open(&log_path).unwrap());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));

        let plugin = Arc::new(ContextHygienePlugin::default());
        let pm = Arc::new(PluginManager::new(2));
        let mut reg = ToolRegistry::new();
        pm.mount(plugin, &mut reg).unwrap();

        let engine = HarnessEngine::with_default_dispatcher(
            Arc::new(NoopLlm),
            pm,
            Arc::new(StdRwLock::new(reg)),
        )
        .with_config(qioqio_core::EngineConfig {
            compaction_keep_recent: 2,
            ..Default::default()
        });

        let _e1 = session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string("a1"),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: "OLD_USER".to_owned(),
                    metadata: BTreeMap::new(),
                },
            ))
            .await
            .unwrap();
        let e2 = session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string("a1"),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "m".to_owned(),
                    content: "OLD_ASSISTANT".to_owned(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                },
            ))
            .await
            .unwrap();
        let _e3 = session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string("a1"),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: "RECENT_KEEP_1".to_owned(),
                    metadata: BTreeMap::new(),
                },
            ))
            .await
            .unwrap();
        let _e4 = session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string("a1"),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "m".to_owned(),
                    content: "RECENT_KEEP_2".to_owned(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                },
            ))
            .await
            .unwrap();

        let pctx = make_plugin_ctx(dir.path(), session.clone());
        let mut msgs = vec![
            ChatMessage::user("OLD_USER"),
            ChatMessage::assistant("OLD_ASSISTANT"),
            ChatMessage::user("RECENT_KEEP_1"),
            ChatMessage::assistant("RECENT_KEEP_2"),
        ];
        engine
            .compact_messages(&pctx, session.as_ref(), &mut msgs)
            .await
            .unwrap();

        let ckpt_head = session.head_event().await.unwrap().expect("checkpoint head");
        let rebuilt_at_ckpt = TreeRollbackHelper::rollback_and_rebuild_messages(session.as_ref(), &ckpt_head)
            .await
            .unwrap();
        assert_eq!(rebuilt_at_ckpt.len(), 3);
        assert_eq!(rebuilt_at_ckpt[0].role, Role::System);
        assert!(rebuilt_at_ckpt[0].content.starts_with("Compaction summary:"));
        assert_eq!(rebuilt_at_ckpt[1].content, "RECENT_KEEP_1");
        assert_eq!(rebuilt_at_ckpt[2].content, "RECENT_KEEP_2");

        // Append an event after checkpoint and verify rollback to it retains summary + kept_recent + post-ckpt
        let post_ev = session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string("a1"),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: "POST_CKPT_USER".to_owned(),
                    metadata: BTreeMap::new(),
                },
            ))
            .await
            .unwrap();
        let rebuilt_post = TreeRollbackHelper::rollback_and_rebuild_messages(session.as_ref(), &post_ev)
            .await
            .unwrap();
        assert_eq!(rebuilt_post.len(), 4);
        assert_eq!(rebuilt_post[1].content, "RECENT_KEEP_1");
        assert_eq!(rebuilt_post[2].content, "RECENT_KEEP_2");
        assert_eq!(rebuilt_post[3].content, "POST_CKPT_USER");

        // Legacy checkpoint fallback (empty kept_messages, pruned_up_to = e2)
        let legacy_ckpt = session
            .append_event(EventEnvelope::new(
                Some(_e4),
                AgentId::from_string("a1"),
                ExecutorKind::Native,
                EventPayload::CompactionCheckpoint {
                    summary: "legacy".to_owned(),
                    pruned_up_to: e2,
                    pinned_constraints_hash: "h".to_owned(),
                    kept_messages: Vec::new(),
                },
            ))
            .await
            .unwrap();
        let rebuilt_legacy =
            TreeRollbackHelper::rollback_and_rebuild_messages(session.as_ref(), &legacy_ckpt)
                .await
                .unwrap();
        assert_eq!(rebuilt_legacy.len(), 3);
        assert_eq!(rebuilt_legacy[1].content, "RECENT_KEEP_1");
        assert_eq!(rebuilt_legacy[2].content, "RECENT_KEEP_2");
    }
}
