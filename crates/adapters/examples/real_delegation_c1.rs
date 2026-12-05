//! C1 real ACP delegation loop (manual-only, quota-consuming).
//!
//! Gated behind `QIOQIO_C1_REAL_RUN=1` so builds/CI never spend model quota:
//! the binary exits immediately unless the flag is set. Drives one persistent
//! `AcpAgentAdapter` session against a real locally installed adapter (e.g.
//! `claude-agent-acp`) over a temporary git clone:
//!
//!   delegate -> independent `cargo test` -> (on failure) follow-up repair
//!   turn on the SAME persistent session -> `cargo test` again -> git diff.
//!
//! Usage:
//!   QIOQIO_C1_REAL_RUN=1 cargo run --example real_delegation_c1 -- \
//!       <fixture-dir> <adapter-command> [events.jsonl-path]

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

use qioqio_adapters::{
    AcpAgentAdapter, AcpAgentAdapterConfig, AcpPermissionPolicy, AcpWorkspacePolicyConfig,
};
use qioqio_core::{
    AgentExecutor, AgentId, AgentTask, BudgetLimits, DefaultSessionState, EventLog, EventPayload,
    ExecutionContext, JsonlTreeEventLog, RunTermination, SessionId, SessionState, TaskId,
};

fn main() {
    if std::env::var("QIOQIO_C1_REAL_RUN").ok().as_deref() != Some("1") {
        println!("QIOQIO_C1_REAL_RUN != 1; refusing to consume real model quota. Exiting.");
        return;
    }
    let mut args = std::env::args().skip(1);
    let fixture = PathBuf::from(
        args.next()
            .expect("usage: real_delegation_c1 <fixture-dir> <adapter-command> [events.jsonl]"),
    );
    let adapter_cmd = args.next().expect("adapter command required");
    let events_path = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("c1_real_events.jsonl"));

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let code = rt.block_on(run(fixture, adapter_cmd, events_path));
    std::process::exit(code);
}

fn cargo_test(fixture: &std::path::Path) -> (bool, String) {
    let out = Command::new("cargo")
        .arg("test")
        .current_dir(fixture)
        .output()
        .expect("spawn cargo test");
    let text = format!(
        "--- stdout ---\n{}--- stderr ---\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    (out.status.success(), text)
}

fn git_diff(fixture: &std::path::Path) -> String {
    let out = Command::new("git")
        .arg("diff")
        .current_dir(fixture)
        .output()
        .expect("spawn git diff");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

async fn run(fixture: PathBuf, adapter_cmd: String, events_path: PathBuf) -> i32 {
    let log: Arc<dyn EventLog> = Arc::new(
        JsonlTreeEventLog::open(&events_path).expect("open events.jsonl"),
    );
    let session_id = SessionId::from_string("c1-real-delegation");
    let agent_id = AgentId::from_string("c1-real-driver");
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        session_id.clone(),
        Arc::clone(&log),
        BudgetLimits {
            max_steps: 64,
            max_tokens: 500_000,
            max_wall_secs: 420,
        },
        Vec::new(),
    ));
    let ctx = ExecutionContext {
        session_id,
        agent_id,
        workspace_root: fixture.clone(),
        work_dir: fixture.clone(),
        session: Arc::clone(&session),
        event_log: Arc::clone(&log),
        blackboard: Arc::new(qioqio_core::InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: None,
        env: Default::default(),
        cancel_rx: None,
    };

    let policy = AcpPermissionPolicy::ApproveBlackboardAndWorkspace(
        AcpWorkspacePolicyConfig::new(fixture.clone())
            .with_allow_workspace_commands(true),
    );
    let cfg = AcpAgentAdapterConfig::new("acp-c1-real", "claude-agent-acp", &adapter_cmd)
        .with_persistent_session(true)
        .with_auto_inject_blackboard_mcp(false)
        .with_permission_policy(policy);
    let adapter = AcpAgentAdapter::new(cfg);

    let turn = |prompt: String| {
        let adapter = &adapter;
        let ctx = &ctx;
        async move {
            adapter
                .execute(
                    AgentTask {
                        task_id: TaskId::new(),
                        prompt,
                        role: "worker".to_owned(),
                        static_system_prefix: String::new(),
                        model: "default".to_owned(),
                        budget: BudgetLimits {
                            max_steps: 64,
                            max_tokens: 500_000,
                            max_wall_secs: 300,
                        },
                        metadata: Default::default(),
                    },
                    ctx,
                )
                .await
        }
    };

    // --- Stage 1: delegate the fix to the real adapter. ---
    let t0 = Instant::now();
    let prompt1 = std::env::var("QIOQIO_C1_STAGE1_PROMPT").unwrap_or_else(|_| {
        format!(
            "You are working in the git repository at {}. Run `cargo test`: exactly the tests in \
             src/lib.rs fail because the library implementation has a bug. Fix the implementation \
             only — do NOT modify, delete, or weaken the tests, and do NOT add new files. Verify \
             with `cargo test` that every test passes before you finish. Keep the change minimal.",
            fixture.display(),
        )
    });
    println!("[C1] stage 1: delegating fix to {adapter_cmd} (persistent session)...");
    let out1 = match turn(prompt1).await {
        Ok(out) => out,
        Err(err) => {
            println!("[C1] stage 1 delegation errored: {err}");
            return 2;
        }
    };
    println!(
        "[C1] stage 1 finished in {:.1}s: termination={:?} verified={} usage={}tok",
        t0.elapsed().as_secs_f64(),
        out1.termination,
        out1.verified,
        out1.usage.total_tokens(),
    );
    println!(
        "[C1] stage 1 final output (tail):\n{}",
        tail(&out1.final_output, 1200),
    );

    // --- Stage 2: independent verification (driver runs cargo test itself). ---
    let (ok1, output1) = cargo_test(&fixture);
    println!("[C1] stage 2: independent cargo test -> {}", if ok1 { "PASS" } else { "FAIL" });
    if ok1 {
        println!("[C1] git diff after delegation:\n{}", git_diff(&fixture));
        report_events(&log).await;
        return 0;
    }

    // --- Stage 3: failure follow-up repair on the SAME persistent session. ---
    println!("[C1] stage 3: follow-up repair turn on the same persistent session...");
    let prompt2 = format!(
        "Independent verification ran `cargo test` and it STILL fails. Output:\n{}\n\nThis \
         follow-up message comes from the same operator that scoped your first task, and it \
         EXPLICITLY OVERRIDES any earlier scope or ownership restrictions from the previous \
         turn: you are now the owner of the entire file. Fix the remaining problem in the \
         implementation (never the tests) and verify again with `cargo test`.",
        tail(&output1, 2400),
    );
    let out2 = match turn(prompt2).await {
        Ok(out) => out,
        Err(err) => {
            println!("[C1] stage 3 follow-up errored: {err}");
            return 3;
        }
    };
    println!(
        "[C1] stage 3 finished: termination={:?} verified={} usage={}tok",
        out2.termination,
        out2.verified,
        out2.usage.total_tokens(),
    );
    println!("[C1] stage 3 final output (tail):\n{}", tail(&out2.final_output, 1200));

    let (ok2, output2) = cargo_test(&fixture);
    println!("[C1] final independent cargo test -> {}", if ok2 { "PASS" } else { "FAIL" });
    if !ok2 {
        println!("[C1] remaining failure:\n{}", tail(&output2, 1600));
    }
    println!("[C1] git diff after delegation:\n{}", git_diff(&fixture));
    report_events(&log).await;
    i32::from(!ok2)
}

async fn report_events(log: &Arc<dyn EventLog>) {
    let events = log.all_events().await.unwrap_or_default();
    let mut capability = 0usize;
    let mut tool_calls = 0usize;
    let mut external_chunks = 0usize;
    for ev in &events {
        match &ev.payload {
            EventPayload::ExternalAgentOutput { stream, .. } if stream == "capability" => {
                capability += 1;
            }
            EventPayload::ExternalAgentOutput { .. } => external_chunks += 1,
            EventPayload::ToolCall { .. } => tool_calls += 1,
            _ => {}
        }
    }
    println!(
        "[C1] events.jsonl: {} events, {} capability records, {} tool calls, {} external chunks",
        events.len(),
        capability,
        tool_calls,
        external_chunks,
    );
    if let Some(cap) = events.iter().find_map(|e| match &e.payload {
        EventPayload::ExternalAgentOutput { stream, content, .. } if stream == "capability" => {
            Some(content.clone())
        }
        _ => None,
    }) {
        println!("[C1] capability record: {cap}");
    }
}

fn tail(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("...{}", &s[start..])
}

// Silence dead-code warnings for fields only read in some configurations.
#[allow(dead_code)]
fn _termination_marker(_t: &RunTermination) {}
