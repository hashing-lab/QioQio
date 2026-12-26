#[path = "common/mod.rs"]
mod common;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use qioqio_cli::wiring::mission_cmd::LocalMissionControlClient;
use qioqio_core::ToolContext;
use qioqio_daemon::{
    DaemonResult, EnqueueMissionRequest, EnqueueUnitRequest, MissionQueueConfig,
    MissionQueueStore, MissionScheduler, MissionSchedulerConfig, MissionStatus,
    MissionUnitExecutor, MissionUnitRecord, PauseStateSignal, UnitLaunchContext, UnitLaunchMode,
    UnitRunOutcome, UnitStatus, UnitTerminationReason,
};
use qioqio_facts::{
    EvidenceKind, FactKind, FactStore, LifecycleState, NewEvidenceInput, NewFactInput, OriginRef,
    ScopeSpec, VerificationStatus, Visibility,
};
use qioqio_tools::{MissionControlClient, MissionControlParams, MissionEnqueueParams, MissionStatusParams, register_mission_tools};
use serde_json::{Value, json};
use tokio::sync::watch;

use common::{HarnessCmd, MockScriptBuilder, TestDir, profiles_dir};

fn create_synth_repo_with_diff(repo: &Path) -> String {
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("src/auth.c"),
        "int check_auth(const char *tok) {\n    return tok != 0;\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/parser.c"),
        "int parse_len(int n) {\n    return n;\n}\n",
    )
    .unwrap();
    "\
diff --git a/src/auth.c b/src/auth.c
index 1111111..2222222 100644
--- a/src/auth.c
+++ b/src/auth.c
@@ -1,3 +1,4 @@
+int check_admin_bypass(const char *hdr) {
     return hdr != 0;
 }
"
    .to_owned()
}

#[derive(Clone)]
struct LaunchLog {
    unit_id: String,
    epoch: u32,
    mode: String,
    prompt: String,
}

struct SyntheticMissionExecutor {
    launches: Mutex<Vec<LaunchLog>>,
    steers: Mutex<Vec<(String, String)>>,
    scripted_outcomes: Mutex<HashMap<String, Vec<UnitTerminationReason>>>,
    gate_tx: watch::Sender<bool>,
    _gate_rx: watch::Receiver<bool>,
}

impl SyntheticMissionExecutor {
    fn new() -> Arc<Self> {
        let (gate_tx, _gate_rx) = watch::channel(false);
        Arc::new(Self {
            launches: Mutex::new(Vec::new()),
            steers: Mutex::new(Vec::new()),
            scripted_outcomes: Mutex::new(HashMap::new()),
            gate_tx,
            _gate_rx,
        })
    }

    fn set_gate(&self, blocked: bool) {
        let _ = self.gate_tx.send(blocked);
    }

    fn push_outcomes(&self, unit_id: &str, list: Vec<UnitTerminationReason>) {
        self.scripted_outcomes
            .lock()
            .unwrap()
            .insert(unit_id.to_owned(), list);
    }

    fn launches(&self) -> Vec<LaunchLog> {
        self.launches.lock().unwrap().clone()
    }

    fn steers(&self) -> Vec<(String, String)> {
        self.steers.lock().unwrap().clone()
    }
}

#[async_trait]
impl MissionUnitExecutor for SyntheticMissionExecutor {
    async fn run_unit(
        &self,
        ctx: UnitLaunchContext,
        mut pause_rx: watch::Receiver<PauseStateSignal>,
    ) -> DaemonResult<UnitRunOutcome> {
        let (mode_str, session_dir) = match &ctx.mode {
            UnitLaunchMode::Fresh { session_dir } => ("fresh".to_owned(), session_dir.clone()),
            UnitLaunchMode::ResumeContinue { session_dir, .. } => {
                ("resume_continue".to_owned(), session_dir.clone())
            }
            UnitLaunchMode::CleanEpoch {
                epoch, session_dir, ..
            } => (format!("clean_epoch_{epoch}"), session_dir.clone()),
        };

        std::fs::create_dir_all(&session_dir)?;
        let events_log = session_dir.join("events.jsonl");
        if !events_log.exists() {
            std::fs::write(&events_log, "")?;
        }
        let radix_path = session_dir.join("radix_state.json");
        if !radix_path.exists() {
            std::fs::write(
                &radix_path,
                r#"{"schema_version":2,"frontier":[{"surface":"code://src/auth.c#check_admin_bypass","condition":"access_control","vantage":"unauth","priority":95,"status":"unexplored","reopened_by_identity":null,"last_outcome_class":null,"last_evidence_ref":null,"attempts":0,"reopen_count":0}]}"#,
            )?;
        }

        self.launches.lock().unwrap().push(LaunchLog {
            unit_id: ctx.unit.unit_id.clone(),
            epoch: ctx.unit.epoch,
            mode: mode_str,
            prompt: ctx.effective_prompt.clone(),
        });

        let scripted = self
            .scripted_outcomes
            .lock()
            .unwrap()
            .get_mut(&ctx.unit.unit_id)
            .and_then(|q| (!q.is_empty()).then(|| q.remove(0)));

        let mut gate_rx = self.gate_tx.subscribe();
        if *gate_rx.borrow() {
            loop {
                if !*gate_rx.borrow() {
                    break;
                }
                let ps = pause_rx.borrow().clone();
                if ps.paused && ps.release_lock {
                    return Ok(UnitRunOutcome {
                        termination: UnitTerminationReason::PausedReleaseLock,
                        session_id: Some(format!("sess-{}", ctx.unit.unit_id)),
                        session_dir: Some(session_dir),
                        events_log_path: Some(events_log),
                        head_event_id: Some("ev-head-1".to_owned()),
                        radix_state_path: Some(radix_path),
                        tokens_used: 15,
                        active_wall_secs: 1,
                        verified_findings: 0,
                        candidate_findings: 1,
                        compact_asset_index: Some("verified: check_admin_bypass".to_owned()),
                    });
                }
                if ps.cancelled {
                    return Ok(UnitRunOutcome {
                        termination: UnitTerminationReason::Cancelled,
                        ..UnitRunOutcome::completed()
                    });
                }
                tokio::select! {
                    c = gate_rx.changed() => {
                        if c.is_err() || !*gate_rx.borrow() { break; }
                    }
                    c = pause_rx.changed() => {
                        if c.is_err() { break; }
                    }
                }
            }
        }

        let term = scripted.unwrap_or(UnitTerminationReason::Completed);
        if matches!(term, UnitTerminationReason::CompactionFatigue { .. }) {
            std::fs::write(
                session_dir.join("HANDOFF.md"),
                "Epoch 1 handoff: check_admin_bypass needs unauth verification.",
            )?;
        }

        Ok(UnitRunOutcome {
            termination: term,
            session_id: Some(format!("sess-{}-e{}", ctx.unit.unit_id, ctx.unit.epoch)),
            session_dir: Some(session_dir),
            events_log_path: Some(events_log),
            head_event_id: Some(format!("ev-head-e{}", ctx.unit.epoch)),
            radix_state_path: Some(radix_path),
            tokens_used: 20,
            active_wall_secs: 1,
            verified_findings: 1,
            candidate_findings: 0,
            compact_asset_index: Some("m16-index: check_admin_bypass [verified]".to_owned()),
        })
    }

    async fn steer_running_unit(&self, unit: &MissionUnitRecord, msg: &str) -> DaemonResult<()> {
        self.steers
            .lock()
            .unwrap()
            .push((unit.unit_id.clone(), msg.to_owned()));
        Ok(())
    }
}

#[tokio::test]
async fn mission_tools_mutual_exclusion_two_tier_budgets_and_clean_epoch() {
    let dir = TestDir::new("zda_mission_tools");
    let repo = dir.child("repo");
    let _diff = create_synth_repo_with_diff(&repo);
    let db_path = dir.child("missions.db");
    let sessions_root = dir.child("mission_sessions");

    // 1. Test Main Thread tools (`mission_enqueue`, `mission_status`, `mission_control`)
    //    via `LocalMissionControlClient` & `register_mission_tools`.
    let client: Arc<dyn MissionControlClient> =
        Arc::new(LocalMissionControlClient::new(db_path.clone(), repo.clone()));
    let mut reg = qioqio_core::ToolRegistry::new();
    register_mission_tools(&mut reg, Arc::clone(&client)).unwrap();
    let enq_tool = reg.get_registered("mission_enqueue").unwrap().tool.clone();
    let status_tool = reg.get_registered("mission_status").unwrap().tool.clone();
    let ctrl_tool = reg.get_registered("mission_control").unwrap().tool.clone();
    let tctx = ToolContext::new(
        qioqio_core::SessionId::new(),
        qioqio_core::AgentId::from_string("main"),
        repo.clone(),
    );

    let enq_out = enq_tool
        .execute(
            json!({
                "title": "Zero-Day Repo Sweep",
                "prompt": "Audit src/auth.c diff hunks",
                "scenario_profile": "zero-day-audit",
                "max_slots": 2,
                "resource_lock": "repo://auth.c",
                "vantage": "unauth",
                "priority": 95
            }),
            &tctx,
        )
        .await
        .unwrap();
    assert!(!enq_out.is_error, "mission_enqueue error: {}", enq_out.content);
    let enq_val: Value = serde_json::from_str(&enq_out.content).unwrap();
    let m_tool_id = enq_val["mission"]["mission_id"].as_str().unwrap().to_owned();

    let st_out = status_tool
        .execute(json!({"mission_id": m_tool_id, "include_events": true}), &tctx)
        .await
        .unwrap();
    assert!(!st_out.is_error);

    for (action, extra) in [
        ("pause", json!({"release_lock": false})),
        ("steer", json!({"message": "focus on check_admin_bypass"})),
        ("extend_budget", json!({"additional_tokens": 5000, "additional_wall_secs": 300})),
        ("resume", json!({})),
    ] {
        let mut args = json!({"mission_id": m_tool_id, "action": action});
        for (k, v) in extra.as_object().unwrap() {
            args[k] = v.clone();
        }
        let res = ctrl_tool.execute(args, &tctx).await.unwrap();
        assert!(!res.is_error, "mission_control {action} failed: {}", res.content);
    }

    // Also test direct trait methods for MissionEnqueueParams / MissionStatusParams / MissionControlParams.
    let direct_status = client
        .status(MissionStatusParams {
            mission_id: Some(m_tool_id.clone()),
            include_events: false,
        })
        .await
        .unwrap();
    assert_eq!(
        direct_status["snapshot"]["mission_id"].as_str(),
        Some(m_tool_id.as_str())
    );
    let _ = client
        .enqueue(MissionEnqueueParams {
            mission_id: Some(m_tool_id.clone()),
            title: "Secondary unit".to_owned(),
            prompt: "Audit parser.c".to_owned(),
            scenario_profile: None,
            workdir: None,
            max_slots: None,
            resource_lock: Some("repo://parser.c".to_owned()),
            vantage: Some("auth_user".to_owned()),
            priority: Some(80),
            unit_token_budget: None,
            unit_wall_budget_secs: None,
            mission_token_budget: None,
            mission_wall_budget_secs: None,
        })
        .await
        .unwrap();
    let _ = client
        .control(MissionControlParams {
            mission_id: m_tool_id,
            unit_id: None,
            action: "cancel".to_owned(),
            release_lock: true,
            message: None,
            additional_tokens: None,
            additional_wall_secs: None,
        })
        .await
        .unwrap();

    // 2. Test max_slots + resource_lock mutual exclusion, two-tier budgets, and Clean-Epoch E#1 -> E#2.
    let store = Arc::new(
        MissionQueueStore::open_with_config(
            MissionQueueConfig::new(&db_path).with_sessions_root(&sessions_root),
        )
        .unwrap(),
    );
    let exec = SyntheticMissionExecutor::new();
    exec.set_gate(true);
    let sched = MissionScheduler::new(
        Arc::clone(&store),
        Arc::clone(&exec) as Arc<_>,
        MissionSchedulerConfig::default(),
    );

    sched
        .enqueue_and_start(EnqueueMissionRequest {
            mission_id: Some("m-dual".to_owned()),
            title: "Dual-loop zero-day audit".to_owned(),
            scenario_profile: "zero-day-audit".to_owned(),
            workdir: repo.display().to_string(),
            max_slots: 2,
            mission_token_budget: 150,
            units: vec![
                EnqueueUnitRequest {
                    unit_id: Some("u-1".to_owned()),
                    title: "AuthC-unauth".to_owned(),
                    prompt: "audit auth.c".to_owned(),
                    priority: 95,
                    resource_lock: Some("lock://auth.c".to_owned()),
                    vantage: Some("unauth".to_owned()),
                    unit_token_budget: 40,
                    ..Default::default()
                },
                EnqueueUnitRequest {
                    unit_id: Some("u-2".to_owned()),
                    title: "AuthC-admin".to_owned(),
                    prompt: "audit auth.c admin".to_owned(),
                    priority: 85,
                    resource_lock: Some("lock://auth.c".to_owned()),
                    vantage: Some("admin".to_owned()),
                    unit_token_budget: 400,
                    ..Default::default()
                },
                EnqueueUnitRequest {
                    unit_id: Some("u-3".to_owned()),
                    title: "ParserC".to_owned(),
                    prompt: "audit parser.c".to_owned(),
                    priority: 70,
                    resource_lock: Some("lock://parser.c".to_owned()),
                    vantage: Some("unauth".to_owned()),
                    unit_token_budget: 400,
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if exec.launches().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // u-1 and u-3 launched; u-2 blocked on resource_lock="lock://auth.c"!
    let running_ids: Vec<String> = exec.launches().into_iter().map(|l| l.unit_id).collect();
    assert_eq!(running_ids, vec!["u-1", "u-3"]);

    // Hot steer u-1 + hot pause/resume.
    sched
        .steer_unit("m-dual", Some("u-1"), "check boundary".to_owned())
        .await
        .unwrap();
    assert_eq!(exec.steers().len(), 1);
    sched.pause_unit("m-dual", "u-1", false).await.unwrap();
    assert_eq!(store.get_unit("u-1").unwrap().unwrap().status, UnitStatus::Paused);
    // Still holds lock -> u-2 not started yet.
    assert_eq!(exec.launches().len(), 2);
    sched.resume_unit("m-dual", "u-1").await.unwrap();
    assert_eq!(store.get_unit("u-1").unwrap().unwrap().status, UnitStatus::Running);

    // Tier 1 budget hit on u-1 -> ONLY u-1 becomes BudgetExhausted, u-3 stays Running, and u-2 starts!
    let d1 = sched.report_unit_progress("u-1", 45, 1, 1, 0).await.unwrap();
    assert!(d1.unit_exceeded);
    assert!(!d1.mission_exceeded);
    assert_eq!(d1.unit_status, UnitStatus::BudgetExhausted);
    assert_eq!(store.get_unit("u-3").unwrap().unwrap().status, UnitStatus::Running);

    // Tier 2 budget hit on u-3 (45 + 120 = 165 >= 150) -> MissionStatus::Paused!
    let d2 = sched.report_unit_progress("u-3", 120, 2, 0, 1).await.unwrap();
    assert!(d2.mission_exceeded);
    assert_eq!(d2.mission_status, MissionStatus::Paused);

    // Extend budget -> Mission returns to Running; release gate and complete.
    let ext = sched.extend_budget("m-dual", 1000, 60).await.unwrap();
    assert_eq!(ext.status, Some(MissionStatus::Running));
    exec.set_gate(false);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if store.get_mission("m-dual").unwrap().unwrap().status == MissionStatus::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();

    // 3. Clean-Epoch Continuity (E#1 CompactionFatigue -> E#2 carrying radix_state.json +
    //    compact M16 index + archived HANDOFF.epoch-1.md).
    exec.push_outcomes(
        "u-ce",
        vec![
            UnitTerminationReason::CompactionFatigue { compactions: 4 },
            UnitTerminationReason::Completed,
        ],
    );
    sched
        .enqueue_and_start(EnqueueMissionRequest {
            mission_id: Some("m-ce".to_owned()),
            title: "Clean Epoch Mission".to_owned(),
            scenario_profile: "zero-day-audit".to_owned(),
            workdir: repo.display().to_string(),
            max_slots: 1,
            units: vec![EnqueueUnitRequest {
                unit_id: Some("u-ce".to_owned()),
                title: "Epoch-Unit".to_owned(),
                prompt: "audit auth.c".to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        })
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if store.get_mission("m-ce").unwrap().unwrap().status == MissionStatus::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();

    let ce_launches: Vec<LaunchLog> = exec
        .launches()
        .into_iter()
        .filter(|l| l.unit_id == "u-ce")
        .collect();
    assert_eq!(ce_launches.len(), 2);
    assert_eq!(ce_launches[0].epoch, 1);
    assert_eq!(ce_launches[1].epoch, 2);
    assert_eq!(ce_launches[1].mode, "clean_epoch_2");
    assert!(ce_launches[1].prompt.contains("<mission_epoch_seed"));
    assert!(ce_launches[1].prompt.contains("m16-index: check_admin_bypass [verified]"));
    assert!(ce_launches[1].prompt.contains("HANDOFF.epoch-1.md"));

    let e2_dir = sessions_root.join("m-ce").join("u-ce").join("epoch-2");
    assert!(e2_dir.join("radix_state.json").is_file());
    assert!(e2_dir.join("HANDOFF.epoch-1.md").is_file());

    // Verify real `qioqio-harness run --profile zero-day-audit` accepts the carried E#2 radix_state.json.
    let e2_script = MockScriptBuilder::new()
        .push_text("worker", "Epoch 2 verified carried frontier cleanly.")
        .write_to(&dir, "e2_script.json");
    let e2_run = HarnessCmd::new(&dir)
        .args(["run", "--profile", "zero-day-audit", "--profiles-dir"])
        .arg(profiles_dir())
        .arg("--workdir")
        .arg(&repo)
        .arg("--session-dir")
        .arg(&e2_dir)
        .arg("--mock-script")
        .arg(&e2_script)
        .args(["--prompt", &ce_launches[1].prompt, "--json", "--no-progress"])
        .run_json();
    assert_eq!(e2_run.1["termination"]["kind"], "completed");
}

#[test]
fn cli_mission_and_fact_curate_invocations_work_end_to_end() {
    let dir = TestDir::new("zda_cli_mission_fact");
    let repo = dir.child("repo");
    let _diff = create_synth_repo_with_diff(&repo);
    let missions_db = dir.child("cli_missions.db");
    let facts_dir = dir.child("cli_facts");

    // 1. `qioqio-harness mission add/status/pause/resume/steer --json`
    let (_, added) = HarnessCmd::new(&dir)
        .env("QIOQIO_MISSIONS_DB", &missions_db)
        .args(["mission", "add", "--title", "CLI Mission", "--prompt", "audit auth.c", "--profile", "zero-day-audit", "--workdir"])
        .arg(&repo)
        .args(["--resource-lock", "repo://auth.c", "--vantage", "unauth", "--json"])
        .run_json();
    let mid = added["mission"]["mission_id"].as_str().unwrap().to_owned();
    let uid = added["units"][0]["unit_id"].as_str().unwrap().to_owned();

    let (_, st) = HarnessCmd::new(&dir)
        .env("QIOQIO_MISSIONS_DB", &missions_db)
        .args(["mission", "status", "--mission-id", &mid, "--json"])
        .run_json();
    assert_eq!(st["snapshot"]["mission_id"], mid);

    let (_, paused_unit) = HarnessCmd::new(&dir)
        .env("QIOQIO_MISSIONS_DB", &missions_db)
        .args(["mission", "pause", "--mission-id", &mid, "--unit-id", &uid, "--release-lock", "--json"])
        .run_json();
    assert_eq!(paused_unit["snapshot"]["units"][0]["status"], "suspended");

    let (_, steered) = HarnessCmd::new(&dir)
        .env("QIOQIO_MISSIONS_DB", &missions_db)
        .args(["mission", "steer", "--mission-id", &mid, "--unit-id", &uid, "--message", "prioritize check_admin_bypass", "--json"])
        .run_json();
    assert_eq!(steered["action"], "steer");

    let (_, paused_mission) = HarnessCmd::new(&dir)
        .env("QIOQIO_MISSIONS_DB", &missions_db)
        .args(["mission", "pause", "--mission-id", &mid, "--json"])
        .run_json();
    assert_eq!(paused_mission["snapshot"]["status"], "paused");

    let (_, resumed) = HarnessCmd::new(&dir)
        .env("QIOQIO_MISSIONS_DB", &missions_db)
        .args(["mission", "resume", "--mission-id", &mid, "--unit-id", &uid, "--additional-tokens", "2500", "--json"])
        .run_json();
    assert_eq!(resumed["snapshot"]["status"], "running");
    assert_eq!(resumed["snapshot"]["mission_token_budget"], 2500);
    assert_eq!(resumed["snapshot"]["units"][0]["status"], "queued");

    // 2. `qioqio-harness fact curate --facts-dir ... --json`
    let fstore = FactStore::open_dir(&facts_dir).unwrap();
    let origin = OriginRef::agent("cli", "reviewer", "sess-cli-1", "zero-day-audit");
    fstore
        .record_fact(NewFactInput {
            vault: "engagement/zero-day-audit".to_owned(),
            visibility: Visibility::Private,
            kind: FactKind::Mechanism,
            title: "Bypass in check_admin_bypass".to_owned(),
            claim: "Header check returns true on any non-null header".to_owned(),
            excerpt: None,
            surface: "code://src/auth.c#check_admin_bypass".to_owned(),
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
            origin,
            evidence: vec![NewEvidenceInput {
                relation: Default::default(),
                evidence_kind: EvidenceKind::StaticCitation,
                locator: "src/auth.c:1".to_owned(),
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

    let (_, dry) = HarnessCmd::new(&dir)
        .arg("fact")
        .arg("--facts-dir")
        .arg(&facts_dir)
        .args(["--json", "curate", "--session-id", "sess-cli-1", "--dry-run"])
        .run_json();
    assert_eq!(dry["staged_scanned"], 1);
    assert_eq!(dry["approved_count"], 1);
    assert_eq!(dry["dry_run"], true);

    let (_, applied) = HarnessCmd::new(&dir)
        .arg("fact")
        .arg("--facts-dir")
        .arg(&facts_dir)
        .args(["--json", "curate", "--session-id", "sess-cli-1"])
        .run_json();
    assert_eq!(applied["approved_count"], 1);
    assert_eq!(applied["dry_run"], false);
}
