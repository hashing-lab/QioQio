#[path = "common/mod.rs"]
mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use clap::Parser;
use qioqio_assets::{AssetScope, AssetStore, Sensitivity};
use qioqio_cli::commands::{Cli, Commands, RunArgs};
use qioqio_cli::wiring::{exec_run, exec_run_with_resume_continue, load_effective_profile};
use qioqio_core::{
    AgentId, AgentRunOutcome, AgentStartContext, BudgetLimits, ChatMessage, CompactContext,
    DefaultSessionState, ExecutorKind, HarnessPlugin, HookDecision, InMemoryBlackboardStore,
    InMemoryEventLog, ModelHookContext, PluginContext, RunTermination, SessionId, StopContext,
    TaskId, TokenUsage, probe_active_session_owner,
};
use qioqio_facts::{
    EvidenceKind, FactKind, FactQuery, FactStore, LifecycleState, NewEvidenceInput, NewFactInput,
    OriginRef, ScopeSpec, VerificationStatus, Visibility,
};
use qioqio_plugins::m01_exact_search::{
    CodeLanguage, DIFF_HUNK_PRIORITY, scan_code_surfaces, seed_code_surfaces_via_sink,
    seed_diff_surfaces,
};
use qioqio_plugins::m02_progressive_skills::{
    M02PolicyOptions, ProgressiveSkillsConfig, ProgressiveSkillsPlugin,
};
use qioqio_plugins::m05_context_hygiene::{ContextHygieneConfig, ContextHygienePlugin};
use qioqio_plugins::m10_safety_guard::Redactor;
use qioqio_plugins::m15_fact_cloud::{
    FactCloudPlugin, FactCloudPluginConfig, FactCuratorMode, curate_facts_dir,
};
use qioqio_plugins::m16_asset_space::{AssetSpaceConfig, AssetSpacePlugin};
use qioqio_plugins::m17_radix_control::{
    FrontierStatus, ObjectiveMode, OutcomeClass, RadixControlConfig, RadixControlPlugin,
    RadixStage, RadixState, ScopedObservation, YieldReason,
};
use qioqio_plugins::state_bridge::{
    AssetSyncProvider, BridgeAssetInput, BridgeSinkRecord, CompactionFatigueCounter, PauseState,
};
use qioqio_profiles::DriverKind;
use qioqio_profiles::schema::plugins::{
    FactCuratorMode as ProfileFactCuratorMode, RadixObjectiveMode,
};
use serde_json::{Value, json};
use tokio::sync::watch;

use common::{
    HarnessCmd, MockScriptBuilder, TestDir, count_payload_type, profiles_dir, read_events_jsonl,
    read_head_file, tool_call, workspace_root,
};

fn build_seven_lang_fixture(repo: &Path) -> String {
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(repo.join("include")).unwrap();
    std::fs::create_dir_all(repo.join("proto")).unwrap();
    std::fs::create_dir_all(repo.join("idl")).unwrap();

    std::fs::write(
        repo.join("src/parser.c"),
        "int parse_packet(const char *buf, int len) {\n    return len;\n}\n",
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

    "\
diff --git a/src/parser.c b/src/parser.c
index 1111111..2222222 100644
--- a/src/parser.c
+++ b/src/parser.c
@@ -1,3 +1,4 @@
+int parse_header_v2(const char *buf, int len) {
     return len;
 }
diff --git a/ApiController.cs b/ApiController.cs
index 1111111..2222222 100644
--- a/ApiController.cs
+++ b/ApiController.cs
@@ -2,3 +2,4 @@ public class ApiController {
+    [HttpPost(\"/api/v2/import\")]
     public async Task Upload() {}
"
    .to_owned()
}

fn make_plugin_ctx(ws: &Path) -> PluginContext {
    let log = Arc::new(InMemoryEventLog::new());
    let sid = SessionId::new();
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
        agent_id: AgentId::from_string("zda-reviewer"),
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

fn make_start_ctx(ws: &Path) -> AgentStartContext {
    AgentStartContext {
        static_system_prefix: "SYS".to_owned(),
        work_dir: ws.to_path_buf(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    }
}

fn parse_run_args(argv: &[&str]) -> RunArgs {
    let mut full = vec!["qioqio-harness", "run"];
    full.extend_from_slice(argv);
    let cli = Cli::try_parse_from(full).expect("parse RunArgs via Cli");
    match cli.command {
        Some(Commands::Run(args)) => *args,
        other => panic!("expected Run command, got {other:?}"),
    }
}

#[tokio::test]
async fn zero_day_audit_profile_agents_cli_and_skill_availability() {
    let profile = load_effective_profile(&profiles_dir(), None, Some("zero-day-audit"), &[], None)
        .expect("load zero-day-audit profile");
    assert_eq!(profile.scenario.id, "zero-day-audit");
    assert_eq!(profile.scenario.driver, DriverKind::Session);
    assert!(!profile.sandbox.read_only_rootfs);
    assert!(profile.sandbox.network_allowed);
    assert_eq!(profile.sandbox.mode, "guard");
    assert_eq!(
        profile.plugins.config.m05_context_hygiene.compaction_max_tokens,
        Some(512_000)
    );
    assert_eq!(
        profile.plugins.config.m05_context_hygiene.compaction_trigger_pct,
        50
    );
    assert_eq!(
        profile.plugins.config.m13_output_compressor.min_spill_bytes,
        24_576
    );
    assert_eq!(
        profile.plugins.config.m15_fact_cloud.curator_mode,
        ProfileFactCuratorMode::OnStopAsync
    );
    let m17_cfg = profile
        .plugins
        .config
        .m17_radix_control
        .as_ref()
        .expect("m17_radix_control config present");
    assert_eq!(m17_cfg.objective_mode, RadixObjectiveMode::Coverage);
    assert_eq!(m17_cfg.max_compactions_before_yield, 4);
    assert!(m17_cfg.trace_enabled);

    let skill_path = workspace_root().join("skills/zero-day-audit/SKILL.md");
    assert!(skill_path.is_file(), "skills/zero-day-audit/SKILL.md must exist");

    // Verify `qioqio-harness agents --profile zero-day-audit --json` succeeds.
    let dir = TestDir::new("zda_agents");
    let (_, agents_json) = HarnessCmd::new(&dir)
        .arg("agents")
        .arg("--profiles-dir")
        .arg(profiles_dir())
        .args(["--profile", "zero-day-audit", "--json"])
        .run_json();
    assert_eq!(agents_json["scenario"]["id"], "zero-day-audit");
    let enabled = agents_json["plugins"]
        .as_array()
        .expect("plugins array")
        .iter()
        .filter_map(|p| p.get("id").and_then(Value::as_str))
        .collect::<Vec<_>>();
    assert!(enabled.contains(&"m17_radix_control"));
    assert!(enabled.contains(&"m16_asset_space"));
    assert!(enabled.contains(&"m15_fact_cloud"));

    // Verify M02 ProgressiveSkillsPlugin resolves `zero-day-audit` from an external workdir.
    let ext_ws = dir.child("external_repo");
    std::fs::create_dir_all(&ext_ws).unwrap();
    let m02 = ProgressiveSkillsPlugin::new(ProgressiveSkillsConfig {
        skill_roots: vec![workspace_root().join("skills")],
        overlay_roots: Vec::new(),
        agents_md_paths: Vec::new(),
        max_agents_md_bytes: 16_384,
        max_agents_md_lines: 100,
        max_index_skills: 64,
    })
    .with_policy_options(
        M02PolicyOptions::default()
            .with_untrusted_repo(true)
            .with_force_enable(vec!["zero-day-audit".to_owned()])
            .with_quarantine_workspace_skills(true),
    );
    m02.refresh_index(&ext_ws, &ext_ws).await;
    let catalog = m02.catalog_snapshot().await;
    assert!(catalog.skills.contains_key("zero-day-audit"));
    let forced = m02.render_forced_skills_static_bundle(&ext_ws, &ext_ws);
    assert!(forced.loaded_skills.iter().any(|s| s == "zero-day-audit"));
}

#[tokio::test]
async fn seven_language_and_diff_seeding_coverage_stop_gate_reopens_trace_m16_m15() {
    let dir = TestDir::new("zda_coverage");
    let repo = dir.child("repo");
    let diff_text = build_seven_lang_fixture(&repo);

    // 1. Verify scan_code_surfaces discovers all 7 language families.
    let (scanned_files, cands) = scan_code_surfaces(&repo, 64);
    assert_eq!(scanned_files, 7);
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
            "expected discovered surface for language {lang:?}"
        );
    }

    // 2. Wire M16 + M17 + M01 sink and verify priority=95 diff seeding, Coverage stop gate,
    //    all 5 ReopenTriggers, Deferred, radix_trace.jsonl, and M16 Sensitivity::Secret isolation.
    let session_dir = dir.child("session_m17");
    let asset_dir = session_dir.join("assets");
    std::fs::create_dir_all(&session_dir).unwrap();

    let m16 = Arc::new(
        AssetSpacePlugin::new(AssetSpaceConfig {
            session_dir: Some(asset_dir.clone()),
            untrusted_repo: true,
            ..Default::default()
        })
        .with_redactor(Arc::new(Redactor::new(&["TOP_SECRET_CRED_007".to_owned()]))),
    );
    let m17 = RadixControlPlugin::new(RadixControlConfig {
        objective_mode: ObjectiveMode::Coverage,
        target_goals: 0,
        session_dir: Some(session_dir.clone()),
        state_path: Some(session_dir.join("radix_state.json")),
        untrusted_repo: true,
        trace_enabled: true,
        ..Default::default()
    })
    .with_asset_sync(Arc::clone(&m16) as Arc<dyn AssetSyncProvider>);

    let ctx = make_plugin_ctx(&repo);
    let mut start = make_start_ctx(&repo);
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

    let diff_rep = seed_diff_surfaces(
        &repo,
        &diff_text,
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
            .expect("diff hunk must enter M17 frontier");
        assert_eq!(diff_entry.priority, DIFF_HUNK_PRIORITY);
    });

    // Coverage mode: 1 verified finding under vantage="auth_user" MUST NOT allow stop while "unauth" stays Unexplored.
    m17.shared_state().write_state(|s| {
        s.upsert_frontier_entry_status(
            "code://src/parser.c#parse_packet",
            "input_validation",
            "auth_user",
            90,
            FrontierStatus::Explored,
            1_000,
        );
        s.upsert_frontier_with_vantage(
            "code://src/parser.c#parse_packet",
            "input_validation",
            "unauth",
            90,
            1_000,
        );
        s.update_verified_goals(Some(1), false, 1_050);
    });

    let stop_ctx = StopContext {
        stop_retry_count: 0,
        max_stop_retries: 3,
        last_response: None,
        last_head_event_id: None,
        work_dir: repo.clone(),
        diagnostics: Vec::new(),
    };
    let stop_dec = m17.on_stop(&ctx, &stop_ctx).await.unwrap();
    assert!(
        matches!(stop_dec, HookDecision::Retry { ref feedback } if feedback.contains("Coverage mode active")),
        "Coverage mode must deny premature stop after 1 finding while unauth remains Unexplored: {stop_dec:?}"
    );

    // Verify all 5 ReopenTriggers + Deferred status + EnvEpochBump -> mark_ephemeral_identities_stale.
    m17.shared_state().write_state(|s| {
        s.identities.push(qioqio_plugins::m17_radix_control::IdentityScope {
            id: "cookie:sid:ephemeral_1".to_owned(),
            label: "ephemeral_sid".to_owned(),
            kind: "cookie".to_owned(),
            discovered_at_step: 1,
            ephemeral: true,
            stale: false,
        });
        for entry in &mut s.frontier {
            entry.status = FrontierStatus::Explored;
        }
        assert!(s.defer_frontier(
            "code://src/parser.c#parse_packet",
            "unauth",
            Some("step:3".to_owned()),
            1_100
        ));
        assert!(s.frontier.iter().any(|e| e.status == FrontierStatus::Deferred));
    });

    for (idx, trigger) in [
        json!({"kind": "new_identity", "identity_id": "role:operator"}),
        json!({"kind": "new_vantage", "vantage": "admin"}),
        json!({"kind": "new_secret_or_key", "key_id": "hmac_signing_key"}),
        json!({"kind": "new_artifact", "artifact_ref": "bin/server_stripped.so"}),
        json!({"kind": "env_epoch_bump", "epoch_tag": "epoch-2026-12"}),
    ]
    .into_iter()
    .enumerate()
    {
        let rec = BridgeSinkRecord {
            uri: "code://src/parser.c#parse_packet".to_owned(),
            dims: vec!["input_validation".to_owned()],
            trust: "confirmed".to_owned(),
            meta: None,
        }
        .with_vantage("unauth")
        .with_reopen_trigger(trigger);
        sink.ingest_records(ctx.blackboard.as_ref(), &[rec], &[], None, &ctx.agent_id)
            .await
            .unwrap();
        m17.shared_state().read_state(|s| {
            let any_reopened = s.frontier.iter().any(|e| e.status == FrontierStatus::Reopened);
            assert!(any_reopened, "trigger #{idx} must reopen matching frontier entries");
        });
    }

    m17.shared_state().read_state(|s| {
        let ephem = s
            .identities
            .iter()
            .find(|i| i.id == "cookie:sid:ephemeral_1")
            .unwrap();
        assert!(ephem.stale, "EnvEpochBump must mark ephemeral identities stale");
        assert_eq!(s.telemetry.last_env_epoch.as_deref(), Some("epoch-2026-12"));
    });

    // Verify trace written inside session_dir (and NOT inside untrusted repo).
    let trace_path = session_dir.join("radix_trace.jsonl");
    assert!(trace_path.is_file());
    let trace_raw = std::fs::read_to_string(&trace_path).unwrap();
    assert!(trace_raw.contains("\"event\":\"reopen\""));
    assert!(trace_raw.contains("\"event\":\"frontier_upsert\""));
    assert!(!repo.join(".qioqio/radix_trace.jsonl").exists());

    // Verify M16 Sensitivity::Secret isolation & redaction.
    let sync_rep = m16
        .sync_frontier_assets(
            &ctx,
            &[
                BridgeAssetInput {
                    title: "Leaked key TOP_SECRET_CRED_007".to_owned(),
                    kind: "secret".to_owned(),
                    status: "verified".to_owned(),
                    vantage: "admin".to_owned(),
                    scope_dims: vec!["secret".to_owned()],
                    summary: Some("secret=TOP_SECRET_CRED_007".to_owned()),
                    location: None,
                    evidence_event_id: None,
                    source_unit_id: None,
                },
                BridgeAssetInput {
                    title: "code://src/parser.c#parse_header_v2".to_owned(),
                    kind: "surface".to_owned(),
                    status: "verified".to_owned(),
                    vantage: "unauth".to_owned(),
                    scope_dims: vec!["input_validation".to_owned()],
                    summary: Some("diff hunk priority 95".to_owned()),
                    location: Some("src/parser.c:1".to_owned()),
                    evidence_event_id: None,
                    source_unit_id: None,
                },
            ],
        )
        .await
        .unwrap();
    assert_eq!(sync_rep.upserted_ids.len(), 2);
    let pulled = m16.pull_startup_context(&ctx, 20).await.unwrap();
    assert!(pulled.iter().all(|a| a.kind != "secret"));
    assert!(pulled.iter().any(|a| a.title == "code://src/parser.c#parse_header_v2"));
    let compact_idx = m16.render_compact_asset_index(&ctx, 600).await.unwrap().unwrap();
    assert!(!compact_idx.contains("TOP_SECRET_CRED_007"));
    let store_s = AssetStore::open(&asset_dir, AssetScope::Session).unwrap();
    let project_s = AssetStore::open(dir.child("project_assets"), AssetScope::Project).unwrap();
    for item in store_s.list(None, None, 20).unwrap() {
        if item.sensitivity == Sensitivity::Secret {
            assert!(store_s.promote_to(&item.id, &project_s).is_err());
        }
    }

    // 3. End-to-end scripted `exec_run` under `zero-day-audit`:
    //    Turn 1 invokes `seed_code_surfaces` & `seed_diff_surfaces`, Turn 2 tries to stop early,
    //    M17 Coverage stop gate denies stop -> Turn 3 completes after retry!
    let run_session = dir.child("exec_run_session");
    let script_path = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "Seeding code and diff surfaces first.",
            vec![
                tool_call("tc-1", "seed_code_surfaces", json!({})),
                tool_call("tc-2", "seed_diff_surfaces", json!({"diff_text": diff_text})),
            ],
        )
        .push_text(
            "worker",
            "Initial check on auth_user finished; attempting early stop.",
        )
        .push_text(
            "worker",
            "Probed remaining unauth surfaces after Coverage Stop Gate retry.",
        )
        .push_text("worker", "Pass 2 verification.")
        .push_text("worker", "Pass 3 verification.")
        .write_to(&dir, "zda_coverage_script.json");

    let args = parse_run_args(&[
        "--profile",
        "zero-day-audit",
        "--profiles-dir",
        profiles_dir().to_str().unwrap(),
        "--workdir",
        repo.to_str().unwrap(),
        "--session-dir",
        run_session.to_str().unwrap(),
        "--mock-script",
        script_path.to_str().unwrap(),
        "--prompt",
        "Audit the 7-language repository and unified diff.",
        "--no-progress",
    ]);
    let outcome = exec_run(args).await.expect("zero-day-audit exec_run");
    assert_eq!(outcome.termination, RunTermination::Completed);
    assert!(
        outcome.steps >= 3,
        "M17 Coverage stop gate must force >= 1 retry turn after early stop attempt (steps={})",
        outcome.steps
    );
    assert!(run_session.join("radix_state.json").is_file());
    assert!(run_session.join("radix_trace.jsonl").is_file());
    let llm_trace_raw = std::fs::read_to_string(run_session.join("llm_trace.jsonl")).unwrap();
    assert!(
        llm_trace_raw.contains("[Radix Stop Gate] Coverage mode active"),
        "expected M17 Coverage Stop Gate retry feedback in llm_trace.jsonl"
    );

    // 4. Verify M15 curation (`curate_facts_dir` + `OnStopAsync` flush).
    let facts_dir = dir.child("facts_curate");
    let fstore = FactStore::open_dir(&facts_dir).unwrap();
    let origin = OriginRef::agent("zda", "reviewer", "sess-curate-1", "zero-day-audit");
    let (staged_good, _) = fstore
        .record_fact(NewFactInput {
            vault: "engagement/zero-day-audit".to_owned(),
            visibility: Visibility::Private,
            kind: FactKind::Mechanism,
            title: "Unchecked packet length".to_owned(),
            claim: "parse_packet uses unchecked len with key SECRET_KEY_999".to_owned(),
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
                locator: "src/parser.c:1".to_owned(),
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
    let (staged_empty, _) = fstore
        .record_fact(NewFactInput {
            vault: "engagement/zero-day-audit".to_owned(),
            visibility: Visibility::Private,
            kind: FactKind::Hypothesis,
            title: "Empty guess".to_owned(),
            claim: "Ungrounded claim".to_owned(),
            excerpt: None,
            surface: "code://src/router.cpp#dispatch".to_owned(),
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

    // Verify OnStopAsync flush via FactCloudPlugin.
    let m15 = FactCloudPlugin::with_store(
        FactCloudPluginConfig {
            facts_dir: facts_dir.clone(),
            read_vaults: vec!["engagement/zero-day-audit".to_owned()],
            write_vault: "engagement/zero-day-audit".to_owned(),
            curator_mode: FactCuratorMode::OnStopAsync,
            curator_timeout_ms: 5_000,
            ..Default::default()
        },
        fstore.clone(),
    )
    .with_redactor(Arc::new(Redactor::new(&["SECRET_KEY_999".to_owned()])));
    let mut fctx = make_plugin_ctx(&repo);
    fctx.session_id = SessionId::from_string("sess-curate-1");
    let mut fout = AgentRunOutcome {
        task_id: TaskId::new(),
        agent_id: fctx.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        final_output: "done".to_owned(),
        steps: 1,
        usage: TokenUsage::default(),
        head_event_id: None,
        verified: true,
        termination: RunTermination::Completed,
    };
    m15.after_agent(&fctx, &mut fout).await.unwrap();
    assert!(m15.flush_pending_curator(Duration::from_secs(5)).await);
    assert_eq!(fstore.get_fact(&staged_good.id).unwrap().lifecycle, LifecycleState::Active);
    assert!(!fstore.get_fact(&staged_good.id).unwrap().claim.contains("SECRET_KEY_999"));
    assert_eq!(fstore.get_fact(&staged_empty.id).unwrap().lifecycle, LifecycleState::Archived);

    // Also verify `curate_facts_dir` dry_run returns zero mutations when clean.
    let dry_rep = curate_facts_dir(&facts_dir, None, &Redactor::new(&[]), true).unwrap();
    assert_eq!(dry_rep.staged_scanned, 0);
    let _ = fstore
        .search(&FactQuery {
            vaults: vec!["engagement/zero-day-audit".to_owned()],
            ..Default::default()
        })
        .unwrap();
}

#[tokio::test]
async fn hot_pause_cold_suspend_exact_lineage_resume_and_compaction_fatigue() {
    let dir = TestDir::new("zda_pause_resume");
    let repo = dir.child("repo");
    let _diff = build_seven_lang_fixture(&repo);

    // 1. Hot Pause/Resume + Compaction Fatigue (4 M05 compactions -> YieldSuggested).
    let m17_dir = dir.child("m17_pause_session");
    let (pause_tx, pause_rx) = watch::channel(PauseState::default());
    let fatigue_counter = CompactionFatigueCounter::new();
    let m05 = ContextHygienePlugin::new(ContextHygieneConfig::default())
        .with_compaction_counter(fatigue_counter.clone());
    let m17 = Arc::new(
        RadixControlPlugin::new(RadixControlConfig {
            objective_mode: ObjectiveMode::Coverage,
            target_goals: 0,
            max_compactions_before_yield: 4,
            yield_stagnation_secs_single: 600,
            session_dir: Some(m17_dir.clone()),
            state_path: Some(m17_dir.join("radix_state.json")),
            untrusted_repo: true,
            trace_enabled: true,
            ..Default::default()
        })
        .with_pause_receiver(pause_rx)
        .with_compaction_counter(fatigue_counter.clone()),
    );

    let shared = m17.shared_state();
    let t0 = 1_900_000_000_000u64;
    shared.clock_override_ms.store(t0, Ordering::Release);

    let ctx = make_plugin_ctx(&repo);
    let mut start = make_start_ctx(&repo);
    m17.before_agent(&ctx, &mut start).await.unwrap();

    // Hot pause: release_lock = false, advance clock 900_000 ms (> 600s), resume.
    pause_tx
        .send(PauseState {
            paused: true,
            release_lock: false,
            cancelled: false,
            reason: Some("hot_pause".to_owned()),
            updated_at_ms: Some(t0),
        })
        .unwrap();

    let m17_clone = Arc::clone(&m17);
    let ctx_clone = ctx.clone();
    let hot_task = tokio::spawn(async move {
        let mut msgs = vec![ChatMessage::user("Audit step")];
        let initial_len = msgs.len();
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
        let dec = m17_clone.before_model(&ctx_clone, &mut mctx).await.unwrap();
        (dec, msgs.len() - initial_len)
    });

    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!hot_task.is_finished());
    shared.clock_override_ms.store(t0 + 900_000, Ordering::Release);
    pause_tx
        .send(PauseState {
            paused: false,
            release_lock: false,
            cancelled: false,
            reason: None,
            updated_at_ms: Some(t0 + 900_000),
        })
        .unwrap();
    let (hot_dec, extra_msgs) = hot_task.await.unwrap();
    assert_eq!(hot_dec, HookDecision::Continue);
    assert_eq!(extra_msgs, 0, "hot pause/resume must inject 0 extra messages");
    shared.read_state(|s| {
        assert_eq!(s.telemetry.total_paused_ms, 900_000);
        assert!(!s.telemetry.yield_requested);
        assert_eq!(s.telemetry.stagnation_secs, 0);
    });

    // Cold suspend (release_lock = true) in Stage2AdvisorActive -> preserves stage, sets suspend_requested=true.
    shared.write_state(|s| {
        s.telemetry.stage = RadixStage::Stage2AdvisorActive;
        s.telemetry.stage2_entered_ms = Some(t0 + 901_000);
        s.record_observation(
            ScopedObservation {
                surface: "code://src/parser.c#parse_packet".to_owned(),
                identity: "anonymous".to_owned(),
                condition: "default".to_owned(),
                outcome_code: Some(200),
                outcome_class: OutcomeClass::Success,
                raw_evidence_ref: "step:1".to_owned(),
                observed_at_step: 1,
                timestamp_ms: t0 + 901_000,
            },
            t0 + 901_000,
        );
    });
    pause_tx
        .send(PauseState {
            paused: true,
            release_lock: true,
            cancelled: false,
            reason: Some("cold_suspend".to_owned()),
            updated_at_ms: Some(t0 + 902_000),
        })
        .unwrap();
    let mut cold_msgs = vec![ChatMessage::user("Audit step")];
    let mut cold_mask = None;
    let mut cold_mctx = ModelHookContext {
        step: 2,
        static_system_prefix: "SYS",
        messages: &mut cold_msgs,
        tools: &[],
        visible_tool_mask: &mut cold_mask,
        pinned_constraints: &[],
        role: "reviewer",
    };
    let cold_dec = m17.before_model(&ctx, &mut cold_mctx).await.unwrap();
    assert!(matches!(
        cold_dec,
        HookDecision::Block { ref reason } if reason == "pause_gate:suspend_release_lock"
    ));
    shared.read_state(|s| {
        assert!(s.telemetry.suspend_requested);
        assert!(!s.telemetry.yield_requested);
        assert_eq!(s.telemetry.stage, RadixStage::Stage2AdvisorActive);
    });

    // Compaction fatigue: 4 M05 pre_compact calls -> YieldSuggested.
    pause_tx.send(PauseState::default()).unwrap();
    for i in 0..4 {
        let mut cctx = CompactContext {
            pinned_constraints: Vec::new(),
            messages: vec![ChatMessage::user(format!("msg {i}"))],
            target_token_budget: 2000,
            allow_semantic_llm: true,
            compacted_summary: None,
            pruned_up_to: None,
        };
        m05.pre_compact(&ctx, &mut cctx).await.unwrap();
    }
    assert_eq!(fatigue_counter.count(), 4);
    let mut fat_msgs = vec![ChatMessage::user("Continue")];
    let mut fat_mask = None;
    let mut fat_mctx = ModelHookContext {
        step: 3,
        static_system_prefix: "SYS",
        messages: &mut fat_msgs,
        tools: &[],
        visible_tool_mask: &mut fat_mask,
        pinned_constraints: &[],
        role: "reviewer",
    };
    m17.before_model(&ctx, &mut fat_mctx).await.unwrap();
    shared.read_state(|s| {
        assert_eq!(s.telemetry.stage, RadixStage::YieldSuggested);
        assert!(s.telemetry.yield_requested);
        assert_eq!(
            s.telemetry.yield_reason,
            Some(YieldReason::CompactionFatigue { count: 4 })
        );
    });

    // 2. Real exact-lineage Cold Suspend & `exec_run_with_resume_continue`:
    //    Run Turn 1 -> verify SessionWriteLock released -> mark RadixStage::Stage2AdvisorActive +
    //    suspend_requested=true -> resume via exec_run_with_resume_continue(prompt="", resume_continue=true) ->
    //    verify 0 extra UserInput events, byte-identical context prefix, retained Stage2AdvisorActive,
    //    and consistent events.jsonl / .head / radix_state.json!
    let cold_session = dir.child("cold_resume_session");
    let script1 = MockScriptBuilder::new()
        .push_text("worker", "Turn 1 analysis of src/parser.c complete.")
        .write_to(&dir, "cold_turn1.json");
    let args1 = parse_run_args(&[
        "--profile",
        "zero-day-audit",
        "--profiles-dir",
        profiles_dir().to_str().unwrap(),
        "--workdir",
        repo.to_str().unwrap(),
        "--session-dir",
        cold_session.to_str().unwrap(),
        "--mock-script",
        script1.to_str().unwrap(),
        "--prompt",
        "EXACT_LINEAGE_INITIAL_PROMPT",
        "--no-progress",
    ]);
    let out1 = exec_run(args1).await.expect("turn 1 exec_run");
    assert_eq!(out1.termination, RunTermination::Completed);

    let events_log = cold_session.join("events.jsonl");
    assert!(
        probe_active_session_owner(&events_log).is_none(),
        "SessionWriteLock must be released after turn 1 exits"
    );
    let events_before = read_events_jsonl(&events_log);
    assert_eq!(count_payload_type(&events_before, "user_input"), 1);
    let head_before = read_head_file(&events_log).expect("head after turn 1");

    // Persist Stage2AdvisorActive + suspend_requested=true in radix_state.json (simulating cold suspend exit).
    let radix_path = cold_session.join("radix_state.json");
    let mut rstate = RadixState::load_if_exists(&radix_path).unwrap().unwrap();
    rstate.telemetry.stage = RadixStage::Stage2AdvisorActive;
    rstate.telemetry.suspend_requested = true;
    rstate.save_atomic(&radix_path).unwrap();

    let script2 = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "Inspecting parser.c on resumed step 1.",
            vec![tool_call("rc_read_1", "read", json!({"path": "src/parser.c"}))],
        )
        .push_text("worker", "Turn 2 resumed continuation complete.")
        .write_to(&dir, "cold_turn2.json");
    let args2 = parse_run_args(&[
        "--profile",
        "zero-day-audit",
        "--profiles-dir",
        profiles_dir().to_str().unwrap(),
        "--workdir",
        repo.to_str().unwrap(),
        "--session-dir",
        cold_session.to_str().unwrap(),
        "--resume",
        events_log.to_str().unwrap(),
        "--mock-script",
        script2.to_str().unwrap(),
        "--no-progress",
    ]);
    let out2 = exec_run_with_resume_continue(args2, Some(events_log.clone()), true)
        .await
        .expect("exec_run_with_resume_continue");
    assert_eq!(out2.termination, RunTermination::Completed);
    assert!(
        probe_active_session_owner(&events_log).is_none(),
        "SessionWriteLock must be released after resume_continue exits"
    );

    // Verify 0 extra UserInput events in events.jsonl and valid .head lineage.
    let events_after = read_events_jsonl(&events_log);
    assert_eq!(
        count_payload_type(&events_after, "user_input"),
        1,
        "exec_run_with_resume_continue must inject ZERO extra UserInput events"
    );
    let head_after = read_head_file(&events_log).expect("head after resume_continue");
    assert_ne!(head_after, head_before);
    let last_ev = events_after.last().unwrap();
    assert_eq!(last_ev["id"].as_str(), Some(head_after.as_str()));

    // Verify context message prefix in llm_trace.jsonl is byte-identical across ALL steps of cold resume!
    let trace_lines: Vec<Value> = std::fs::read_to_string(cold_session.join("llm_trace.jsonl"))
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect();
    assert_eq!(
        trace_lines.len(),
        3,
        "expected 3 LLM requests (turn 1 + resumed step 1 tool_call + resumed step 2 text)"
    );
    for step_idx in [1usize, 2usize] {
        assert_eq!(
            trace_lines[step_idx]["request"]["static_system_prefix"],
            trace_lines[0]["request"]["static_system_prefix"],
            "static_system_prefix must remain byte-identical across cold resume step {step_idx}"
        );
    }
    let t1_msgs = trace_lines[0]["request"]["messages"].as_array().unwrap();
    let t2_step1_msgs = trace_lines[1]["request"]["messages"].as_array().unwrap();
    let t2_step2_msgs = trace_lines[2]["request"]["messages"].as_array().unwrap();
    let is_conversation_msg = |m: &&Value| {
        let role = m["role"].as_str().unwrap_or("");
        let is_plugin_ctx = m
            .get("opaque_state")
            .and_then(|o| o.get("qioqio_plugin_context_source"))
            .is_some();
        !is_plugin_ctx && matches!(role, "user" | "assistant" | "tool")
    };
    let t1_conv: Vec<&Value> = t1_msgs.iter().filter(is_conversation_msg).collect();
    let t2_s1_conv: Vec<&Value> = t2_step1_msgs.iter().filter(is_conversation_msg).collect();
    let t2_s2_conv: Vec<&Value> = t2_step2_msgs.iter().filter(is_conversation_msg).collect();
    assert_eq!(t1_conv.len(), 1);
    assert_eq!(t2_s1_conv.len(), 2);
    assert_eq!(
        t2_s1_conv[0], t1_conv[0],
        "resumed step 1 conversation prefix must be byte-identical to turn 1"
    );
    assert_eq!(t2_s1_conv[1]["role"], "assistant");
    assert_eq!(
        t2_s1_conv[1]["content"],
        "Turn 1 analysis of src/parser.c complete."
    );
    assert_eq!(
        t2_step1_msgs[..2],
        t1_msgs[..2],
        "resumed step 1 system skill index and forced_skill prefix must be byte-identical to turn 1"
    );
    assert_eq!(
        t2_step2_msgs[..2],
        t1_msgs[..2],
        "resumed step 2 system skill index and forced_skill prefix must remain byte-identical"
    );
    assert_eq!(
        t2_s2_conv[..2],
        t2_s1_conv[..2],
        "resumed step 2+ conversation prefix must remain byte-identical with zero leaked empty User messages"
    );
    assert_eq!(
        t2_s1_conv.iter().filter(|m| m["role"] == "user").count(),
        1,
        "resumed step 1 must inject 0 extra user messages"
    );
    assert_eq!(
        t2_s2_conv.iter().filter(|m| m["role"] == "user").count(),
        1,
        "resumed step 2+ after tool call must inject 0 extra user messages"
    );

    // Verify RadixStage::Stage2AdvisorActive was retained and suspend_requested cleared.
    let rstate_after = RadixState::load_if_exists(&radix_path).unwrap().unwrap();
    assert_eq!(rstate_after.telemetry.stage, RadixStage::Stage2AdvisorActive);
    assert!(!rstate_after.telemetry.suspend_requested);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_stdio_resume_continue_empty_follow_up_completes_with_zero_user_input() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;

    let dir = TestDir::new("zda_daemon_stdio_rc");
    let repo = dir.child("repo");
    let _diff = build_seven_lang_fixture(&repo);
    let sess_dir = dir.child("sess_stdio_rc");
    let home_dir = dir.child("home");
    std::fs::create_dir_all(&home_dir).unwrap();

    // 1. Seed initial session lineage with 1 UserInput.
    let script1 = MockScriptBuilder::new()
        .push_text("worker", "Daemon Turn 1 seed complete.")
        .write_to(&dir, "daemon_turn1.json");
    let args1 = parse_run_args(&[
        "--profile",
        "zero-day-audit",
        "--profiles-dir",
        profiles_dir().to_str().unwrap(),
        "--workdir",
        repo.to_str().unwrap(),
        "--session-dir",
        sess_dir.to_str().unwrap(),
        "--mock-script",
        script1.to_str().unwrap(),
        "--prompt",
        "INITIAL_DAEMON_SEED_PROMPT",
        "--no-progress",
    ]);
    let out1 = exec_run(args1).await.expect("seed run completes");
    assert_eq!(out1.termination, RunTermination::Completed);
    let events_log = sess_dir.join("events.jsonl");
    assert_eq!(count_payload_type(&read_events_jsonl(&events_log), "user_input"), 1);

    // 2. Spawn `qioqio-harness daemon --stdio --exit-on-turn-end --resume ... --resume-continue`
    //    and send an empty `follow_up` (`""`), matching `ProcessMissionUnitExecutor`.
    let script2 = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "Resumed daemon step 1 tool read.",
            vec![tool_call("drc_read_1", "read", json!({"path": "src/parser.c"}))],
        )
        .push_text("worker", "Daemon Turn 2 resume_continue complete.")
        .write_to(&dir, "daemon_turn2.json");

    let mut child = std::process::Command::new(common::harness_bin_path())
        .env("HOME", &home_dir)
        .env("QIOQIO_HOME", &home_dir)
        .env("QIOQIO_OFFLINE", "1")
        .args([
            "daemon",
            "--stdio",
            "--exit-on-turn-end",
            "--profile",
            "zero-day-audit",
            "--profiles-dir",
        ])
        .arg(profiles_dir())
        .arg("--workdir")
        .arg(&repo)
        .arg("--session-dir")
        .arg(&sess_dir)
        .args(["--session-id", "zda-stdio-rc-1"])
        .arg("--resume")
        .arg(&events_log)
        .arg("--resume-continue")
        .arg("--mock-script")
        .arg(&script2)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn qioqio-harness daemon --stdio");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();

    let hello = json!({
        "type": "hello",
        "protocol_version": 1,
        "client_os": std::env::consts::OS,
        "subscribe_from_seq": 0
    });
    writeln!(stdin, "{hello}").unwrap();
    stdin.flush().unwrap();

    let reader_handle = std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let mut frames = Vec::new();
        let mut saw_welcome = false;
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                if v.get("type").and_then(Value::as_str) == Some("welcome") {
                    saw_welcome = true;
                }
                frames.push(v);
            }
            line.clear();
            if saw_welcome {
                break;
            }
        }
        (frames, reader)
    });

    let (welcome_frames, mut reader) = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || reader_handle.join().unwrap()),
    )
    .await
    .expect("timed out waiting for daemon --stdio Welcome")
    .unwrap();
    assert!(
        welcome_frames
            .iter()
            .any(|v| v.get("type").and_then(Value::as_str) == Some("welcome")),
        "missing welcome frame: {welcome_frames:?}"
    );
    assert_eq!(
        welcome_frames[0]["status_snapshot"]["status"].as_str(),
        Some("active")
    );

    // Send empty FollowUp (`""`) — must NOT be dropped silently!
    writeln!(stdin, "{}", json!({ "type": "follow_up", "prompt": "" })).unwrap();
    stdin.flush().unwrap();

    let rest_frames = tokio::time::timeout(
        Duration::from_secs(15),
        tokio::task::spawn_blocking(move || {
            let mut frames = Vec::new();
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                    frames.push(v);
                }
                line.clear();
            }
            frames
        }),
    )
    .await
    .expect("daemon --stdio --exit-on-turn-end hung on empty FollowUp resume_continue!")
    .unwrap();

    drop(stdin);
    let status = child.wait().expect("wait child");
    assert!(status.success(), "daemon --stdio exited with {status}");
    assert!(
        probe_active_session_owner(&events_log).is_none(),
        "SessionWriteLock must be released on exit"
    );

    let saw_resumed_response = rest_frames.iter().any(|f| {
        f.get("type").and_then(Value::as_str) == Some("event_delta")
            && f.pointer("/event/payload/type").and_then(Value::as_str) == Some("model_response")
            && f.pointer("/event/payload/content")
                .and_then(Value::as_str)
                .is_some_and(|c| c.contains("Daemon Turn 2 resume_continue complete"))
    });
    assert!(
        saw_resumed_response,
        "expected EventDelta with resumed ModelResponse, got: {rest_frames:?}"
    );

    let events_after = read_events_jsonl(&events_log);
    assert_eq!(
        count_payload_type(&events_after, "user_input"),
        1,
        "daemon --stdio --resume-continue must inject ZERO extra UserInput events"
    );
    assert!(
        events_after.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("model_response")
                && e.pointer("/payload/content")
                    .and_then(Value::as_str)
                    .is_some_and(|c| c.contains("Daemon Turn 2 resume_continue complete"))
        }),
        "events.jsonl must record resumed ModelResponse"
    );
}

#[test]
fn e2e_external_session_dir_frontier_sink_writable_under_untrusted_repo_and_exits_promptly() {
    let ws_dir = TestDir::new("zda_ext_sink_ws");
    let sess_dir = TestDir::new("zda_ext_sink_sess");
    let outside_dir = TestDir::new("zda_ext_sink_outside");
    let sink_path = sess_dir.path().join("frontier_sink.jsonl");
    let outside_probe = outside_dir.path().join("should_fail.txt");

    // Seed a tiny workspace file so zero-day-audit has a valid repo root.
    ws_dir.write_file("src/Vault.sol", "contract Vault { function sweep() external {} }\n");

    let overlay = ws_dir.write_file(
        "overlay.toml",
        r#"
[sandbox]
writable_paths = ["."]

[plugins.config.m08_clean_critic]
verify_citations = false

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
enforce_frontier_completeness = false
"#,
    );

    let bash_cmd = format!(
        r#"printf '%s\n' '{{"record_kind":"defer","uri":"src/Mock.sol","reason":"out_of_scope"}}' >> "$QIOQIO_FRONTIER_SINK" && echo "SINK_WRITE_OK" && (touch '{}' 2>/dev/null && echo "OUTSIDE_LEAK" || echo "OUTSIDE_DENIED")"#,
        outside_probe.display()
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "reviewer",
            "appending defer record to frontier sink",
            vec![tool_call("c_sink", "bash_pty", json!({ "command": bash_cmd }))],
        )
        .push_tool_calls(
            "reviewer",
            "spawning background worker with long sleep to verify clean prompt exit",
            vec![tool_call(
                "c_bg",
                "spawn_subagent",
                json!({
                    "role": "worker",
                    "background": true,
                    "task": "run a long command"
                }),
            )],
        )
        .push_tool_calls(
            "worker",
            "running long sleep in background subagent",
            vec![tool_call(
                "c_sleep",
                "bash_pty",
                json!({ "command": "sleep 25" }),
            )],
        )
        .push_text(
            "reviewer",
            "Audit complete. Deferral written to $QIOQIO_FRONTIER_SINK cleanly.",
        )
        .push_text(
            "reviewer",
            r#"{"passed":true,"score":0.95,"rationale":"verified","dissent":[]}"#,
        )
        .write_to(&ws_dir, "mock.json");

    let started = std::time::Instant::now();
    let (out, val) = HarnessCmd::new(&ws_dir)
        .args([
            "run",
            "--profile",
            "zero-day-audit",
            "--profiles-dir",
        ])
        .arg(profiles_dir())
        .args(["--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "verify external session_dir frontier sink and prompt exit"])
        .args(["--workdir"])
        .arg(ws_dir.path())
        .args(["--session-dir"])
        .arg(sess_dir.path())
        .args(["--untrusted-repo", "--max-steps", "10", "--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    let elapsed = started.elapsed();

    assert!(out.success, "expected exit 0, stderr:\n{}", out.stderr);
    assert_eq!(
        val.pointer("/termination/kind").and_then(Value::as_str),
        Some("completed"),
        "expected completed outcome: {val}"
    );
    assert!(
        elapsed < Duration::from_secs(12),
        "qioqio-harness run hung after completion (elapsed={elapsed:?}; background sleep was 25s)"
    );

    let sink_content = std::fs::read_to_string(&sink_path).expect(
        "external <session_dir>/frontier_sink.jsonl must be writable under --untrusted-repo",
    );
    assert!(
        sink_content.contains("src/Mock.sol"),
        "frontier_sink.jsonl missing written defer record: {sink_content:?}"
    );
    assert!(
        !outside_probe.exists(),
        "unrelated external directory must remain read-only under --untrusted-repo"
    );
}

#[test]
fn zero_day_audit_untrusted_repo_two_session_m15_curates_and_recalls_facts() {
    let dir = TestDir::new("zda_m15_two_session");
    let repo = dir.mkdir("untrusted_repo");
    let sess1 = dir.mkdir("sess1");
    let sess2 = dir.mkdir("sess2");

    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("src/parser.c"),
        "int parse_packet(const unsigned char *buf, int len) {\n    if (len < 0) return -1;\n    return buf[0];\n}\n",
    )
    .unwrap();

    // Session 1: runs unmodified `zero-day-audit` under `--untrusted-repo` with `$QIOQIO_HOME/facts`
    // outside `repo`, reads `src/parser.c`, and emits a grounded Markdown finding citing `src/parser.c:1-4`.
    let script1 = MockScriptBuilder::new()
        .push_tool_calls(
            "reviewer",
            "reading target parser source",
            vec![tool_call("c_read", "read", json!({ "path": "src/parser.c" }))],
        )
        .push_text(
            "reviewer",
            concat!(
                "# Audit Report\n\n",
                "## Zero-length buffer read in parse_packet\n\n",
                "In `src/parser.c:1-4` (`parse_packet`), `len == 0` bypasses `len < 0` and reads ",
                "`buf[0]` out of bounds when an empty payload arrives.\n",
            ),
        )
        .push_text(
            "reviewer",
            r#"{"scores":{"evidence_citation":9.0,"severity_accuracy":9.0,"remediation_clarity":9.0},"verdict":"pass","summary":"verified citation and finding","dissent_notes":null}"#,
        )
        .write_to(&dir, "script1.json");

    let t1 = std::time::Instant::now();
    let (out1, val1) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "zero-day-audit", "--profiles-dir"])
        .arg(profiles_dir())
        .args(["--workdir"])
        .arg(&repo)
        .args(["--session-dir"])
        .arg(&sess1)
        .args(["--untrusted-repo", "--max-steps", "10", "--mock-script"])
        .arg(&script1)
        .args(["--prompt", "Audit src/parser.c", "--json"])
        .run_json();
    assert!(out1.success, "Session 1 failed:\n{}", out1.stderr);
    assert_eq!(
        val1.pointer("/termination/kind").and_then(Value::as_str),
        Some("completed")
    );
    assert!(
        t1.elapsed() < Duration::from_secs(15),
        "Session 1 hung during M15 curator flush (elapsed={:?})",
        t1.elapsed()
    );

    // Verify `$QIOQIO_HOME/facts/facts.db` (outside untrusted repo) received >= 1 active curated
    // fact in `engagement/zero-day-audit`, >= 1 evidence_ref, and >= 1 curation_log entry.
    let facts_dir = dir.qioqio_home().join("facts");
    assert!(
        facts_dir.join("facts.db").is_file(),
        "expected facts.db under $QIOQIO_HOME/facts: {}",
        facts_dir.display()
    );
    let store = FactStore::open_dir(&facts_dir).expect("open persisted FactStore");
    let s1_hits = store
        .search(&FactQuery {
            query: "parse_packet".to_owned(),
            vaults: vec!["engagement/zero-day-audit".to_owned()],
            ..Default::default()
        })
        .expect("search curated facts");
    assert!(
        !s1_hits.verified_and_active.is_empty(),
        "Session 1 must curate >= 1 active fact into engagement/zero-day-audit: {s1_hits:?}"
    );
    let curated_id = s1_hits.verified_and_active[0].fact.id.clone();
    let detail = store.get_detail(&curated_id, true, true).unwrap();
    assert!(
        detail
            .evidence
            .iter()
            .any(|e| e.locator.contains("src/parser.c:1-4")),
        "expected persisted evidence_refs row for src/parser.c:1-4: {:?}",
        detail.evidence
    );
    assert!(
        !detail.history.is_empty(),
        "expected >= 1 curation_log entry for curated fact"
    );

    // Session 2: fresh `zero-day-audit --untrusted-repo` run must see Session 1's fact in its
    // Turn-1 `[FactCloud M15 Catalog]` hint AND retrieve it via `fact_search`.
    let script2 = MockScriptBuilder::new()
        .push_tool_calls(
            "reviewer",
            "querying Fact Cloud for prior parse_packet findings",
            vec![
                tool_call("c_fs", "fact_search", json!({ "query": "parse_packet" })),
                tool_call("c_rd", "read", json!({ "path": "src/parser.c" })),
            ],
        )
        .push_text(
            "reviewer",
            concat!(
                "# Follow-up Report\n\n",
                "## Zero-length buffer read in parse_packet\n\n",
                "Confirmed prior Fact Cloud observation at `src/parser.c:1-4` (`parse_packet`): ",
                "`len == 0` bypasses `len < 0` and reads `buf[0]`.\n",
            ),
        )
        .push_text(
            "reviewer",
            r#"{"scores":{"evidence_citation":9.0,"severity_accuracy":9.0,"remediation_clarity":9.0},"verdict":"pass","summary":"confirmed follow-up","dissent_notes":null}"#,
        )
        .write_to(&dir, "script2.json");

    let t2 = std::time::Instant::now();
    let (out2, val2) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "zero-day-audit", "--profiles-dir"])
        .arg(profiles_dir())
        .args(["--workdir"])
        .arg(&repo)
        .args(["--session-dir"])
        .arg(&sess2)
        .args(["--untrusted-repo", "--max-steps", "10", "--mock-script"])
        .arg(&script2)
        .args(["--prompt", "Follow-up audit of src/parser.c", "--json"])
        .run_json();
    assert!(out2.success, "Session 2 failed:\n{}", out2.stderr);
    assert_eq!(
        val2.pointer("/termination/kind").and_then(Value::as_str),
        Some("completed")
    );
    assert!(
        t2.elapsed() < Duration::from_secs(15),
        "Session 2 hung on exit (elapsed={:?})",
        t2.elapsed()
    );

    let trace2 = std::fs::read_to_string(sess2.join("llm_trace.jsonl")).unwrap();
    assert!(
        trace2.contains("[FactCloud M15 Catalog]")
            && trace2.contains("engagement/zero-day-audit")
            && trace2.contains("1 active"),
        "Session 2 Turn-1 prompt must surface Session 1's active fact via read_vaults:\n{trace2}"
    );
    let events2 = std::fs::read_to_string(sess2.join("events.jsonl")).unwrap();
    assert!(
        events2.contains(&curated_id),
        "Session 2 `fact_search` tool_result must return Session 1 curated fact id {curated_id}"
    );

    // Re-running with the same heading/surface must deduplicate rather than duplicate active rows.
    let s2_hits = store
        .search(&FactQuery {
            query: "parse_packet".to_owned(),
            vaults: vec!["engagement/zero-day-audit".to_owned()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        s2_hits.verified_and_active.len(),
        1,
        "Session 2 curator must deduplicate identical finding against Session 1 active fact"
    );
}
