//! Milestone M2 end-to-end offline tests covering:
//! 1. `ExactDocumentUri` vs `EndpointStructural` and `single_carrier_auto_focus = false` wiring
//!    on `deep-research.toml` vs `cyber-tsecbench.toml` (zero TSecBench perturbation).
//! 2. 50+ message `M05` compaction + `FrontierSweep` (`scenario = "deep-research"`)
//!    `DeliverableReport` offline `MockLlmProvider` test preserving 100% of `SqliteWalStore`
//!    ledger citations & provenance into `report.md`, mirroring `research/meta` & `EvidenceRecord`s
//!    to the parent `SqliteWalStore` Blackboard, and passing deterministic zero-LLM `M08`
//!    citation/contradiction verification (`verification_status.json`).
//! 3. `M08` deterministic rejection (`HookDecision::Retry`) of hallucinated URLs and recovery
//!    after removal/fix, plus honest `"contradicted"` source badges.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use qioqio_cli::wiring::driver_frontier::FrontierDriverConfig;
use qioqio_cli::wiring::frontier_sweep::{
    FrontierSweepRequest, FrontierSweepResult, FrontierSweepRunner, FrontierSweepTool,
};
use qioqio_cli::wiring::{load_effective_profile, resolve_profiles_dir};
use qioqio_core::{
    AgentId, BlackboardStore, BudgetLimits, ChatMessage, CompactContext, DefaultSessionState,
    EventLog, EventPayload, ExecutorKind, ExecutorRegistry, HarnessPlugin, HookDecision,
    InMemoryEventLog, LlmProvider, PluginContext, SessionId, SessionState, StopContext, Tool,
    ToolContext, ToolRegistry,
};
use qioqio_llm::MockLlmProvider;
use qioqio_plugins::m08_clean_critic::{
    CleanCriticConfig, CleanCriticPlugin, RESEARCH_META_KEY, RESEARCH_VERIFICATION_KEY,
    ResearchVerificationStatus,
};
use qioqio_plugins::m14_frontier_ledger::{
    EvidenceKind, EvidenceProvenance, EvidenceWriteInput, FrontierSinkRecord, FrontierTrust,
    ReopenScope, SurfaceCanonicalizationMode, canonicalize_surface_key_with_mode,
    load_active_evidence, record_evidence_with_provenance,
};
use qioqio_plugins::{ContextHygieneConfig, ContextHygienePlugin, SqliteWalStore};
use qioqio_profiles::FinalSynthesisMode;
use qioqio_tools::web::{session_research_dir, write_source_snapshot};
use serde_json::json;

struct TempWs(PathBuf);

impl TempWs {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "qioqio_m2_e2e_{label}_{}_{}",
            std::process::id(),
            SessionId::new()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempWs {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn m2_deep_research_and_tsecbench_driver_configs_honor_profile_defaults() {
    let profiles_dir = resolve_profiles_dir(None);

    let deep = load_effective_profile(&profiles_dir, None, Some("deep-research"), &[], None)
        .expect("deep-research loads");
    let deep_driver = FrontierDriverConfig::from_profile(&deep);
    assert!(!deep_driver.single_carrier_auto_focus);
    assert_eq!(
        deep_driver.final_synthesis_mode,
        FinalSynthesisMode::DeliverableReport
    );
    assert_eq!(
        deep_driver.deliverable_report_path.as_deref(),
        Some(Path::new(".qioqio/research/report.md"))
    );

    let cyber = load_effective_profile(&profiles_dir, None, Some("cyber"), &[], None)
        .expect("cyber loads");
    let cyber_driver = FrontierDriverConfig::from_profile(&cyber);
    assert!(cyber_driver.single_carrier_auto_focus);
    assert_eq!(
        cyber_driver.final_synthesis_mode,
        FinalSynthesisMode::DiagnosticSummary
    );
    assert_eq!(cyber_driver.deliverable_report_path, None);

    // ExactDocumentUri vs EndpointStructural separation lock.
    assert_ne!(
        canonicalize_surface_key_with_mode(
            "https://arxiv.org/abs/2401.12345",
            SurfaceCanonicalizationMode::ExactDocumentUri
        ),
        canonicalize_surface_key_with_mode(
            "https://arxiv.org/abs/2401.99999",
            SurfaceCanonicalizationMode::ExactDocumentUri
        )
    );
    assert_ne!(
        canonicalize_surface_key_with_mode(
            "https://example.com/search?q=rust",
            SurfaceCanonicalizationMode::ExactDocumentUri
        ),
        canonicalize_surface_key_with_mode(
            "https://example.com/search?q=zig",
            SurfaceCanonicalizationMode::ExactDocumentUri
        )
    );
    assert_eq!(
        canonicalize_surface_key_with_mode(
            "https://example.com/search?q=rust",
            SurfaceCanonicalizationMode::EndpointStructural
        ),
        canonicalize_surface_key_with_mode(
            "https://example.com/search?q=zig",
            SurfaceCanonicalizationMode::EndpointStructural
        )
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m2_50_message_compaction_plus_frontier_sweep_deliverable_report_preserves_sqlite_wal_citations()
{
    let ws = TempWs::new("compaction_sweep");
    let sid = SessionId::new();
    let agent = AgentId::from_string("deep-research-leader");
    let db_path = ws.path().join(".qioqio/blackboard.sqlite");
    let parent_bb: Arc<dyn BlackboardStore> = Arc::new(SqliteWalStore::open(&db_path).unwrap());
    let event_log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let parent_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&event_log),
        BudgetLimits::default(),
        Vec::new(),
    ));

    // 1. Persist 4 genuine source snapshots and 4 verified EvidenceRecords in SqliteWalStore
    //    (including two distinct papers on the same host `arxiv.org` and a `contradicts` pair).
    let sources_seed = [
        (
            "paper/2401_12345",
            "https://arxiv.org/abs/2401.12345",
            "Paper A: Tokio Scheduler",
            "arxiv.org",
            "api",
            "# Paper A\nLine 2: Work-stealing scheduler achieves 42us p99.\n",
            Vec::<String>::new(),
        ),
        (
            "paper/2401_99999",
            "https://arxiv.org/abs/2401.99999",
            "Paper B: io_uring Runtime",
            "arxiv.org",
            "api",
            "# Paper B\nLine 2: Thread-per-core io_uring scales linearly.\n",
            Vec::<String>::new(),
        ),
        (
            "bench/primary_claim",
            "https://bench-a.org/2026/runtime?q=rust",
            "Bench A Report",
            "bench-a.org",
            "local_fetch",
            "# Bench A\nLine 2: Peak throughput reaches 120k RPS.\n",
            vec!["bench/counter_claim".to_owned()],
        ),
        (
            "bench/counter_claim",
            "https://bench-b.edu/2026/audit?q=zig",
            "Bench B Counter-Audit",
            "bench-b.edu",
            "browser_dom",
            "# Bench B\nLine 2: Under TLS 1.3 throughput drops to 68k RPS.\n",
            vec!["bench/primary_claim".to_owned()],
        ),
    ];

    let mut snap_rel_paths = Vec::new();
    for (idx, (key, url, title, indep, channel, md, contradicts)) in
        sources_seed.iter().enumerate()
    {
        let snap = write_source_snapshot(
            ws.path(),
            sid.as_str(),
            url,
            url,
            title,
            channel,
            md,
            None,
        )
        .unwrap();
        let rel = snap
            .markdown_path
            .strip_prefix(ws.path())
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        snap_rel_paths.push(rel.clone());

        record_evidence_with_provenance(
            parent_bb.as_ref(),
            None,
            false,
            EvidenceWriteInput {
                kind: EvidenceKind::VerifiedFact,
                key: (*key).to_owned(),
                target_surface: Some((*url).to_owned()),
                value: json!({ "summary": format!("Verified finding from {title}") }),
                evidence_event_id: format!("ev-prior-{idx}"),
                spill_path: None,
                supersedes: Vec::new(),
                reopen_scope: ReopenScope::None,
                author: agent.clone(),
            },
            Some(EvidenceProvenance {
                source_locator: Some((*url).to_owned()),
                snapshot_locator: Some(format!("{rel}:2")),
                independence_key: Some((*indep).to_owned()),
                channel: Some((*channel).to_owned()),
                verbatim_excerpt: Some(md.lines().nth(1).unwrap_or("").to_owned()),
                corroborates: Vec::new(),
                contradicts: contradicts.clone(),
            }),
        )
        .await
        .unwrap();
    }

    // 2. Simulate 54-message conversation history (including >28 tool messages so M05 drops old
    //    messages from its 28-item ledger) and trigger M05 ContextHygiene compaction!
    let m05 = ContextHygienePlugin::new(ContextHygieneConfig::default());
    let plugin_ctx = PluginContext {
        session_id: sid.clone(),
        agent_id: agent.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.path().to_path_buf(),
        work_dir: ws.path().to_path_buf(),
        session: Arc::clone(&parent_session),
        event_log: Arc::clone(&event_log),
        blackboard: Arc::clone(&parent_bb),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let mut messages = Vec::new();
    for turn in 0..27 {
        messages.push(ChatMessage::user(format!(
            "Research turn {turn}: inspect source metrics and compare scheduler latency."
        )));
        messages.push(ChatMessage::assistant(format!(
            "Completed turn {turn} analysis note with intermediate scratch text."
        )));
    }
    assert_eq!(messages.len(), 54);
    let mut compact_ctx = CompactContext {
        pinned_constraints: vec!["Cite only verified ledger URLs".to_owned()],
        messages,
        target_token_budget: 2048,
        allow_semantic_llm: true,
        compacted_summary: None,
        pruned_up_to: None,
    };
    m05.pre_compact(&plugin_ctx, &mut compact_ctx)
        .await
        .unwrap();
    let compacted_summary = compact_ctx
        .compacted_summary
        .as_deref()
        .expect("M05 pre_compact must generate a compacted summary for 54 messages");
    assert!(
        !compacted_summary.trim().is_empty(),
        "M05 compacted summary must be non-empty"
    );
    // Simulate engine pruning active window to [compacted_summary] + last 12 messages.
    let recent_tail = compact_ctx.messages.split_off(compact_ctx.messages.len() - 12);
    let active_after_compaction = std::iter::once(ChatMessage::user(compacted_summary.to_owned()))
        .chain(recent_tail)
        .collect::<Vec<_>>();
    assert_eq!(active_after_compaction.len(), 13);
    assert_eq!(
        load_active_evidence(parent_bb.as_ref()).await.unwrap().len(),
        4,
        "SqliteWalStore ledger must remain untouched by M05 compaction"
    );

    // 3. Run FrontierSweepTool (scenario = "deep-research") with offline MockLlmProvider.
    //    Seed two distinct papers on the SAME host (`arxiv.org`) to exercise ExactDocumentUri
    //    and `single_carrier_auto_focus = false`.
    let worker_llm = Arc::new(MockLlmProvider::new("mock-worker"));
    worker_llm.push_text(
        json!({
            "outcome": "verified",
            "scope": "primary_paper_a",
            "evidence_summary": "Confirmed Paper A metrics"
        })
        .to_string(),
    );
    worker_llm.push_text(
        json!({
            "outcome": "verified",
            "scope": "primary_paper_b",
            "evidence_summary": "Confirmed Paper B metrics"
        })
        .to_string(),
    );

    let synth_llm = Arc::new(MockLlmProvider::new("mock-synth"));
    // First call may be exhausted-frontier synthesis (if triggered) -> return JSON directive,
    // followed by the dedicated DeliverableReport final synthesis pass -> return Markdown report.
    let report_markdown = format!(
        "# Async Runtime Research Report\n\n\
         ## 执行摘要\n\
         Independent benchmarks show 42us p99 scheduling latency [1] and linear io_uring scaling [2], with TLS overhead creating a documented throughput dispute between 120k RPS [3] and 68k RPS [4].\n\n\
         ## 已核实结论\n\
         - Paper A reports 42us p99 [1](https://arxiv.org/abs/2401.12345) (`{}:2`).\n\
         - Paper B reports linear io_uring scaling [2](https://arxiv.org/abs/2401.99999) (`{}:2`).\n\n\
         ## 推导与争议\n\
         - Bench A claims 120k RPS [3](https://bench-a.org/2026/runtime?q=rust) (`{}:2`), directly contradicted by Bench B measuring 68k RPS under TLS 1.3 [4](https://bench-b.edu/2026/audit?q=zig) (`{}:2`).\n\n\
         ## 未决局限\n\
         - Long-tail NUMA contention under mixed workloads remains unmeasured.\n\n\
         ## 参考来源\n\
         - [1] https://arxiv.org/abs/2401.12345\n\
         - [2] https://arxiv.org/abs/2401.99999\n\
         - [3] https://bench-a.org/2026/runtime?q=rust\n\
         - [4] https://bench-b.edu/2026/audit?q=zig\n",
        snap_rel_paths[0], snap_rel_paths[1], snap_rel_paths[2], snap_rel_paths[3]
    );
    // Queue JSON for optional incremental/exhausted synth + Markdown for DeliverableReport pass.
    // Wait: let's inspect the order — if exhausted final synth triggers (since ev_count=4 > 0
    // and total_synth_invocations == 0), that consumes turn 1, and DeliverableReport consumes turn 2!
    synth_llm.push_text(
        json!({
            "final_summary": "All seeded research papers covered; ready for final deliverable report.",
            "goal_complete": true,
            "new_slices": []
        })
        .to_string(),
    );
    synth_llm.push_text(report_markdown.clone());

    let tool_reg = Arc::new(RwLock::new(ToolRegistry::new()));
    let runner = FrontierSweepRunner::new(
        "DEEP_RESEARCH_STATIC_PREFIX".to_owned(),
        Arc::clone(&worker_llm) as Arc<dyn LlmProvider>,
        Arc::clone(&synth_llm) as Arc<dyn LlmProvider>,
        "mock-worker".to_owned(),
        "mock-synth".to_owned(),
        Arc::clone(&parent_session),
        tool_reg,
        Arc::new(ExecutorRegistry::new()),
    )
    .with_parent_blackboard(Arc::clone(&parent_bb));
    let sweep_tool = FrontierSweepTool::new(runner);

    let sweep_req = FrontierSweepRequest {
        goal: "Compare Rust async runtime schedulers and reconcile benchmark conflicts".to_owned(),
        scenario: "deep-research".to_owned(),
        initial_surfaces: vec![
            FrontierSinkRecord {
                uri: "https://arxiv.org/abs/2401.12345?utm_source=test".to_owned(),
                dims: vec!["primary_evidence".to_owned()],
                trust: FrontierTrust::Confirmed,
                ..Default::default()
            },
            FrontierSinkRecord {
                uri: "https://arxiv.org/abs/2401.99999".to_owned(),
                dims: vec!["primary_evidence".to_owned()],
                trust: FrontierTrust::Confirmed,
                ..Default::default()
            },
        ],
        concurrency: Some(2),
        max_waves: Some(4),
        max_steps_per_probe: Some(4),
        max_wall_secs: Some(600),
        max_tokens: Some(1_000_000),
    };
    let tctx = ToolContext::new(sid.clone(), agent.clone(), ws.path().to_path_buf());
    let out = sweep_tool
        .execute(serde_json::to_value(sweep_req).unwrap(), &tctx)
        .await
        .unwrap();
    assert!(!out.is_error, "frontier_sweep failed: {}", out.content);

    let parsed: FrontierSweepResult = serde_json::from_str(&out.content).unwrap();
    assert_eq!(parsed.scenario, "deep-research");
    assert!(
        parsed.frontier_summary.total >= 2,
        "ExactDocumentUri must keep both arxiv.org papers as distinct cells: {:?}",
        parsed.frontier_summary
    );
    assert!(
        parsed.verified_evidence.len() >= 4,
        "All 4 hydrated SqliteWalStore evidence records must survive sweep"
    );
    let report_path_rel = parsed
        .report_path
        .as_deref()
        .expect("DeliverableReport must return report_path");

    // Verify the final DeliverableReport prompt received ALL 4 compacted-out URLs & provenance!
    let synth_reqs = synth_llm.recorded_requests();
    let final_prompt = synth_reqs
        .last()
        .and_then(|r| r.messages.last())
        .map(|m| m.content.as_str())
        .expect("deliverable synthesis request recorded");
    for required_url in [
        "https://arxiv.org/abs/2401.12345",
        "https://arxiv.org/abs/2401.99999",
        "https://bench-a.org/2026/runtime?q=rust",
        "https://bench-b.edu/2026/audit?q=zig",
    ] {
        assert!(
            final_prompt.contains(required_url),
            "DeliverableReport synthesis prompt must include {required_url} from SqliteWalStore ledger"
        );
    }
    assert!(
        final_prompt.contains("contradicts=["),
        "DeliverableReport synthesis prompt must include provenance.contradicts"
    );

    // Verify report.md written atomically at session research dir and contains all citations!
    let report_abs = ws.path().join(report_path_rel);
    assert!(report_abs.is_file(), "report.md must exist at {report_abs:?}");
    let disk_report = fs::read_to_string(&report_abs).unwrap();
    assert!(disk_report.contains("## 已核实结论"));
    assert!(disk_report.contains("## 推导与争议"));
    assert!(disk_report.contains("## 未决局限"));
    assert!(disk_report.contains("https://arxiv.org/abs/2401.12345"));
    assert!(disk_report.contains("https://bench-b.edu/2026/audit?q=zig"));

    // Verify parent BlackboardStore received mirrored `research/meta`, `research/frontier_summary`,
    // and parent EventLog received `BlackboardMutation` events for Desktop live streaming!
    let meta_entry = parent_bb
        .read(RESEARCH_META_KEY)
        .await
        .unwrap()
        .expect("research/meta mirrored to parent SqliteWalStore");
    assert_eq!(meta_entry.value["report_path"], json!(report_path_rel));
    let summary_entry = parent_bb
        .read("research/frontier_summary")
        .await
        .unwrap()
        .expect("research/frontier_summary mirrored to parent SqliteWalStore");
    assert!(summary_entry.value["total"].as_u64().unwrap_or(0) >= 2);

    let events = event_log.all_events().await.unwrap();
    let mutated_keys: Vec<String> = events
        .iter()
        .filter_map(|ev| match &ev.payload {
            EventPayload::BlackboardMutation { key, .. } => Some(key.clone()),
            _ => None,
        })
        .collect();
    assert!(
        mutated_keys.iter().any(|k| k == RESEARCH_META_KEY),
        "parent session must emit BlackboardMutation for research/meta; got {mutated_keys:?}"
    );
    assert!(
        mutated_keys.iter().any(|k| k == "research/frontier_summary"),
        "parent session must emit BlackboardMutation for research/frontier_summary; got {mutated_keys:?}"
    );

    // 4. Run M08 CleanCriticPlugin::on_stop (zero-LLM deterministic check) against parent SqliteWalStore!
    let critic = CleanCriticPlugin::new(
        CleanCriticConfig {
            verify_on_stop: true,
            verify_citations_on_stop: true,
            verify_external_citations_against_ledger: true,
            min_independent_sources_per_key_claim: 2,
            ..CleanCriticConfig::default()
        },
        Vec::new(),
    );
    let stop_ctx = StopContext {
        stop_retry_count: 0,
        max_stop_retries: 2,
        last_response: Some(parsed.summary.clone()),
        last_head_event_id: None,
        work_dir: ws.path().to_path_buf(),
        diagnostics: Vec::new(),
    };
    let decision = critic.on_stop(&plugin_ctx, &stop_ctx).await.unwrap();
    assert!(
        matches!(decision, HookDecision::Continue),
        "M08 deterministic verification must pass valid DeliverableReport: {decision:?}"
    );

    let research_dir = session_research_dir(ws.path(), sid.as_str());
    let ver_path = research_dir.join("verification_status.json");
    assert!(ver_path.is_file(), "verification_status.json must be written");
    let ver_status: ResearchVerificationStatus =
        serde_json::from_str(&fs::read_to_string(&ver_path).unwrap()).unwrap();
    assert!(ver_status.all_valid);
    assert_eq!(ver_status.broken_citations.len(), 0);
    assert_eq!(ver_status.total_citations, 8); // 4 URLs + 4 local snapshot file:line citations
    assert_eq!(ver_status.valid_citations, 8);
    assert!(
        ver_status
            .sources
            .iter()
            .any(|s| s.url == "https://arxiv.org/abs/2401.12345" && s.status == "verified")
    );
    assert!(
        ver_status
            .sources
            .iter()
            .any(|s| s.url == "https://bench-a.org/2026/runtime?q=rust"
                && s.status == "contradicted")
    );
    assert!(
        parent_bb
            .read(RESEARCH_VERIFICATION_KEY)
            .await
            .unwrap()
            .is_some(),
        "research/verification must be mirrored to parent SqliteWalStore"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m2_m08_rejects_hallucinated_url_and_passes_after_fix() {
    let ws = TempWs::new("m08_retry_recover");
    let sid = SessionId::new();
    let agent = AgentId::from_string("researcher");
    let bb: Arc<dyn BlackboardStore> =
        Arc::new(SqliteWalStore::open(ws.path().join(".qioqio/bb.sqlite")).unwrap());
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log),
        BudgetLimits::default(),
        Vec::new(),
    ));

    let snap = write_source_snapshot(
        ws.path(),
        sid.as_str(),
        "https://real.example.org/spec",
        "https://real.example.org/spec",
        "Real Spec",
        "api",
        "# Real Spec\nLine 2: Deterministic verification.\n",
        None,
    )
    .unwrap();
    let snap_rel = snap
        .markdown_path
        .strip_prefix(ws.path())
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/");

    let research_dir = session_research_dir(ws.path(), sid.as_str());
    fs::create_dir_all(&research_dir).unwrap();
    let report_path = research_dir.join("report.md");

    // Attempt 0: hallucinated URL present -> MUST trigger HookDecision::Retry.
    fs::write(
        &report_path,
        format!(
            "## 已核实结论\n- Real [1](https://real.example.org/spec) ({snap_rel}:2)\n- Fake [2](https://ghost-hallucination.invalid/fake-2026)\n"
        ),
    )
    .unwrap();

    let critic = CleanCriticPlugin::new(
        CleanCriticConfig {
            verify_on_stop: true,
            verify_citations_on_stop: true,
            verify_external_citations_against_ledger: true,
            ..CleanCriticConfig::default()
        },
        Vec::new(),
    );
    let plugin_ctx = PluginContext {
        session_id: sid.clone(),
        agent_id: agent,
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.path().to_path_buf(),
        work_dir: ws.path().to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::clone(&bb),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let dec0 = critic
        .on_stop(
            &plugin_ctx,
            &StopContext {
                stop_retry_count: 0,
                max_stop_retries: 2,
                last_response: Some("Initial report".to_owned()),
                last_head_event_id: None,
                work_dir: ws.path().to_path_buf(),
                diagnostics: Vec::new(),
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(&dec0, HookDecision::Retry { feedback } if feedback.contains("https://ghost-hallucination.invalid/fake-2026")),
        "expected Retry naming hallucinated URL, got {dec0:?}"
    );

    // Attempt 1: agent removes hallucinated URL -> MUST pass cleanly!
    fs::write(
        &report_path,
        format!("## 已核实结论\n- Real [1](https://real.example.org/spec) ({snap_rel}:2)\n"),
    )
    .unwrap();
    let dec1 = critic
        .on_stop(
            &plugin_ctx,
            &StopContext {
                stop_retry_count: 1,
                max_stop_retries: 2,
                last_response: Some("Fixed report".to_owned()),
                last_head_event_id: None,
                work_dir: ws.path().to_path_buf(),
                diagnostics: Vec::new(),
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(dec1, HookDecision::Continue),
        "fixed report must pass M08 cleanly: {dec1:?}"
    );
    let saved: ResearchVerificationStatus = serde_json::from_str(
        &fs::read_to_string(research_dir.join("verification_status.json")).unwrap(),
    )
    .unwrap();
    assert!(saved.all_valid);
    assert_eq!(saved.total_citations, 2);
    assert_eq!(saved.valid_citations, 2);
}
