use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use qioqio_assets::{AssetScope, AssetStore, NewAssetInput, Sensitivity};
use qioqio_core::{
    AgentId, AgentRunOutcome, AgentStartContext, BudgetLimits, ChatMessage, CompactContext,
    CoreError, DefaultSessionState, ExecutorKind, HarnessPlugin, HookDecision,
    InMemoryBlackboardStore, InMemoryEventLog, ModelHookContext, PluginContext, RunTermination,
    SessionId, StopContext, TaskId, TokenUsage,
};
use qioqio_facts::{
    EvidenceKind, FactKind, FactQuery, FactStore, LifecycleState, NewEvidenceInput, NewFactInput,
    OriginRef, ScopeSpec, VerificationStatus, Visibility,
};
use qioqio_plugins::m01_exact_search::{
    CodeLanguage, DIFF_HUNK_PRIORITY, scan_code_surfaces, seed_code_surfaces_via_sink,
    seed_diff_surfaces,
};
use qioqio_plugins::m05_context_hygiene::{ContextHygieneConfig, ContextHygienePlugin};
use qioqio_plugins::m10_safety_guard::Redactor;
use qioqio_plugins::m15_fact_cloud::{
    FactCloudPlugin, FactCloudPluginConfig, FactCuratorMode, curate_session_facts,
};
use qioqio_plugins::m16_asset_space::{AssetSpaceConfig, AssetSpacePlugin};
use qioqio_plugins::m17_radix_control::{
    FrontierStatus, ObjectiveMode, OutcomeClass, RADIX_STATE_SCHEMA_VERSION,
    RadixControlConfig, RadixControlPlugin, RadixStage, RadixState, ReopenTrigger,
    ScopedObservation, YieldReason, compensate_paused_duration,
};
use qioqio_plugins::state_bridge::{
    AssetSyncProvider, BridgeAssetInput, BridgeSinkRecord, CompactionFatigueCounter, PauseState,
};
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::watch;

fn make_ctx(ws: &Path, session_id: Option<SessionId>) -> PluginContext {
    let log = Arc::new(InMemoryEventLog::new());
    let sid = session_id.unwrap_or_default();
    let session = Arc::new(DefaultSessionState::new(
        sid.clone(),
        log.clone(),
        BudgetLimits {
            max_steps: 200,
            max_tokens: 1_000_000,
            max_wall_secs: 3_600,
        },
        Vec::new(),
    ));
    PluginContext {
        session_id: sid,
        agent_id: AgentId::from_string("zda-agent"),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.to_path_buf(),
        work_dir: ws.to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    }
}

fn make_start(ws: &Path, env: BTreeMap<String, String>) -> AgentStartContext {
    AgentStartContext {
        static_system_prefix: "SYS".to_owned(),
        work_dir: ws.to_path_buf(),
        sandbox_handle: None,
        env,
        metadata: BTreeMap::new(),
    }
}

fn make_outcome(ctx: &PluginContext) -> AgentRunOutcome {
    AgentRunOutcome {
        task_id: TaskId::new(),
        agent_id: ctx.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        final_output: "done".to_owned(),
        steps: 1,
        usage: TokenUsage::default(),
        head_event_id: None,
        verified: true,
        termination: RunTermination::Completed,
    }
}

#[tokio::test]
async fn m17_coverage_mode_vantage_deferred_and_stop_gate() {
    let dir = TempDir::new().unwrap();
    let session_dir = dir.path().join("session");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let plugin = RadixControlPlugin::new(RadixControlConfig {
        objective_mode: ObjectiveMode::Coverage,
        target_goals: 0,
        session_dir: Some(session_dir),
        untrusted_repo: true,
        ..Default::default()
    });
    let ctx = make_ctx(&ws, None);
    let mut start = make_start(&ws, BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();

    // Seed two surfaces with distinct vantages + same surface under two vantages.
    plugin.shared_state().write_state(|s| {
        assert!(s.upsert_frontier_with_vantage("code://src/a.c#fn1", "access_control", "Auth_User", 85, 1_000));
        assert!(s.upsert_frontier_with_vantage("code://src/a.c#fn1", "access_control", "Unauth", 85, 1_000));
        assert!(s.upsert_frontier_with_vantage("code://src/b.c#low", "input_validation", "Unauth", 40, 1_000));
        assert_eq!(s.frontier.len(), 3, "(surface, vantage) must track distinct vantages");

        // Verify multiple goals and mark first two explored; low-prio third stays Unexplored.
        s.update_verified_goals(Some(5), false, 1_100);
        s.upsert_frontier_entry_status("code://src/a.c#fn1", "access_control", "auth_user", 85, FrontierStatus::Explored, 1_100);
        s.upsert_frontier_entry_status("code://src/a.c#fn1", "access_control", "unauth", 85, FrontierStatus::Explored, 1_100);
    });

    let stop_ctx = StopContext {
        stop_retry_count: 0,
        max_stop_retries: 3,
        last_response: None,
        last_head_event_id: None,
        work_dir: ws.clone(),
        diagnostics: Vec::new(),
    };

    // Coverage mode MUST deny premature stop even when verified_goals == 5 and remaining is low-prio!
    let d1 = plugin.on_stop(&ctx, &stop_ctx).await.unwrap();
    assert!(
        matches!(d1, HookDecision::Retry { .. }),
        "Coverage mode must deny premature stop while any Unexplored entry remains: {d1:?}"
    );

    // Deferring the remaining entry allows stop cleanly.
    plugin.shared_state().write_state(|s| {
        assert!(s.defer_frontier("code://src/b.c#low", "unauth", Some("step:9".to_owned()), 1_200));
    });
    assert_eq!(
        plugin.on_stop(&ctx, &stop_ctx).await.unwrap(),
        HookDecision::Continue,
        "all Explored|Deferred|Blocked entries must allow clean stop in Coverage mode"
    );

    // Reopening transitions back to denying stop until yield_requested or suspend_requested.
    plugin.shared_state().write_state(|s| {
        let count = s.apply_reopen_trigger(
            ReopenTrigger::NewVantage {
                vantage: "admin".to_owned(),
            },
            Some("code://src/b.c#low"),
            1_300,
        );
        assert!(count >= 1);
    });
    assert!(matches!(
        plugin.on_stop(&ctx, &stop_ctx).await.unwrap(),
        HookDecision::Retry { .. }
    ));

    // suspend_requested = true allows stop cleanly.
    plugin.shared_state().write_state(|s| {
        s.telemetry.suspend_requested = true;
    });
    assert_eq!(
        plugin.on_stop(&ctx, &stop_ctx).await.unwrap(),
        HookDecision::Continue
    );
}

#[test]
fn m17_all_five_reopen_triggers_and_v1_state_compat() {
    // 1. Legacy v1 radix_state.json deserializes cleanly and upgrades schema_version to 2.
    let dir = TempDir::new().unwrap();
    let v1_path = dir.path().join("radix_state.json");
    let v1_json = json!({
        "schema_version": 1,
        "identities": [
            {"id": "anonymous", "label": "unauth", "kind": "default", "discovered_at_step": 0, "ephemeral": false, "stale": false},
            {"id": "cookie:sid:abc", "label": "sid", "kind": "cookie", "discovered_at_step": 2, "ephemeral": true, "stale": false}
        ],
        "observations": [],
        "frontier": [
            {"surface": "http://primary/api", "condition": "method:GET", "priority": 80, "status": "explored", "reopened_by_identity": null, "last_outcome_class": "success", "last_evidence_ref": "step:1", "attempts": 1}
        ],
        "verified_assets": [],
        "telemetry": {
            "progress_epoch": 1, "last_progress_ms": 1000, "started_at_ms": 900,
            "total_steps": 2, "stagnation_steps": 0, "stagnation_secs": 0,
            "stage": "stage1_fast", "stage2_entered_ms": null, "advisor_absorbed_ms": null,
            "frontier_covered": 1, "frontier_total": 1, "verified_goals": 0, "target_goals": 0,
            "advisor_invocations": 0, "last_advisor_call_ms": null, "requeue_count": 0, "yield_requested": false
        },
        "pending_advice": []
    });
    std::fs::write(&v1_path, serde_json::to_string(&v1_json).unwrap()).unwrap();
    let mut state = RadixState::load_if_exists(&v1_path).unwrap().unwrap();
    assert_eq!(state.schema_version, RADIX_STATE_SCHEMA_VERSION);
    assert_eq!(state.frontier[0].vantage, "");
    assert_eq!(state.frontier[0].status, FrontierStatus::Explored);

    // Add a Deferred entry and a Blocked entry to test exact reopen rules.
    state.upsert_frontier_entry_status("code://src/x.c#f", "default", "unauth", 75, FrontierStatus::Deferred, 1_000);
    state.upsert_frontier_entry_status("code://src/dead.c#g", "default", "unauth", 75, FrontierStatus::Blocked, 1_000);

    // Trigger 1: NewArtifact -> reopens Explored | Deferred, SKIPS Blocked!
    let r_art = state.apply_reopen_trigger(
        ReopenTrigger::NewArtifact {
            artifact_ref: "bin/target.elf".to_owned(),
        },
        None,
        1_100,
    );
    assert_eq!(r_art, 2);
    assert_eq!(state.frontier[0].status, FrontierStatus::Reopened);
    assert_eq!(state.frontier[1].status, FrontierStatus::Reopened);
    assert_eq!(state.frontier[2].status, FrontierStatus::Blocked);
    assert!(state.verified_assets.iter().any(|a| a == "artifact:bin/target.elf"));

    // Mark first two Explored/Deferred again; Trigger 2: EnvEpochBump -> marks ephemeral stale + reopens Explored|Deferred, SKIPS Blocked.
    state.frontier[0].status = FrontierStatus::Explored;
    state.frontier[1].status = FrontierStatus::Deferred;
    let r_epoch = state.apply_reopen_trigger(
        ReopenTrigger::EnvEpochBump {
            epoch_tag: "epoch-42".to_owned(),
        },
        None,
        1_200,
    );
    assert!(r_epoch >= 2);
    assert!(state.identities.iter().find(|i| i.id == "cookie:sid:abc").unwrap().stale);
    assert_eq!(state.telemetry.last_env_epoch.as_deref(), Some("epoch-42"));
    assert_eq!(state.frontier[2].status, FrontierStatus::Blocked);

    // Trigger 3: NewIdentity -> expands reachability including Blocked!
    state.frontier[0].status = FrontierStatus::Explored;
    let r_id = state.apply_reopen_trigger(
        ReopenTrigger::NewIdentity {
            identity_id: "role:admin".to_owned(),
        },
        Some("code://src/dead.c#g"),
        1_300,
    );
    assert_eq!(r_id, 1);
    assert_eq!(state.frontier[2].status, FrontierStatus::Reopened);

    // Trigger 4: NewSecretOrKey -> expands reachability including Blocked.
    state.frontier[2].status = FrontierStatus::Blocked;
    let r_key = state.apply_reopen_trigger(
        ReopenTrigger::NewSecretOrKey {
            key_id: "hmac_master".to_owned(),
        },
        Some("code://src/dead.c#g"),
        1_400,
    );
    assert_eq!(r_key, 1);
    assert_eq!(state.frontier[2].status, FrontierStatus::Reopened);

    // Trigger 5: NewVantage -> transitions Explored entry to Reopened.
    state.frontier[0].status = FrontierStatus::Explored;
    let r_vantage = state.apply_reopen_trigger(
        ReopenTrigger::NewVantage {
            vantage: "Admin".to_owned(),
        },
        Some("http://primary/api"),
        1_500,
    );
    assert_eq!(r_vantage, 1);
    assert_eq!(state.frontier[0].status, FrontierStatus::Reopened);
    assert_eq!(state.frontier[0].vantage, "admin");
}

#[tokio::test]
async fn m05_m17_compaction_fatigue_yield_and_trace_containment() {
    let dir = TempDir::new().unwrap();
    let ws = dir.path().join("untrusted_ws");
    let session_dir = dir.path().join("session_out");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&session_dir).unwrap();

    let counter = CompactionFatigueCounter::new();
    let redactor = Arc::new(Redactor::new(&["SUPER_SECRET_TOKEN_XYZ".to_owned()]));

    let m05 = ContextHygienePlugin::new(ContextHygieneConfig::default())
        .with_compaction_counter(counter.clone());
    let m17 = RadixControlPlugin::new(RadixControlConfig {
        objective_mode: ObjectiveMode::Coverage,
        target_goals: 0,
        max_compactions_before_yield: 4,
        session_dir: Some(session_dir.clone()),
        state_path: Some(session_dir.join("radix_state.json")),
        untrusted_repo: true,
        trace_enabled: true,
        ..Default::default()
    })
    .with_compaction_counter(counter.clone())
    .with_redactor(redactor);

    let ctx = make_ctx(&ws, None);
    let mut start = make_start(&ws, BTreeMap::new());
    m17.before_agent(&ctx, &mut start).await.unwrap();

    // Trigger 4 M05 compactions.
    for i in 0..4 {
        let mut cctx = CompactContext {
            pinned_constraints: Vec::new(),
            messages: vec![ChatMessage::user(format!("turn {i}"))],
            target_token_budget: 2000,
            allow_semantic_llm: true,
            compacted_summary: None,
            pruned_up_to: None,
        };
        m05.pre_compact(&ctx, &mut cctx).await.unwrap();
    }
    assert_eq!(counter.count(), 4);

    let mut msgs = vec![ChatMessage::user("Continue audit")];
    let mut mask = None;
    let mut mctx = ModelHookContext {
        step: 10,
        static_system_prefix: "SYS",
        messages: &mut msgs,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "reviewer",
    };
    let decision = m17.before_model(&ctx, &mut mctx).await.unwrap();
    assert_eq!(decision, HookDecision::Continue);

    m17.shared_state().read_state(|s| {
        assert_eq!(s.telemetry.stage, RadixStage::YieldSuggested);
        assert!(s.telemetry.yield_requested);
        assert_eq!(
            s.telemetry.yield_reason,
            Some(YieldReason::CompactionFatigue { count: 4 })
        );
    });
    assert!(
        msgs.last()
            .unwrap()
            .content
            .contains("[Radix Clean-Epoch Yield]")
    );
    assert!(
        msgs.last()
            .unwrap()
            .content
            .contains(&session_dir.join("HANDOFF.md").display().to_string()),
        "directive must point HANDOFF.md into session_dir when untrusted_repo=true"
    );

    let trace_file = session_dir.join("radix_trace.jsonl");
    assert!(trace_file.is_file(), "trace must be written inside session_dir");
    let trace_body = std::fs::read_to_string(&trace_file).unwrap();
    assert!(trace_body.contains("\"event\":\"compaction_fatigue\""));
    assert!(trace_body.contains("\"event\":\"yield\""));
    assert!(
        !ws.join(".qioqio/radix_trace.jsonl").exists(),
        "untrusted workspace must never receive trace writes"
    );

    // Fail closed when session_dir is unset on untrusted_repo.
    let m17_untrusted_no_session = RadixControlPlugin::new(RadixControlConfig {
        untrusted_repo: true,
        trace_enabled: true,
        ..Default::default()
    });
    let mut start2 = make_start(&ws, BTreeMap::new());
    m17_untrusted_no_session.before_agent(&ctx, &mut start2).await.unwrap();
    m17_untrusted_no_session
        .shared_state()
        .emit_state_trace("yield", "", json!({"secret": "SUPER_SECRET_TOKEN_XYZ"}));
    assert!(!ws.join(".qioqio/radix_trace.jsonl").exists());
}

#[tokio::test]
async fn m17_pause_gate_hot_cold_stage_restore_and_compensate_duration() {
    let dir = TempDir::new().unwrap();
    let session_dir = dir.path().join("session");
    let state_path = session_dir.join("radix_state.json");

    let (pause_tx, pause_rx) = watch::channel(PauseState::default());
    let plugin = RadixControlPlugin::new(RadixControlConfig {
        state_path: Some(state_path.clone()),
        session_dir: Some(session_dir.clone()),
        yield_stagnation_secs_single: 600,
        ..Default::default()
    })
    .with_pause_receiver(pause_rx.clone());

    let shared = plugin.shared_state();
    let t0 = 1_800_000_000_000u64;
    shared.clock_override_ms.store(t0, Ordering::Release);

    let ctx = make_ctx(dir.path(), None);
    let mut start = make_start(dir.path(), BTreeMap::new());
    plugin.before_agent(&ctx, &mut start).await.unwrap();

    // 1. Hot suspend (`paused=true, release_lock=false`) blocks in before_model without holding state lock,
    //    then compensates paused duration on resume so 900s pause does NOT trigger yield!
    pause_tx
        .send(PauseState {
            paused: true,
            release_lock: false,
            cancelled: false,
            reason: Some("user_hot_pause".to_owned()),
            updated_at_ms: Some(t0),
        })
        .unwrap();

    let plugin_arc = Arc::new(plugin);
    let p_clone = Arc::clone(&plugin_arc);
    let ctx_clone = ctx.clone();
    let handle = tokio::spawn(async move {
        let mut msgs = vec![ChatMessage::user("Work")];
        let mut mask = None;
        let mut mctx = ModelHookContext {
            step: 1,
            static_system_prefix: "SYS",
            messages: &mut msgs,
            tools: &[],
            visible_tool_mask: &mut mask,
            pinned_constraints: &[],
            role: "reviewer",
        };
        p_clone.before_model(&ctx_clone, &mut mctx).await.unwrap()
    });

    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(!handle.is_finished(), "hot pause must wait asynchronously");

    // Advance mock clock by 900_000 ms (> yield_stagnation_secs_single = 600s) and resume.
    shared
        .clock_override_ms
        .store(t0 + 900_000, Ordering::Release);
    pause_tx
        .send(PauseState {
            paused: false,
            release_lock: false,
            cancelled: false,
            reason: None,
            updated_at_ms: Some(t0 + 900_000),
        })
        .unwrap();

    let decision = handle.await.unwrap();
    assert_eq!(decision, HookDecision::Continue);
    shared.read_state(|s| {
        assert_eq!(s.telemetry.total_paused_ms, 900_000);
        assert_eq!(s.telemetry.last_progress_ms, t0 + 900_000);
        assert!(!s.telemetry.yield_requested);
        assert_eq!(s.telemetry.stage, RadixStage::Stage1Fast);
    });

    // 2. Cold suspend (`release_lock=true`) while in Stage2AdvisorActive preserves exact stage and
    //    sets suspend_requested=true (NOT YieldSuggested / yield_requested!).
    shared.write_state(|s| {
        s.telemetry.stage = RadixStage::Stage2AdvisorActive;
        s.telemetry.stage2_entered_ms = Some(t0 + 905_000);
        s.record_observation(
            ScopedObservation {
                surface: "code://src/a.c#fn1".to_owned(),
                identity: "anonymous".to_owned(),
                condition: "default".to_owned(),
                outcome_code: Some(200),
                outcome_class: OutcomeClass::Success,
                raw_evidence_ref: "step:1".to_owned(),
                observed_at_step: 1,
                timestamp_ms: t0 + 905_000,
            },
            t0 + 905_000,
        );
    });
    shared
        .clock_override_ms
        .store(t0 + 910_000, Ordering::Release);
    pause_tx
        .send(PauseState {
            paused: true,
            release_lock: true,
            cancelled: false,
            reason: Some("cold_suspend".to_owned()),
            updated_at_ms: Some(t0 + 910_000),
        })
        .unwrap();

    let mut msgs2 = vec![ChatMessage::user("Work")];
    let mut mask2 = None;
    let mut mctx2 = ModelHookContext {
        step: 2,
        static_system_prefix: "SYS",
        messages: &mut msgs2,
        tools: &[],
        visible_tool_mask: &mut mask2,
        pinned_constraints: &[],
        role: "reviewer",
    };
    let cold_decision = plugin_arc.before_model(&ctx, &mut mctx2).await.unwrap();
    assert!(matches!(
        cold_decision,
        HookDecision::Block { ref reason } if reason == "pause_gate:suspend_release_lock"
    ));
    shared.read_state(|s| {
        assert!(s.telemetry.suspend_requested);
        assert!(!s.telemetry.yield_requested);
        assert_eq!(s.telemetry.stage, RadixStage::Stage2AdvisorActive);
    });
    let trace_body = std::fs::read_to_string(session_dir.join("radix_trace.jsonl")).unwrap();
    assert!(trace_body.contains("\"event\":\"suspend_release_lock\""));

    // 3. Exact-lineage resume restores Stage2AdvisorActive and clears suspend_requested!
    let (_tx2, rx2) = watch::channel(PauseState::default());
    let resumed = RadixControlPlugin::new(RadixControlConfig {
        state_path: Some(state_path),
        session_dir: Some(session_dir),
        ..Default::default()
    })
    .with_pause_receiver(rx2);
    resumed
        .shared_state()
        .clock_override_ms
        .store(t0 + 1_010_000, Ordering::Release);
    let mut start_res = make_start(dir.path(), BTreeMap::new());
    resumed.before_agent(&ctx, &mut start_res).await.unwrap();
    resumed.shared_state().read_state(|s| {
        assert_eq!(s.telemetry.stage, RadixStage::Stage2AdvisorActive);
        assert!(!s.telemetry.suspend_requested);
        assert_eq!(s.telemetry.total_paused_ms, 1_000_000);
        assert_eq!(s.telemetry.requeue_count, 0);
    });

    // Verify compensate_paused_duration direct helper shifts all active timestamps.
    let mut direct = RadixState::new(1000, 0, 0);
    direct.telemetry.stage2_entered_ms = Some(2000);
    direct.telemetry.advisor_absorbed_ms = Some(3000);
    direct.telemetry.last_advisor_call_ms = Some(2500);
    compensate_paused_duration(&mut direct, 500);
    assert_eq!(direct.telemetry.last_progress_ms, 1500);
    assert_eq!(direct.telemetry.started_at_ms, 1500);
    assert_eq!(direct.telemetry.stage2_entered_ms, Some(2500));
    assert_eq!(direct.telemetry.advisor_absorbed_ms, Some(3500));
    assert_eq!(direct.telemetry.last_advisor_call_ms, Some(3000));
    assert_eq!(direct.telemetry.total_paused_ms, 500);
}

#[tokio::test]
async fn m01_seven_languages_diff_seed_priority95_and_m16_asset_sync() {
    let dir = TempDir::new().unwrap();
    let repo = dir.path().join("repo");
    let session_dir = dir.path().join("session");
    let asset_session_dir = session_dir.join("assets");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(repo.join("include")).unwrap();
    std::fs::create_dir_all(repo.join("proto")).unwrap();
    std::fs::create_dir_all(repo.join("idl")).unwrap();

    std::fs::write(
        repo.join("src/parser.c"),
        "int parse_packet(const char *buf, int len) {\n    return 0;\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/router.cpp"),
        "void Router::dispatch(int cmd) {\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("include/ipc.h"),
        "extern int ipc_recv(int fd, void *out);\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("ApiController.cs"),
        "public class ApiController {\n    [HttpPost(\"/api/v1/upload\")]\n    public async Task Upload() {}\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("UserService.java"),
        "public class UserService {\n    @GetMapping(\"/users\")\n    public String listUsers() { return \"\"; }\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("proto/auth.proto"),
        "service AuthService {\n    rpc VerifyToken (TokenReq) returns (TokenResp);\n}\nmessage TokenReq { string tok = 1; }\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("idl/rpc.idl"),
        "interface IRpcEndpoint {\n    HRESULT ExecuteCommand(long id);\n};\n",
    )
    .unwrap();

    let (scanned, cands) = scan_code_surfaces(&repo, 64);
    assert_eq!(scanned, 7);
    for lang in [
        CodeLanguage::C,
        CodeLanguage::Cpp,
        CodeLanguage::Header,
        CodeLanguage::CSharp,
        CodeLanguage::Java,
        CodeLanguage::Protobuf,
        CodeLanguage::Idl,
    ] {
        assert!(
            cands.iter().any(|c| c.language == Some(lang)),
            "expected scanned surface for {lang:?}"
        );
    }

    // Wire M16 AssetSpacePlugin -> M17 RadixControlPlugin -> M01 sink seeding.
    let m16 = Arc::new(
        AssetSpacePlugin::new(AssetSpaceConfig {
            session_dir: Some(asset_session_dir.clone()),
            untrusted_repo: true,
            ..Default::default()
        })
        .with_redactor(Arc::new(Redactor::new(&["TOP_SECRET_VAL".to_owned()]))),
    );
    let m17 = RadixControlPlugin::new(RadixControlConfig {
        objective_mode: ObjectiveMode::Coverage,
        target_goals: 0,
        session_dir: Some(session_dir.clone()),
        state_path: Some(session_dir.join("radix_state.json")),
        untrusted_repo: true,
        ..Default::default()
    })
    .with_asset_sync(Arc::clone(&m16) as Arc<dyn AssetSyncProvider>);

    let ctx = make_ctx(&repo, None);
    let mut start = make_start(&repo, BTreeMap::new());
    m16.before_agent(&ctx, &mut start).await.unwrap();
    m17.before_agent(&ctx, &mut start).await.unwrap();

    let sink = m17.frontier_sink_handle();
    let code_rep = seed_code_surfaces_via_sink(
        ctx.blackboard.as_ref(),
        sink.as_ref(),
        &repo,
        64,
        None,
        &ctx.agent_id,
    )
    .await
    .unwrap();
    assert!(code_rep.surfaces_discovered >= 7);

    let diff = "\
diff --git a/src/parser.c b/src/parser.c
index 1111111..2222222 100644
--- a/src/parser.c
+++ b/src/parser.c
@@ -1,3 +1,4 @@
+int parse_header_v2(const char *buf, int len) {
     return 0;
 }
diff --git a/ApiController.cs b/ApiController.cs
index 1111111..2222222 100644
--- a/ApiController.cs
+++ b/ApiController.cs
@@ -2,3 +2,4 @@ public class ApiController {
+    [HttpPost(\"/api/v2/import\")]
     public async Task Upload() {}
";
    let diff_rep = seed_diff_surfaces(
        &repo,
        diff,
        sink.as_ref(),
        ctx.blackboard.as_ref(),
        &ctx.agent_id,
    )
    .await
    .unwrap();
    assert_eq!(diff_rep.files_in_diff, 2);
    assert_eq!(diff_rep.hunks_parsed, 2);
    assert!(diff_rep.surfaces_discovered >= 2);

    m17.shared_state().read_state(|s| {
        let diff_entry = s
            .frontier
            .iter()
            .find(|e| e.surface == "code://src/parser.c#parse_header_v2")
            .expect("diff hunk surface must be in M17 frontier");
        assert_eq!(diff_entry.priority, DIFF_HUNK_PRIORITY);
    });

    // Test Sink reopen trigger + M16 secret non-promotion & untrusted containment.
    sink.ingest_records(
        ctx.blackboard.as_ref(),
        &[BridgeSinkRecord {
            uri: "code://src/parser.c#parse_packet".to_owned(),
            dims: vec!["input_validation".to_owned()],
            trust: "confirmed".to_owned(),
            meta: None,
        }
        .with_vantage("unauth")
        .with_reopen_trigger(json!({"kind": "new_vantage", "vantage": "admin"}))],
        &[],
        None,
        &ctx.agent_id,
    )
    .await
    .unwrap();

    // Sync secret + normal items into M16; verify secret is stored with Sensitivity::Secret,
    // redacted, and excluded from pull_startup_context & render_compact_asset_index.
    let sync_rep = m16
        .sync_frontier_assets(
            &ctx,
            &[
                BridgeAssetInput {
                    title: "Secret token TOP_SECRET_VAL".to_owned(),
                    kind: "secret".to_owned(),
                    status: "verified".to_owned(),
                    vantage: "admin".to_owned(),
                    scope_dims: vec!["secret".to_owned()],
                    summary: Some("raw TOP_SECRET_VAL".to_owned()),
                    location: None,
                    evidence_event_id: None,
                    source_unit_id: None,
                },
                BridgeAssetInput {
                    title: "code://src/parser.c#parse_header_v2".to_owned(),
                    kind: "surface".to_owned(),
                    status: "discovered".to_owned(),
                    vantage: "unauth".to_owned(),
                    scope_dims: vec!["input_validation".to_owned()],
                    summary: Some("diff hunk priority 95".to_owned()),
                    location: Some("src/parser.c".to_owned()),
                    evidence_event_id: None,
                    source_unit_id: None,
                },
            ],
        )
        .await
        .unwrap();
    assert_eq!(sync_rep.upserted_ids.len(), 2);

    let session_store = AssetStore::open(&asset_session_dir, AssetScope::Session).unwrap();
    let stored = session_store.list(None, None, 100).unwrap();
    let secret_rec = stored
        .iter()
        .find(|a| a.sensitivity == Sensitivity::Secret)
        .expect("secret item must stay Sensitivity::Secret");
    assert!(!secret_rec.title.contains("TOP_SECRET_VAL"));

    let pulled = m16.pull_startup_context(&ctx, 50).await.unwrap();
    assert!(pulled.iter().all(|p| !p.title.contains("redacted-secret") && p.kind != "secret"));
    assert!(pulled.iter().any(|p| p.title == "code://src/parser.c#parse_header_v2"));

    let compact = m16.render_compact_asset_index(&ctx, 800).await.unwrap().unwrap();
    assert!(!compact.contains("TOP_SECRET_VAL"));
    assert!(compact.chars().count() <= 803);

    // Untrusted containment check: session_dir inside untrusted repo must fail closed.
    let unsafe_m16 = AssetSpacePlugin::new(AssetSpaceConfig {
        session_dir: Some(repo.join(".qioqio/assets")),
        untrusted_repo: true,
        ..Default::default()
    });
    let err = unsafe_m16
        .sync_frontier_assets(
            &ctx,
            &[BridgeAssetInput {
                title: "x".to_owned(),
                kind: "surface".to_owned(),
                status: "discovered".to_owned(),
                vantage: String::new(),
                scope_dims: Vec::new(),
                summary: None,
                location: None,
                evidence_event_id: None,
                source_unit_id: None,
            }],
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::SafetyViolation(_)));

    // Verify M16 also blocks direct Secret promotion via AssetStore::put + promote_to.
    let project_store = AssetStore::open(dir.path().join("project_assets"), AssetScope::Project).unwrap();
    let mut sec_input = NewAssetInput::inline(qioqio_assets::AssetKind::Note, "secret-key", "abc");
    sec_input.sensitivity = Sensitivity::Secret;
    let sec_asset = session_store.put(sec_input).unwrap();
    assert!(session_store.promote_to(&sec_asset.id, &project_store).is_err());

    let mut outcome = make_outcome(&ctx);
    m17.after_agent(&ctx, &mut outcome).await.unwrap();

    // Verify ExactSearchPlugin::tools gating & byte-identical SeedCodeSurfacesTool schema.
    use qioqio_plugins::m01_exact_search::{ExactSearchConfig, ExactSearchPlugin};
    let m01_default = ExactSearchPlugin::new(ExactSearchConfig {
        enable_surface_seed: true,
        ..Default::default()
    })
    .with_frontier_sink(Arc::clone(&sink));
    let default_tools = m01_default.tools();
    let default_names: Vec<String> = default_tools.iter().map(|t| t.spec().name).collect();
    assert_eq!(
        default_names,
        vec!["audited_rg", "ast_grep_wrapper", "seed_code_surfaces"]
    );
    let seed_spec = default_tools
        .iter()
        .find(|t| t.spec().name == "seed_code_surfaces")
        .unwrap()
        .spec();
    let props = seed_spec.parameters_schema["properties"].as_object().unwrap();
    assert_eq!(props.len(), 2);
    assert!(props.contains_key("path"));
    assert!(props.contains_key("max_files"));

    let m01_diff = ExactSearchPlugin::new(ExactSearchConfig {
        enable_surface_seed: true,
        enable_diff_seed: true,
        ..Default::default()
    })
    .with_frontier_sink(Arc::clone(&sink));
    let diff_names: Vec<String> = m01_diff.tools().into_iter().map(|t| t.spec().name).collect();
    assert_eq!(
        diff_names,
        vec![
            "audited_rg",
            "ast_grep_wrapper",
            "seed_code_surfaces",
            "seed_diff_surfaces"
        ]
    );
}

#[tokio::test]
async fn m15_fact_curator_modes_dedup_prune_redact_and_async_flush() {
    let dir = TempDir::new().unwrap();
    let facts_dir = dir.path().join("facts_home");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let store = FactStore::open_dir(&facts_dir).unwrap();
    let ctx = make_ctx(&ws, None);
    let sid = ctx.session_id.to_string();
    let origin = OriginRef::agent("m", "reviewer", &sid, "zda");

    // 1. Active baseline fact (duplicate target).
    let (active_fact, _) = store
        .record_fact(NewFactInput {
            vault: "engagement/zda".to_owned(),
            visibility: Visibility::Private,
            kind: FactKind::Invariant,
            title: "Frame size bound".to_owned(),
            claim: "Parser rejects frames > 4096 bytes".to_owned(),
            excerpt: None,
            surface: "code://src/parser.c#parse_packet".to_owned(),
            dimension: Default::default(),
            sub_anchors: Vec::new(),
            scope: ScopeSpec::default(),
            testability: Default::default(),
            requested_status: Some(VerificationStatus::Observed),
            lifecycle: Some(LifecycleState::Active),
            closure_proof: None,
            tested_scope: None,
            untested_gap: None,
            outcome_class: Default::default(),
            wait_condition: None,
            skill_refs: Vec::new(),
            tags: Vec::new(),
            origin: origin.clone(),
            evidence: vec![NewEvidenceInput {
                relation: Default::default(),
                evidence_kind: EvidenceKind::StaticCitation,
                locator: "src/parser.c:10".to_owned(),
                content_sha256: None,
                summary: "checked".to_owned(),
                upstream_lineage_key: None,
                ext: Default::default(),
            }],
            host_verified_evidence: false,
            source_bundle_id: None,
            ext: Default::default(),
        })
        .unwrap();

    // 2. Staged duplicate of active fact.
    let (dup_staged, _) = store
        .record_fact(NewFactInput {
            vault: "engagement/zda".to_owned(),
            visibility: Visibility::Private,
            kind: FactKind::Invariant,
            title: "Frame size bound".to_owned(),
            claim: "Parser rejects frames > 4096 bytes".to_owned(),
            excerpt: None,
            surface: "code://src/parser.c#parse_packet".to_owned(),
            dimension: Default::default(),
            sub_anchors: Vec::new(),
            scope: ScopeSpec::default(),
            testability: Default::default(),
            requested_status: Some(VerificationStatus::Observed),
            lifecycle: Some(LifecycleState::Staged),
            closure_proof: None,
            tested_scope: None,
            untested_gap: None,
            outcome_class: Default::default(),
            wait_condition: None,
            skill_refs: Vec::new(),
            tags: Vec::new(),
            origin: origin.clone(),
            evidence: vec![NewEvidenceInput {
                relation: Default::default(),
                evidence_kind: EvidenceKind::StaticCitation,
                locator: "src/parser.c:10".to_owned(),
                content_sha256: None,
                summary: "dup".to_owned(),
                upstream_lineage_key: None,
                ext: Default::default(),
            }],
            host_verified_evidence: false,
            source_bundle_id: None,
            ext: Default::default(),
        })
        .unwrap();

    // 3. Staged grounded fact containing secret literal -> redacted + approved to Active.
    let (good_staged, _) = store
        .record_fact(NewFactInput {
            vault: "engagement/zda".to_owned(),
            visibility: Visibility::Private,
            kind: FactKind::Mechanism,
            title: "Auth bypass on /upload".to_owned(),
            claim: "Missing auth check when header X-Key=SECRET_LITERAL_999".to_owned(),
            excerpt: None,
            surface: "code://ApiController.cs#Upload".to_owned(),
            dimension: Default::default(),
            sub_anchors: Vec::new(),
            scope: ScopeSpec::default(),
            testability: Default::default(),
            requested_status: Some(VerificationStatus::Observed),
            lifecycle: Some(LifecycleState::Staged),
            closure_proof: None,
            tested_scope: None,
            untested_gap: None,
            outcome_class: Default::default(),
            wait_condition: None,
            skill_refs: Vec::new(),
            tags: Vec::new(),
            origin: origin.clone(),
            evidence: vec![NewEvidenceInput {
                relation: Default::default(),
                evidence_kind: EvidenceKind::StaticCitation,
                locator: "ApiController.cs:3".to_owned(),
                content_sha256: None,
                summary: "observed".to_owned(),
                upstream_lineage_key: None,
                ext: Default::default(),
            }],
            host_verified_evidence: false,
            source_bundle_id: None,
            ext: Default::default(),
        })
        .unwrap();

    // 4. Staged zero-evidence hypothesis -> pruned (retracted).
    let (empty_staged, _) = store
        .record_fact(NewFactInput {
            vault: "engagement/zda".to_owned(),
            visibility: Visibility::Private,
            kind: FactKind::Hypothesis,
            title: "Ungrounded guess".to_owned(),
            claim: "Maybe overflow somewhere".to_owned(),
            excerpt: None,
            surface: "code://src/unknown.c#foo".to_owned(),
            dimension: Default::default(),
            sub_anchors: Vec::new(),
            scope: ScopeSpec::default(),
            testability: Default::default(),
            requested_status: Some(VerificationStatus::Hypothesis),
            lifecycle: Some(LifecycleState::Staged),
            closure_proof: None,
            tested_scope: None,
            untested_gap: None,
            outcome_class: Default::default(),
            wait_condition: None,
            skill_refs: Vec::new(),
            tags: Vec::new(),
            origin,
            evidence: Vec::new(),
            host_verified_evidence: false,
            source_bundle_id: None,
            ext: Default::default(),
        })
        .unwrap();

    let redactor = Redactor::new(&["SECRET_LITERAL_999".to_owned()]);
    let dry = curate_session_facts(&store, Some(&sid), &redactor, true).unwrap();
    assert_eq!(dry.staged_scanned, 3);
    assert_eq!(dry.deduplicated_count, 1);
    assert_eq!(dry.approved_count, 1);
    assert_eq!(dry.pruned_count, 1);
    assert_eq!(dry.redacted_count, 1);
    assert_eq!(
        store.get_fact(&good_staged.id).unwrap().lifecycle,
        LifecycleState::Staged,
        "dry_run must not mutate store"
    );

    // Run OnStopAsync via FactCloudPlugin::after_agent + flush_pending_curator!
    let m15 = FactCloudPlugin::with_store(
        FactCloudPluginConfig {
            facts_dir,
            read_vaults: vec!["engagement/zda".to_owned()],
            write_vault: "engagement/zda".to_owned(),
            curator_mode: FactCuratorMode::OnStopAsync,
            curator_timeout_ms: 5_000,
            ..Default::default()
        },
        store.clone(),
    )
    .with_redactor(Arc::new(redactor));

    let mut outcome = make_outcome(&ctx);
    m15.after_agent(&ctx, &mut outcome).await.unwrap();
    assert!(m15.flush_pending_curator(Duration::from_secs(5)).await);

    let approved = store.get_fact(&good_staged.id).unwrap();
    assert_eq!(approved.lifecycle, LifecycleState::Active);
    assert!(!approved.claim.contains("SECRET_LITERAL_999"));

    let dup_after = store.get_fact(&dup_staged.id).unwrap();
    assert_eq!(dup_after.verification_status, VerificationStatus::Superseded);
    assert_eq!(dup_after.merged_into.as_deref(), Some(active_fact.id.as_str()));

    let pruned_after = store.get_fact(&empty_staged.id).unwrap();
    assert_eq!(pruned_after.lifecycle, LifecycleState::Archived);

    let search = store
        .search(&FactQuery {
            query: "Auth bypass".to_owned(),
            vaults: vec!["engagement/zda".to_owned()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(search.total_matched, 1);

    // Verify zero-day-audit.toml configures M15 read-only (`allow_agent_writes = false`) +
    // `curator_mode = "on_stop_async"` and `SKILL.md` omits M15 write tools.
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let profile_raw = std::fs::read_to_string(manifest_dir.join("../../profiles/scenarios/zero-day-audit.toml")).unwrap();
    let m15_section = profile_raw
        .split("[plugins.config.m15_fact_cloud]")
        .nth(1)
        .and_then(|s| s.split("\n[").next())
        .expect("m15_fact_cloud section in zero-day-audit.toml");
    assert!(m15_section.contains("allow_agent_writes = false"));
    assert!(m15_section.contains("curator_mode = \"on_stop_async\""));
    let skill_raw = std::fs::read_to_string(manifest_dir.join("../../skills/zero-day-audit/SKILL.md")).unwrap();
    assert!(!skill_raw.contains("fact_record"));
    assert!(!skill_raw.contains("fact_revise"));

    let ro_m15 = FactCloudPlugin::new(FactCloudPluginConfig {
        allow_agent_writes: false,
        curator_mode: FactCuratorMode::OnStopAsync,
        ..Default::default()
    });
    let ro_tool_names: Vec<String> = ro_m15.tools().into_iter().map(|t| t.spec().name).collect();
    assert_eq!(ro_tool_names, vec!["fact_search", "fact_get", "fact_graph"]);
}

#[tokio::test]
async fn subdir_seed_preserves_workspace_relative_paths_and_m17_passively_tracks_code_reads() {
    use qioqio_core::{ToolCallId, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput};
    use qioqio_plugins::m01_exact_search::seed_code_surfaces_via_sink_relative;

    let tmp = TempDir::new().unwrap();
    let sub = tmp.path().join("bridge-src");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(
        sub.join("Vault.sol"),
        "contract Vault {\n    function deposit() external {}\n    function withdraw() external {}\n}\n",
    )
    .unwrap();

    let ctx = make_ctx(tmp.path(), None);
    let radix = RadixControlPlugin::new(RadixControlConfig {
        objective_mode: ObjectiveMode::Coverage,
        target_goals: 0,
        ..RadixControlConfig::default()
    });
    let sink = radix.frontier_sink_handle();
    let report = seed_code_surfaces_via_sink_relative(
        ctx.blackboard.as_ref(),
        sink.as_ref(),
        &sub,
        tmp.path(),
        64,
        Some("seed-call"),
        &ctx.agent_id,
    )
    .await
    .unwrap();
    assert_eq!(report.surfaces_discovered, 2);

    let state_after_seed = radix.shared_state().snapshot();
    assert!(
        state_after_seed
            .frontier
            .iter()
            .any(|e| e.surface == "bridge-src/Vault.sol::deposit"),
        "subdir seed must keep workspace-relative path: {:?}",
        state_after_seed.frontier
    );
    assert_eq!(state_after_seed.telemetry.frontier_covered, 0);

    // Simulate reading ONLY lines containing `deposit` (not `withdraw`).
    let tool_ctx = ToolContext::new(
        ctx.session_id.clone(),
        ctx.agent_id.clone(),
        tmp.path().to_path_buf(),
    );
    let read_call = ToolCallSpec {
        call_id: ToolCallId::from("call-read-1"),
        name: "read".to_owned(),
        arguments: json!({ "path": "bridge-src/Vault.sol", "offset": 1, "limit": 2 }),
        opaque_state: None,
    };
    let next = ToolCallNext::new(|_call| {
        Box::pin(async {
            Ok(ToolOutput::ok(
                "1: contract Vault {\n2:     function deposit() external {}\n",
            ))
        })
    });
    let _ = radix
        .wrap_tool_call(&ctx, &tool_ctx, read_call, next)
        .await
        .unwrap();

    let snap = radix.shared_state().snapshot();
    assert_eq!(snap.telemetry.frontier_covered, 1);
    assert_eq!(snap.telemetry.frontier_total, 2);
    let dep = snap
        .frontier
        .iter()
        .find(|e| e.surface == "bridge-src/Vault.sol::deposit")
        .unwrap();
    let wd = snap
        .frontier
        .iter()
        .find(|e| e.surface == "bridge-src/Vault.sol::withdraw")
        .unwrap();
    assert_eq!(dep.status, FrontierStatus::Explored);
    assert_eq!(wd.status, FrontierStatus::Unexplored);
}

#[tokio::test]
async fn solidity_multiline_seeder_skips_interfaces_and_sink_defer_updates_in_place() {
    use qioqio_core::{ToolCallId, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput};
    use qioqio_plugins::m01_exact_search::seed_code_surfaces_via_sink_relative;

    let tmp = TempDir::new().unwrap();
    let bridge_dir = tmp.path().join("contracts/shared/bridge");
    let iface_dir = tmp.path().join("contracts/layer1/iface");
    std::fs::create_dir_all(&bridge_dir).unwrap();
    std::fs::create_dir_all(&iface_dir).unwrap();

    // Multi-line formatted Solidity implementation (forge fmt style) + pure interface + abstract decl.
    std::fs::write(
        bridge_dir.join("Bridge.sol"),
        r#"
// function fakeComment() external {}
abstract contract BaseBridge {
    function unimplementedDecl(uint256 x) external virtual;
}
contract Bridge is BaseBridge {
    function processMessage(
        bytes calldata _message,
        bytes calldata _proof
    )
        external
        returns (bool ok_)
    {
        return _message.length > 0 && _proof.length > 0;
    }

    receive() external payable {}

    function _internalHelper() internal pure returns (uint256) {
        return 1;
    }
}
"#,
    )
    .unwrap();
    std::fs::write(
        iface_dir.join("IBondManager.sol"),
        r#"
interface IBondManager {
    function deposit(address _user, uint256 _amount) external;
    function cancelWithdrawal(address _user) external;
}
"#,
    )
    .unwrap();

    let sink_file = tmp.path().join("frontier_sink.jsonl");
    let ctx = make_ctx(tmp.path(), None);
    let radix = RadixControlPlugin::new(RadixControlConfig {
        objective_mode: ObjectiveMode::Coverage,
        target_goals: 0,
        sink_path: Some(sink_file.clone()),
        ..RadixControlConfig::default()
    });
    let sink = radix.frontier_sink_handle();
    let report = seed_code_surfaces_via_sink_relative(
        ctx.blackboard.as_ref(),
        sink.as_ref(),
        &tmp.path().join("contracts"),
        tmp.path(),
        64,
        Some("seed-sol"),
        &ctx.agent_id,
    )
    .await
    .unwrap();

    let snap = radix.shared_state().snapshot();
    let surfaces: Vec<&str> = snap.frontier.iter().map(|e| e.surface.as_str()).collect();
    assert_eq!(report.surfaces_discovered, 2, "expected processMessage + receive, got: {surfaces:?}");
    assert!(surfaces.contains(&"contracts/shared/bridge/Bridge.sol::processMessage"));
    assert!(surfaces.contains(&"contracts/shared/bridge/Bridge.sol::receive"));
    assert!(
        !surfaces.iter().any(|s| s.contains("IBondManager") || s.contains("fakeComment") || s.contains("unimplementedDecl") || s.contains("_internalHelper")),
        "interfaces, comments, bodyless decls, and internal fns must not be seeded: {surfaces:?}"
    );

    // Append `record_kind: "close"` (with `code://` + `#` notation) and `record_kind: "defer"`
    // with `code://` file wildcard prefix to verify cross-notation in-place updates with zero
    // duplicates AND that wildcard defer preserves already-`Explored` entries.
    std::fs::write(
        &sink_file,
        concat!(
            "{\"record_kind\":\"close\",\"uri\":\"code://contracts/shared/bridge/Bridge.sol#processMessage\"}\n",
            "{\"record_kind\":\"defer\",\"uri\":\"code://contracts/shared/bridge/Bridge.sol*\"}\n",
        ),
    )
    .unwrap();

    // Trigger sink ingestion through a normal tool call.
    let tool_ctx = ToolContext::new(
        ctx.session_id.clone(),
        ctx.agent_id.clone(),
        tmp.path().to_path_buf(),
    );
    let _ = radix
        .wrap_tool_call(
            &ctx,
            &tool_ctx,
            ToolCallSpec {
                call_id: ToolCallId::from("call-sink-1"),
                name: "bash_pty".to_owned(),
                arguments: json!({"command": "echo ok"}),
                opaque_state: None,
            },
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("ok")) })),
        )
        .await
        .unwrap();

    let after = radix.shared_state().snapshot();
    // No duplicate entries created; original `access_control` rows updated in place!
    assert_eq!(after.frontier.len(), 2, "must update existing rows in place without duplicates: {:?}", after.frontier);
    let pm = after
        .frontier
        .iter()
        .find(|e| e.surface == "contracts/shared/bridge/Bridge.sol::processMessage")
        .unwrap();
    let recv = after
        .frontier
        .iter()
        .find(|e| e.surface == "contracts/shared/bridge/Bridge.sol::receive")
        .unwrap();
    assert_eq!(pm.status, FrontierStatus::Explored);
    assert_eq!(recv.status, FrontierStatus::Deferred);
    assert_eq!(after.telemetry.frontier_covered, 1);

    // Stop gate must now pass cleanly!
    let stop_ctx = StopContext {
        stop_retry_count: 0,
        max_stop_retries: 3,
        last_response: None,
        last_head_event_id: None,
        work_dir: tmp.path().to_path_buf(),
        diagnostics: Vec::new(),
    };
    assert_eq!(radix.on_stop(&ctx, &stop_ctx).await.unwrap(), HookDecision::Continue);
}

#[test]
fn m17_cross_format_code_surface_dedup_all_statuses_and_vantages() {
    let mut state = RadixState::new(1_000, 0, 0);

    // 1. Seed `path::sym` baseline (`vantage=""`) and verify `code://path#sym` `Unexplored`
    // deduplicates in place instead of spawning a duplicate row.
    let (created, updated) = state.upsert_frontier_entry_status(
        "contracts/Router.sol::ccipSend",
        "access_control",
        "",
        80,
        FrontierStatus::Unexplored,
        1_000,
    );
    assert!(created && !updated);
    assert_eq!(state.frontier.len(), 1);

    let (created, updated) = state.upsert_frontier_entry_status(
        "code://contracts/Router.sol#ccipSend",
        "semantic",
        "",
        85,
        FrontierStatus::Unexplored,
        1_050,
    );
    assert!(!created && updated, "cross-format Unexplored must update in place");
    assert_eq!(state.frontier.len(), 1);
    assert_eq!(state.frontier[0].priority, 85);

    // 2. Untagged `vantage=""` baseline adopts first non-empty vantage (`unauth`) in place,
    // while a second distinct non-empty vantage (`auth_user`) creates a separate row.
    let (created, updated) = state.upsert_frontier_entry_status(
        "code://contracts/Router.sol#ccipSend",
        "authority",
        "unauth",
        90,
        FrontierStatus::Unexplored,
        1_100,
    );
    assert!(!created && updated);
    assert_eq!(state.frontier.len(), 1);
    assert_eq!(state.frontier[0].vantage, "unauth");

    let (created, _) = state.upsert_frontier_entry_status(
        "contracts/Router.sol::ccipSend",
        "authority",
        "auth_user",
        90,
        FrontierStatus::Unexplored,
        1_150,
    );
    assert!(created, "distinct non-empty vantage must remain separate");
    assert_eq!(state.frontier.len(), 2);

    // 3. Mark both Explored; subsequent cross-format `Unexplored` must NOT create a duplicate
    // or regress `Explored` -> `Unexplored`.
    state.upsert_frontier_entry_status(
        "code://contracts/Router.sol#ccipSend",
        "default",
        "",
        90,
        FrontierStatus::Explored,
        1_200,
    );
    assert!(state.frontier.iter().all(|e| e.status == FrontierStatus::Explored));

    let (created, updated) = state.upsert_frontier_entry_status(
        "code://contracts/Router.sol#ccipSend",
        "semantic",
        "",
        95,
        FrontierStatus::Unexplored,
        1_250,
    );
    assert!(!created && !updated);
    assert_eq!(state.frontier.len(), 2);
    assert!(state.frontier.iter().all(|e| e.status == FrontierStatus::Explored));

    // 4. Cross-format `Reopened` transitions in place without duplicating.
    let (created, updated) = state.upsert_frontier_entry_status(
        "code://contracts/Router.sol#ccipSend",
        "default",
        "unauth",
        95,
        FrontierStatus::Reopened,
        1_300,
    );
    assert!(!created && updated);
    assert_eq!(state.frontier.len(), 2);
    assert_eq!(state.frontier[0].status, FrontierStatus::Reopened);
    assert_eq!(state.frontier[0].reopen_count, 1);

    // 5. Cross-format `defer_frontier` closes `path::sym` when called with `code://path#sym`.
    state.upsert_frontier_entry_status(
        "contracts/pools/extractors/AdvancedPoolHooksExtractor.sol::extract",
        "access_control",
        "",
        85,
        FrontierStatus::Unexplored,
        1_350,
    );
    assert!(state.defer_frontier(
        "code://contracts/pools/extractors/AdvancedPoolHooksExtractor.sol#extract",
        "",
        Some("deferred".to_owned()),
        1_400,
    ));
    let ext = state
        .frontier
        .iter()
        .find(|e| e.surface.contains("AdvancedPoolHooksExtractor"))
        .unwrap();
    assert_eq!(ext.status, FrontierStatus::Deferred);
}

#[tokio::test]
async fn m17_coverage_mapper_and_sink_drop_hallucinated_code_surfaces_and_dedup() {
    use async_trait::async_trait;
    use qioqio_core::{
        CoreResult, FinishReason, LlmProvider, LlmRequest, LlmResponse, ToolCallId, ToolCallNext,
        ToolCallSpec, ToolContext, ToolOutput,
    };

    struct StaticMapperLlm {
        payload: String,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait]
    impl LlmProvider for StaticMapperLlm {
        fn provider_id(&self) -> &str {
            "mock-mapper"
        }

        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            self.calls.fetch_add(1, Ordering::AcqRel);
            Ok(LlmResponse {
                model: request.model,
                content: self.payload.clone(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }

    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    let contracts = ws.join("contracts");
    let extractors = contracts.join("pools/extractors");
    std::fs::create_dir_all(&extractors).unwrap();
    std::fs::write(
        contracts.join("Router.sol"),
        "contract Router {\n    function ccipSend() external {}\n    function routeMessage() external {}\n}\n",
    )
    .unwrap();
    std::fs::write(
        extractors.join("AdvancedPoolHooksExtractor.sol"),
        "contract AdvancedPoolHooksExtractor {\n    function extract() external {}\n}\n",
    )
    .unwrap();

    let mapper_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mapper_llm = Arc::new(StaticMapperLlm {
        payload: json!({
            "surfaces": [
                {"surface": "code://contracts/Router.sol#ccipSend", "condition": "semantic", "priority": 90},
                {"surface": "code://contracts/Router.sol#manualExecution", "condition": "semantic", "priority": 95},
                {"surface": "code://contracts/NonExistent.sol#phantom", "condition": "semantic", "priority": 95},
                {"surface": "code://contracts/Router.sol#routeMessage", "condition": "semantic", "priority": 88}
            ],
            "identities": [],
            "pivot_hosts": [],
            "reopen_surfaces": [
                "code://contracts/Router.sol#getValidChainIdAndAllowList"
            ],
            "raw_evidence_refs": []
        })
        .to_string(),
        calls: Arc::clone(&mapper_calls),
    });

    let sink_file = tmp.path().join("frontier_sink.jsonl");
    let radix = RadixControlPlugin::new(RadixControlConfig {
        objective_mode: ObjectiveMode::Coverage,
        target_goals: 0,
        sink_path: Some(sink_file.clone()),
        mapper_enabled: true,
        mapper_min_elapsed_secs: 0,
        mapper_min_steps: 1,
        mapper_interval_steps: 1,
        ..RadixControlConfig::default()
    })
    .with_mapper_llm(mapper_llm, "mock-flash");

    let ctx = make_ctx(&ws, None);
    let mut start = make_start(&ws, BTreeMap::new());
    radix.before_agent(&ctx, &mut start).await.unwrap();

    // Seed `ccipSend` as already Explored (`path::sym`) and `extract` as Unexplored (`path::sym`).
    radix.shared_state().write_state(|s| {
        s.upsert_frontier_entry_status(
            "contracts/Router.sol::ccipSend",
            "access_control",
            "",
            85,
            FrontierStatus::Explored,
            1_000,
        );
        s.upsert_frontier_entry_status(
            "contracts/pools/extractors/AdvancedPoolHooksExtractor.sol::extract",
            "access_control",
            "",
            85,
            FrontierStatus::Unexplored,
            1_000,
        );
    });

    // Write both a hallucinated Unexplored code surface and a valid cross-format defer into sink.
    std::fs::write(
        &sink_file,
        concat!(
            "{\"uri\":\"code://contracts/Router.sol#manualExecution\",\"dims\":[\"ledger\"],\"vantage\":\"unauth\",\"priority\":95}\n",
            "{\"record_kind\":\"defer\",\"uri\":\"code://contracts/pools/extractors/AdvancedPoolHooksExtractor.sol#extract\"}\n",
        ),
    )
    .unwrap();

    let tool_ctx = ToolContext::new(ctx.session_id.clone(), ctx.agent_id.clone(), ws.clone());
    let _ = radix
        .wrap_tool_call(
            &ctx,
            &tool_ctx,
            ToolCallSpec {
                call_id: ToolCallId::from("call-map-1"),
                name: "bash_pty".to_owned(),
                arguments: json!({"command": "echo inspect"}),
                opaque_state: None,
            },
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("ok")) })),
        )
        .await
        .unwrap();

    // Wait for async semantic mapper completion.
    let shared = radix.shared_state();
    for _ in 0..40 {
        if mapper_calls.load(Ordering::Acquire) > 0
            && !shared.mapper_in_flight.load(Ordering::Acquire)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(mapper_calls.load(Ordering::Acquire), 1);

    let snap = shared.snapshot();
    // No hallucinated files or symbols may enter the frontier from either mapper or sink.
    assert!(
        !snap.frontier.iter().any(|e| {
            e.surface.contains("manualExecution")
                || e.surface.contains("getValidChainIdAndAllowList")
                || e.surface.contains("NonExistent.sol")
        }),
        "hallucinated code surfaces must be dropped, got: {:?}",
        snap.frontier
    );
    // `ccipSend` must NOT be duplicated or regressed from Explored.
    let ccip_entries: Vec<_> = snap
        .frontier
        .iter()
        .filter(|e| e.surface.contains("ccipSend"))
        .collect();
    assert_eq!(ccip_entries.len(), 1, "ccipSend must not duplicate across URI formats: {ccip_entries:?}");
    assert_eq!(ccip_entries[0].status, FrontierStatus::Explored);

    // `extract` must be deferred in place via cross-format sink defer.
    let ext = snap
        .frontier
        .iter()
        .find(|e| e.surface.contains("AdvancedPoolHooksExtractor"))
        .unwrap();
    assert_eq!(ext.status, FrontierStatus::Deferred);

    // Valid new real symbol `routeMessage` MUST be accepted.
    let route = snap
        .frontier
        .iter()
        .find(|e| e.surface.contains("routeMessage"))
        .expect("valid real symbol routeMessage must be inserted by mapper");
    assert_eq!(route.status, FrontierStatus::Unexplored);

    // Closing `routeMessage` allows Coverage stop-gate to pass cleanly with zero phantom retries.
    shared.write_state(|s| {
        s.upsert_frontier_entry_status(
            "contracts/Router.sol::routeMessage",
            "default",
            "",
            88,
            FrontierStatus::Explored,
            2_000,
        );
    });
    let stop_ctx = StopContext {
        stop_retry_count: 0,
        max_stop_retries: 3,
        last_response: None,
        last_head_event_id: None,
        work_dir: ws,
        diagnostics: Vec::new(),
    };
    assert_eq!(radix.on_stop(&ctx, &stop_ctx).await.unwrap(), HookDecision::Continue);
}
