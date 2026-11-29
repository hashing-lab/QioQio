#[cfg(test)]
mod tests;
pub mod sticky_goal;

pub use sticky_goal::{
    STICKY_GOAL_AUDIT_DECISION, STICKY_GOAL_MAX_CHARS, STICKY_GOAL_TAG, current_sticky_goal,
    initial_user_goal, is_summary_message, latest_pinned_sticky_goal, latest_sticky_goal_audit,
    normalize_goal_text, parse_sticky_goal_line, render_sticky_header, sticky_goal_from_summary,
    sticky_goal_line, superseded_sticky_goals,
};

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use qioqio_core::{
    AgentStartContext, ChatMessage, CompactContext, CoreResult, Durability, EventId, EventPayload,
    HarnessPlugin, HookDecision, PluginContext, PluginMetadata, Role, SessionState, ToolCallNext,
    ToolCallSpec, ToolContext, ToolOutput,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::storage_quota::{
    DEFAULT_SESSION_SPILLS_QUOTA_BYTES, StorageQuotaConfig, enforce_local_storage_quota,
    enforce_spills_dir_quota,
};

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

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        _start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        let qroot = ctx.workspace_root.join(".qioqio");
        let _ = enforce_local_storage_quota(
            &qroot,
            Some(ctx.session_id.as_str()),
            &StorageQuotaConfig::default(),
        );
        Ok(HookDecision::Continue)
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
        let _ = enforce_spills_dir_quota(&spill_root, DEFAULT_SESSION_SPILLS_QUOTA_BYTES);
        let _ = enforce_local_storage_quota(
            &ctx.workspace_root.join(".qioqio"),
            Some(ctx.session_id.as_str()),
            &StorageQuotaConfig::default(),
        );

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

        // Sticky top-level goal (initial prompt or explicit `/goal`): resolved here, before
        // the summary is built, and re-asserted verbatim at the head of the summary so it is
        // never squeezed out by the char budget applied to the body below.
        let sticky_goal = sticky_goal::resolve_sticky_goal(ctx, compact_ctx).await;
        let header = sticky_goal::render_sticky_header(
            sticky_goal.as_deref(),
            &compact_ctx.pinned_constraints,
        );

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
        // The header is exempt from the budget; only the digest body is bounded.
        let body_budget = budget_chars
            .saturating_sub(header.chars().count())
            .max(128);
        let bounded = head_chars_safe(&raw_summary, body_budget);
        compact_ctx.compacted_summary = Some(format!("{header}\n{bounded}"));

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
