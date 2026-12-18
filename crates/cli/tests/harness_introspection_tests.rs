//! Offline tests for the LLM Self-Introspection Dashboard:
//! 1. Passive `<harness_hud ... />` dynamic tail note across two consecutive turns
//!    with growing context usage & runtime state changes while `PrefixStabilityGuard`
//!    strictly maintains 0 alerts (`static_system_prefix` & `prefix_hash` 100% invariant).
//! 2. High-watermark (>75%) context warning and `harness_hud_enabled = false` toggle.
//! 3. Direct read-only `harness_status` tool invocation returning complete structured
//!    JSON for `all`, `context`, `modules`, `tools_mcp`, and `skills`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use qioqio_cli::policy::{
    HarnessIntrospectionPlugin, HarnessStatusTool, HarnessTelemetryCollector, SharedActiveMasks,
};
use qioqio_core::{
    AgentId, AgentTask, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardStore,
    BudgetLimits, CoreResult, DefaultSessionState, EventLog, ExecutionContext, FinishReason,
    HarnessEngine, HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog, LlmProvider,
    LlmRequest, LlmResponse, LlmStream, LlmStreamChunk, PluginManager, SessionId, SessionState,
    TaskId, TokenUsage, Tool, ToolContext, ToolOutput, ToolRegistry, ToolSpec,
};
use qioqio_llm::PrefixStabilityGuard;
use qioqio_plugins::m02_progressive_skills::{ProgressiveSkillsConfig, ProgressiveSkillsPlugin};
use qioqio_profiles::ProfileConfig;
use qioqio_tools::{ReadTool, ToolScheduler};
use serde_json::{Value, json};

struct TempWs(PathBuf);

impl TempWs {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_introspection_{tag}_{}_{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp ws");
        Self(dir)
    }
}

impl Drop for TempWs {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Recording LLM provider that captures every outgoing `LlmRequest` verbatim.
struct RecordingLlm {
    recorded: Arc<Mutex<Vec<LlmRequest>>>,
}

#[async_trait]
impl LlmProvider for RecordingLlm {
    fn provider_id(&self) -> &str {
        "recording-mock"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        self.recorded
            .lock()
            .expect("lock recorded")
            .push(request);
        Ok(LlmResponse {
            model: "claude-sonnet-4-5".to_owned(),
            content: "acknowledged".to_owned(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage {
                input_tokens: 100,
                output_tokens: 20,
                cached_tokens: 80,
                cache_creation_tokens: 0,
                reasoning_tokens: 0,
            },
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        })
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<LlmStream> {
        let resp = self.complete(request).await?;
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        let _ = tx.send(Ok(LlmStreamChunk::Done(resp))).await;
        Ok(rx)
    }
}

/// Minimal simulated external MCP tool carrying the canonical `mcp:<server>` tag.
struct StubMcpTool {
    spec: ToolSpec,
}

impl StubMcpTool {
    fn new(server: &str, name: &str) -> Self {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert(
            "properties".to_owned(),
            json!({ "repo": { "type": "string" } }),
        );
        Self {
            spec: ToolSpec::new(name, "Simulated MCP list issues tool", schema)
                .with_read_only(true)
                .with_tags(vec![format!("mcp:{server}")]),
        }
    }
}

#[async_trait]
impl Tool for StubMcpTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(ToolOutput::ok("[]"))
    }
}

#[tokio::test]
async fn passive_hud_updates_dynamically_across_turns_with_zero_prefix_stability_alerts() {
    let ws = TempWs::new("hud_kv_cache");
    std::fs::write(ws.0.join("AGENTS.md"), "# Workspace Map\nAlways run unit tests.\n")
        .expect("write AGENTS.md");
    let skill_dir = ws.0.join("skills/audit-helper");
    std::fs::create_dir_all(&skill_dir).expect("mkdir skill");
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: audit-helper\ndescription: Static audit checklist\n---\n## Procedure\nCheck invariants.\n",
    )
    .expect("write SKILL.md");

    let mut profile = ProfileConfig::default();
    profile.model.default_model = "claude-sonnet-4-5".to_owned();
    profile.model.context_window = Some(200_000);
    profile.model.harness_hud_enabled = true;

    let session_id = SessionId::from_string("sess-hud-kv");
    let event_log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        session_id.clone(),
        Arc::clone(&event_log),
        profile.safety.budget.to_budget_limits(),
        Vec::new(),
    ));
    let blackboard: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());

    let m02 = Arc::new(ProgressiveSkillsPlugin::new(ProgressiveSkillsConfig {
        skill_roots: vec![ws.0.join("skills")],
        overlay_roots: Vec::new(),
        agents_md_paths: vec![PathBuf::from("AGENTS.md")],
        max_agents_md_lines: 100,
        max_agents_md_bytes: 8_192,
        max_index_skills: 64,
    }));
    m02.refresh_index(&ws.0, &ws.0).await;

    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(ReadTool::new())).expect("register read");
    reg.register_builtin(Arc::new(StubMcpTool::new("github", "mcp__github__list_issues")))
        .expect("register mcp stub");

    let shared_reg = Arc::new(RwLock::new(reg.clone()));
    let active_masks: SharedActiveMasks = Arc::new(RwLock::new(BTreeMap::new()));
    let collector = Arc::new(HarnessTelemetryCollector::new(
        profile.clone(),
        ws.0.clone(),
        session_id.clone(),
        Arc::clone(&shared_reg),
        Arc::clone(&blackboard),
        Arc::clone(&event_log),
        Some(Arc::clone(&m02)),
        active_masks,
    ));

    let status_tool = Arc::new(HarnessStatusTool::new(Arc::clone(&collector)));
    reg.register_builtin(Arc::clone(&status_tool) as Arc<dyn Tool>)
        .expect("register harness_status");
    *shared_reg.write().expect("write shared_reg") = reg;

    let pm = Arc::new(PluginManager::new(1));
    {
        let mut reg_guard = shared_reg.write().expect("lock reg");
        pm.mount(
            Arc::new(HarnessIntrospectionPlugin::new(Arc::clone(&collector)))
                as Arc<dyn HarnessPlugin>,
            &mut reg_guard,
        )
        .expect("mount introspection plugin");
    }

    let recorded = Arc::new(Mutex::new(Vec::new()));
    let guard = Arc::new(PrefixStabilityGuard::from_provider(RecordingLlm {
        recorded: Arc::clone(&recorded),
    }));
    let shared_guards = Arc::new(RwLock::new(vec![Arc::clone(&guard)]));
    collector.set_shared_guards(shared_guards);

    let engine = HarnessEngine::new(
        Arc::clone(&guard) as Arc<dyn LlmProvider>,
        Arc::clone(&pm),
        Arc::clone(&shared_reg),
        Arc::new(ToolScheduler::new()),
    );

    let exec_ctx = ExecutionContext {
        session_id: session_id.clone(),
        agent_id: AgentId::from_string("worker"),
        workspace_root: ws.0.clone(),
        work_dir: ws.0.clone(),
        session: Arc::clone(&session),
        event_log: Arc::clone(&event_log),
        blackboard: Arc::clone(&blackboard),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: Some(Arc::clone(&pm)),
        tool_registry: Some(Arc::clone(&shared_reg)),
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: None,
    };

    const STATIC_PREFIX: &str = "FROZEN_STATIC_PREFIX_V1";
    let make_task = |prompt: String| AgentTask {
        task_id: TaskId::new(),
        prompt,
        role: "worker".to_owned(),
        static_system_prefix: STATIC_PREFIX.to_owned(),
        model: "claude-sonnet-4-5".to_owned(),
        budget: BudgetLimits::default(),
        metadata: BTreeMap::new(),
    };

    // Turn 1: initial run under sandbox="guard".
    let task1 = make_task("Turn 1 short prompt".to_owned());
    let out1 = engine.run(task1, &exec_ctx).await.expect("turn 1 must succeed");
    assert_eq!(out1.final_output, "acknowledged");
    assert_eq!(guard.epoch(), 0, "PrefixStabilityGuard must never reset on Turn 1");
    let baseline_hash_1 = guard.baseline_hash().expect("baseline hash after Turn 1");

    // Mutate dynamic runtime state between turns:
    // 1. Add a sizable blackboard fact
    // 2. Switch sandbox mode to "strict"
    // 3. Disable one module in profile
    blackboard
        .write(BlackboardEntry::new(
            "finding:overflow",
            BlackboardLayer::Working,
            BlackboardEntryKind::Finding,
            json!({ "details": "x".repeat(4_000) }),
            AgentId::from_string("worker"),
        ))
        .await
        .expect("write blackboard fact");
    collector.set_sandbox_mode("strict");
    let mut updated_profile = profile.clone();
    updated_profile
        .plugins
        .enabled
        .retain(|id| id != "m12_temporary_scaffolds");
    collector.sync_profile(updated_profile.clone());

    // Turn 2: larger prompt + updated runtime state through the SAME PrefixStabilityGuard.
    let big_prompt = format!("Turn 2 expanded context: {}", "payload ".repeat(600));
    let task2 = make_task(big_prompt);
    let out2 = engine.run(task2, &exec_ctx).await.expect("turn 2 must succeed without prefix error");
    assert_eq!(out2.final_output, "acknowledged");

    // Zero KV-cache prefix breakage assertions!
    assert_eq!(guard.epoch(), 0, "PrefixStabilityGuard must stay at 0 resets/alerts");
    assert_eq!(
        guard.baseline_hash().as_deref(),
        Some(baseline_hash_1.as_str()),
        "baseline prefix hash must be 100% invariant"
    );

    let reqs = recorded.lock().expect("lock recorded").clone();
    assert_eq!(reqs.len(), 2, "expected 2 recorded LLM requests");
    assert_eq!(reqs[0].static_system_prefix, STATIC_PREFIX);
    assert_eq!(reqs[1].static_system_prefix, STATIC_PREFIX);
    assert_eq!(reqs[0].prefix_hash(), reqs[1].prefix_hash());

    let tail1 = &reqs[0].messages.last().expect("turn 1 tail").content;
    let tail2 = &reqs[1].messages.last().expect("turn 2 tail").content;

    assert!(tail1.contains("<harness_hud "), "Turn 1 missing HUD tag:\n{tail1}");
    assert!(tail1.contains("sandbox=\"guard\""), "Turn 1 expected guard:\n{tail1}");
    assert!(tail1.contains("mcp_servers=\"1\""), "Turn 1 expected 1 MCP server:\n{tail1}");
    assert!(tail1.contains("skills=\"0_loaded/1_available\""), "Turn 1 skills:\n{tail1}");
    assert!(tail1.contains("m12"), "Turn 1 expected m12 active:\n{tail1}");

    assert!(tail2.contains("<harness_hud "), "Turn 2 missing HUD tag:\n{tail2}");
    assert!(tail2.contains("sandbox=\"strict\""), "Turn 2 expected strict:\n{tail2}");
    assert!(!tail2.contains("m12"), "Turn 2 should reflect disabled m12:\n{tail2}");
    assert_ne!(tail1, tail2, "HUD tail must reflect updated live state");

    // Verify high-watermark (>75%) warning triggers when window is tight.
    let mut tight_profile = updated_profile.clone();
    tight_profile.model.context_window = Some(1_000);
    collector.sync_profile(tight_profile);
    let task3 = make_task("a".repeat(3_200));
    engine.run(task3, &exec_ctx).await.expect("turn 3 must succeed");
    let req3 = recorded.lock().expect("lock recorded")[2].clone();
    let tail3 = &req3.messages.last().expect("turn 3 tail").content;
    assert!(
        tail3.contains("[Context warning:"),
        "expected >75% context warning in Turn 3 HUD:\n{tail3}"
    );

    // Verify config switch `harness_hud_enabled = false` cleanly disables injection.
    let mut off_profile = updated_profile;
    off_profile.model.harness_hud_enabled = false;
    collector.sync_profile(off_profile);
    let task4 = make_task("Turn 4 without HUD".to_owned());
    engine.run(task4, &exec_ctx).await.expect("turn 4 must succeed");
    let req4 = recorded.lock().expect("lock recorded")[3].clone();
    let tail4 = &req4.messages.last().expect("turn 4 tail").content;
    assert!(
        !tail4.contains("<harness_hud "),
        "HUD must not be injected when harness_hud_enabled=false:\n{tail4}"
    );
    assert_eq!(guard.epoch(), 0, "still 0 prefix alerts across all 4 turns");

    // Direct read-only `harness_status` tool invocation test.
    let spec = status_tool.spec();
    assert_eq!(spec.name, "harness_status");
    assert!(spec.read_only, "harness_status must be read_only");
    assert!(status_tool.is_concurrency_safe(), "harness_status must be concurrency safe");

    let tool_ctx = ToolContext::new(session_id, AgentId::from_string("worker"), ws.0.clone());
    let all_out = status_tool
        .execute(json!({ "section": "all" }), &tool_ctx)
        .await
        .expect("execute harness_status(all)");
    assert!(!all_out.is_error, "unexpected error: {}", all_out.content);

    let all_json: Value = serde_json::from_str(&all_out.content).expect("valid JSON");
    assert!(all_json["context"]["window_tokens"].as_u64() == Some(200_000));
    assert!(all_json["context"]["used_tokens"].as_u64().unwrap_or(0) > 0);
    assert!(all_json["context"]["output_ceiling_tokens"].as_u64().unwrap_or(0) > 0);
    assert_eq!(all_json["context"]["autocompact_trigger_pct"].as_u64(), Some(50));
    assert_eq!(all_json["modules"]["sandbox_mode"].as_str(), Some("strict"));
    assert_eq!(all_json["modules"]["blackboard_facts_count"].as_u64(), Some(1));
    assert!(
        all_json["modules"]["disabled"]
            .as_array()
            .expect("disabled array")
            .iter()
            .any(|v| v.as_str() == Some("m12_temporary_scaffolds")),
        "expected m12 in disabled list: {all_json}"
    );
    assert!(
        all_json["tools_and_mcp"]["builtin_tools"]
            .as_array()
            .expect("builtin_tools")
            .iter()
            .any(|t| t["name"].as_str() == Some("harness_status")),
        "expected harness_status in builtin_tools: {all_json}"
    );
    assert_eq!(
        all_json["tools_and_mcp"]["mcp_servers"][0]["name"].as_str(),
        Some("github")
    );
    assert_eq!(all_json["skills"]["available_count"].as_u64(), Some(1));
    assert_eq!(
        all_json["skills"]["available"][0]["name"].as_str(),
        Some("audit-helper")
    );

    // Individual section filtering checks.
    for (sec, expected_key) in [
        ("context", "context"),
        ("modules", "modules"),
        ("tools_mcp", "tools_and_mcp"),
        ("skills", "skills"),
    ] {
        let out = status_tool
            .execute(json!({ "section": sec }), &tool_ctx)
            .await
            .expect("execute section");
        assert!(!out.is_error, "section {sec} errored: {}", out.content);
        let v: Value = serde_json::from_str(&out.content).expect("valid section json");
        let obj = v.as_object().expect("json object");
        assert_eq!(obj.len(), 1, "section {sec} should return only its key");
        assert!(obj.contains_key(expected_key), "missing {expected_key} for {sec}");
    }
}
