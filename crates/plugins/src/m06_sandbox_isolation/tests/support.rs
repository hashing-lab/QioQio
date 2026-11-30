use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BudgetLimits, ConflictReport, CoreError, CoreResult, DefaultSessionState, ExecOutput,
    ExecRequest, ExecutionContext, FinishReason, InMemoryBlackboardStore, InMemoryEventLog,
    LlmProvider, LlmRequest, LlmResponse, MergeOutcome, SandboxHandle, SandboxKind,
    SandboxProvider, SandboxSpec, SessionId, SessionState, TokenUsage, Tool, ToolCallId,
    ToolCallSpec, ToolContext, ToolOutput, ToolSpec, WorktreeMergeQueue,
};
use serde_json::Value;

pub(super) struct MockSandbox {
    pub(super) kind: SandboxKind,
    pub(super) work_dir: PathBuf,
    pub(super) fail_provision: bool,
    pub(super) provision_calls: AtomicUsize,
    pub(super) teardown_calls: AtomicUsize,
}

#[async_trait]
impl SandboxProvider for MockSandbox {
    fn kind(&self) -> SandboxKind {
        self.kind
    }

    async fn provision(&self, spec: &SandboxSpec) -> CoreResult<SandboxHandle> {
        self.provision_calls.fetch_add(1, Ordering::SeqCst);
        if self.fail_provision {
            return Err(CoreError::Sandbox("provision denied".to_owned()));
        }
        Ok(SandboxHandle {
            id: "sb-mock-1".to_owned(),
            kind: spec.kind,
            workspace_root: spec.workspace_root.clone(),
            work_dir: self.work_dir.clone(),
            branch: Some("agent/work".to_owned()),
            container_id: None,
            writable_paths: spec.writable_paths.clone(),
            denied_paths: spec.denied_paths.clone(),
            network_allowed: spec.network_allowed,
            metadata: BTreeMap::new(),
        })
    }

    async fn exec(&self, _handle: &SandboxHandle, _req: ExecRequest) -> CoreResult<ExecOutput> {
        Ok(ExecOutput {
            exit_code: 0,
            stdout: "ok".to_owned(),
            stderr: String::new(),
            duration_ms: 1,
            timed_out: false,
            truncated: false,
        })
    }

    async fn teardown(&self, _handle: &SandboxHandle) -> CoreResult<()> {
        self.teardown_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

pub(super) struct MockMergeQueue {
    pub(super) has_conflicts: bool,
    pub(super) merge_called: AtomicBool,
}

#[async_trait]
impl WorktreeMergeQueue for MockMergeQueue {
    async fn enqueue_rebase_merge(
        &self,
        handle: &SandboxHandle,
        target_branch: &str,
    ) -> CoreResult<MergeOutcome> {
        self.merge_called.store(true, Ordering::SeqCst);
        Ok(MergeOutcome {
            merged: !self.has_conflicts,
            source_branch: handle.branch.clone().unwrap_or_default(),
            target_branch: target_branch.to_owned(),
            merge_commit: Some("abc123".to_owned()),
            conflict_report: None,
            message: "merged".to_owned(),
        })
    }

    async fn detect_conflicts(
        &self,
        handle: &SandboxHandle,
        target_branch: &str,
    ) -> CoreResult<ConflictReport> {
        Ok(ConflictReport {
            source_branch: handle.branch.clone().unwrap_or_default(),
            target_branch: target_branch.to_owned(),
            conflicting_files: if self.has_conflicts {
                vec![PathBuf::from("src/lib.rs")]
            } else {
                Vec::new()
            },
            has_conflicts: self.has_conflicts,
            details: None,
        })
    }
}

pub(super) struct InspectTool {
    pub(super) observed_work_dir: Mutex<Option<PathBuf>>,
    pub(super) observed_sandbox_id: Mutex<Option<String>>,
}

#[async_trait]
impl Tool for InspectTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("inspect_ctx", "Inspects ToolContext", BTreeMap::new())
    }

    async fn execute(&self, _args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        *self.observed_work_dir.lock().unwrap() = Some(ctx.work_dir.clone());
        *self.observed_sandbox_id.lock().unwrap() =
            ctx.sandbox_handle.as_ref().map(|h| h.id.clone());
        Ok(ToolOutput::ok("ok"))
    }
}

pub(super) struct CallInspectOnceLlm {
    pub(super) step: AtomicUsize,
}

#[async_trait]
impl LlmProvider for CallInspectOnceLlm {
    fn provider_id(&self) -> &str {
        "inspect-llm"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        let n = self.step.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            Ok(LlmResponse {
                model: request.model,
                content: "inspecting".to_owned(),
                reasoning_content: None,
                tool_calls: vec![ToolCallSpec::new(
                    ToolCallId::from_string("c1"),
                    "inspect_ctx",
                    serde_json::json!({}),
                )],
                usage: TokenUsage::default(),
                finish_reason: FinishReason::ToolCalls,
                opaque_state: None,
            })
        } else {
            Ok(LlmResponse {
                model: request.model,
                content: "done".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }
}

pub(super) fn base_exec_ctx(ws: &Path) -> ExecutionContext {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    ExecutionContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("a1"),
        workspace_root: ws.to_path_buf(),
        work_dir: ws.to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: None,
        env: BTreeMap::from([
            ("PATH".to_owned(), "/usr/bin".to_owned()),
            ("SECRET_TOKEN".to_owned(), "leak".to_owned()),
        ]),
        cancel_rx: None,
    }
}
