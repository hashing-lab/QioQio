use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentRunOutcome, AgentStartContext, AgentTask, ChatMessage, CoreResult,
    DefaultSessionState, EventEnvelope, EventId, EventLog, EventPayload,
    ExecutionContext, ExecutorKind, FinishReason, HarnessEngine, HarnessPlugin, HookDecision,
    InMemoryBlackboardStore, InMemoryEventLog, LlmProvider, LlmRequest, LlmResponse,
    ModelHookContext, PluginContext, PluginManager, Role, RunTermination, SandboxHandle,
    SandboxKind, SandboxProvider, SandboxSpec, SessionId, SessionState, TokenUsage, ToolCallId,
    ToolCallSpec, ToolContext, ToolOutput, ToolRegistry,
};
use qioqio_llm::PrefixStabilityGuard;
use qioqio_plugins::m06_sandbox_isolation::SandboxIsolationConfig;
use qioqio_profiles::BlackboardBackend;
use qioqio_sandbox::{GitWorktreeProvider, LocalSandboxConfig, OsNetworkMode};
use qioqio_tools::ToolScheduler;
use serde_json::json;

use crate::interactive::history::{
    InteractiveHistoryPlugin, PersistentSandboxPlugin, resolve_event_id, resolve_resume_paths,
    sanitize_unpaired_tool_calls, validate_event_log_integrity,
};
use crate::interactive::slash::{SLASH_COMMANDS, SlashCommand, parse_slash_command};
use crate::policy::AutoCommitWorktreeQueue;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_m2_hist_{prefix}_{}_{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct RecordingLlm {
    requests: Arc<Mutex<Vec<LlmRequest>>>,
    replies: Mutex<VecDeque<String>>,
}

#[async_trait]
impl LlmProvider for RecordingLlm {
    fn provider_id(&self) -> &str {
        "recording-llm"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        self.requests.lock().expect("lock reqs").push(request.clone());
        let reply = self
            .replies
            .lock()
            .expect("lock replies")
            .pop_front()
            .unwrap_or_else(|| "ok".to_owned());
        Ok(LlmResponse {
            model: request.model,
            content: reply,
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage {
                input_tokens: 100,
                output_tokens: 10,
                cached_tokens: 50,
                cache_creation_tokens: 0,
                reasoning_tokens: 0,
            },
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        })
    }
}

#[tokio::test]
async fn interactive_history_plugin_preserves_prefix_hash_and_cross_turn_duplicates() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let llm: Arc<dyn LlmProvider> = Arc::new(PrefixStabilityGuard::new(Arc::new(RecordingLlm {
        requests: Arc::clone(&requests),
        replies: Mutex::new(VecDeque::from(vec![
            "pong-1".to_owned(),
            "pong-2".to_owned(),
        ])),
    })));

    let pm = Arc::new(PluginManager::new(1));
    let mut reg = ToolRegistry::new();
    let history_plugin = Arc::new(InteractiveHistoryPlugin::new(Vec::new()));
    pm.mount(
        Arc::clone(&history_plugin) as Arc<dyn HarnessPlugin>,
        &mut reg,
    )
    .expect("mount history plugin");
    let reg = Arc::new(std::sync::RwLock::new(reg));

    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        Arc::clone(&log),
        Default::default(),
        Vec::new(),
    ));
    let engine = HarnessEngine::new(
        llm,
        Arc::clone(&pm),
        Arc::clone(&reg),
        Arc::new(ToolScheduler::new()),
    );
    let ctx = ExecutionContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("worker"),
        workspace_root: PathBuf::from("."),
        work_dir: PathBuf::from("."),
        session: Arc::clone(&session),
        event_log: Arc::clone(&log),
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: Some(Arc::clone(&pm)),
        tool_registry: Some(reg),
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: None,
    };

    let task1 = AgentTask {
        task_id: Default::default(),
        prompt: "ping".to_owned(),
        role: "worker".to_owned(),
        static_system_prefix: "STATIC-PREFIX".to_owned(),
        model: "mock-model".to_owned(),
        budget: Default::default(),
        metadata: BTreeMap::new(),
    };
    let out1 = engine.run(task1, &ctx).await.expect("turn 1 ok");
    assert_eq!(out1.final_output, "pong-1");

    *history_plugin.history_handle().write().await = vec![
        ChatMessage::user("ping"),
        ChatMessage::assistant("pong-1"),
    ];

    let task2 = AgentTask {
        task_id: Default::default(),
        prompt: "ping".to_owned(),
        role: "worker".to_owned(),
        static_system_prefix: "STATIC-PREFIX".to_owned(),
        model: "mock-model".to_owned(),
        budget: Default::default(),
        metadata: BTreeMap::new(),
    };
    let out2 = engine.run(task2, &ctx).await.expect("turn 2 ok");
    assert_eq!(out2.final_output, "pong-2");

    let recorded = requests.lock().expect("lock requests");
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].prefix_hash(), recorded[1].prefix_hash());
    let turn2_msgs: Vec<(&Role, &str)> = recorded[1]
        .messages
        .iter()
        .map(|m| (&m.role, m.content.as_str()))
        .collect();
    assert_eq!(
        turn2_msgs,
        vec![
            (&Role::User, "ping"),
            (&Role::Assistant, "pong-1"),
            (&Role::User, "ping"),
        ]
    );
}

#[tokio::test]
async fn interactive_history_plugin_splices_after_system_and_skips_after_compaction() {
    let plugin = InteractiveHistoryPlugin::new(vec![
        ChatMessage::user("old user"),
        ChatMessage::assistant("old assistant"),
    ]);
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        Arc::clone(&log),
        Default::default(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("worker"),
        executor_kind: ExecutorKind::Native,
        workspace_root: PathBuf::from("."),
        work_dir: PathBuf::from("."),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let mut start = AgentStartContext {
        static_system_prefix: "sys".to_owned(),
        work_dir: PathBuf::from("."),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    plugin.before_agent(&pctx, &mut start).await.expect("before_agent");

    let mut msgs = vec![
        ChatMessage::system("[Role Instructions (worker)]"),
        ChatMessage::user("new user"),
    ];
    let mut mask = None;
    let mut mctx = ModelHookContext {
        step: 0,
        static_system_prefix: "sys",
        messages: &mut msgs,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "worker",
    };
    plugin.before_model(&pctx, &mut mctx).await.expect("before_model");
    assert_eq!(msgs[0].role, Role::System);
    assert_eq!(msgs[1].content, "old user");
    assert_eq!(msgs[2].content, "old assistant");
    assert_eq!(msgs[3].content, "new user");

    let mut compacted = vec![
        ChatMessage::system("Compaction summary:\nkept summary"),
        ChatMessage::user("new user"),
    ];
    let mut mctx2 = ModelHookContext {
        step: 1,
        static_system_prefix: "sys",
        messages: &mut compacted,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "worker",
    };
    plugin.before_model(&pctx, &mut mctx2).await.expect("skip compacted");
    assert_eq!(compacted.len(), 2);
}

struct CountingSandboxProvider {
    work_dir: PathBuf,
    provisions: AtomicUsize,
    teardowns: AtomicUsize,
}

#[async_trait]
impl SandboxProvider for CountingSandboxProvider {
    fn kind(&self) -> SandboxKind {
        SandboxKind::Local
    }

    async fn provision(&self, _spec: &SandboxSpec) -> CoreResult<SandboxHandle> {
        let n = self.provisions.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(SandboxHandle {
            id: format!("mock-sb-{n}"),
            kind: SandboxKind::Local,
            workspace_root: self.work_dir.clone(),
            work_dir: self.work_dir.clone(),
            branch: None,
            container_id: None,
            writable_paths: vec![self.work_dir.clone()],
            denied_paths: Vec::new(),
            network_allowed: false,
            metadata: BTreeMap::new(),
        })
    }

    async fn exec(
        &self,
        _handle: &SandboxHandle,
        _req: qioqio_core::ExecRequest,
    ) -> CoreResult<qioqio_core::ExecOutput> {
        unreachable!("not used")
    }

    async fn teardown(&self, _handle: &SandboxHandle) -> CoreResult<()> {
        self.teardowns.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn persistent_sandbox_plugin_provisions_once_and_tears_down_once() {
    let dir = TempDirGuard::new("sb");
    let provider = Arc::new(CountingSandboxProvider {
        work_dir: dir.path().to_path_buf(),
        provisions: AtomicUsize::new(0),
        teardowns: AtomicUsize::new(0),
    });
    let cfg = SandboxIsolationConfig {
        kind: SandboxKind::Local,
        writable_paths: vec![dir.path().to_path_buf()],
        ..SandboxIsolationConfig::default()
    };
    let plugin = PersistentSandboxPlugin::new(
        cfg,
        Some(Arc::clone(&provider) as Arc<dyn SandboxProvider>),
        None,
    );

    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let sid = SessionId::new();
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log),
        Default::default(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: sid.clone(),
        agent_id: AgentId::from_string("worker"),
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: Some(Arc::clone(&provider) as Arc<dyn SandboxProvider>),
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };

    for turn in 0..2 {
        let mut start = AgentStartContext {
            static_system_prefix: "sys".to_owned(),
            work_dir: dir.path().to_path_buf(),
            sandbox_handle: None,
            env: BTreeMap::from([("PATH".to_owned(), "/bin".to_owned()), ("SECRET".to_owned(), "x".to_owned())]),
            metadata: BTreeMap::new(),
        };
        let dec = plugin.before_agent(&pctx, &mut start).await.expect("before_agent");
        assert!(matches!(dec, HookDecision::Continue));
        assert_eq!(start.sandbox_handle.as_ref().expect("handle").id, "mock-sb-1");
        assert!(!start.env.contains_key("SECRET"));
        assert_eq!(provider.provisions.load(Ordering::SeqCst), 1);

        let mut outcome = AgentRunOutcome {
            task_id: Default::default(),
            agent_id: AgentId::from_string("worker"),
            executor_kind: ExecutorKind::Native,
            final_output: format!("turn-{turn}"),
            steps: 1,
            usage: TokenUsage::default(),
            head_event_id: None,
            verified: true,
            termination: RunTermination::Completed,
        };
        plugin.after_agent(&pctx, &mut outcome).await.expect("after_agent");
        assert_eq!(provider.teardowns.load(Ordering::SeqCst), 0);
    }

    let tctx = ToolContext::new(sid.clone(), AgentId::from_string("worker"), dir.path().to_path_buf())
        .with_sandbox_handle(plugin.current_handle(&sid).await.expect("cached handle"));
    let _ = plugin
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::from_string("c1"), "read", json!({"path": "ok.txt"})),
            qioqio_core::ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("hi")) })),
        )
        .await
        .expect("wrap_tool_call ok");

    plugin.teardown_session(true).await.expect("teardown 1");
    assert_eq!(provider.teardowns.load(Ordering::SeqCst), 1);
    plugin.teardown_session(true).await.expect("teardown 2 idempotent");
    assert_eq!(provider.teardowns.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn persistent_sandbox_plugin_git_worktree_merges_only_on_shutdown() {
    let dir = TempDirGuard::new("wt");
    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(dir.path())
            .args(args)
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    };
    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.email", "test@example.com"]);
    run_git(&["config", "user.name", "Test"]);
    std::fs::write(dir.path().join("README.md"), "init\n").expect("write readme");
    run_git(&["add", "README.md"]);
    run_git(&["commit", "-m", "initial"]);

    let wt = Arc::new(GitWorktreeProvider::new().with_sandbox_config(LocalSandboxConfig {
        fail_closed: true,
        network_mode: OsNetworkMode::Offline,
        force_unsupported_for_test: false,
        deny_write_only: false,
    }));
    let mq: Arc<dyn qioqio_core::WorktreeMergeQueue> =
        Arc::new(AutoCommitWorktreeQueue::new(Arc::clone(&wt) as Arc<dyn qioqio_core::WorktreeMergeQueue>));
    let cfg = SandboxIsolationConfig {
        kind: SandboxKind::GitWorktree,
        writable_paths: vec![dir.path().to_path_buf()],
        target_branch: "main".to_owned(),
        auto_merge_on_success: true,
        teardown_on_exit: false,
        teardown_on_drop: true,
        ..SandboxIsolationConfig::default()
    };
    let plugin = PersistentSandboxPlugin::new(cfg, Some(wt), Some(mq));

    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let sid = SessionId::new();
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log),
        Default::default(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: sid.clone(),
        agent_id: AgentId::from_string("worker"),
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };

    let mut start1 = AgentStartContext {
        static_system_prefix: "sys".to_owned(),
        work_dir: dir.path().to_path_buf(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    plugin.before_agent(&pctx, &mut start1).await.expect("wt turn 1");
    let wt_dir = start1.work_dir.clone();
    assert_ne!(wt_dir, dir.path());
    std::fs::write(wt_dir.join("turn1.txt"), "hello\n").expect("write turn1");

    let mut out1 = AgentRunOutcome {
        task_id: Default::default(),
        agent_id: AgentId::from_string("worker"),
        executor_kind: ExecutorKind::Native,
        final_output: "done".to_owned(),
        steps: 1,
        usage: TokenUsage::default(),
        head_event_id: None,
        verified: true,
        termination: RunTermination::Completed,
    };
    plugin.after_agent(&pctx, &mut out1).await.expect("after turn 1");
    assert!(wt_dir.exists(), "worktree must survive after turn 1");
    assert!(!dir.path().join("turn1.txt").exists(), "must not merge before shutdown");

    let mut start2 = AgentStartContext {
        static_system_prefix: "sys".to_owned(),
        work_dir: dir.path().to_path_buf(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    plugin.before_agent(&pctx, &mut start2).await.expect("wt turn 2");
    assert_eq!(start2.work_dir, wt_dir);
    std::fs::write(wt_dir.join("turn2.txt"), "world\n").expect("write turn2");
    plugin.after_agent(&pctx, &mut out1).await.expect("after turn 2");

    plugin.teardown_session(true).await.expect("teardown merges and cleans up");
    assert!(dir.path().join("turn1.txt").exists());
    assert!(dir.path().join("turn2.txt").exists());
    assert!(!wt_dir.exists(), "worktree must be torn down on shutdown");
}

#[tokio::test]
async fn resume_and_tree_edge_cases_fail_closed_and_sanitize_unpaired_calls() {
    let dir = TempDirGuard::new("resume");
    let missing = dir.path().join("nope");
    assert!(resolve_resume_paths(&missing, None, BlackboardBackend::JsonlGit).is_err());

    let empty_dir = dir.path().join("empty_sess");
    std::fs::create_dir_all(&empty_dir).expect("mkdir");
    assert!(resolve_resume_paths(&empty_dir, None, BlackboardBackend::JsonlGit).is_err());

    let log_path = empty_dir.join("events.jsonl");
    let bad_ev = EventEnvelope::new(
        Some(EventId::from_string("missing-parent-id")),
        AgentId::from_string("worker"),
        ExecutorKind::Native,
        EventPayload::UserInput {
            content: "hi".to_owned(),
            metadata: BTreeMap::new(),
        },
    );
    std::fs::write(
        &log_path,
        format!("{}\n", serde_json::to_string(&bad_ev).expect("json")),
    )
    .expect("write bad jsonl");
    let opened = qioqio_core::JsonlTreeEventLog::open(&log_path).expect("open");
    assert!(validate_event_log_integrity(&opened, &log_path).await.is_err());

    let ev_a = EventEnvelope {
        id: EventId::from_string("evt_alpha_1111"),
        parent_id: None,
        timestamp: bad_ev.timestamp,
        agent_id: AgentId::from_string("worker"),
        executor_kind: ExecutorKind::Native,
        payload: EventPayload::UserInput {
            content: "a".to_owned(),
            metadata: BTreeMap::new(),
        },
    };
    let ev_b = EventEnvelope {
        id: EventId::from_string("evt_alpha_2222"),
        parent_id: Some(ev_a.id.clone()),
        ..ev_a.clone()
    };
    let events = vec![ev_a.clone(), ev_b];
    assert!(resolve_event_id(&events, "evt_alpha").is_err());
    assert!(resolve_event_id(&events, "evt").is_err());
    assert_eq!(resolve_event_id(&events, "evt_alpha_1").expect("unique"), ev_a.id);

    let mut msgs = vec![
        ChatMessage::user("run tools"),
        ChatMessage::assistant_tool_calls(
            String::new(),
            vec![
                ToolCallSpec::new(ToolCallId::from_string("c1"), "read", json!({})),
                ToolCallSpec::new(ToolCallId::from_string("c2"), "bash_pty", json!({})),
            ],
        ),
        ChatMessage::tool_result(ToolCallId::from_string("c1"), "read", "ok"),
        ChatMessage::user("next turn"),
    ];
    sanitize_unpaired_tool_calls(&mut msgs);
    assert_eq!(msgs.len(), 5);
    assert_eq!(msgs[3].role, Role::Tool);
    assert_eq!(msgs[3].tool_call_id.as_ref().map(ToolCallId::as_str), Some("c2"));
    assert_eq!(msgs[3].content, "[Cancelled by user]");
}

#[test]
fn slash_parser_and_specs_cover_all_commands() {
    assert!(SLASH_COMMANDS.iter().any(|s| s.name == "/stats"));
    assert!(SLASH_COMMANDS.iter().any(|s| s.name == "/tree rollback"));
    assert!(SLASH_COMMANDS.iter().any(|s| s.name == "/bb read"));
    assert_eq!(parse_slash_command("hello world"), Ok(None));
    assert_eq!(parse_slash_command("/help"), Ok(Some(SlashCommand::Help)));
    assert_eq!(parse_slash_command("/stats"), Ok(Some(SlashCommand::Stats)));
    assert_eq!(parse_slash_command("/tree"), Ok(Some(SlashCommand::Tree)));
    assert_eq!(
        parse_slash_command("/tree rollback abc1234"),
        Ok(Some(SlashCommand::TreeRollback("abc1234".to_owned())))
    );
    assert_eq!(parse_slash_command("/bb"), Ok(Some(SlashCommand::BbList)));
    assert_eq!(
        parse_slash_command("/bb read planner/plan"),
        Ok(Some(SlashCommand::BbRead("planner/plan".to_owned())))
    );
    assert_eq!(parse_slash_command("/compact"), Ok(Some(SlashCommand::Compact(None))));
    assert_eq!(parse_slash_command("/clear"), Ok(Some(SlashCommand::Clear)));
    assert_eq!(parse_slash_command("/mouse"), Ok(Some(SlashCommand::MouseToggle)));
    assert_eq!(parse_slash_command("/exit"), Ok(Some(SlashCommand::Quit)));
    assert_eq!(parse_slash_command("/quit"), Ok(Some(SlashCommand::Quit)));
    assert!(parse_slash_command("/tree rollback").is_err());
    assert!(parse_slash_command("/bb read").is_err());
    assert!(parse_slash_command("/unknown").is_err());
}
