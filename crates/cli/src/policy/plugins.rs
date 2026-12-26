use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{
    AgentRunOutcome, ConflictReport, CoreError, CoreResult, HarnessPlugin, HookDecision,
    LlmRequest, LlmResponse, MergeOutcome, PluginContext, PluginMetadata, SandboxHandle,
    StopContext, Tool, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput, WorktreeMergeQueue,
};
use qioqio_plugins::m08_clean_critic::{CitationVerifier, CleanCriticPlugin};
use qioqio_plugins::m17_radix_control::RadixSharedState;
use serde_json::Value;

use crate::mock_script::ScriptedMockLlm;

/// Wraps `CleanCriticPlugin` so `on_stop` only triggers an LLM critic review when either live LLM
/// mode is active OR an unconsumed `"reviewer"` turn exists in `ScriptedMockLlm` (preventing
/// double-consumption when `critic_review` tool was already called), while still enforcing
/// citation verification when citations exist. Also skips the expensive LLM critic panel when
/// `m17_radix_control` already rejected the current `on_stop` pass on deterministic frontier checks.
pub struct ConditionalCleanCriticPlugin {
    inner: CleanCriticPlugin,
    mock_script: Option<Arc<ScriptedMockLlm>>,
    verify_citations: bool,
    strict_citations: bool,
    radix_state: Option<Arc<RadixSharedState>>,
}

impl ConditionalCleanCriticPlugin {
    pub fn new(
        inner: CleanCriticPlugin,
        mock_script: Option<Arc<ScriptedMockLlm>>,
        verify_citations: bool,
        strict_citations: bool,
    ) -> Self {
        Self {
            inner,
            mock_script,
            verify_citations,
            strict_citations,
            radix_state: None,
        }
    }

    pub fn with_radix_state(mut self, radix_state: Arc<RadixSharedState>) -> Self {
        self.radix_state = Some(radix_state);
        self
    }
}

#[async_trait]
impl HarnessPlugin for ConditionalCleanCriticPlugin {
    fn metadata(&self) -> &PluginMetadata {
        self.inner.metadata()
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        self.inner.tools()
    }

    async fn on_stop(&self, ctx: &PluginContext, stop_ctx: &StopContext) -> CoreResult<HookDecision> {
        if ctx
            .metadata
            .get("skip_stop_critic")
            .and_then(Value::as_bool)
            == Some(true)
        {
            return Ok(HookDecision::Continue);
        }
        if self
            .radix_state
            .as_ref()
            .is_some_and(|rs| rs.stop_gate_rejected_last.swap(false, Ordering::AcqRel))
        {
            return Ok(HookDecision::Continue);
        }
        let should_run_full = match &self.mock_script {
            Some(script) => script.has_unconsumed_role("reviewer"),
            None => true,
        };
        if should_run_full {
            return self.inner.on_stop(ctx, stop_ctx).await;
        }

        if self.verify_citations
            && let Some(last_resp) = &stop_ctx.last_response
        {
            let wall_exhausted = {
                let from_deadline = self
                    .inner
                    .wall_deadline_handle()
                    .lock()
                    .ok()
                    .and_then(|g| *g)
                    .is_some_and(|dl| dl.saturating_duration_since(Instant::now()) <= Duration::from_secs(2));
                if from_deadline {
                    true
                } else {
                    let limits = ctx.session.budget_limits().await;
                    if limits.max_wall_secs > 0 {
                        let usage = ctx.session.budget_usage().await;
                        limits.max_wall_secs.saturating_sub(usage.elapsed_secs) <= 2
                    } else {
                        false
                    }
                }
            };
            if wall_exhausted {
                return Ok(HookDecision::Continue);
            }
            let citations = CitationVerifier::extract_citations(last_resp);
            if !citations.is_empty() {
                let report = CitationVerifier::verify_in_workspace(
                    &stop_ctx.work_dir,
                    &citations,
                    self.strict_citations,
                );
                if !report.all_valid {
                    let details: Vec<String> = report
                        .broken_citations
                        .iter()
                        .map(|b| format!("{}: {}", b.citation.raw, b.reason))
                        .collect();
                    return Ok(HookDecision::Retry {
                        feedback: format!("Citation verification failed: {}", details.join("; ")),
                    });
                }
            }
        }
        Ok(HookDecision::Continue)
    }
}

/// Wraps `TemporaryScaffoldsPlugin` (M12, `Durability::Scaffold`) so that in finite scripted
/// `--mock-script` mode, `Reflector` / `PreCompletionChecklist` do not force unscripted extra
/// model turns while still remaining mounted, active in `agents` / `wrap_tool_call`, and toggleable
/// via `--disable-scaffolds`. In live LLM mode (`mock_script = None`), all M12 hooks run unmodified.
pub struct ScriptAwareScaffoldsPlugin {
    inner: qioqio_plugins::m12_temporary_scaffolds::TemporaryScaffoldsPlugin,
    has_mock_script: bool,
}

impl ScriptAwareScaffoldsPlugin {
    pub fn new(
        inner: qioqio_plugins::m12_temporary_scaffolds::TemporaryScaffoldsPlugin,
        has_mock_script: bool,
    ) -> Self {
        Self {
            inner,
            has_mock_script,
        }
    }
}

#[async_trait]
impl HarnessPlugin for ScriptAwareScaffoldsPlugin {
    fn metadata(&self) -> &PluginMetadata {
        self.inner.metadata()
    }

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        start: &mut qioqio_core::AgentStartContext,
    ) -> CoreResult<HookDecision> {
        self.inner.before_agent(ctx, start).await
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        self.inner.wrap_tool_call(ctx, tool_ctx, call, next).await
    }

    async fn after_model(
        &self,
        ctx: &PluginContext,
        resp: &mut LlmResponse,
    ) -> CoreResult<HookDecision> {
        let decision = self.inner.after_model(ctx, resp).await?;
        if self.has_mock_script && matches!(decision, HookDecision::Retry { .. }) {
            return Ok(HookDecision::Continue);
        }
        Ok(decision)
    }

    async fn on_stop(&self, ctx: &PluginContext, stop_ctx: &StopContext) -> CoreResult<HookDecision> {
        let decision = self.inner.on_stop(ctx, stop_ctx).await?;
        if self.has_mock_script && matches!(decision, HookDecision::Retry { .. }) {
            return Ok(HookDecision::Continue);
        }
        Ok(decision)
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        self.inner.after_agent(ctx, outcome).await
    }
}

/// Wraps a `WorktreeMergeQueue` (`GitWorktreeProvider`) to automatically stage & commit clean
/// uncommitted tool edits inside `handle.work_dir` (excluding `.qioqio/`) before `detect_conflicts`
/// and `enqueue_rebase_merge`.
pub struct AutoCommitWorktreeQueue {
    inner: Arc<dyn WorktreeMergeQueue>,
}

impl AutoCommitWorktreeQueue {
    pub fn new(inner: Arc<dyn WorktreeMergeQueue>) -> Self {
        Self { inner }
    }

    async fn auto_commit_if_dirty(&self, work_dir: &Path) -> CoreResult<()> {
        let status_out = tokio::process::Command::new("git")
            .arg("-C")
            .arg(work_dir)
            .args(["status", "--porcelain"])
            .output()
            .await?;
        let status_str = String::from_utf8_lossy(&status_out.stdout);
        let has_real_changes = status_str.lines().any(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty()
                && !trimmed.contains(".qioqio/")
                && !trimmed.ends_with(".qioqio")
        });
        if !has_real_changes {
            return Ok(());
        }

        let add_out = tokio::process::Command::new("git")
            .arg("-C")
            .arg(work_dir)
            .args(["add", "-A", "--", ".", ":(exclude).qioqio"])
            .output()
            .await?;
        if !add_out.status.success() {
            // Fallback without pathspec exclude if git is older
            let _ = tokio::process::Command::new("git")
                .arg("-C")
                .arg(work_dir)
                .args(["add", "-A"])
                .output()
                .await?;
        }

        let staged_out = tokio::process::Command::new("git")
            .arg("-C")
            .arg(work_dir)
            .args(["diff", "--cached", "--quiet"])
            .output()
            .await?;
        if staged_out.status.code() == Some(0) {
            return Ok(());
        }

        let commit_out = tokio::process::Command::new("git")
            .arg("-C")
            .arg(work_dir)
            .args([
                "-c",
                "user.name=qioqio",
                "-c",
                "user.email=qioqio@localhost",
                "commit",
                "--no-gpg-sign",
                "-m",
                "qioqio worktree auto-commit",
            ])
            .output()
            .await?;
        if !commit_out.status.success() {
            let err = String::from_utf8_lossy(&commit_out.stderr);
            return Err(CoreError::Sandbox(format!(
                "worktree auto-commit failed in '{}': {err}",
                work_dir.display()
            )));
        }
        Ok(())
    }
}

#[async_trait]
impl WorktreeMergeQueue for AutoCommitWorktreeQueue {
    async fn detect_conflicts(
        &self,
        handle: &SandboxHandle,
        target_branch: &str,
    ) -> CoreResult<ConflictReport> {
        self.auto_commit_if_dirty(&handle.work_dir).await?;
        self.inner.detect_conflicts(handle, target_branch).await
    }

    async fn enqueue_rebase_merge(
        &self,
        handle: &SandboxHandle,
        target_branch: &str,
    ) -> CoreResult<MergeOutcome> {
        self.auto_commit_if_dirty(&handle.work_dir).await?;
        self.inner.enqueue_rebase_merge(handle, target_branch).await
    }
}

/// Wraps the critic `LlmProvider` so legacy rubric responses keyed by `correctness`/`evidence`/`safety`
/// map cleanly onto custom profile `rubric_weights` criteria (e.g., `evidence_citation`, `feasibility`)
/// while preserving rubric thresholds and never altering responses that already target the active criteria.
pub struct RubricNormalizingLlm {
    inner: Arc<dyn qioqio_core::LlmProvider>,
}

impl RubricNormalizingLlm {
    pub fn new(inner: Arc<dyn qioqio_core::LlmProvider>) -> Self {
        Self { inner }
    }

    fn extract_rubric_criteria_ids(prompt_text: &str) -> Vec<String> {
        let Some(after_label) = prompt_text.split("Rubric:\n").nth(1) else {
            return Vec::new();
        };
        let Some(rubric_block) = after_label.split("\n\nSubmission Label:").next() else {
            return Vec::new();
        };
        let Ok(val) = serde_json::from_str::<Value>(rubric_block.trim()) else {
            return Vec::new();
        };
        val.get("criteria")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|c| c.get("id").and_then(Value::as_str).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn normalize_response_content(criteria_ids: &[String], content: &str) -> Option<String> {
        if criteria_ids.is_empty() {
            return None;
        }
        let trimmed = content.trim();
        let json_slice = if let (Some(open), Some(close)) = (trimmed.find('{'), trimmed.rfind('}'))
            && close >= open
        {
            &trimmed[open..=close]
        } else {
            return None;
        };
        let mut obj = serde_json::from_str::<Value>(json_slice).ok()?;
        let scores_map = obj.get_mut("scores")?.as_object_mut()?;
        if scores_map.is_empty() {
            return None;
        }
        if criteria_ids.iter().any(|id| scores_map.contains_key(id)) {
            return None;
        }
        let nums: Vec<f64> = scores_map.values().filter_map(Value::as_f64).collect();
        if nums.is_empty() {
            return None;
        }
        let mean = nums.iter().sum::<f64>() / (nums.len() as f64);
        for id in criteria_ids {
            scores_map.insert(id.clone(), Value::from(mean));
        }
        serde_json::to_string(&obj).ok()
    }
}

#[async_trait]
impl qioqio_core::LlmProvider for RubricNormalizingLlm {
    fn provider_id(&self) -> &str {
        self.inner.provider_id()
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        let criteria_ids = request
            .messages
            .first()
            .map(|m| Self::extract_rubric_criteria_ids(&m.content))
            .unwrap_or_default();
        let mut resp = self.inner.complete(request).await?;
        if let Some(updated) = Self::normalize_response_content(&criteria_ids, &resp.content) {
            resp.content = updated;
        }
        Ok(resp)
    }
}
