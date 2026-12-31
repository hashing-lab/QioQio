use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use qioqio_core::{
    AgentCapabilities, AgentExecutor, AgentId, AgentRunOutcome, AgentTask, BlackboardStore,
    BudgetLimits, CoreResult, DefaultSessionState, ExecutionContext, ExecutorKind,
    ExecutorKindTag, ExecutorRegistry, HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog,
    RunTermination, SessionId, SessionState, TaskId, TokenUsage,
};

use super::{
    CapabilityFilterSnapshot, MultiAgentOrchestratorConfig, MultiAgentOrchestratorPlugin,
    OrchestrationRequest, OrchestrationTopology, SubtaskSpec, TeamRosterPreset,
};

struct MockExecutor {
    id: String,
    kind: ExecutorKind,
    caps: AgentCapabilities,
    output: String,
    recorded_prompts: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl AgentExecutor for MockExecutor {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> ExecutorKind {
        self.kind.clone()
    }

    fn capabilities(&self) -> &AgentCapabilities {
        &self.caps
    }

    async fn execute(
        &self,
        task: AgentTask,
        ctx: &ExecutionContext,
    ) -> CoreResult<AgentRunOutcome> {
        self.recorded_prompts
            .lock()
            .unwrap()
            .push(task.prompt.clone());
        Ok(AgentRunOutcome {
            task_id: task.task_id,
            agent_id: ctx.agent_id.clone(),
            executor_kind: self.kind.clone(),
            final_output: self.output.clone(),
            steps: 1,
            usage: TokenUsage {
                input_tokens: 10,
                output_tokens: 5,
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

fn make_exec_ctx(bb: Arc<dyn BlackboardStore>) -> ExecutionContext {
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
        workspace_root: std::path::PathBuf::from("."),
        work_dir: std::path::PathBuf::from("."),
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
async fn m11_adaptive_topology_mixed_pool_swarm_and_capped_debate() {
    let reg = Arc::new(ExecutorRegistry::new());
    let prompts = Arc::new(Mutex::new(Vec::new()));

    reg.register(Arc::new(MockExecutor {
        id: "native-planner".to_owned(),
        kind: ExecutorKind::Native,
        caps: AgentCapabilities {
            executor_kind: ExecutorKind::Native,
            supports_mcp: true,
            supports_streaming: true,
            supports_blackboard: true,
            supports_cancel: true,
            declared_tools: vec![],
            supported_roles: vec![
                "planner".to_owned(),
                "reviewer".to_owned(),
                "dev".to_owned(),
            ],
        },
        output: "APPROVE: architecture sound".to_owned(),
        recorded_prompts: Arc::clone(&prompts),
    }))
    .unwrap();

    reg.register(Arc::new(MockExecutor {
        id: "acp-claude".to_owned(),
        kind: ExecutorKind::Acp {
            adapter: "claude-agent-acp".to_owned(),
        },
        caps: AgentCapabilities {
            executor_kind: ExecutorKind::Acp {
                adapter: "claude-agent-acp".to_owned(),
            },
            supports_mcp: true,
            supports_streaming: true,
            supports_blackboard: true,
            supports_cancel: true,
            declared_tools: vec![],
            supported_roles: vec!["worker".to_owned(), "reviewer".to_owned()],
        },
        output: "APPROVE via acp-claude (claude)".to_owned(),
        recorded_prompts: Arc::clone(&prompts),
    }))
    .unwrap();

    reg.register(Arc::new(MockExecutor {
        id: "cli-codex".to_owned(),
        kind: ExecutorKind::GenericCli {
            command: "codex".to_owned(),
        },
        caps: AgentCapabilities {
            executor_kind: ExecutorKind::GenericCli {
                command: "codex".to_owned(),
            },
            supports_mcp: false,
            supports_streaming: false,
            supports_blackboard: false,
            supports_cancel: false,
            declared_tools: vec![],
            supported_roles: vec!["worker".to_owned(), "reviewer".to_owned()],
        },
        output: "REJECT: missing edge-case validation (codex)".to_owned(),
        recorded_prompts: Arc::clone(&prompts),
    }))
    .unwrap();

    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let plugin = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::clone(&reg),
        Some(Arc::clone(&bb)),
    );
    assert_eq!(plugin.tools().len(), 2);
    let ctx = make_exec_ctx(Arc::clone(&bb));

    let single_req = OrchestrationRequest {
        goal: "Fix typo".to_owned(),
        topology: None,
        subtasks: Vec::new(),
        verifiability: 0.9,
        parallelizability: 0.1,
        write_coupling: 0.8,
        side_effect_risk: 0.1,
        needs_debate: false,
    };
    assert_eq!(
        plugin.select_topology(&single_req),
        OrchestrationTopology::Single
    );
    let single_res = plugin.orchestrate(single_req, &ctx).await.unwrap();
    assert_eq!(single_res.selected_topology, OrchestrationTopology::Single);

    let ow_req = OrchestrationRequest {
        goal: "Implement feature".to_owned(),
        topology: Some(OrchestrationTopology::OrchestratorWorker),
        subtasks: vec![
            SubtaskSpec {
                key: "part_acp".to_owned(),
                prompt: "Write module A".to_owned(),
                role: "worker".to_owned(),
                preferred_kind: Some(ExecutorKindTag::Acp),
                capability_filter: CapabilityFilterSnapshot::default(),
                claim_lease_secs: 60,
            },
            SubtaskSpec {
                key: "part_cli".to_owned(),
                prompt: "Write module B".to_owned(),
                role: "worker".to_owned(),
                preferred_kind: Some(ExecutorKindTag::GenericCli),
                capability_filter: CapabilityFilterSnapshot::default(),
                claim_lease_secs: 60,
            },
        ],
        verifiability: 0.8,
        parallelizability: 0.8,
        write_coupling: 0.3,
        side_effect_risk: 0.2,
        needs_debate: false,
    };
    let ow_res = plugin.orchestrate(ow_req, &ctx).await.unwrap();
    assert_eq!(
        ow_res.selected_topology,
        OrchestrationTopology::OrchestratorWorker
    );
    assert_eq!(ow_res.worker_outcomes.len(), 2);
    assert!(bb.read("finding/part_acp").await.unwrap().is_some());
    assert!(bb.list_intents().await.unwrap().is_empty());

    let swarm_req = OrchestrationRequest {
        goal: "Audit files in parallel".to_owned(),
        topology: None,
        subtasks: Vec::new(),
        verifiability: 0.8,
        parallelizability: 0.9,
        write_coupling: 0.2,
        side_effect_risk: 0.2,
        needs_debate: false,
    };
    let swarm_res = plugin.orchestrate(swarm_req, &ctx).await.unwrap();
    assert_eq!(
        swarm_res.selected_topology,
        OrchestrationTopology::BlackboardSwarm
    );
    assert!(bb.read("swarm/goal").await.unwrap().is_some());

    prompts.lock().unwrap().clear();
    let debate_req = OrchestrationRequest {
        goal: "Choose database migration strategy".to_owned(),
        topology: Some(OrchestrationTopology::GroupDebate { max_rounds: 9 }),
        subtasks: Vec::new(),
        verifiability: 0.2,
        parallelizability: 0.5,
        write_coupling: 0.5,
        side_effect_risk: 0.8,
        needs_debate: true,
    };
    let debate_res = plugin.orchestrate(debate_req, &ctx).await.unwrap();
    assert_eq!(
        debate_res.selected_topology,
        OrchestrationTopology::GroupDebate { max_rounds: 2 }
    );
    assert_eq!(debate_res.rounds_executed, 2);
    assert_eq!(debate_res.minority_dissents.len(), 1);
    assert!(debate_res.minority_dissents[0].contains("REJECT"));
    assert!(bb.read("debate/minority_dissent").await.unwrap().is_some());

    {
        let captured = prompts.lock().unwrap();
        let r2_prompts: Vec<&String> = captured
            .iter()
            .filter(|p| p.contains("Debate Round 2"))
            .collect();
        assert_eq!(r2_prompts.len(), 3);
        for p in r2_prompts {
            assert!(!p.contains("acp-claude"));
            assert!(!p.contains("cli-codex"));
            assert!(!p.contains("claude"));
            assert!(!p.contains("codex"));
            assert!(p.contains("Participant 1"));
            assert!(p.contains("[REDACTED_IDENTITY]"));
        }
    }

    let events = ctx.event_log.all_events().await.unwrap();
    assert!(!events.is_empty());
    let mut seen_parents = std::collections::HashSet::new();
    for ev in &events {
        if let Some(pid) = &ev.parent_id {
            assert!(
                seen_parents.insert(pid.clone()),
                "forked parent_id detected in EventLog: {pid}"
            );
        }
    }
}

#[test]
fn m11_roster_preset_names_and_spawn_subagent_opt_in() {
    assert_eq!(TeamRosterPreset::DevSquad.as_str(), "dev-squad");
    assert_eq!(TeamRosterPreset::AuditWolfpack.as_str(), "audit-wolfpack");
    assert_eq!(TeamRosterPreset::CtfStrike.as_str(), "ctf-strike");
    assert_eq!(
        TeamRosterPreset::from_preset_name("dev-squad"),
        Some(TeamRosterPreset::DevSquad)
    );
    assert_eq!(
        TeamRosterPreset::from_preset_name("audit-wolfpack"),
        Some(TeamRosterPreset::AuditWolfpack)
    );
    assert_eq!(
        TeamRosterPreset::from_preset_name("ctf-strike"),
        Some(TeamRosterPreset::CtfStrike)
    );

    let reg = Arc::new(ExecutorRegistry::new());
    let p_default = MultiAgentOrchestratorPlugin::new(
        MultiAgentOrchestratorConfig::default(),
        Arc::clone(&reg),
        None,
    );
    assert_eq!(p_default.tools().len(), 2);

    let p_opt = MultiAgentOrchestratorPlugin::new(MultiAgentOrchestratorConfig::default(), reg, None)
        .with_spawn_subagent_tool(true);
    let names: Vec<String> = p_opt.tools().into_iter().map(|t| t.spec().name).collect();
    assert_eq!(names.len(), 5);
    assert!(names.contains(&"spawn_subagent".to_owned()));
    assert!(names.contains(&"steer_subagent".to_owned()));
    assert!(names.contains(&"wait_subagent".to_owned()));
}

#[tokio::test]
async fn m11_blackboard_projection_merges_into_ephemeral_user_tail_without_system_mutation() {
    use qioqio_core::{
        BlackboardEntry, BlackboardEntryKind, BlackboardLayer, ChatMessage, ModelHookContext,
        PluginContext, Role,
    };

    let reg = Arc::new(ExecutorRegistry::new());
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    bb.write(BlackboardEntry::new(
        "fact/k1",
        BlackboardLayer::Core,
        BlackboardEntryKind::Fact,
        serde_json::json!({"v": 42}),
        AgentId::from_string("orch"),
    ))
    .await
    .unwrap();

    let cfg = MultiAgentOrchestratorConfig {
        multi_agent_projection: true,
        ..MultiAgentOrchestratorConfig::default()
    };
    let plugin = MultiAgentOrchestratorPlugin::new(cfg, reg, Some(Arc::clone(&bb)));
    let exec_ctx = make_exec_ctx(Arc::clone(&bb));
    let pctx = PluginContext {
        session_id: exec_ctx.session_id,
        agent_id: exec_ctx.agent_id,
        executor_kind: ExecutorKind::Native,
        workspace_root: exec_ctx.workspace_root,
        work_dir: exec_ctx.work_dir,
        session: exec_ctx.session,
        event_log: exec_ctx.event_log,
        blackboard: bb,
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };

    let mut msgs = vec![
        ChatMessage::system("FROZEN_SYS"),
        ChatMessage::user("hello"),
    ];
    let mut mask = None;
    let mut mctx = ModelHookContext {
        step: 1,
        static_system_prefix: "STATIC",
        messages: &mut msgs,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "worker",
    };
    plugin.before_model(&pctx, &mut mctx).await.unwrap();

    assert_eq!(
        msgs.len(),
        3,
        "must append dedicated plugin_context message without mutating system or user messages"
    );
    assert_eq!(msgs[0].role, Role::System);
    assert_eq!(msgs[0].content, "FROZEN_SYS");
    assert_eq!(msgs[1].role, Role::User);
    assert_eq!(msgs[1].content, "hello");
    assert_eq!(
        msgs[2].plugin_context_source(),
        Some("plugin_context:m11_blackboard_projection")
    );
    assert!(msgs[2].content.contains("[Multi-Agent Blackboard Context]"));
    assert!(msgs[2].content.contains("fact/k1"));

    // Calling before_model again with unchanged blackboard state must not duplicate the context.
    let mut mctx2 = ModelHookContext {
        step: 2,
        static_system_prefix: "STATIC",
        messages: &mut msgs,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "worker",
    };
    plugin.before_model(&pctx, &mut mctx2).await.unwrap();
    assert_eq!(msgs.len(), 3, "unchanged blackboard projection must be deduplicated");
}
