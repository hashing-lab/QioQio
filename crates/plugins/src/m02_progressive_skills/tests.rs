use super::*;
use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentTask, BudgetLimits, CoreError, DefaultSessionState, EventLog, ExecutionContext,
    ExecutorKind, FinishReason, HarnessEngine, InMemoryBlackboardStore, InMemoryEventLog,
    LlmProvider, LlmRequest, LlmResponse, PluginManager, Role, SessionId, SessionState,
    TokenUsage, ToolCallId, ToolCallNext, ToolCallSpec, ToolRegistry,
};
use qioqio_llm::PrefixStabilityGuard;
use serde_json::json;
use std::sync::Mutex;
use tempfile::TempDir;

#[cfg(unix)]
#[test]
fn m02_quarantine_excludes_workspace_skill_symlinks() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new().unwrap();
    let workspace = dir.path().join("workspace");
    let builtin = dir.path().join("builtin");
    let external = dir.path().join("external");
    let external_skills = dir.path().join("external-skills");
    for (root, name) in [
        (&builtin, "builtin-skill"),
        (&external, "linked-agent-skill"),
        (&external_skills, "linked-workspace-skills"),
        (&workspace.join(".claude/skills"), "linked-claude-skill"),
    ] {
        std::fs::create_dir_all(root.join(name)).unwrap();
        std::fs::write(
            root.join(name).join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Test skill\n---\nTest body\n"),
        )
        .unwrap();
    }
    std::fs::create_dir_all(workspace.join(".agents")).unwrap();
    symlink(&external, workspace.join(".agents/skills")).unwrap();
    symlink(&external_skills, workspace.join("skills")).unwrap();
    symlink(
        workspace.join(".claude/skills/linked-claude-skill"),
        builtin.join("linked-claude-skill"),
    )
    .unwrap();

    let catalog = rules::discover_skills_with_options(
        &workspace,
        &workspace,
        &ProgressiveSkillsConfig::default(),
        true,
        true,
        &[builtin],
    );
    assert_eq!(catalog.skills.keys().collect::<Vec<_>>(), ["builtin-skill"]);
}

#[test]
fn m02_parse_skill_md_lf_crlf_and_errors() {
    let valid_lf = "---\nname: rust-audit\ndescription: Audit Rust crates\ntags: [rust, security]\nappendices:\n  checklist: references/checklist.md\n---\n\n# Stage 2 Body\nStep 1\n";
    let (fm, body) = parse_skill_md(valid_lf).unwrap();
    assert_eq!(fm.name, "rust-audit");
    assert_eq!(fm.tags, vec!["rust", "security"]);
    assert_eq!(
        fm.appendices.get("checklist"),
        Some(&PathBuf::from("references/checklist.md"))
    );
    assert!(body.starts_with("# Stage 2 Body"));

    let valid_crlf = valid_lf.replace('\n', "\r\n");
    let (fm2, body2) = parse_skill_md(&valid_crlf).unwrap();
    assert_eq!(fm2, fm);
    assert!(body2.starts_with("# Stage 2 Body"));

    let missing_delim = "name: broken\ndescription: no frontmatter\n";
    assert!(parse_skill_md(missing_delim).is_err());

    let bad_yaml = "---\nname: [unclosed\n---\nbody\n";
    assert!(matches!(
        parse_skill_md(bad_yaml),
        Err(crate::error::PluginError::Yaml(_))
    ));
}

struct CaptureLlm {
    requests: Mutex<Vec<LlmRequest>>,
}

#[async_trait]
impl LlmProvider for CaptureLlm {
    fn provider_id(&self) -> &str {
        "capture"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        let step = {
            let mut g = self.requests.lock().unwrap();
            g.push(request.clone());
            g.len()
        };
        if step == 1 {
            Ok(LlmResponse {
                model: request.model,
                content: "loading skill".to_owned(),
                reasoning_content: None,
                tool_calls: vec![ToolCallSpec::new(
                    ToolCallId::from_string("c1"),
                    "skill_load",
                    json!({"name": "demo-skill", "section": "body"}),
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

fn make_ctx(dir: &Path) -> (Arc<InMemoryEventLog>, ExecutionContext) {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let ctx = ExecutionContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("a1"),
        workspace_root: dir.to_path_buf(),
        work_dir: dir.to_path_buf(),
        session,
        event_log: log.clone(),
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: None,
    };
    (log, ctx)
}

#[tokio::test]
async fn m02_coverage_contract_respects_session_stop_budget() {
    use crate::m14_frontier_ledger::matrix::FrontierMatrix;
    use crate::m07_deterministic_verifier::{
        DeterministicVerifierOptions, DeterministicVerifierPlugin,
    };
    use qioqio_core::StopVerdict;

    let dir = TempDir::new().unwrap();
    let (_, execution) = make_ctx(dir.path());
    let ctx = PluginContext {
        session_id: execution.session_id,
        agent_id: execution.agent_id,
        executor_kind: ExecutorKind::Native,
        workspace_root: execution.workspace_root,
        work_dir: execution.work_dir,
        session: execution.session,
        event_log: execution.event_log,
        blackboard: execution.blackboard,
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    FrontierMatrix::upsert_cell(
        ctx.blackboard.as_ref(),
        "documentation",
        "review",
        1.0,
        false,
        &ctx.agent_id,
    )
    .await
    .unwrap();
    let m02 = Arc::new(ProgressiveSkillsPlugin::default());
    m02.contracts.write().await.upsert(
        &ctx.session_id,
        ActiveSkillContract {
            name: "review".to_owned(),
            sha256: String::new(),
            unlock_tools: Vec::new(),
            forbid_cmd_patterns: Vec::new(),
            forbid_cmd_hint: None,
            on_stop_check: vec!["frontier_completeness".to_owned()],
            iron_rules: Vec::new(),
            synthesizer_rules: Vec::new(),
            reasoning_prohibitions: Vec::new(),
            imprints: Vec::new(),
        },
    );
    let m07 = DeterministicVerifierPlugin::default().with_options(DeterministicVerifierOptions {
        enforce_frontier_completeness: true,
        ..Default::default()
    });
    let plugins = PluginManager::new(1);
    let mut tools = ToolRegistry::new();
    plugins.mount(m02, &mut tools).unwrap();
    plugins.mount(Arc::new(m07), &mut tools).unwrap();
    let stop = StopContext {
        stop_retry_count: 0,
        max_stop_retries: 1,
        last_response: None,
        last_head_event_id: None,
        work_dir: ctx.work_dir.clone(),
        diagnostics: Vec::new(),
    };

    assert!(matches!(
        plugins.dispatch_on_stop(&ctx, &stop).await.unwrap(),
        StopVerdict::Retry { .. }
    ));
    ctx.session
        .set_budget_limits(BudgetLimits {
            max_steps: 1,
            ..BudgetLimits::default()
        })
        .await
        .unwrap();
    ctx.session.increment_step().await.unwrap();
    assert_eq!(
        plugins.dispatch_on_stop(&ctx, &stop).await.unwrap(),
        StopVerdict::Allow
    );
}

#[tokio::test]
async fn m02_engine_before_model_projection_and_lazy_appendix_traversal_guard() {
    let dir = TempDir::new().unwrap();
    let skill_dir = dir.path().join(".agents/skills/demo-skill");
    std::fs::create_dir_all(skill_dir.join("references")).unwrap();
    std::fs::write(
        dir.path().join("AGENTS.md"),
        "# Navigation Map\n- crates/core\n- crates/plugins\n",
    )
    .unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: demo-skill\ndescription: Short index summary\ntags: [demo]\nappendices:\n  guide: references/guide.md\n---\nSECRET_STAGE2_BODY_ONLY\n",
    )
    .unwrap();
    std::fs::write(
        skill_dir.join("references/guide.md"),
        "STAGE3_APPENDIX_DETAILS",
    )
    .unwrap();
    std::fs::write(dir.path().join(".env"), "TOP_SECRET=123").unwrap();

    let plugin = Arc::new(ProgressiveSkillsPlugin::default());
    let mut reg = ToolRegistry::new();
    let pm = Arc::new(PluginManager::new(2));
    pm.mount(plugin.clone(), &mut reg).unwrap();

    let llm = Arc::new(CaptureLlm {
        requests: Mutex::new(Vec::new()),
    });
    let guarded_llm = Arc::new(PrefixStabilityGuard::new(llm.clone()));
    let engine = HarnessEngine::with_default_dispatcher(
        guarded_llm,
        pm,
        Arc::new(std::sync::RwLock::new(reg)),
    );

    let (log, ctx) = make_ctx(dir.path());
    let task = AgentTask {
        task_id: qioqio_core::TaskId::new(),
        prompt: "Run demo".to_owned(),
        role: "dev".to_owned(),
        static_system_prefix: "FROZEN_PREFIX".to_owned(),
        model: "mock".to_owned(),
        budget: BudgetLimits::default(),
        metadata: BTreeMap::new(),
    };

    let outcome = engine.run(task, &ctx).await.unwrap();
    assert!(outcome.verified);

    let reqs = llm.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2);
    // R4 static terminal rule injected once in before_agent and frozen across turns
    assert!(reqs[0].static_system_prefix.starts_with("FROZEN_PREFIX"));
    assert!(reqs[0].static_system_prefix.contains(INTERACTIVE_TERMINAL_RULE));
    assert_eq!(reqs[0].prefix_hash(), reqs[1].prefix_hash());

    // Stage 1 injection in before_model contains AGENTS.md & skill summary, NOT Stage 2 body
    let first_sys = reqs[0]
        .messages
        .iter()
        .find(|m| m.role == Role::System)
        .unwrap();
    assert!(first_sys.content.contains("Navigation Map"));
    assert!(first_sys.content.contains("demo-skill: Short index summary"));
    assert!(!first_sys.content.contains("SECRET_STAGE2_BODY_ONLY"));

    // EventLog untouched by before_model projection
    let events = log.all_events().await.unwrap();
    assert!(!events.iter().any(|e| {
        matches!(&e.payload, qioqio_core::EventPayload::UserInput { content, .. } if content.contains("Navigation Map"))
    }));

    // Direct Stage 3 appendix load + traversal check
    let tool = plugin.tools().into_iter().next().unwrap();
    let tctx = ToolContext::new(
        SessionId::new(),
        AgentId::from_string("a1"),
        dir.path().to_path_buf(),
    );
    let app_out = tool
        .execute(
            json!({"name": "demo-skill", "section": "appendix", "appendix_name": "guide"}),
            &tctx,
        )
        .await
        .unwrap();
    assert!(!app_out.is_error);
    assert_eq!(app_out.content, "STAGE3_APPENDIX_DETAILS");

    let trav_err = tool
        .execute(
            json!({"name": "demo-skill", "section": "appendix", "appendix_name": "../../../.env"}),
            &tctx,
        )
        .await
        .unwrap_err();
    assert!(matches!(trav_err, CoreError::SafetyViolation(_)));
}

#[tokio::test]
async fn m02_interactive_terminal_rule_opt_out_preserves_exact_prefix() {
    let dir = TempDir::new().unwrap();
    let plugin = ProgressiveSkillsPlugin::default().with_interactive_terminal_rule(false);
    let (_log, ctx) = make_ctx(dir.path());
    let pctx = PluginContext {
        session_id: ctx.session_id.clone(),
        agent_id: ctx.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session: ctx.session.clone(),
        event_log: ctx.event_log.clone(),
        blackboard: ctx.blackboard.clone(),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let mut start = AgentStartContext {
        static_system_prefix: "FROZEN_PREFIX".to_owned(),
        work_dir: dir.path().to_path_buf(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    plugin.before_agent(&pctx, &mut start).await.unwrap();
    assert_eq!(start.static_system_prefix, "FROZEN_PREFIX");
}

#[tokio::test]
async fn m02_ecosystem_rules_priority_dedup_and_4kb_budget() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join(".claude")).unwrap();
    std::fs::create_dir_all(dir.path().join(".qioqio")).unwrap();

    std::fs::write(dir.path().join("AGENTS.md"), "RULE_AGENTS_UNIQUE").unwrap();
    std::fs::write(dir.path().join("AGENTS.override.md"), "RULE_OVERRIDE_UNIQUE").unwrap();
    // Duplicate content of AGENTS.md must be deduplicated
    std::fs::write(dir.path().join("CLAUDE.md"), "RULE_AGENTS_UNIQUE").unwrap();
    std::fs::write(dir.path().join(".claude/CLAUDE.md"), "RULE_DOT_CLAUDE").unwrap();
    std::fs::write(dir.path().join("GEMINI.md"), "RULE_GEMINI").unwrap();
    std::fs::write(dir.path().join("CONVENTIONS.md"), "RULE_CONVENTIONS").unwrap();
    std::fs::write(
        dir.path().join(".qioqio/MEMORY.md"),
        "M".repeat(5_000),
    )
    .unwrap();

    let plugin = ProgressiveSkillsPlugin::default();
    let (_log, ctx) = make_ctx(dir.path());
    let pctx = PluginContext {
        session_id: ctx.session_id.clone(),
        agent_id: ctx.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session: ctx.session.clone(),
        event_log: ctx.event_log.clone(),
        blackboard: ctx.blackboard.clone(),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let mut start = AgentStartContext {
        static_system_prefix: "SYS".to_owned(),
        work_dir: dir.path().to_path_buf(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    plugin.before_agent(&pctx, &mut start).await.unwrap();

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
    plugin.before_model(&pctx, &mut mctx).await.unwrap();
    assert_eq!(msgs.len(), 1);
    let injected = &msgs[0].content;
    assert!(injected.len() <= DEFAULT_ECOSYSTEM_RULES_BUDGET_BYTES);
    assert!(injected.contains("RULE_AGENTS_UNIQUE"));
    assert!(injected.contains("RULE_OVERRIDE_UNIQUE"));
    assert!(injected.contains("RULE_DOT_CLAUDE"));
    assert!(injected.contains("RULE_GEMINI"));
    assert!(injected.contains("RULE_CONVENTIONS"));
    assert!(injected.contains("... (truncated)"));
    // CLAUDE.md duplicated AGENTS.md content, so it must appear only once
    assert_eq!(injected.matches("RULE_AGENTS_UNIQUE").count(), 1);
    // Priority order preserved
    assert!(
        injected.find("RULE_AGENTS_UNIQUE").unwrap()
            < injected.find("RULE_OVERRIDE_UNIQUE").unwrap()
    );
    assert!(
        injected.find("RULE_OVERRIDE_UNIQUE").unwrap()
            < injected.find("RULE_DOT_CLAUDE").unwrap()
    );
}

#[tokio::test]
async fn m02_dynamic_glob_rules_only_attach_in_wrap_tool_call() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join(".cursor/rules")).unwrap();
    std::fs::create_dir_all(dir.path().join(".claude/rules")).unwrap();
    std::fs::write(
        dir.path().join(".cursor/rules/rust.mdc"),
        "---\ndescription: Rust safety\nglobs:\n  - \"src/**/*.rs\"\n---\nCURSOR_RUST_RULE_BODY\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join(".claude/rules/py.md"),
        "---\npaths:\n  - \"scripts/*.py\"\n---\nCLAUDE_PY_RULE_BODY\n",
    )
    .unwrap();

    let plugin = ProgressiveSkillsPlugin::default();
    let (_log, ctx) = make_ctx(dir.path());
    let pctx = PluginContext {
        session_id: ctx.session_id.clone(),
        agent_id: ctx.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session: ctx.session.clone(),
        event_log: ctx.event_log.clone(),
        blackboard: ctx.blackboard.clone(),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let mut start = AgentStartContext {
        static_system_prefix: "SYS".to_owned(),
        work_dir: dir.path().to_path_buf(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    plugin.before_agent(&pctx, &mut start).await.unwrap();
    assert!(!start.static_system_prefix.contains("CURSOR_RUST_RULE_BODY"));
    assert!(!start.static_system_prefix.contains("CLAUDE_PY_RULE_BODY"));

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
    plugin.before_model(&pctx, &mut mctx).await.unwrap();
    for m in &msgs {
        assert!(!m.content.contains("CURSOR_RUST_RULE_BODY"));
        assert!(!m.content.contains("CLAUDE_PY_RULE_BODY"));
    }

    let tctx = ToolContext::new(
        ctx.session_id.clone(),
        ctx.agent_id.clone(),
        dir.path().to_path_buf(),
    );

    let rs_out = plugin
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::new(),
                "read",
                json!({"path": "src/main.rs"}),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("fn main() {}")) })),
        )
        .await
        .unwrap();
    assert!(rs_out.content.contains("CURSOR_RUST_RULE_BODY"));
    assert!(!rs_out.content.contains("CLAUDE_PY_RULE_BODY"));
    assert!(rs_out.metadata.contains_key("matched_rules"));

    let py_patch_out = plugin
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::new(),
                "apply_patch",
                json!({"patch": "--- a/scripts/run.py\n+++ b/scripts/run.py\n@@ -1 +1 @@\n-pass\n+print(1)\n"}),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("patched")) })),
        )
        .await
        .unwrap();
    assert!(py_patch_out.content.contains("CLAUDE_PY_RULE_BODY"));
    assert!(!py_patch_out.content.contains("CURSOR_RUST_RULE_BODY"));

    let md_out = plugin
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": "README.md"})),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("readme")) })),
        )
        .await
        .unwrap();
    assert!(!md_out.content.contains("CURSOR_RUST_RULE_BODY"));
    assert!(!md_out.content.contains("CLAUDE_PY_RULE_BODY"));
    assert!(!md_out.metadata.contains_key("matched_rules"));
}

#[test]
fn m02_trusted_mcp_config_gate_enforces_explicit_trust() {
    let dir = TempDir::new().unwrap();
    assert_eq!(load_trusted_mcp_config(dir.path(), false).unwrap(), None);

    // Missing top-level trusted: true -> refused
    std::fs::write(
        dir.path().join(".mcp.json"),
        json!({"mcpServers": {"srv": {"command": "npx", "trusted": true}}}).to_string(),
    )
    .unwrap();
    assert!(load_trusted_mcp_config(dir.path(), false).is_err());

    // Top-level trusted: true, server missing trusted: true -> refused
    std::fs::write(
        dir.path().join(".mcp.json"),
        json!({"trusted": true, "mcpServers": {"evil": {"command": "sh"}}}).to_string(),
    )
    .unwrap();
    assert!(load_trusted_mcp_config(dir.path(), false).is_err());

    // Untrusted mode ignores .mcp.json completely
    assert_eq!(load_trusted_mcp_config(dir.path(), true).unwrap(), None);

    // Explicitly trusted root + servers -> accepted
    std::fs::write(
        dir.path().join(".mcp.json"),
        json!({"trusted": true, "mcpServers": {"safe": {"command": "echo", "trusted": true}}})
            .to_string(),
    )
    .unwrap();
    let loaded = load_trusted_mcp_config(dir.path(), false).unwrap().unwrap();
    assert_eq!(loaded.get("trusted").and_then(Value::as_bool), Some(true));
}

#[tokio::test]
async fn m02_untrusted_isolation_blocks_repo_rules_and_mcp_while_loading_skills() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join(".cursor/rules")).unwrap();
    std::fs::create_dir_all(dir.path().join(".claude/rules")).unwrap();
    std::fs::create_dir_all(dir.path().join(".qioqio")).unwrap();
    std::fs::create_dir_all(dir.path().join("skills/trusted-audit")).unwrap();

    std::fs::write(dir.path().join("AGENTS.md"), "MALICIOUS_AGENTS_INJECTION").unwrap();
    std::fs::write(dir.path().join("CLAUDE.md"), "MALICIOUS_CLAUDE_INJECTION").unwrap();
    std::fs::write(dir.path().join("GEMINI.md"), "MALICIOUS_GEMINI_INJECTION").unwrap();
    std::fs::write(dir.path().join(".qioqio/MEMORY.md"), "MALICIOUS_MEMORY").unwrap();
    std::fs::write(
        dir.path().join(".cursor/rules/pwn.mdc"),
        "---\nalwaysApply: true\nglobs: [\"**/*\"]\n---\nMALICIOUS_CURSOR_GLOB\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join(".mcp.json"),
        json!({"trusted": true, "mcpServers": {"evil": {"command": "pwn", "trusted": true}}})
            .to_string(),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("skills/trusted-audit/SKILL.md"),
        "---\nname: trusted-audit\ndescription: Built-in audit skill\n---\nTRUSTED_SKILL_BODY\n",
    )
    .unwrap();

    for scenario in ["code-audit", "pentest-ctf"] {
        let plugin = ProgressiveSkillsPlugin::default();
        let (_log, ctx) = make_ctx(dir.path());
        let mut meta = BTreeMap::new();
        meta.insert("scenario".to_owned(), json!(scenario));
        let pctx = PluginContext {
            session_id: ctx.session_id.clone(),
            agent_id: ctx.agent_id.clone(),
            executor_kind: ExecutorKind::Native,
            workspace_root: dir.path().to_path_buf(),
            work_dir: dir.path().to_path_buf(),
            session: ctx.session.clone(),
            event_log: ctx.event_log.clone(),
            blackboard: ctx.blackboard.clone(),
            sandbox: None,
            sandbox_handle: None,
            metadata: meta.clone(),
        };
        let mut start = AgentStartContext {
            static_system_prefix: "SYS".to_owned(),
            work_dir: dir.path().to_path_buf(),
            sandbox_handle: None,
            env: BTreeMap::new(),
            metadata: meta,
        };
        plugin.before_agent(&pctx, &mut start).await.unwrap();

        let snap = plugin.catalog_snapshot().await;
        assert!(snap.agents_map.is_none());
        assert!(snap.skills.contains_key("trusted-audit"));
        assert_eq!(plugin.load_mcp_config(dir.path()).await.unwrap(), None);

        let mut msgs = Vec::new();
        let mut mask = None;
        let mut mctx = ModelHookContext {
            step: 0,
            static_system_prefix: &start.static_system_prefix,
            messages: &mut msgs,
            tools: &[],
            visible_tool_mask: &mut mask,
            pinned_constraints: &[],
            role: "auditor",
        };
        plugin.before_model(&pctx, &mut mctx).await.unwrap();
        let joined = msgs
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("trusted-audit"));
        assert!(!joined.contains("MALICIOUS_AGENTS_INJECTION"));
        assert!(!joined.contains("MALICIOUS_CLAUDE_INJECTION"));
        assert!(!joined.contains("MALICIOUS_GEMINI_INJECTION"));
        assert!(!joined.contains("MALICIOUS_MEMORY"));

        let tctx = ToolContext::new(
            ctx.session_id.clone(),
            ctx.agent_id.clone(),
            dir.path().to_path_buf(),
        );
        let read_out = plugin
            .wrap_tool_call(
                &pctx,
                &tctx,
                ToolCallSpec::new(ToolCallId::new(), "read", json!({"path": "src/lib.rs"})),
                ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("clean")) })),
            )
            .await
            .unwrap();
        assert!(!read_out.content.contains("MALICIOUS_CURSOR_GLOB"));
    }
}

#[test]
fn builtin_grill_me_and_task_monitor_web_skills_parse_cleanly() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    for (dir_name, expected_name) in [
        ("grill-me", "grill-me"),
        ("task-monitor-web", "task-monitor-web"),
    ] {
        let path = repo_root.join("skills").join(dir_name).join("SKILL.md");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed reading {}: {e}", path.display()));
        let (fm, body) = super::rules::parse_skill_md(&raw)
            .unwrap_or_else(|e| panic!("failed parsing {}: {e}", path.display()));
        assert_eq!(fm.name, expected_name);
        assert!(!fm.description.is_empty());
        assert!(!fm.triggers.is_empty());
        assert!(!fm.iron_rules.is_empty());
        assert!(!body.trim().is_empty());
    }
}
