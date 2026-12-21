use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{
    AgentCapabilities, AgentExecutor, AgentId, AgentRunOutcome, AgentStartContext, AgentTask,
    BlackboardStore, BudgetLimits, ChatMessage, CoreResult, DefaultSessionState, EventEnvelope,
    EventId, EventLog, EventPayload, ExecOutput, ExecRequest, ExecutionContext, ExecutorKind,
    FinishReason, HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog, LlmProvider,
    LlmRequest, LlmResponse, ModelHookContext, PluginContext, RunTermination, SandboxHandle,
    SandboxKind, SandboxProvider, SandboxSpec, SessionId, SessionState, StopContext, TaskId,
    TokenUsage, ToolCallId, ToolCallSpec, ToolContext, ToolOutput,
};
use qioqio_plugins::{
    AcpSubagentDelegate, AttemptWriteRequest, DevilsAdvocateVerifier, EvidenceGrade,
    FalsificationChallenge, FalsificationReport, FalsificationTarget, InputScope,
    OutputCompressorPlugin, ProgressiveSkillsPlugin, ReviewVerdict, SafetyGuardPlugin,
};
use qioqio_core::ToolCallNext;
use qioqio_tools::{MuxSessionManager, SubagentOutcome, SubagentRequest};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

pub fn builtin_skills_root() -> PathBuf {
    repo_root().join("skills")
}

pub fn b64(s: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let b = s.as_bytes();
    let mut out = String::new();
    for chunk in b.chunks(3) {
        let (b0, b1, b2) = (
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        );
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(b2 & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

pub async fn send_proxy_request(proxy_port: u16, raw_req: &str) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", proxy_port))
        .await
        .expect("connect to proxy");
    s.write_all(raw_req.as_bytes()).await.expect("write req");
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out).await;
    String::from_utf8_lossy(&out).into_owned()
}

pub fn split_http_response(resp: &str) -> (&str, &str) {
    resp.split_once("\r\n\r\n").unwrap_or((resp, ""))
}

pub async fn spawn_toggleable_http_server(
    return_502: Arc<AtomicBool>,
) -> (SocketAddr, Arc<AtomicUsize>, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let captured = Arc::new(Mutex::new(Vec::new()));
    let hits_bg = Arc::clone(&hits);
    let captured_bg = Arc::clone(&captured);

    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            hits_bg.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            if let Ok(mut guard) = captured_bg.lock() {
                guard.push(req);
            }
            if return_502.load(Ordering::SeqCst) {
                let _ = s
                    .write_all(
                        b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 3\r\nConnection: close\r\n\r\nBAD",
                    )
                    .await;
            } else {
                let _ = s
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
                    )
                    .await;
            }
        }
    });

    (addr, hits, captured)
}

pub fn base_llm_request(model: &str) -> LlmRequest {
    LlmRequest {
        model: model.to_owned(),
        static_system_prefix: "You are a deterministic test harness.".to_owned(),
        messages: vec![ChatMessage::user("hi")],
        tools: Vec::new(),
        visible_tool_mask: None,
        reasoning_effort: None,
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: None,
    }
}

pub fn llm_stop(content: &str) -> LlmResponse {
    LlmResponse {
        model: "m".to_owned(),
        content: content.to_owned(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    }
}

pub fn llm_tool(call_id: &str, tool_name: &str, arguments: Value) -> LlmResponse {
    LlmResponse {
        model: "m".to_owned(),
        content: tool_name.to_owned(),
        reasoning_content: None,
        tool_calls: vec![ToolCallSpec::new(
            ToolCallId::from_string(call_id),
            tool_name,
            arguments,
        )],
        usage: TokenUsage {
            input_tokens: 10,
            output_tokens: 10,
            ..Default::default()
        },
        finish_reason: FinishReason::ToolCalls,
        opaque_state: None,
    }
}

pub fn make_exec_ctx(ws: &Path, bb: Arc<dyn BlackboardStore>) -> ExecutionContext {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    ExecutionContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("worker"),
        workspace_root: ws.to_path_buf(),
        work_dir: ws.to_path_buf(),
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

pub fn pctx_from_exec(ctx: &ExecutionContext) -> PluginContext {
    PluginContext {
        session_id: ctx.session_id.clone(),
        agent_id: ctx.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: ctx.workspace_root.clone(),
        work_dir: ctx.work_dir.clone(),
        session: ctx.session.clone(),
        event_log: ctx.event_log.clone(),
        blackboard: ctx.blackboard.clone(),
        sandbox: ctx.sandbox.clone(),
        sandbox_handle: ctx.sandbox_handle.clone(),
        metadata: BTreeMap::new(),
    }
}

pub fn make_plugin_ctx(ws: &Path, bb: Arc<dyn BlackboardStore>) -> (PluginContext, ToolContext) {
    let exec = make_exec_ctx(ws, bb);
    let pctx = pctx_from_exec(&exec);
    let tctx = ToolContext::new(exec.session_id, exec.agent_id, ws.to_path_buf());
    (pctx, tctx)
}

pub fn make_agent_task(
    prompt: &str,
    static_prefix: &str,
    metadata: BTreeMap<String, Value>,
) -> AgentTask {
    AgentTask {
        task_id: TaskId::new(),
        prompt: prompt.to_owned(),
        role: "worker".to_owned(),
        static_system_prefix: static_prefix.to_owned(),
        model: "mock".to_owned(),
        budget: BudgetLimits::default(),
        metadata,
    }
}

pub async fn append_bash_verif_event(
    pctx: &PluginContext,
    call_id: &str,
    cmd: &str,
    output: ToolOutput,
) -> EventId {
    let cid = ToolCallId::from_string(call_id);
    let e1 = pctx
        .session
        .append_event(EventEnvelope::new(
            None,
            pctx.agent_id.clone(),
            ExecutorKind::Native,
            EventPayload::ToolCall {
                call_id: cid.clone(),
                tool_name: "bash_pty".to_owned(),
                arguments: json!({"command": cmd}),
            },
        ))
        .await
        .unwrap();
    pctx.session
        .append_event(EventEnvelope::new(
            Some(e1),
            pctx.agent_id.clone(),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: cid,
                tool_name: "bash_pty".to_owned(),
                output,
                duration_ms: 10,
            },
        ))
        .await
        .unwrap()
}

pub fn stop_ctx(work_dir: &Path, last_response: &str, head: Option<EventId>) -> StopContext {
    StopContext {
        stop_retry_count: 0,
        max_stop_retries: 2,
        last_response: Some(last_response.to_owned()),
        last_head_event_id: head,
        work_dir: work_dir.to_path_buf(),
        diagnostics: Vec::new(),
    }
}

pub async fn run_m02_model_messages(
    m02: &ProgressiveSkillsPlugin,
    ws: &Path,
    scenario: Option<&str>,
) -> (PluginContext, ToolContext, Vec<ChatMessage>) {
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let (mut pctx, tctx) = make_plugin_ctx(ws, bb);
    let mut meta = BTreeMap::new();
    if let Some(s) = scenario {
        meta.insert("scenario".to_owned(), json!(s));
        pctx.metadata.insert("scenario".to_owned(), json!(s));
    }
    let mut start = AgentStartContext {
        static_system_prefix: "SYS".to_owned(),
        work_dir: ws.to_path_buf(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: meta,
    };
    m02.before_agent(&pctx, &mut start).await.unwrap();
    let mut msgs = Vec::new();
    let mut mask = None;
    let mut mctx = ModelHookContext {
        step: 0,
        static_system_prefix: &start.static_system_prefix,
        messages: &mut msgs,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "dev",
    };
    m02.before_model(&pctx, &mut mctx).await.unwrap();
    (pctx, tctx, msgs)
}

pub struct ScriptedLlm {
    responses: Mutex<VecDeque<LlmResponse>>,
    recorded: Arc<Mutex<Vec<LlmRequest>>>,
}

impl ScriptedLlm {
    pub fn new(responses: Vec<LlmResponse>) -> Self {
        Self {
            responses: Mutex::new(VecDeque::from(responses)),
            recorded: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn recorded_requests(&self) -> Vec<LlmRequest> {
        self.recorded.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmProvider for ScriptedLlm {
    fn provider_id(&self) -> &str {
        "e2e-scripted-llm"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        self.recorded.lock().unwrap().push(request.clone());
        Ok(self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| llm_stop("done")))
    }
}

pub struct MockAcpDelegate {
    pub seen: Arc<Mutex<Vec<(String, SubagentRequest)>>>,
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

pub struct MockDevilsAdvocate;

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
            if is_fp {
                falsified += 1;
            } else {
                survived += 1;
            }
            challenges.push(FalsificationChallenge {
                finding_id: t.finding_id.clone(),
                falsified: is_fp,
                confidence: 0.95,
                counter_evidence: if is_fp {
                    "guarded by owner check"
                } else {
                    "reproduced"
                }
                .to_owned(),
                missing_preconditions: Vec::new(),
                verdict: if is_fp {
                    ReviewVerdict::RequestChanges
                } else {
                    ReviewVerdict::Approve
                },
            });
        }
        Ok(FalsificationReport {
            challenges,
            survived_count: survived,
            falsified_count: falsified,
        })
    }
}

pub struct MockWorktreeSandbox {
    pub provisioned: Arc<AtomicUsize>,
    pub torn_down: Arc<AtomicUsize>,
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

pub struct RosterMockExec {
    pub id: String,
    pub caps: AgentCapabilities,
    pub output: String,
    pub sleep_ms: u64,
    pub active: Option<Arc<AtomicUsize>>,
    pub peak: Option<Arc<AtomicUsize>>,
}

impl RosterMockExec {
    pub fn new(id: &str, roles: &[&str], output: &str, sleep_ms: u64) -> Self {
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
            active: None,
            peak: None,
        }
    }

    pub fn with_counters(mut self, active: Arc<AtomicUsize>, peak: Arc<AtomicUsize>) -> Self {
        self.active = Some(active);
        self.peak = Some(peak);
        self
    }
}

#[async_trait]
impl AgentExecutor for RosterMockExec {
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
        struct ActiveGuard(Option<Arc<AtomicUsize>>);
        impl Drop for ActiveGuard {
            fn drop(&mut self) {
                if let Some(a) = &self.0 {
                    a.fetch_sub(1, Ordering::SeqCst);
                }
            }
        }
        if let (Some(a), Some(p)) = (&self.active, &self.peak) {
            let cur = a.fetch_add(1, Ordering::SeqCst) + 1;
            p.fetch_max(cur, Ordering::SeqCst);
        }
        let _active_guard = ActiveGuard(self.active.clone());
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
            usage: TokenUsage {
                input_tokens: 15,
                output_tokens: 10,
                ..Default::default()
            },
            head_event_id: None,
            verified: true,
            termination: RunTermination::Completed,
        })
    }
    async fn cancel(&self, _task_id: &TaskId) -> CoreResult<()> {
        Ok(())
    }
}

pub async fn append_tool_pair(
    log: &InMemoryEventLog,
    call_id: &str,
    tool_name: &str,
    command: &str,
    exit_code: Option<i32>,
    is_error: bool,
    timed_out: bool,
) -> String {
    let cid = ToolCallId::from_string(call_id);
    log.append(EventEnvelope::new(
        None,
        AgentId::from_string("a1"),
        ExecutorKind::Native,
        EventPayload::ToolCall {
            call_id: cid.clone(),
            tool_name: tool_name.to_owned(),
            arguments: json!({"command": command}),
        },
    ))
    .await
    .unwrap();

    let mut out = if is_error {
        ToolOutput::err("command failed")
    } else {
        ToolOutput::ok("command output")
    };
    if let Some(code) = exit_code {
        out = out.with_metadata("exit_code", json!(code));
    }
    if timed_out {
        out = out.with_metadata("timed_out", json!(true));
    }

    let eid = log
        .append(EventEnvelope::new(
            None,
            AgentId::from_string("a1"),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: cid,
                tool_name: tool_name.to_owned(),
                output: out,
                duration_ms: 12,
            },
        ))
        .await
        .unwrap();
    eid.to_string()
}

pub async fn wait_for_pane_contains(
    mgr: &MuxSessionManager,
    id: &str,
    needle: &str,
    timeout: Duration,
) -> String {
    let deadline = Instant::now() + timeout;
    loop {
        let pane = mgr.capture_pane(id, Some(200)).await.unwrap();
        if pane.contains(needle) {
            return pane;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for '{needle}' in pane output:\n{pane}");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

pub async fn m10_wrap(
    m10: &SafetyGuardPlugin,
    pctx: &PluginContext,
    tctx: &ToolContext,
    id: &str,
    tool: &str,
    args: Value,
    inner_out: ToolOutput,
) -> CoreResult<ToolOutput> {
    m10.wrap_tool_call(
        pctx,
        tctx,
        ToolCallSpec::new(ToolCallId::from_string(id), tool, args),
        ToolCallNext::new(move |_| {
            let out = inner_out.clone();
            Box::pin(async move { Ok(out) })
        }),
    )
    .await
}

pub async fn m13_wrap(
    m13: &OutputCompressorPlugin,
    pctx: &PluginContext,
    tctx: &ToolContext,
    id: &str,
    cmd: &str,
    inner_out: ToolOutput,
) -> CoreResult<ToolOutput> {
    m13.wrap_tool_call(
        pctx,
        tctx,
        ToolCallSpec::new(ToolCallId::from_string(id), "bash_pty", json!({"command": cmd})),
        ToolCallNext::new(move |_| {
            let out = inner_out.clone();
            Box::pin(async move { Ok(out) })
        }),
    )
    .await
}

pub fn m04_attempt_req(
    target: &str,
    vector: &str,
    items: &[&str],
    scope_label: &str,
    grade: EvidenceGrade,
    ev_id: &str,
    author: AgentId,
) -> AttemptWriteRequest {
    AttemptWriteRequest {
        id: None,
        target: target.to_owned(),
        vector: vector.to_owned(),
        input_scope: InputScope::from_items(items, scope_label),
        requested_grade: grade,
        evidence_event_id: ev_id.to_owned(),
        from_facts: Vec::new(),
        note: None,
        author,
    }
}
