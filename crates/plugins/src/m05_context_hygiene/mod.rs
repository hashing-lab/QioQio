#[cfg(test)]
mod tests;
pub mod digest;
pub mod semantic;
pub mod sticky_goal;

pub use digest::{SpillRef, format_unified_spill_tag, parse_spill_refs};
pub use semantic::SemanticCompactor;
pub use sticky_goal::{
    STICKY_GOAL_AUDIT_DECISION, STICKY_GOAL_MAX_CHARS, STICKY_GOAL_TAG, current_sticky_goal,
    initial_user_goal, is_summary_message, latest_pinned_sticky_goal, latest_sticky_goal_audit,
    normalize_goal_text, parse_sticky_goal_line, render_sticky_header, sticky_goal_from_summary,
    sticky_goal_line, superseded_sticky_goals,
};

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock as StdRwLock};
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

use crate::m13_output_compressor::{DEFAULT_MAX_LINE_BYTES, contains_binary_garbage};
use crate::state_bridge::{
    CompactionFatigueCounter, DigestAnchorProvider, SpillRecord, SpillRegistry,
};
use crate::storage_quota::{
    DEFAULT_SESSION_SPILLS_QUOTA_BYTES, StorageQuotaConfig, enforce_local_storage_quota,
    enforce_spills_dir_quota,
};

pub const PLUGIN_ID: &str = "m05_context_hygiene";

fn default_l1_max_line_bytes() -> usize {
    DEFAULT_MAX_LINE_BYTES
}

fn default_semantic_summary_timeout_secs() -> u64 {
    15
}

/// Strategy used by `M05` (`ContextHygienePlugin`) when building L2 compaction summaries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionStrategy {
    Deterministic,
    #[default]
    HybridLlm,
}

/// Controls whether `M05` anchors Turn 1 verbatim across compactions or only explicit `/goal` pins.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalAnchorMode {
    #[default]
    ExplicitOnly,
    StickyFirstPrompt,
}

/// Byte ceiling under which a clean, non-minified `self_bounded` on-disk read (e.g. `read`)
/// passes through without redundant duplication into `.qioqio/spill/`.
const SELF_BOUNDED_PASSTHROUGH_MAX_BYTES: usize = 32 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextHygieneConfig {
    pub l1_spill_threshold_bytes: usize,
    pub l1_spill_threshold_lines: usize,
    #[serde(default = "default_l1_max_line_bytes")]
    pub l1_max_line_bytes: usize,
    pub l1_preview_head_chars: usize,
    pub l1_preview_tail_chars: usize,
    /// Optional set of tool names whose L1 output spilling is delegated to another plugin
    /// (e.g., `M13` in `lossless_valve_mode`) so `M05` does not crush their outputs with
    /// smaller defaults before `M13` evaluates them. Does NOT affect L2 compaction.
    #[serde(default)]
    pub l1_skip_tools: std::collections::BTreeSet<String>,
    pub spill_dir: Option<PathBuf>,
    pub policy_constraint_patterns: Vec<String>,
    pub max_summary_chars: usize,
    #[serde(default)]
    pub compaction_strategy: CompactionStrategy,
    #[serde(default)]
    pub goal_anchor_mode: GoalAnchorMode,
    #[serde(default = "default_semantic_summary_timeout_secs")]
    pub semantic_summary_timeout_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantic_summary_model: Option<String>,
}

impl Default for ContextHygieneConfig {
    fn default() -> Self {
        Self {
            l1_spill_threshold_bytes: 16_384,
            l1_spill_threshold_lines: 250,
            l1_max_line_bytes: default_l1_max_line_bytes(),
            l1_preview_head_chars: 1_500,
            l1_preview_tail_chars: 1_000,
            l1_skip_tools: std::collections::BTreeSet::new(),
            spill_dir: None,
            policy_constraint_patterns: vec![
                r"(?i)^\s*(never|must not|do not|don't|forbidden|prohibited|scope)\b".to_owned(),
            ],
            max_summary_chars: 14_000,
            compaction_strategy: CompactionStrategy::default(),
            goal_anchor_mode: GoalAnchorMode::default(),
            semantic_summary_timeout_secs: default_semantic_summary_timeout_secs(),
            semantic_summary_model: None,
        }
    }
}

pub struct ContextHygienePlugin {
    meta: PluginMetadata,
    config: ContextHygieneConfig,
    live_l1_skip_tools: StdRwLock<BTreeSet<String>>,
    compiled_patterns: Vec<Regex>,
    spill_seq: AtomicU64,
    digest_anchor_providers: Vec<Arc<dyn DigestAnchorProvider>>,
    spill_registry: Option<Arc<SpillRegistry>>,
    compaction_counter: Option<CompactionFatigueCounter>,
    semantic_compactor: StdRwLock<Option<SemanticCompactor>>,
    redactor: StdRwLock<Option<Arc<crate::m10_safety_guard::Redactor>>>,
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
        let live_l1_skip_tools = StdRwLock::new(config.l1_skip_tools.clone());
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "context_hygiene".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Capability,
                description: "L1 tool output spill-to-disk, L2 policy-pinned hybrid compaction, and L3 state reset / tree rollback helper.".to_owned(),
            },
            config,
            live_l1_skip_tools,
            compiled_patterns,
            spill_seq: AtomicU64::new(0),
            digest_anchor_providers: Vec::new(),
            spill_registry: None,
            compaction_counter: None,
            semantic_compactor: StdRwLock::new(None),
            redactor: StdRwLock::new(None),
        }
    }

    pub fn with_redactor(self, redactor: Arc<crate::m10_safety_guard::Redactor>) -> Self {
        self.set_redactor(Some(redactor));
        self
    }

    pub fn set_redactor(&self, redactor: Option<Arc<crate::m10_safety_guard::Redactor>>) {
        if let Ok(mut guard) = self.redactor.write() {
            *guard = redactor;
        }
    }

    /// Updates the live set of tool names whose L1 spilling is delegated to another plugin
    /// (such as M13 in `lossless_valve_mode`) without rebuilding the plugin.
    pub fn set_l1_skip_tools(&self, tools: BTreeSet<String>) {
        if let Ok(mut guard) = self.live_l1_skip_tools.write() {
            *guard = tools;
        }
    }

    pub fn with_digest_anchor_provider(mut self, provider: Arc<dyn DigestAnchorProvider>) -> Self {
        self.digest_anchor_providers.push(provider);
        self
    }

    pub fn with_spill_registry(mut self, registry: Arc<SpillRegistry>) -> Self {
        self.spill_registry = Some(registry);
        self
    }

    pub fn with_compaction_counter(mut self, counter: CompactionFatigueCounter) -> Self {
        self.compaction_counter = Some(counter);
        self
    }

    pub fn with_semantic_compactor(self, compactor: SemanticCompactor) -> Self {
        self.set_semantic_compactor(Some(compactor));
        self
    }

    /// Installs or clears the live `SemanticCompactor` used for `HybridLlm` compaction without
    /// rebuilding the plugin registry.
    pub fn set_semantic_compactor(&self, compactor: Option<SemanticCompactor>) {
        let configured = compactor.map(|c| {
            c.with_model_override(self.config.semantic_summary_model.as_deref())
        });
        if let Ok(mut guard) = self.semantic_compactor.write() {
            *guard = configured;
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

fn clip_digest_preserving_tail(s: &str, max_chars: usize) -> String {
    let total = s.chars().count();
    if total <= max_chars {
        return s.to_owned();
    }
    const SEP: &str = "\n...[middle digest elided]...\n";
    let sep_len = SEP.chars().count();
    if max_chars <= sep_len + 64 {
        return head_chars_safe(s, max_chars);
    }
    let usable = max_chars - sep_len;
    let head_budget = (usable * 55) / 100;
    let tail_budget = usable - head_budget;
    let head = head_chars_safe(s, head_budget);
    let tail = tail_chars_safe(s, tail_budget);
    format!("{head}{SEP}{tail}")
}

fn build_spill_preview(
    content: &str,
    spill_path: &Path,
    head_chars: usize,
    tail_chars: usize,
    is_binary: bool,
    structural_hint: &str,
) -> String {
    let bytes = content.len();
    let lines = content.lines().count();
    let total_chars = content.chars().count();
    let disp = spill_path.to_string_lossy().replace('\\', "/");
    let tag_hint = if structural_hint.is_empty() {
        "L1 offloaded".to_owned()
    } else {
        format!("L1 offloaded, {structural_hint}")
    };
    let unified_tag = format_unified_spill_tag(&disp, bytes, lines, &tag_hint);
    if is_binary {
        return format!(
            "{unified_tag}\n[L1 offloaded {bytes} bytes / {lines} lines to '{}']\n[binary output omitted from inline preview; inspect '{}' with binary/hex tools instead of raw text dump]",
            spill_path.display(),
            spill_path.display(),
        );
    }
    if total_chars <= head_chars.saturating_add(tail_chars) {
        return format!(
            "{unified_tag}\n[L1 offloaded {bytes} bytes / {lines} lines to '{}']\nUse read tool on '{}' to inspect full output.\n\n{}",
            spill_path.display(),
            spill_path.display(),
            content
        );
    }
    let head = head_chars_safe(content, head_chars);
    let tail = tail_chars_safe(content, tail_chars);
    let omitted = total_chars.saturating_sub(head_chars.saturating_add(tail_chars));
    format!(
        "{unified_tag}\n[L1 offloaded {bytes} bytes / {lines} lines to '{}']\nUse read tool on '{}' to inspect full output.\n\n--- HEAD ({head_chars} chars) ---\n{head}\n\n... [{omitted} chars omitted; full output at '{}'] ...\n\n--- TAIL ({tail_chars} chars) ---\n{tail}",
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

        if self
            .live_l1_skip_tools
            .read()
            .is_ok_and(|skip| skip.contains(&call.name))
        {
            return Ok(out);
        }

        let byte_len = out.content.len();
        let line_count = out.content.lines().count();
        let has_long_line = self.config.l1_max_line_bytes > 0
            && out
                .content
                .lines()
                .any(|l| l.len() > self.config.l1_max_line_bytes);
        let is_binary = contains_binary_garbage(&out.content);
        let self_bounded = out
            .metadata
            .get("self_bounded")
            .and_then(serde_json::Value::as_bool)
            == Some(true);

        // Clean, non-minified, non-binary output from a self-bounded file-window reader (`read`)
        // within `SELF_BOUNDED_PASSTHROUGH_MAX_BYTES` does not need redundant duplication into
        // `.qioqio/spill/` because the source file is already on disk and paginated.
        let self_bounded_cap = if self.config.l1_spill_threshold_bytes >= 16_384 {
            self.config
                .l1_spill_threshold_bytes
                .max(SELF_BOUNDED_PASSTHROUGH_MAX_BYTES)
        } else {
            self.config.l1_spill_threshold_bytes
        };
        if self_bounded
            && !has_long_line
            && !is_binary
            && line_count <= self.config.l1_spill_threshold_lines
            && byte_len <= self_bounded_cap
        {
            return Ok(out);
        }

        if byte_len <= self.config.l1_spill_threshold_bytes
            && line_count <= self.config.l1_spill_threshold_lines
            && !has_long_line
            && !is_binary
        {
            return Ok(out);
        }

        let primary_root = match &self.config.spill_dir {
            Some(dir) => dir.clone(),
            None => tool_ctx
                .work_dir
                .join(".qioqio/spill")
                .join(sanitize_filename_segment(ctx.session_id.as_str())),
        };
        let seq = self.spill_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let call_seg = sanitize_filename_segment(call.call_id.as_str());
        let tool_seg = sanitize_filename_segment(&call.name);
        let file_name = format!("{seq:04}_{call_seg}_{tool_seg}.txt");
        let redactor = self.redactor.read().ok().and_then(|g| g.clone());
        let spill_text: std::borrow::Cow<'_, str> = match redactor {
            Some(r) => std::borrow::Cow::Owned(r.redact_str_sync(&out.content)),
            None => std::borrow::Cow::Borrowed(&out.content),
        };
        let (spill_root, spill_path) = if tokio::fs::create_dir_all(&primary_root).await.is_ok()
            && tokio::fs::write(primary_root.join(&file_name), spill_text.as_bytes())
                .await
                .is_ok()
        {
            let p = primary_root.join(&file_name);
            (primary_root, p)
        } else {
            let fallback_root = std::env::temp_dir()
                .join("qioqio-spills")
                .join(sanitize_filename_segment(ctx.session_id.as_str()));
            tokio::fs::create_dir_all(&fallback_root).await?;
            let p = fallback_root.join(&file_name);
            tokio::fs::write(&p, spill_text.as_bytes()).await?;
            (fallback_root, p)
        };
        let _ = enforce_spills_dir_quota(&spill_root, DEFAULT_SESSION_SPILLS_QUOTA_BYTES);
        let _ = enforce_local_storage_quota(
            &ctx.workspace_root.join(".qioqio"),
            Some(ctx.session_id.as_str()),
            &StorageQuotaConfig::default(),
        );

        let mut hints: Vec<&'static str> = Vec::new();
        if is_binary {
            hints.push("binary");
        }
        if has_long_line {
            hints.push("minified/long-line");
        }
        let structural_hint = hints.join(", ");
        if let Some(reg) = &self.spill_registry {
            let physical_hint = if structural_hint.is_empty() {
                "L1 spill".to_owned()
            } else {
                format!("L1 spill, {structural_hint}")
            };
            reg.register(SpillRecord {
                tool_call_id: call.call_id.as_str().to_owned(),
                tool_name: call.name.clone(),
                path: spill_path.clone(),
                byte_len: byte_len as u64,
                line_count,
                physical_hint,
            });
        }
        let preview = build_spill_preview(
            &out.content,
            &spill_path,
            self.config.l1_preview_head_chars,
            self.config.l1_preview_tail_chars,
            is_binary,
            &structural_hint,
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
            if msg.plugin_context_source().is_some() {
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

        // Sticky top-level goal: in `ExplicitOnly` mode (interactive multi-turn default), only
        // explicit `/goal` pins are elevated to a global anchor so completed Turn 1 requests are
        // never re-asserted as immutable commands. Single-mission benchmark profiles opt into
        // `StickyFirstPrompt` to preserve Turn 1 verbatim across marathon runs.
        let sticky_goal = sticky_goal::resolve_sticky_goal_with_mode(
            ctx,
            compact_ctx,
            self.config.goal_anchor_mode,
        )
        .await;
        let header = sticky_goal::render_sticky_header(
            sticky_goal.as_deref(),
            &compact_ctx.pinned_constraints,
        );

        let mut anchor_blocks = Vec::new();
        let mut has_primary_blackboard_anchor = false;
        for provider in &self.digest_anchor_providers {
            if let Ok(Some(anchor)) = provider.render_digest_anchor(ctx).await
                && !anchor.trim().is_empty()
            {
                if matches!(
                    provider.provider_id(),
                    "m04_state_blackboard" | "m14_frontier_ledger"
                ) {
                    has_primary_blackboard_anchor = true;
                }
                anchor_blocks.push(anchor);
            }
        }
        if !has_primary_blackboard_anchor
            && let Some(bb_snap) = digest::render_blackboard_snapshot(ctx.blackboard.as_ref()).await
            && !bb_snap.trim().is_empty()
        {
            let bounded_bb = if anchor_blocks.is_empty() {
                bb_snap
            } else {
                crate::state_bridge::clip_digest_anchor(
                    &bb_snap,
                    crate::state_bridge::MAX_DIGEST_ANCHOR_CHARS,
                )
            };
            anchor_blocks.insert(0, bounded_bb);
        }
        let authoritative_body = (!anchor_blocks.is_empty()).then(|| anchor_blocks.join("\n\n"));
        let authoritative_section = authoritative_body.as_deref().map(|body| {
            digest::render_authoritative_state_block_with_mission(
                sticky_goal.as_deref(),
                body,
                digest::MAX_AUTHORITATIVE_STATE_CHARS,
            )
        });

        let raw_summary = digest::build_compaction_digest_without_bb_section(
            &compact_ctx.messages,
            compact_ctx.pinned_constraints.len(),
            sticky_goal.as_deref(),
            ctx.blackboard.as_ref(),
            self.spill_registry.as_deref(),
        )
        .await;

        let pinned_prefix = match authoritative_section {
            Some(auth) => format!("{header}\n{auth}"),
            None => header,
        };
        let budget_chars = self
            .config
            .max_summary_chars
            .min(compact_ctx.target_token_budget.saturating_mul(4))
            .max(128);
        let body_budget = budget_chars
            .saturating_sub(pinned_prefix.chars().count())
            .max(128);

        let compactor_opt = if self.config.compaction_strategy == CompactionStrategy::HybridLlm
            && compact_ctx.allow_semantic_llm
        {
            self.semantic_compactor
                .read()
                .ok()
                .and_then(|guard| guard.clone())
        } else {
            None
        };

        let body = if let Some(compactor) = compactor_opt {
            let reference = format!("{pinned_prefix}\n{raw_summary}");
            match semantic::synthesize_semantic_handoff(
                &compactor,
                &compact_ctx.messages,
                &reference,
                self.spill_registry.as_deref(),
            )
            .await
            {
                semantic::SemanticHandoffOutcome::Synthesized(handoff) => {
                    let semantic_block = format!(
                        "[Compaction Mode: hybrid_llm ({})]\n\
                         [Semantic Handoff (Summarized Prior History — Do Not Re-Execute Completed Work)]\n\
                         {handoff}",
                        compactor.model()
                    );
                    let remaining_for_ledger = body_budget
                        .saturating_sub(semantic_block.chars().count())
                        .max(128);
                    let bounded_ledger =
                        clip_digest_preserving_tail(&raw_summary, remaining_for_ledger);
                    format!(
                        "{semantic_block}\n\n[Deterministic Working-Memory Ledger]\n{bounded_ledger}"
                    )
                }
                semantic::SemanticHandoffOutcome::Fallback(reason) => {
                    let bounded = clip_digest_preserving_tail(&raw_summary, body_budget);
                    format!("[Compaction Mode: deterministic_fallback ({reason})]\n{bounded}")
                }
            }
        } else {
            let mode_tag = if !compact_ctx.allow_semantic_llm {
                "deterministic_overflow"
            } else {
                "deterministic"
            };
            let bounded = clip_digest_preserving_tail(&raw_summary, body_budget);
            format!("[Compaction Mode: {mode_tag}]\n{bounded}")
        };

        compact_ctx.compacted_summary = Some(format!("{pinned_prefix}\n{body}"));
        if let Some(counter) = &self.compaction_counter {
            counter.record_compaction();
        }

        Ok(HookDecision::Continue)
    }
}

pub struct TreeRollbackHelper;

fn push_rebuilt_message_from_payload(payload: &EventPayload, rebuilt: &mut Vec<ChatMessage>) {
    match payload {
        EventPayload::UserInput { content, .. } => {
            rebuilt.push(ChatMessage::user(content.clone()));
        }
        EventPayload::SteeringInject { content, source } => {
            if qioqio_core::is_plugin_context_source(source) {
                rebuilt.push(ChatMessage::persisted_plugin_context(
                    source.clone(),
                    content.clone(),
                ));
            } else {
                rebuilt.push(ChatMessage::user(content.clone()));
            }
        }
        EventPayload::ModelResponse {
            content,
            reasoning_content,
            tool_calls,
            opaque_state,
            ..
        } => {
            let mut clean_content = content.clone();
            let mut clean_calls = tool_calls.clone();
            qioqio_core::sanitize_assistant_truncation_contamination(
                &mut clean_content,
                &mut clean_calls,
            );
            let mut msg = if clean_calls.is_empty() {
                ChatMessage::assistant(clean_content)
            } else {
                ChatMessage::assistant_tool_calls(clean_content, clean_calls)
            };
            msg.reasoning_content = reasoning_content.clone();
            msg.opaque_state = opaque_state.clone();
            rebuilt.push(msg);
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
                    rebuilt.push(ChatMessage::system(
                        qioqio_core::format_compaction_summary_message(summary),
                    ));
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
