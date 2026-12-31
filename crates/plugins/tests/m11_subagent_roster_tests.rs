use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{
    AgentCapabilities, AgentExecutor, AgentId, AgentRunOutcome, AgentTask, BlackboardStore,
    BudgetLimits, CoreResult, DefaultSessionState, EventEnvelope, EventLog, EventPayload,
    ExecOutput, ExecRequest, ExecutionContext, ExecutorKind, ExecutorRegistry, FinishReason,
    InMemoryBlackboardStore, InMemoryEventLog, LlmProvider, LlmRequest, LlmResponse,
    RunTermination, SandboxHandle, SandboxKind, SandboxProvider, SandboxSpec, SessionId,
    SessionState, TaskId, TokenUsage, Tool, ToolCallId, ToolCallSpec, ToolContext, ToolRegistry,
};
use qioqio_llm::RateLimitTracker;
use qioqio_plugins::{
    AcpSubagentDelegate, DeliverableStatus, DevilsAdvocateVerifier, FalsificationChallenge,
    FalsificationReport, FalsificationTarget, MultiAgentOrchestratorConfig,
    MultiAgentOrchestratorPlugin, NativeSubagentRuntime, OrchestratorRuntimeOptions, ReviewVerdict,
    RosterExecutionRequest, TeamRosterPreset, VerifierCommand,
};
use qioqio_tools::{SpawnSubagentTool, SubagentOutcome, SubagentRequest, register_atomic_tools};
use serde_json::json;
use tempfile::TempDir;
use tokio::task::JoinSet;

struct ScriptedSubagentLlm {
    seen_requests: Arc<Mutex<Vec<LlmRequest>>>,
    mode: &'static str,
}

#[async_trait]
impl LlmProvider for ScriptedSubagentLlm {
    fn provider_id(&self) -> &str {
        "scripted-subagent-llm"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        let idx = {
            let mut g = self.seen_requests.lock().unwrap();
            g.push(request.clone());
            g.len()
        };
        let usage = TokenUsage { input_tokens: 10, output_tokens: 5, ..Default::default() };
        match self.mode {
            "static_tries_write" if idx == 1 => Ok(LlmResponse {
                model: request.model,
                content: "attempting write".to_owned(),
                reasoning_content: None,
                tool_calls: vec![ToolCallSpec::new(
                    ToolCallId::from_string("w1"),
                    "write",
                    json!({"path": "foo.txt", "content": "x"}),
                )],
                usage,
                finish_reason: FinishReason::ToolCalls,
                opaque_state: None,
            }),
            "static_tries_write" => Ok(LlmResponse {
                model: request.model,
                content: "Checked src/lib.rs:42 cleanly.".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage,
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            }),
            "never_stops" => Ok(LlmResponse {
                model: request.model,
                content: "still working".to_owned(),
                reasoning_content: None,
                tool_calls: vec![ToolCallSpec::new(
                    ToolCallId::from_string(format!("r-{idx}")),
                    "read",
                    json!({"path": "missing.txt"}),
                )],
                usage,
                finish_reason: FinishReason::ToolCalls,
                opaque_state: None,
            }),
            "sleep_slow" => {
                tokio::time::sleep(Duration::from_secs(3)).await;
                Ok(LlmResponse {
                    model: request.model,
                    content: "done".to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage,
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                })
            }
            _ => Ok(LlmResponse {
                model: request.model,
                content: "Verified issue at src/main.rs:12.".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage,
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            }),
        }
    }
}

struct MockAcpDelegate {
    seen: Arc<Mutex<Vec<(String, SubagentRequest)>>>,
}

#[async_trait]
impl AcpSubagentDelegate for MockAcpDelegate {
    async fn spawn_acp(
        &self,
        adapter_name: &str,
        _ctx: &ToolContext,
        req: SubagentRequest,
    ) -> CoreResult<SubagentOutcome> {
        self.seen.lock().unwrap().push((adapter_name.to_owned(), req));
        Ok(SubagentOutcome {
            summary: format!("ACP '{adapter_name}' completed src/acp.rs:7"),
            evidence_event_ids: vec!["ev-acp-1".to_owned()],
            file_line_refs: vec!["src/acp.rs:7".to_owned()],
            used_steps: 2,
            used_tokens: 40,
            serialized_due_to_429: false,
            aborted: false,
            subagent_id: None,
            effective_model_tier: None,
            frontier_slot_busy: false,
            branch_group_id: None,
        })
    }
}

fn make_exec_ctx(dir: &Path, bb: Arc<dyn BlackboardStore>) -> ExecutionContext {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    ExecutionContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("orch"),
        workspace_root: dir.to_path_buf(),
        work_dir: dir.to_path_buf(),
        session,
        event_log: log,
        blackboard: bb,
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: None,
    }
}

#[tokio::test]
async fn m11_spawn_subagent_context_isolation_strategy_caps_timeout_and_acp() {
    let dir = TempDir::new().unwrap();
    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    let reg_arc = Arc::new(StdRwLock::new(reg));

    let seen_reqs = Arc::new(Mutex::new(Vec::new()));
    let llm = Arc::new(ScriptedSubagentLlm {
        seen_requests: Arc::clone(&seen_reqs),
        mode: "ok_with_citation",
    });

    let parent_log = Arc::new(InMemoryEventLog::new());
    parent_log
        .append(EventEnvelope::new(
            None,
            AgentId::from_string("parent"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "TOP_SECRET_PARENT_HISTORY_DO_NOT_LEAK".to_owned(),
                metadata: BTreeMap::new(),
            },
        ))
        .await
        .unwrap();
    let parent_session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        parent_log,
        BudgetLimits { max_steps: 50, max_tokens: 1_000, max_wall_secs: 600 },
        Vec::new(),
    ));
    parent_session
        .record_usage(&TokenUsage { input_tokens: 200, output_tokens: 0, ..Default::default() })
        .await
        .unwrap();

    let acp_seen = Arc::new(Mutex::new(Vec::new()));
    let acp_delegate = Arc::new(MockAcpDelegate { seen: Arc::clone(&acp_seen) });

    let plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_runtime_options(
        OrchestratorRuntimeOptions::default()
            .with_native_runtime(NativeSubagentRuntime::new(llm, Arc::clone(&reg_arc)))
            .with_acp_delegate(acp_delegate)
            .with_parent_session(parent_session),
    );

    let spawn_tool = SpawnSubagentTool::new(plugin.subagent_delegate());
    let mut tctx = ToolContext::new(
        SessionId::new(),
        AgentId::from_string("parent"),
        dir.path().to_path_buf(),
    );

    // 1. StaticSearch masks tools, isolates parent history, extracts citations
    let out = spawn_tool
        .execute(
            json!({
                "task": "Inspect src/main.rs",
                "executor": "native",
                "strategy": "static_search",
                "max_steps": 12,
                "token_budget_pct": 25
            }),
            &tctx,
        )
        .await
        .unwrap();
    let outcome: SubagentOutcome = serde_json::from_str(&out.content).unwrap();
    assert!(outcome.file_line_refs.contains(&"src/main.rs:12".to_owned()));
    assert!(!outcome.aborted);

    // 1b. Soft-block wrap_tool_call blocks `write` under StaticSearch without crashing the subagent
    let seen_write_reqs = Arc::new(Mutex::new(Vec::new()));
    let write_block_plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_native_runtime(NativeSubagentRuntime::new(
        Arc::new(ScriptedSubagentLlm {
            seen_requests: Arc::clone(&seen_write_reqs),
            mode: "static_tries_write",
        }),
        Arc::clone(&reg_arc),
    ));
    let blocked_out = SpawnSubagentTool::new(write_block_plugin.subagent_delegate())
        .execute(
            json!({"task": "Try write", "executor": "native", "strategy": "static_search"}),
            &tctx,
        )
        .await
        .expect("StaticSearch write block should return soft error and allow subagent recovery");
    assert!(!blocked_out.is_error, "expected subagent recovery: {blocked_out:?}");
    assert!(!tctx.work_dir.join("foo.txt").exists(), "blocked write must never create foo.txt");
    {
        let reqs = seen_write_reqs.lock().unwrap();
        assert!(
            reqs.iter()
                .skip(1)
                .any(|r| r.messages.iter().any(|m| m.content.contains("forbids tool 'write'"))),
            "expected soft scope error fed back to subagent: {reqs:?}"
        );
    }

    {
        let captured = seen_reqs.lock().unwrap();
        assert!(!captured.is_empty());
        let first = &captured[0];
        assert!(
            first
                .messages
                .iter()
                .all(|m| !m.content.contains("TOP_SECRET_PARENT_HISTORY_DO_NOT_LEAK"))
        );
        let mask = first.visible_tool_mask.as_ref().unwrap();
        assert!(mask.contains("read") && mask.contains("audited_rg"));
        assert!(!mask.contains("write") && !mask.contains("bash_pty") && !mask.contains("spawn_subagent"));
    }

    // 2. token_budget_pct > 25 rejected; read_only rejects compile_exec
    assert!(
        spawn_tool
            .execute(json!({"task": "Too many tokens", "token_budget_pct": 50}), &tctx)
            .await
            .is_err()
    );
    tctx.read_only = true;
    assert!(
        spawn_tool
            .execute(json!({"task": "Compile", "strategy": "compile_exec"}), &tctx)
            .await
            .is_err()
    );
    tctx.read_only = false;

    // 3. acp:* delegation routes through AcpSubagentDelegate
    let acp_out = spawn_tool
        .execute(
            json!({"task": "Analyze with pi", "executor": "acp:pi-acp", "strategy": "static_search"}),
            &tctx,
        )
        .await
        .unwrap();
    let acp_parsed: SubagentOutcome = serde_json::from_str(&acp_out.content).unwrap();
    assert!(acp_parsed.summary.contains("pi-acp"));
    assert_eq!(acp_seen.lock().unwrap().len(), 1);

    // 4. Hard step cap enforcement
    let never_plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_native_runtime(NativeSubagentRuntime::new(
        Arc::new(ScriptedSubagentLlm {
            seen_requests: Arc::new(Mutex::new(Vec::new())),
            mode: "never_stops",
        }),
        Arc::clone(&reg_arc),
    ));
    let capped_out = SpawnSubagentTool::new(never_plugin.subagent_delegate())
        .execute(json!({"task": "Loop bounded", "max_steps": 3, "token_budget_pct": 10}), &tctx)
        .await
        .unwrap();
    let capped_parsed: SubagentOutcome = serde_json::from_str(&capped_out.content).unwrap();
    assert!(capped_parsed.aborted);
    assert!(capped_parsed.used_steps <= 3);

    // 5. Hypothesis timeout aborts cleanly
    let slow_plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        None,
    )
    .with_runtime_options(
        OrchestratorRuntimeOptions::default()
            .with_default_hypothesis_timeout_secs(1)
            .with_native_runtime(NativeSubagentRuntime::new(
                Arc::new(ScriptedSubagentLlm {
                    seen_requests: Arc::new(Mutex::new(Vec::new())),
                    mode: "sleep_slow",
                }),
                reg_arc,
            )),
    );
    let slow_out = SpawnSubagentTool::new(slow_plugin.subagent_delegate())
        .execute(json!({"task": "Slow hypothesis"}), &tctx)
        .await
        .unwrap();
    let slow_parsed: SubagentOutcome = serde_json::from_str(&slow_out.content).unwrap();
    assert!(slow_parsed.aborted);
    assert!(slow_parsed.summary.contains("timed out"));
}

struct ConcurrencyMeasuringExecutor {
    id: String,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    delay_ms: u64,
}

#[async_trait]
impl AgentExecutor for ConcurrencyMeasuringExecutor {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> ExecutorKind {
        ExecutorKind::Native
    }
    fn capabilities(&self) -> &AgentCapabilities {
        static CAPS: std::sync::OnceLock<AgentCapabilities> = std::sync::OnceLock::new();
        CAPS.get_or_init(|| AgentCapabilities {
            executor_kind: ExecutorKind::Native,
            supports_mcp: true,
            supports_streaming: true,
            supports_blackboard: true,
            supports_cancel: true,
            declared_tools: vec![],
            supported_roles: vec!["worker".to_owned()],
        })
    }
    async fn execute(&self, task: AgentTask, ctx: &ExecutionContext) -> CoreResult<AgentRunOutcome> {
        let cur = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(cur, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        Ok(AgentRunOutcome {
            task_id: task.task_id,
            agent_id: ctx.agent_id.clone(),
            executor_kind: ExecutorKind::Native,
            final_output: "ok".to_owned(),
            steps: 1,
            usage: TokenUsage::default(),
            head_event_id: None,
            verified: true,
            termination: RunTermination::Completed,
        })
    }
    async fn cancel(&self, _task_id: &TaskId) -> CoreResult<()> {
        Ok(())
    }
}

#[tokio::test]
async fn m11_429_rate_limit_tracker_serializes_concurrent_subagents_to_1() {
    let dir = TempDir::new().unwrap();
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let reg = Arc::new(ExecutorRegistry::new());
    reg.register(Arc::new(ConcurrencyMeasuringExecutor {
        id: "native-1".to_owned(),
        active,
        peak: Arc::clone(&peak),
        delay_ms: 40,
    }))
    .unwrap();

    let tracker = Arc::new(RateLimitTracker::new());
    tracker.observe_429();
    assert!(tracker.is_rate_limited(1));

    let plugin = MultiAgentOrchestratorPlugin::new(MultiAgentOrchestratorConfig::default(), reg, None)
        .with_rate_limit_tracker(Arc::clone(&tracker));

    let delegate = plugin.subagent_delegate();
    let mut set = JoinSet::new();
    for i in 0..4 {
        let del = Arc::clone(&delegate);
        let path = dir.path().to_path_buf();
        set.spawn(async move {
            let tctx = ToolContext::new(SessionId::new(), AgentId::from_string("p"), path);
            del.spawn(
                &tctx,
                SubagentRequest {
                    task: format!("worker {i}"),
                    executor: "native".to_owned(),
                    strategy: qioqio_tools::SubagentStrategy::StaticSearch,
                    max_steps: Some(4),
                    max_tokens: None,
                    token_budget_pct: Some(10),
                    compaction_max_tokens: None,
                    target_files: Vec::new(),
                    roster_role: Some("worker".to_owned()),
                    context_notes: None,
                    work_dir: None,
                    max_wall_secs: None,
                    env: Default::default(),
                    model_tier: None,
                    resume_subagent_id: None,
                    branch_group_id: None,
                    cancel_siblings_on_success: false,
                    isolation: Default::default(),
                },
            )
            .await
            .unwrap()
        });
    }

    let mut outcomes = Vec::new();
    while let Some(res) = set.join_next().await {
        outcomes.push(res.unwrap());
    }
    assert_eq!(outcomes.len(), 4);
    assert!(outcomes.iter().all(|o| o.serialized_due_to_429));
    assert_eq!(peak.load(Ordering::SeqCst), 1, "429 must enforce concurrency == 1");
}

struct MockWorktreeSandbox {
    provisioned: Arc<AtomicUsize>,
    torn_down: Arc<AtomicUsize>,
}

#[async_trait]
impl SandboxProvider for MockWorktreeSandbox {
    fn kind(&self) -> SandboxKind {
        SandboxKind::GitWorktree
    }
    async fn provision(&self, spec: &SandboxSpec) -> CoreResult<SandboxHandle> {
        let idx = self.provisioned.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(SandboxHandle {
            id: format!("wt-{idx}"),
            kind: spec.kind,
            workspace_root: spec.workspace_root.clone(),
            work_dir: spec.workspace_root.join(format!("wt_{idx}")),
            branch: Some(format!("wt-branch-{idx}")),
            container_id: None,
            writable_paths: spec.writable_paths.clone(),
            denied_paths: spec.denied_paths.clone(),
            network_allowed: false,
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
        self.torn_down.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct RosterMockExecutor {
    id: String,
    caps: AgentCapabilities,
    output: String,
    sleep_ms: u64,
}

impl RosterMockExecutor {
    fn new(id: &str, roles: &[&str], output: &str, sleep_ms: u64) -> Self {
        Self {
            id: id.to_owned(),
            caps: AgentCapabilities {
                executor_kind: ExecutorKind::Native,
                supports_mcp: true,
                supports_streaming: true,
                supports_blackboard: true,
                supports_cancel: true,
                declared_tools: Vec::new(),
                supported_roles: roles.iter().map(|s| (*s).to_owned()).collect(),
            },
            output: output.to_owned(),
            sleep_ms,
        }
    }
}

#[async_trait]
impl AgentExecutor for RosterMockExecutor {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> ExecutorKind {
        ExecutorKind::Native
    }
    fn capabilities(&self) -> &AgentCapabilities {
        &self.caps
    }
    async fn execute(&self, task: AgentTask, ctx: &ExecutionContext) -> CoreResult<AgentRunOutcome> {
        if self.sleep_ms > 0 {
            let mut rx = ctx.cancel_rx.clone();
            tokio::select! {
                biased;
                _ = async {
                    if let Some(ref mut r) = rx {
                        if *r.borrow() { return; }
                        let _ = r.changed().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    return Ok(AgentRunOutcome {
                        task_id: task.task_id,
                        agent_id: ctx.agent_id.clone(),
                        executor_kind: ExecutorKind::Native,
                        final_output: "cancelled".to_owned(),
                        steps: 0,
                        usage: TokenUsage::default(),
                        head_event_id: None,
                        verified: false,
                        termination: RunTermination::Cancelled,
                    });
                }
                _ = tokio::time::sleep(Duration::from_millis(self.sleep_ms)) => {}
            }
        }
        Ok(AgentRunOutcome {
            task_id: task.task_id,
            agent_id: ctx.agent_id.clone(),
            executor_kind: ExecutorKind::Native,
            final_output: self.output.clone(),
            steps: 1,
            usage: TokenUsage { input_tokens: 15, output_tokens: 10, ..Default::default() },
            head_event_id: None,
            verified: true,
            termination: RunTermination::Completed,
        })
    }
    async fn cancel(&self, _task_id: &TaskId) -> CoreResult<()> {
        Ok(())
    }
}

struct MockDevilsAdvocate;

#[async_trait]
impl DevilsAdvocateVerifier for MockDevilsAdvocate {
    async fn challenge_findings(
        &self,
        targets: &[FalsificationTarget],
        _work_dir: &Path,
    ) -> CoreResult<FalsificationReport> {
        let mut challenges = Vec::with_capacity(targets.len());
        let (mut survived, mut falsified) = (0usize, 0usize);
        for t in targets {
            let is_fp = t.claim.contains("FALSE_POSITIVE");
            if is_fp { falsified += 1; } else { survived += 1; }
            challenges.push(FalsificationChallenge {
                finding_id: t.finding_id.clone(),
                falsified: is_fp,
                confidence: 0.95,
                counter_evidence: if is_fp { "guarded by owner check" } else { "reproduced" }.to_owned(),
                missing_preconditions: Vec::new(),
                verdict: if is_fp { ReviewVerdict::RequestChanges } else { ReviewVerdict::Approve },
            });
        }
        Ok(FalsificationReport { challenges, survived_count: survived, falsified_count: falsified })
    }
}

#[tokio::test]
async fn m11_three_rosters_dev_squad_audit_wolfpack_and_ctf_strike_short_circuit() {
    let dir = TempDir::new().unwrap();
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let ctx = make_exec_ctx(dir.path(), Arc::clone(&bb));

    // 1. DevSquad with GitWorktree SandboxProvider
    let provisioned = Arc::new(AtomicUsize::new(0));
    let torn_down = Arc::new(AtomicUsize::new(0));
    let sb = Arc::new(MockWorktreeSandbox {
        provisioned: Arc::clone(&provisioned),
        torn_down: Arc::clone(&torn_down),
    });
    let dev_reg = Arc::new(ExecutorRegistry::new());
    dev_reg.register(Arc::new(RosterMockExecutor::new("planner", &["planner"], "Plan", 0))).unwrap();
    dev_reg.register(Arc::new(RosterMockExecutor::new("builder", &["worker"], "Built", 0))).unwrap();
    dev_reg.register(Arc::new(RosterMockExecutor::new("reviewer", &["reviewer"], "LGTM", 0))).unwrap();

    let dev_plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        dev_reg,
        Some(Arc::clone(&bb)),
    )
    .with_runtime_options(OrchestratorRuntimeOptions::default().with_sandbox_provider(sb));

    let dev_res = dev_plugin
        .run_roster(
            RosterExecutionRequest {
                preset: TeamRosterPreset::DevSquad,
                goal: "Build feature X".to_owned(),
                target_files: vec!["src/a.rs".to_owned(), "src/b.rs".to_owned()],
                subtasks: Vec::new(),
                hypothesis_timeout_secs: None,
                ctf_verifier_command: None,
            },
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(dev_res.preset, TeamRosterPreset::DevSquad);
    assert_eq!(provisioned.load(Ordering::SeqCst), 2);
    assert_eq!(torn_down.load(Ordering::SeqCst), 2);
    assert!(dev_res.final_summary.contains("LGTM"));

    // 2. AuditWolfpack with Lead + dual Hunters + Devil's Advocate
    let audit_reg = Arc::new(ExecutorRegistry::new());
    audit_reg.register(Arc::new(RosterMockExecutor::new("lead", &["planner"], "Scope Vault.sol", 0))).unwrap();
    audit_reg
        .register(Arc::new(RosterMockExecutor::new(
            "hunter",
            &["hunter"],
            &json!({
                "findings": [
                    {"id": "F-FP", "title": "Admin leak", "claim": "FALSE_POSITIVE missing modifier"},
                    {"id": "F-REAL", "title": "Rounding drain", "claim": "Real precision loss at Vault.sol:88"}
                ]
            })
            .to_string(),
            0,
        )))
        .unwrap();

    let audit_plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        audit_reg,
        Some(Arc::clone(&bb)),
    )
    .with_devils_advocate(Arc::new(MockDevilsAdvocate));

    let audit_res = audit_plugin
        .run_roster(
            RosterExecutionRequest {
                preset: TeamRosterPreset::AuditWolfpack,
                goal: "Audit Vault.sol".to_owned(),
                target_files: vec!["Vault.sol".to_owned()],
                subtasks: Vec::new(),
                hypothesis_timeout_secs: None,
                ctf_verifier_command: None,
            },
            &ctx,
        )
        .await
        .unwrap();
    let rep = audit_res.falsification_report.unwrap();
    assert!(rep.falsified_count >= 1 && rep.survived_count >= 1);
    assert!(audit_res.surviving_findings.iter().all(|f| !f.contains("FALSE_POSITIVE")));
    assert!(audit_res.surviving_findings.iter().any(|f| f.contains("Rounding drain")));

    // 3. CtfStrike: Exploiter captures FLAG -> M07 verifies -> CancellationToken short-circuits 5s Recon
    let ctf_reg = Arc::new(ExecutorRegistry::new());
    ctf_reg.register(Arc::new(RosterMockExecutor::new("slow-recon", &["recon"], "scanning", 5_000))).unwrap();
    ctf_reg
        .register(Arc::new(RosterMockExecutor::new(
            "fast-exploiter",
            &["worker"],
            "Captured FLAG{ctf_m07_verified_777}",
            10,
        )))
        .unwrap();

    let ctf_plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        ctf_reg,
        Some(Arc::clone(&bb)),
    );

    let started = Instant::now();
    let ctf_res = ctf_plugin
        .run_roster(
            RosterExecutionRequest {
                preset: TeamRosterPreset::CtfStrike,
                goal: "Capture flag".to_owned(),
                target_files: Vec::new(),
                subtasks: Vec::new(),
                hypothesis_timeout_secs: None,
                ctf_verifier_command: Some(VerifierCommand::new(
                    "flag_replay",
                    "echo",
                    vec!["FLAG{ctf_m07_verified_777}".to_owned()],
                )),
            },
            &ctx,
        )
        .await
        .unwrap();
    let elapsed = started.elapsed();

    assert!(ctf_res.short_circuited);
    let deliv = ctf_res.verified_deliverable.unwrap();
    assert_eq!(deliv.status, DeliverableStatus::Verified);
    assert_eq!(deliv.value, "FLAG{ctf_m07_verified_777}");
    assert!(elapsed < Duration::from_secs(2), "short-circuit took {elapsed:?}");
}
