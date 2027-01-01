use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use qioqio_core::{ChatMessage, Role, ToolSpec};
use serde_json::json;

use super::*;

fn make_rule(id: &str, priority: ImprintPriority, trigger: ImprintTriggerSpec, body: &str) -> SkillImprintSpec {
    SkillImprintSpec {
        id: id.to_owned(),
        priority,
        trigger,
        body: body.to_owned(),
        decay_turns: DEFAULT_DECAY_TURNS,
        cooldown_turns: DEFAULT_COOLDOWN_TURNS,
        max_fires_per_session: None,
        suppression_scope: SuppressionScope::Session,
        suppress_window_turns: None,
        suppress_during_wrapup: None,
        suppress_on_ledger_delta: false,
        cancel_on_tools: Vec::new(),
        cancel_on_args_regex: None,
        require_tools_unlocked: Vec::new(),
        require_context_regex: None,
        suppress_on_history_regex: None,
    }
}

#[test]
fn yaml_round_trip_all_triggers_and_relaxed_defaults() {
    let yaml = r#"
- id: r_contract
  priority: critical
  trigger:
    kind: contract_rejected
  body: "Switch to interactive tool."
- id: r_err
  trigger:
    kind: tool_error
    tool_names: [exec_tool]
    min_consecutive: 2
  body: "Check arguments after errors."
- id: r_timeout
  priority: high
  trigger:
    kind: tool_timeout_or_detached
    tool_names: [exec_tool]
  cancel_on_tools: [session_mux]
  require_tools_unlocked: [session_mux]
  body: "Inspect background session."
- id: r_spill
  trigger:
    kind: output_spill
    spill_tags: [binary, minified, truncated]
  body: "Inspect spill path directly."
- id: r_regex
  trigger:
    kind: tool_output_regex
    tool_names: [exec_tool]
    regex: "SIGNAL_[0-9]+"
  cancel_on_args_regex: "mode=structured"
  body: "Run structured mode."
- id: r_streak
  trigger:
    kind: fallback_tool_streak
    tool_names: [exec_tool]
    min_streak: 4
  suppress_on_ledger_delta: true
  body: "Pivot away from fallback tool."
- id: r_stall
  trigger:
    kind: stall_warning
    min_stall_steps: 2
  body: "Break stall loop."
- id: r_focus
  trigger:
    kind: gear_focus_enter
  body: "Focus mode guidance."
- id: r_compact
  trigger:
    kind: post_compaction
  body: "Post-compaction recovery."
- id: r_cold
  trigger:
    kind: worker_cold_start
  decay_turns: 10
  body: "Cold start checklist."
"#;
    let specs: Vec<SkillImprintSpec> = yaml_serde::from_str(yaml).expect("valid yaml");
    assert_eq!(specs.len(), 10);
    assert_eq!(specs[0].priority, ImprintPriority::Critical);
    assert_eq!(specs[0].decay_turns, 2);
    assert_eq!(specs[0].cooldown_turns, 4);
    assert_eq!(specs[0].max_fires_per_session, None);
    assert!(!specs[0].effective_suppress_during_wrapup());
    assert!(specs[1].effective_suppress_during_wrapup());
    assert!(specs[2].effective_suppress_during_wrapup());
    assert!(!specs[1].suppress_on_ledger_delta);
    assert!(specs[5].suppress_on_ledger_delta);
    // No arbitrary upper clamp on decay_turns.
    assert_eq!(specs[9].effective_decay_turns(), 10);

    let serialized = yaml_serde::to_string(&specs).expect("serialize");
    let reparsed: Vec<SkillImprintSpec> = yaml_serde::from_str(&serialized).expect("reparse");
    assert_eq!(specs, reparsed);
}

#[test]
fn verbatim_long_body_is_never_truncated() {
    let long_body = format!(
        "step 1: run command\n{}\nstep 99: verify final output",
        "arg=value ".repeat(300)
    );
    assert!(long_body.len() > 2_500);
    let compiled = compile_skill_imprints(
        "demo_skill",
        &[make_rule("long_card", ImprintPriority::Normal, ImprintTriggerSpec::WorkerColdStart, &long_body)],
    );
    let mut coord = RecencyImprintCoordinator::new(compiled, ImprintCoordinatorConfig::default());
    coord.on_worker_cold_start();
    let rendered = coord.render_for_turn(false, None);
    assert_eq!(rendered.len(), 1);
    assert!(rendered[0].contains(&long_body));
}

#[test]
fn decay_cooldown_and_unlimited_session_refires_work_across_long_sessions() {
    let mut spec = make_rule("refire_rule", ImprintPriority::High, ImprintTriggerSpec::ContractRejected, "Use alternate tool");
    spec.decay_turns = 2;
    spec.cooldown_turns = 3;
    spec.max_fires_per_session = None;
    let compiled = compile_skill_imprints("skill_a", &[spec]);
    let mut coord = RecencyImprintCoordinator::new(compiled, ImprintCoordinatorConfig::default());

    for cycle in 1..=5u32 {
        coord.on_contract_rejected("skill_a", "exec_tool", "blocked");
        let t1 = coord.render_for_turn(false, None);
        assert_eq!(t1.len(), 1, "cycle {cycle} turn 1");
        assert!(t1[0].contains("turns_left=\"2\""));
        let t2 = coord.render_for_turn(false, None);
        assert_eq!(t2.len(), 1, "cycle {cycle} turn 2");
        assert!(t2[0].contains("turns_left=\"1\""));

        // During cooldown (3 turns), re-triggers are ignored.
        for _ in 0..3 {
            coord.on_contract_rejected("skill_a", "exec_tool", "blocked during cooldown");
            assert!(coord.render_for_turn(false, None).is_empty());
        }
        assert_eq!(coord.rule_states()[0].fire_count, cycle);
    }
}

#[test]
fn explicit_max_fires_per_session_and_max_active_per_turn_are_respected() {
    let mut r1 = make_rule("r_high", ImprintPriority::High, ImprintTriggerSpec::GearFocusEnter, "High body");
    r1.decay_turns = 1;
    r1.cooldown_turns = 0;
    r1.max_fires_per_session = Some(1);
    let mut r2 = make_rule("r_crit", ImprintPriority::Critical, ImprintTriggerSpec::GearFocusEnter, "Crit body");
    r2.decay_turns = 1;
    r2.cooldown_turns = 0;

    // Unlimited default renders both ordered Critical -> High.
    let compiled = compile_skill_imprints("s", &[r1.clone(), r2.clone()]);
    let mut coord = RecencyImprintCoordinator::new(compiled, ImprintCoordinatorConfig::default());
    coord.on_gear_focus_enter();
    let out = coord.render_for_turn(false, None);
    assert_eq!(out.len(), 2);
    assert!(out[0].contains("id=\"r_crit\""));
    assert!(out[1].contains("id=\"r_high\""));

    // Second trigger: r_high is capped at 1 fire; r_crit fires again.
    coord.on_gear_focus_enter();
    let out2 = coord.render_for_turn(false, None);
    assert_eq!(out2.len(), 1);
    assert!(out2[0].contains("id=\"r_crit\""));

    // Explicit max_active_per_turn = Some(1) keeps highest priority.
    let compiled_cap = compile_skill_imprints("s", &[r1, r2]);
    let mut coord_cap = RecencyImprintCoordinator::new(
        compiled_cap,
        ImprintCoordinatorConfig {
            max_active_per_turn: Some(1),
            ..ImprintCoordinatorConfig::default()
        },
    );
    coord_cap.on_gear_focus_enter();
    let capped = coord_cap.render_for_turn(false, None);
    assert_eq!(capped.len(), 1);
    assert!(capped[0].contains("id=\"r_crit\""));
}

#[test]
fn critical_fires_during_wrapup_while_high_and_normal_defer() {
    let r_crit = make_rule("crit_card", ImprintPriority::Critical, ImprintTriggerSpec::ContractRejected, "Critical fix");
    let r_high = make_rule("high_card", ImprintPriority::High, ImprintTriggerSpec::ContractRejected, "High hint");
    let compiled = compile_skill_imprints("s", &[r_high, r_crit]);
    let mut coord = RecencyImprintCoordinator::new(compiled, ImprintCoordinatorConfig::default());

    coord.on_contract_rejected("s", "exec_tool", "blocked");
    let during_wrapup = coord.render_for_turn(true, None);
    assert_eq!(during_wrapup.len(), 1);
    assert!(during_wrapup[0].contains("id=\"crit_card\""));

    // High card did not lose its decay turns during wrapup.
    let after = coord.render_for_turn(false, None);
    assert_eq!(after.len(), 2);
}

#[test]
fn early_cancellation_supports_native_tool_and_args_regex_and_ledger_delta() {
    let mut r_tool = make_rule(
        "cancel_tool",
        ImprintPriority::High,
        ImprintTriggerSpec::ToolTimeoutOrDetached {
            tool_names: vec!["exec_tool".to_owned()],
        },
        "Use session_mux",
    );
    r_tool.cancel_on_tools = vec!["session_mux".to_owned()];

    let mut r_args = make_rule(
        "cancel_args",
        ImprintPriority::High,
        ImprintTriggerSpec::ToolOutputRegex {
            tool_names: vec!["exec_tool".to_owned()],
            regex: "NEED_ALT_FLAG".to_owned(),
            args_regex: None,
        },
        "Pass --structured",
    );
    r_args.cancel_on_args_regex = Some(r"--structured\b".to_owned());

    let mut r_delta = make_rule(
        "cancel_delta",
        ImprintPriority::Normal,
        ImprintTriggerSpec::StallWarning { min_stall_steps: 2 },
        "Break stall",
    );
    r_delta.suppress_on_ledger_delta = true;

    let compiled = compile_skill_imprints("s", &[r_tool, r_args, r_delta]);
    let mut coord = RecencyImprintCoordinator::new(compiled, ImprintCoordinatorConfig::default());

    let mut timeout_meta = BTreeMap::new();
    timeout_meta.insert("timed_out".to_owned(), json!(true));
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "exec_tool",
        arguments: &json!({"command": "slow_job"}),
        output_content: "NEED_ALT_FLAG observed",
        output_metadata: &timeout_meta,
        offloaded_path: None,
        is_error: true,
        ledger_delta: false,
    });
    coord.on_stall_warning(2);
    assert_eq!(coord.render_for_turn(false, None).len(), 3);

    // 1) Native tool cancel clears r_tool only.
    let empty_meta = BTreeMap::new();
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "session_mux",
        arguments: &json!({"action": "new_session"}),
        output_content: "started",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    // 2) Args regex cancel clears r_args only.
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "exec_tool",
        arguments: &json!({"command": "runner --structured input"}),
        output_content: "ok",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    // 3) Ledger delta cancels opt-in r_delta.
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "exec_tool",
        arguments: &json!({"command": "save_result"}),
        output_content: "ok",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: true,
    });

    assert!(coord.render_for_turn(false, None).is_empty());
}

#[test]
fn output_regex_scans_8kb_head_and_8kb_tail_safely_with_multibyte_utf8() {
    let r_head = make_rule(
        "head_hit",
        ImprintPriority::Normal,
        ImprintTriggerSpec::ToolOutputRegex {
            tool_names: vec![],
            regex: "HEAD_MARKER_7000".to_owned(),
            args_regex: None,
        },
        "Found near 7KB",
    );
    let r_tail = make_rule(
        "tail_hit",
        ImprintPriority::Normal,
        ImprintTriggerSpec::ToolOutputRegex {
            tool_names: vec![],
            regex: "TAIL_MARKER_END".to_owned(),
            args_regex: None,
        },
        "Found near tail",
    );
    let compiled = compile_skill_imprints("s", &[r_head, r_tail]);
    let mut coord = RecencyImprintCoordinator::new(compiled, ImprintCoordinatorConfig::default());

    let mut blob = "x".repeat(7_000);
    blob.push_str("HEAD_MARKER_7000");
    blob.push_str(&"中".repeat(6_000)); // 18KB of multi-byte UTF-8 in the middle
    blob.push_str("TAIL_MARKER_END");
    blob.push_str(&"y".repeat(2_000));

    let empty_meta = BTreeMap::new();
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "exec_tool",
        arguments: &json!({}),
        output_content: &blob,
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    let out = coord.render_for_turn(false, None);
    assert_eq!(out.len(), 2);
}

#[test]
fn output_spill_and_explicit_background_vs_auto_detach() {
    let r_bin = make_rule(
        "spill_bin",
        ImprintPriority::High,
        ImprintTriggerSpec::OutputSpill {
            spill_tags: vec!["binary".to_owned()],
        },
        "Handle binary spill",
    );
    let r_det = make_rule(
        "det_rule",
        ImprintPriority::High,
        ImprintTriggerSpec::ToolTimeoutOrDetached {
            tool_names: vec!["exec_tool".to_owned()],
        },
        "Handle unexpected detach",
    );
    let compiled = compile_skill_imprints("s", &[r_bin, r_det]);
    let mut coord = RecencyImprintCoordinator::new(compiled, ImprintCoordinatorConfig::default());

    // Intentional background=true must NOT fire ToolTimeoutOrDetached.
    let mut bg_meta = BTreeMap::new();
    bg_meta.insert("auto_detached".to_owned(), json!(true));
    bg_meta.insert("explicit_background".to_owned(), json!(true));
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "exec_tool",
        arguments: &json!({"command": "long_task", "background": true}),
        output_content: "[BACKGROUNDED -> mux_session=\"bg_1\"]",
        output_metadata: &bg_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    assert!(coord.render_for_turn(false, None).is_empty());

    // Unexpected auto-detach + binary spill tag both trigger cleanly.
    let mut meta = BTreeMap::new();
    meta.insert("auto_detached".to_owned(), json!(true));
    meta.insert("explicit_background".to_owned(), json!(false));
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "exec_tool",
        arguments: &json!({"command": "dump_blob"}),
        output_content: "preview\n[Spill: .qioqio/spills/c1.raw.log | 90000B | 400L | binary]",
        output_metadata: &meta,
        offloaded_path: Some(Path::new(".qioqio/spills/c1.raw.log")),
        is_error: false,
        ledger_delta: false,
    });
    let out = coord.render_for_turn(false, None);
    assert_eq!(out.len(), 2);
}

#[test]
fn require_tools_unlocked_and_fallback_streak_and_tool_error() {
    let mut r_req = make_rule(
        "needs_special",
        ImprintPriority::High,
        ImprintTriggerSpec::FallbackToolStreak {
            tool_names: vec!["basic_tool".to_owned()],
            min_streak: 3,
        },
        "Use special_tool",
    );
    r_req.require_tools_unlocked = vec!["special_tool".to_owned()];

    let r_err = make_rule(
        "err_twice",
        ImprintPriority::Normal,
        ImprintTriggerSpec::ToolError {
            tool_names: vec!["basic_tool".to_owned()],
            min_consecutive: 2,
        },
        "Fix consecutive errors",
    );

    let compiled = compile_skill_imprints("s", &[r_req, r_err]);
    let mut coord = RecencyImprintCoordinator::new(compiled, ImprintCoordinatorConfig::default());
    let empty_meta = BTreeMap::new();

    for i in 0..3 {
        coord.on_tool_executed(ImprintToolOutcome {
            tool_name: "basic_tool",
            arguments: &json!({"n": i}),
            output_content: "err",
            output_metadata: &empty_meta,
            offloaded_path: None,
            is_error: i >= 1,
            ledger_delta: false,
        });
    }

    // Without special_tool unlocked, only err_twice renders.
    let masked: BTreeSet<String> = ["basic_tool".to_owned()].into_iter().collect();
    let out1 = coord.render_for_turn(false, Some(&masked));
    assert_eq!(out1.len(), 1);
    assert!(out1[0].contains("id=\"err_twice\""));

    // Once special_tool is visible, needs_special renders immediately.
    let unlocked: BTreeSet<String> = ["basic_tool".to_owned(), "special_tool".to_owned()]
        .into_iter()
        .collect();
    let out2 = coord.render_for_turn(false, Some(&unlocked));
    assert_eq!(out2.len(), 2);
    assert!(out2[0].contains("id=\"needs_special\""));
}

#[test]
fn compaction_observer_and_ephemeral_tail_preserve_prefix_stability() {
    let mut obs = CompactionObserver::default();
    let msgs_turn1 = vec![
        ChatMessage::user("m1"),
        ChatMessage::assistant("a1"),
        ChatMessage::user("m2"),
        ChatMessage::assistant("a2"),
        ChatMessage::user("m3"),
    ];
    assert!(!obs.observe(&msgs_turn1));

    // Compaction summary message triggers PostCompaction once per distinct summary.
    let msgs_compacted = vec![
        ChatMessage::system("Compaction summary:\n[Pinned Constraints]\n(none)\nCompacted 4 messages"),
        ChatMessage::user("continue"),
    ];
    assert!(obs.observe(&msgs_compacted));
    assert!(!obs.observe(&msgs_compacted));

    // Ephemeral tail merges into trailing Role::User without adding a new message or touching System.
    let mut msgs = vec![
        ChatMessage::system("FROZEN_SYSTEM"),
        ChatMessage::user("user turn"),
    ];
    append_ephemeral_tail(&mut msgs, &["<skill_imprint id=\"a\">A</skill_imprint>".to_owned()]);
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].role, Role::System);
    assert_eq!(msgs[0].content, "FROZEN_SYSTEM");
    assert!(msgs[1].content.starts_with("user turn\n<skill_imprint"));

    // Effective visible tool names respects deferred tools when mask is None.
    let tools = vec![
        ToolSpec {
            name: "read".to_owned(),
            description: String::new(),
            parameters_schema: BTreeMap::new(),
            deferred: false,
            read_only: true,
            tags: Vec::new(),
        },
        ToolSpec {
            name: "deferred_tool".to_owned(),
            description: String::new(),
            parameters_schema: BTreeMap::new(),
            deferred: true,
            read_only: true,
            tags: Vec::new(),
        },
    ];
    let vis = effective_visible_tool_names(&tools, None).expect("visible set");
    assert!(vis.contains("read"));
    assert!(!vis.contains("deferred_tool"));
}

#[tokio::test]
async fn m02_plugin_triggers_contract_rejected_and_post_compaction_into_ephemeral_tail() {
    use std::sync::Arc;
    use qioqio_core::{
        AgentId, BudgetLimits, DefaultSessionState, EventLog, ExecutorKind, HarnessPlugin,
        InMemoryBlackboardStore, InMemoryEventLog, ModelHookContext, PluginContext, SessionId,
        SessionState, ToolCallId, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
    };
    use tempfile::TempDir;

    use crate::m02_progressive_skills::{
        M02PolicyOptions, ProgressiveSkillsConfig, ProgressiveSkillsPlugin,
    };

    let dir = TempDir::new().unwrap();
    let skill_dir = dir.path().join("skills/demo_imprint_skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        r#"---
name: demo_imprint_skill
description: "Synthetic imprint contract skill"
forbid_cmd_regex:
  - '(?m)^\s*blocked_interactive_cmd\b'
imprints:
  - id: demo_block_card
    priority: critical
    decay_turns: 2
    cooldown_turns: 1
    trigger:
      kind: contract_rejected
    cancel_on_tools: [mux_session]
    body: "Switch to mux_session after contract block."
  - id: demo_compact_card
    priority: high
    decay_turns: 1
    cooldown_turns: 2
    trigger:
      kind: post_compaction
    body: "Reload state after compaction."
---
# Demo
Body text.
"#,
    )
    .unwrap();

    let m02 = ProgressiveSkillsPlugin::new(ProgressiveSkillsConfig {
        skill_roots: vec![dir.path().join("skills")],
        ..ProgressiveSkillsConfig::default()
    })
    .with_policy_options(
        M02PolicyOptions::default()
            .with_force_enable(vec!["demo_imprint_skill".to_owned()])
            .with_interactive_terminal_rule(false),
    );
    m02.refresh_index(dir.path(), dir.path()).await;

    let sid = SessionId::new();
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let ctx = PluginContext {
        session_id: sid.clone(),
        agent_id: AgentId::from_string("agent"),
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
    let tctx = ToolContext::new(sid.clone(), AgentId::from_string("agent"), dir.path().to_path_buf());

    // Turn 1 activates forced skill contract.
    let mut msgs = vec![ChatMessage::user("start")];
    let mut mask = None;
    let mut mctx = ModelHookContext {
        step: 0,
        static_system_prefix: "STATIC_PREFIX",
        messages: &mut msgs,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "worker",
    };
    m02.before_model(&ctx, &mut mctx).await.unwrap();

    // Forbidden command in bash_pty is blocked and fires ContractRejected imprint.
    let blocked = m02
        .wrap_tool_call(
            &ctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("c1"),
                "bash_pty",
                json!({"command": "blocked_interactive_cmd arg"}),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("nope")) })),
        )
        .await
        .unwrap();
    assert!(blocked.is_error);

    // Same command in mux_session is NEVER blocked by forbid_cmd_regex.
    let mut msgs2 = vec![ChatMessage::user("next step")];
    let mut mask2 = None;
    let mut mctx2 = ModelHookContext {
        step: 1,
        static_system_prefix: "STATIC_PREFIX",
        messages: &mut msgs2,
        tools: &[],
        visible_tool_mask: &mut mask2,
        pinned_constraints: &[],
        role: "worker",
    };
    m02.before_model(&ctx, &mut mctx2).await.unwrap();
    let tail = msgs2.last().unwrap();
    assert_eq!(tail.role, Role::User);
    assert!(tail.content.contains("id=\"demo_block_card\""));

    // Calling mux_session succeeds and cancels the active imprint early.
    let allowed = m02
        .wrap_tool_call(
            &ctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("c2"),
                "mux_session",
                json!({"action": "new_session", "command": "blocked_interactive_cmd arg"}),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("started")) })),
        )
        .await
        .unwrap();
    assert!(!allowed.is_error);

    // Next turn with Compaction summary triggers PostCompaction (and block card stayed cancelled).
    let mut msgs3 = vec![
        ChatMessage::system("Compaction summary:\n[Pinned Constraints]\n(none)\nCompacted 5 messages"),
        ChatMessage::user("resume"),
    ];
    let mut mask3 = None;
    let mut mctx3 = ModelHookContext {
        step: 2,
        static_system_prefix: "STATIC_PREFIX",
        messages: &mut msgs3,
        tools: &[],
        visible_tool_mask: &mut mask3,
        pinned_constraints: &[],
        role: "worker",
    };
    m02.before_model(&ctx, &mut mctx3).await.unwrap();
    let tail3 = msgs3.last().unwrap();
    assert_eq!(tail3.role, Role::User);
    assert!(tail3.content.contains("id=\"demo_compact_card\""));
    assert!(!tail3.content.contains("id=\"demo_block_card\""));
}

#[test]
fn all_repo_skill_md_files_parse_and_compile_imprints_cleanly() {
    let skills_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../skills");
    assert!(skills_root.is_dir(), "repo skills/ directory must exist");

    let mut parsed_skills = 0usize;
    let mut skills_with_imprints = 0usize;
    for entry in std::fs::read_dir(&skills_root).expect("read skills dir") {
        let entry = entry.expect("dir entry");
        let skill_md = entry.path().join("SKILL.md");
        if !skill_md.is_file() {
            continue;
        }
        let raw = std::fs::read_to_string(&skill_md).expect("read SKILL.md");
        let (fm, _body) =
            crate::m02_progressive_skills::parse_skill_md(&raw).unwrap_or_else(|e| {
                panic!("failed to parse {}: {e}", skill_md.display())
            });
        parsed_skills += 1;

        // Every declared appendix must exist inside the skill directory.
        let skill_dir = entry.path();
        for (key, rel) in &fm.appendices {
            let full = skill_dir.join(rel);
            assert!(
                full.is_file(),
                "skill '{}' appendix '{}' points to missing file {}",
                fm.name,
                key,
                full.display()
            );
        }

        // Every modular imprint YAML on disk under imprints/ must be registered in imprint_files,
        // and every registered imprint_files entry must exist and parse cleanly.
        let mut all_specs = fm.imprints.clone();
        let registered: std::collections::BTreeSet<std::path::PathBuf> =
            fm.imprint_files.iter().cloned().collect();
        for rel in &fm.imprint_files {
            let full = skill_dir.join(rel);
            assert!(
                full.is_file(),
                "skill '{}' imprint_files entry '{}' does not exist",
                fm.name,
                rel.display()
            );
        }
        let imprints_dir = skill_dir.join("imprints");
        if imprints_dir.is_dir() {
            for yaml_entry in std::fs::read_dir(&imprints_dir).expect("read imprints dir") {
                let yaml_path = yaml_entry.expect("yaml entry").path();
                if yaml_path
                    .extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|ext| matches!(ext, "yaml" | "yml"))
                {
                    let rel = yaml_path
                        .strip_prefix(&skill_dir)
                        .expect("strip skill dir")
                        .to_path_buf();
                    assert!(
                        registered.contains(&rel),
                        "skill '{}' has unregistered orphan imprint file '{}'",
                        fm.name,
                        rel.display()
                    );
                }
            }
        }
        if !fm.imprint_files.is_empty() {
            let skill_entry = crate::m02_progressive_skills::SkillEntry {
                frontmatter: fm.clone(),
                skill_md_path: skill_md.clone(),
                skill_dir: skill_dir.clone(),
                overlay_dirs: Vec::new(),
            };
            let modular =
                crate::m02_progressive_skills::enforcer::load_modular_imprint_files_pub(
                    &skill_entry,
                );
            assert!(
                modular.len() >= fm.imprint_files.len(),
                "skill '{}' failed to load one or more imprint_files (loaded {} from {} files)",
                fm.name,
                modular.len(),
                fm.imprint_files.len()
            );
            all_specs.extend(modular);
        }

        if all_specs.is_empty() {
            continue;
        }
        skills_with_imprints += 1;
        let compiled = compile_skill_imprints(&fm.name, &all_specs);
        assert_eq!(
            compiled.len(),
            all_specs.len(),
            "skill '{}' had malformed or duplicate imprint cards",
            fm.name
        );
        for rule in &compiled {
            if rule
                .spec
                .cancel_on_args_regex
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            {
                assert!(
                    rule.cancel_on_args_re.is_some(),
                    "skill '{}' rule '{}' has invalid cancel_on_args_regex",
                    fm.name,
                    rule.spec.id
                );
            }
            if rule
                .spec
                .require_context_regex
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            {
                assert!(
                    rule.require_context_re.is_some(),
                    "skill '{}' rule '{}' has invalid require_context_regex",
                    fm.name,
                    rule.spec.id
                );
            }
            if rule
                .spec
                .suppress_on_history_regex
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            {
                assert!(
                    rule.suppress_on_history_re.is_some(),
                    "skill '{}' rule '{}' has invalid suppress_on_history_regex",
                    fm.name,
                    rule.spec.id
                );
            }
        }
        // Verify RegexSet compiles across all inline + modular rules in the skill.
        let coord = RecencyImprintCoordinator::new(compiled, ImprintCoordinatorConfig::default());
        assert_eq!(coord.rule_count(), all_specs.len());
    }
    assert!(parsed_skills >= 4);
    assert!(
        skills_with_imprints >= 4,
        "expected >= 4 repo skills with compiled imprints, got {skills_with_imprints}"
    );
}

#[test]
fn fallback_streak_and_recurring_triggers_decay_and_cooldown_without_infinite_repin() {
    let mut streak = make_rule(
        "streak_guard",
        ImprintPriority::High,
        ImprintTriggerSpec::FallbackToolStreak {
            tool_names: vec!["basic_tool".to_owned()],
            min_streak: 4,
        },
        "Try specialized lookup",
    );
    streak.decay_turns = 2;
    streak.cooldown_turns = 5;
    streak.cancel_on_args_regex = Some(r"--already-fixed\b".to_owned());

    let mut timeout_rule = make_rule(
        "timeout_guard",
        ImprintPriority::High,
        ImprintTriggerSpec::ToolTimeoutOrDetached {
            tool_names: vec!["basic_tool".to_owned()],
        },
        "Bound command runtime",
    );
    timeout_rule.decay_turns = 2;
    timeout_rule.cooldown_turns = 4;
    timeout_rule.cancel_on_args_regex = Some(r"--bounded\b".to_owned());

    let compiled = compile_skill_imprints("s", &[streak, timeout_rule]);
    let mut coord = RecencyImprintCoordinator::new(compiled, ImprintCoordinatorConfig::default());
    let empty_meta = BTreeMap::new();

    // Run 30 consecutive calls to `basic_tool` with render_for_turn after each call.
    // Cycle length = 4 (streak) + 2 (active decay: turns_left 2 then 1) + 5 (cooldown) - 1 overlap
    // Wait: during active turn 1 (after call 4) & active turn 2 (after call 5), counter stays 0;
    // cooldown ticks for 5 turns (calls 6..10), then 4 fresh calls (11..14) before firing again.
    let mut streak_renders = Vec::new();
    for step in 1..=30 {
        coord.on_tool_executed(ImprintToolOutcome {
            tool_name: "basic_tool",
            arguments: &json!({"command": format!("probe {step}")}),
            output_content: "ok",
            output_metadata: &empty_meta,
            offloaded_path: None,
            is_error: false,
            ledger_delta: false,
        });
        let rendered = coord.render_for_turn(false, None);
        if let Some(card) = rendered.iter().find(|r| r.contains("id=\"streak_guard\"")) {
            let tl = if card.contains("turns_left=\"2\"") {
                2
            } else if card.contains("turns_left=\"1\"") {
                1
            } else {
                0
            };
            streak_renders.push((step, tl));
        }
    }
    // Must cleanly decay 2 -> 1 -> cooldown -> fresh 4-call streak (NEVER pinned at turns_left=2!).
    assert_eq!(
        streak_renders,
        vec![(4, 2), (5, 1), (14, 2), (15, 1), (24, 2), (25, 1)],
        "fallback_tool_streak must decay cleanly and honor cooldown + fresh min_streak"
    );
    assert_eq!(coord.rule_states()[0].fire_count, 3);

    // Calling a tool that ALREADY matches cancel_on_args_regex must NOT trigger the rule on that call.
    let mut timeout_meta = BTreeMap::new();
    timeout_meta.insert("timed_out".to_owned(), json!(true));
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "basic_tool",
        arguments: &json!({"command": "probe --bounded"}),
        output_content: "timed out",
        output_metadata: &timeout_meta,
        offloaded_path: None,
        is_error: true,
        ledger_delta: false,
    });
    assert!(
        coord
            .render_for_turn(false, None)
            .iter()
            .all(|r| !r.contains("id=\"timeout_guard\"")),
        "command already matching cancel_on_args_regex must not fire imprint"
    );
}

#[test]
fn skill_imprint_mode_and_forced_body_switch_default_on_and_filter_cleanly() {
    use crate::m02_progressive_skills::{
        M02PolicyOptions, ProgressiveSkillsConfig, ProgressiveSkillsPlugin, SkillImprintMode,
        filter_imprints_by_mode,
    };

    // Default policy options must keep both switches enabled (default ON).
    let default_opts = M02PolicyOptions::default();
    assert_eq!(default_opts.imprint_mode, SkillImprintMode::Full);
    assert!(default_opts.inject_forced_skill_body);
    assert_eq!(SkillImprintMode::parse_str("full"), Some(SkillImprintMode::Full));
    assert_eq!(
        SkillImprintMode::parse_str("reactive_only"),
        Some(SkillImprintMode::ReactiveOnly)
    );
    assert_eq!(
        SkillImprintMode::parse_str("stall_only"),
        Some(SkillImprintMode::ReactiveOnly)
    );
    assert_eq!(SkillImprintMode::parse_str("off"), Some(SkillImprintMode::Off));

    // Verify filter_imprints_by_mode across Full / ReactiveOnly / Off.
    let compiled = compile_skill_imprints(
        "demo",
        &[
            make_rule(
                "cold_card",
                ImprintPriority::Normal,
                ImprintTriggerSpec::WorkerColdStart,
                "Cold start tip",
            ),
            make_rule(
                "stall_card",
                ImprintPriority::High,
                ImprintTriggerSpec::StallWarning { min_stall_steps: 2 },
                "Stall recovery tip",
            ),
        ],
    );
    assert_eq!(
        filter_imprints_by_mode(compiled.clone(), SkillImprintMode::Full).len(),
        2
    );
    let reactive = filter_imprints_by_mode(compiled.clone(), SkillImprintMode::ReactiveOnly);
    assert_eq!(reactive.len(), 1);
    assert_eq!(reactive[0].spec.id, "stall_card");
    assert!(filter_imprints_by_mode(compiled, SkillImprintMode::Off).is_empty());

    // Verify render_forced_skills_static_bundle honors both switches while preserving contracts/iron_rules.
    let tmp = std::env::temp_dir().join(format!(
        "qioqio_m02_switch_test_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    let skill_dir = tmp.join("skills/demo-switch");
    std::fs::create_dir_all(skill_dir.join("references")).expect("mkdir");
    std::fs::write(skill_dir.join("references/guide.md"), "# Guide\nDetails.\n").expect("write app");
    std::fs::write(
        skill_dir.join("SKILL.md"),
        r#"---
name: demo-switch
description: "Demo switch skill"
appendices:
  guide: references/guide.md
iron_rules:
  - "MUST obey iron rule"
imprints:
  - id: demo_cold
    trigger:
      kind: worker_cold_start
    body: "Cold tip"
  - id: demo_stall
    trigger:
      kind: stall_warning
      min_stall_steps: 2
    body: "Stall tip"
---
LONG_INLINE_BODY_MARKER
"#,
    )
    .expect("write SKILL.md");

    let cfg = ProgressiveSkillsConfig {
        skill_roots: vec![tmp.join("skills")],
        ..ProgressiveSkillsConfig::default()
    };

    // 1. Default ON: full body + all imprints.
    let plugin_full = ProgressiveSkillsPlugin::new(cfg.clone()).with_policy_options(
        M02PolicyOptions::default().with_force_enable(vec!["demo-switch".to_owned()]),
    );
    let full_bundle = plugin_full.render_forced_skills_static_bundle(&tmp, &tmp);
    assert!(full_bundle.prefix_block.contains("LONG_INLINE_BODY_MARKER"));
    assert_eq!(full_bundle.imprints.len(), 2);
    assert_eq!(full_bundle.iron_rules.len(), 1);

    // 2. ReactiveOnly + inject_forced_skill_body=false: compact index + stall imprint only + iron_rules preserved.
    let plugin_light = ProgressiveSkillsPlugin::new(cfg).with_policy_options(
        M02PolicyOptions::default()
            .with_force_enable(vec!["demo-switch".to_owned()])
            .with_imprint_mode(SkillImprintMode::ReactiveOnly)
            .with_inject_forced_skill_body(false),
    );
    let light_bundle = plugin_light.render_forced_skills_static_bundle(&tmp, &tmp);
    assert!(!light_bundle.prefix_block.contains("LONG_INLINE_BODY_MARKER"));
    assert!(light_bundle.prefix_block.contains("<forced_skill_index name=\"demo-switch\""));
    assert!(light_bundle.prefix_block.contains("appendices=\"guide\""));
    assert_eq!(light_bundle.imprints.len(), 1);
    assert_eq!(light_bundle.imprints[0].spec.id, "demo_stall");
    assert_eq!(light_bundle.iron_rules.len(), 1);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn standalone_activity_observer_detects_interleaved_terse_zero_variance_and_stalls() {
    use std::collections::BTreeMap;
    use super::StandaloneActivityObserver;

    let mut obs = StandaloneActivityObserver::default();
    let mut exec_meta = BTreeMap::new();
    exec_meta.insert("exit_code".to_owned(), json!(0));
    let helper_meta: BTreeMap<String, serde_json::Value> = BTreeMap::new();

    // Healthy rich outputs across varying size buckets must not trigger streak >= 2.
    let (_, zv0) = obs.observe_tool(
        0,
        "exec_tool",
        &json!({ "command": "inspect_a" }),
        &"A".repeat(400),
        &exec_meta,
        false,
        false,
    );
    let (_, zv1) = obs.observe_tool(
        1,
        "exec_tool",
        &json!({ "command": "inspect_b" }),
        &"B".repeat(3200),
        &exec_meta,
        false,
        false,
    );
    let (_, zv2) = obs.observe_tool(
        2,
        "exec_tool",
        &json!({ "command": "inspect_c" }),
        &"C".repeat(9000),
        &exec_meta,
        false,
        false,
    );
    assert_eq!((zv0, zv1, zv2), (1, 1, 1));

    // Interleaved helper calls (without exit_code) between terse exec runs must still reach
    // zero_variance_streak == 3 even when terse output lengths vary within <= 256 bytes.
    let (_, _) = obs.observe_tool(
        3,
        "file_helper",
        &json!({ "path": "step1.py" }),
        "saved 1200 bytes",
        &helper_meta,
        false,
        false,
    );
    let (_, s1) = obs.observe_tool(
        4,
        "exec_tool",
        &json!({ "command": "run step1.py" }),
        "result: 0",
        &exec_meta,
        false,
        false,
    );
    let (_, _) = obs.observe_tool(
        5,
        "file_helper",
        &json!({ "path": "step2.py" }),
        "saved 2400 bytes",
        &helper_meta,
        false,
        false,
    );
    let (_, s2) = obs.observe_tool(
        6,
        "exec_tool",
        &json!({ "command": "run step2.py" }),
        "variant a: 0\nvariant b: 0\ntotal: 0\ndone",
        &exec_meta,
        false,
        false,
    );
    let (_, _) = obs.observe_tool(
        7,
        "file_helper",
        &json!({ "path": "step3.py" }),
        "saved 1800 bytes",
        &helper_meta,
        false,
        false,
    );
    let (_, s3) = obs.observe_tool(
        8,
        "exec_tool",
        &json!({ "command": "run step3.py" }),
        "empty output summary: none",
        &exec_meta,
        false,
        false,
    );
    assert_eq!((s1, s2, s3), (1, 2, 3));

    // Ledger delta resets both global and per-exec streaks.
    let (stall_after_delta, zv_after_delta) = obs.observe_tool(
        9,
        "exec_tool",
        &json!({ "command": "record_finding" }),
        "ok",
        &exec_meta,
        false,
        true,
    );
    assert_eq!((stall_after_delta, zv_after_delta), (0, 0));

    // Repeated identical tool calls across steps advance loop_stall_steps (`stall_warning`).
    let (st0, _) = obs.observe_tool(
        10,
        "exec_tool",
        &json!({ "command": "same_cmd" }),
        "same",
        &exec_meta,
        false,
        false,
    );
    let (st1, _) = obs.observe_tool(
        11,
        "exec_tool",
        &json!({ "command": "same_cmd" }),
        "same",
        &exec_meta,
        false,
        false,
    );
    let (st2, _) = obs.observe_tool(
        12,
        "exec_tool",
        &json!({ "command": "same_cmd" }),
        "same",
        &exec_meta,
        false,
        false,
    );
    assert_eq!((st0, st1, st2), (0, 1, 2));
}

#[tokio::test]
async fn static_skill_guard_standalone_drives_zero_variance_and_stall_while_delegated_skips() {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use qioqio_core::{
        AgentId, BudgetLimits, ChatMessage, DefaultSessionState, EventLog, ExecutorKind,
        HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog, ModelHookContext, PluginContext,
        SessionId, SessionState, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
    };
    use crate::m02_progressive_skills::{ActiveSkillContract, StaticSkillCommandGuardPlugin};

    let imprints = compile_skill_imprints(
        "demo",
        &[
            make_rule(
                "zv_card",
                ImprintPriority::High,
                ImprintTriggerSpec::ZeroVarianceStreak { min_steps: 3 },
                "ZERO_VARIANCE_PIVOT_BODY",
            ),
            make_rule(
                "stall_card",
                ImprintPriority::High,
                ImprintTriggerSpec::StallWarning { min_stall_steps: 2 },
                "STALL_PIVOT_BODY",
            ),
        ],
    );
    let contract = ActiveSkillContract {
        name: "demo".to_owned(),
        sha256: "abc".to_owned(),
        unlock_tools: Vec::new(),
        forbid_cmd_patterns: Vec::new(),
        forbid_cmd_hint: None,
        on_stop_check: Vec::new(),
        iron_rules: Vec::new(),
        synthesizer_rules: Vec::new(),
        reasoning_prohibitions: Vec::new(),
        imprints,
    };
    let guard = StaticSkillCommandGuardPlugin::new(vec![contract]);

    let make_ctx = |sid_str: &str| {
        let sid = SessionId::from_string(sid_str);
        let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            sid.clone(),
            Arc::clone(&log),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let pctx = PluginContext {
            session_id: sid.clone(),
            agent_id: AgentId::from_string("worker"),
            executor_kind: ExecutorKind::Native,
            workspace_root: std::env::temp_dir(),
            work_dir: std::env::temp_dir(),
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            session,
            event_log: log,
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };
        let tctx = ToolContext::new(sid, AgentId::from_string("worker"), std::env::temp_dir());
        (pctx, tctx)
    };

    // 1. Standalone worker session: alternating helper + exec terse outputs fires `zv_card`,
    //    and duplicate calls fire `stall_card`.
    let (pctx, tctx) = make_ctx("standalone-worker");
    let mut step = 0usize;
    let mut prefix = String::new();
    let mut pinned = Vec::new();
    let mut mask = None;
    for i in 1..=3usize {
        let mut msgs = vec![ChatMessage::user("start")];
        let mut mctx = ModelHookContext {
            step,
            static_system_prefix: &mut prefix,
            pinned_constraints: &mut pinned,
            messages: &mut msgs,
            tools: &[],
            visible_tool_mask: &mut mask,
            role: "worker",
        };
        guard.before_model(&pctx, &mut mctx).await.unwrap();
        let write_call = ToolCallSpec {
            call_id: format!("w{i}").into(),
            name: "write_helper".to_owned(),
            arguments: json!({ "path": format!("s{i}.py") }),
            opaque_state: None,
        };
        let _ = guard
            .wrap_tool_call(
                &pctx,
                &tctx,
                write_call,
                ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("wrote 500 bytes")) })),
            )
            .await
            .unwrap();
        step += 1;

        let mut msgs2 = vec![ChatMessage::user("next")];
        let mut mctx2 = ModelHookContext {
            step,
            static_system_prefix: &mut prefix,
            pinned_constraints: &mut pinned,
            messages: &mut msgs2,
            tools: &[],
            visible_tool_mask: &mut mask,
            role: "worker",
        };
        guard.before_model(&pctx, &mut mctx2).await.unwrap();
        let exec_call = ToolCallSpec {
            call_id: format!("e{i}").into(),
            name: "exec_tool".to_owned(),
            arguments: json!({ "command": format!("run s{i}.py") }),
            opaque_state: None,
        };
        let out_text = format!("attempt {i}: 0");
        let _ = guard
            .wrap_tool_call(
                &pctx,
                &tctx,
                exec_call,
                ToolCallNext::new(move |_| {
                    let body = out_text.clone();
                    Box::pin(async move {
                        Ok(ToolOutput::ok(body).with_metadata("exit_code", json!(0)))
                    })
                }),
            )
            .await
            .unwrap();
        step += 1;
    }

    let mut check_msgs = vec![ChatMessage::user("observe")];
    let mut check_ctx = ModelHookContext {
        step,
        static_system_prefix: &mut prefix,
        pinned_constraints: &mut pinned,
        messages: &mut check_msgs,
        tools: &[],
        visible_tool_mask: &mut mask,
        role: "worker",
    };
    guard.before_model(&pctx, &mut check_ctx).await.unwrap();
    let tail = check_msgs.last().unwrap().content.clone();
    assert!(
        tail.contains("ZERO_VARIANCE_PIVOT_BODY"),
        "standalone worker must receive zero_variance_streak imprint, got: {tail}"
    );

    // Repeat identical call 3 times across distinct steps -> loop_stall_steps reaches 2 -> fires stall_card.
    for j in 0..3usize {
        step += 1;
        let mut msgs = vec![ChatMessage::user("retry")];
        let mut mctx = ModelHookContext {
            step,
            static_system_prefix: &mut prefix,
            pinned_constraints: &mut pinned,
            messages: &mut msgs,
            tools: &[],
            visible_tool_mask: &mut mask,
            role: "worker",
        };
        guard.before_model(&pctx, &mut mctx).await.unwrap();
        let dup_call = ToolCallSpec {
            call_id: format!("dup{j}").into(),
            name: "exec_tool".to_owned(),
            arguments: json!({ "command": "identical_probe" }),
            opaque_state: None,
        };
        let _ = guard
            .wrap_tool_call(
                &pctx,
                &tctx,
                dup_call,
                ToolCallNext::new(|_| {
                    Box::pin(async {
                        Ok(ToolOutput::ok("unchanged").with_metadata("exit_code", json!(0)))
                    })
                }),
            )
            .await
            .unwrap();
    }
    step += 1;
    let mut stall_msgs = vec![ChatMessage::user("after stall")];
    let mut stall_ctx = ModelHookContext {
        step,
        static_system_prefix: &mut prefix,
        pinned_constraints: &mut pinned,
        messages: &mut stall_msgs,
        tools: &[],
        visible_tool_mask: &mut mask,
        role: "worker",
    };
    guard.before_model(&pctx, &mut stall_ctx).await.unwrap();
    let stall_tail = stall_msgs.last().unwrap().content.clone();
    assert!(
        stall_tail.contains("STALL_PIVOT_BODY"),
        "standalone worker must receive stall_warning imprint, got: {stall_tail}"
    );

    // 2. Delegated M14 session: internal standalone activity tracking must NOT fire on its own.
    let (dctx, dtctx) = make_ctx("delegated-m14-worker");
    guard.register_delegated_session(&dctx.session_id);
    for i in 0..4usize {
        let dup_call = ToolCallSpec {
            call_id: format!("d{i}").into(),
            name: "exec_tool".to_owned(),
            arguments: json!({ "command": "identical_probe" }),
            opaque_state: None,
        };
        let _ = guard
            .wrap_tool_call(
                &dctx,
                &dtctx,
                dup_call,
                ToolCallNext::new(|_| {
                    Box::pin(async {
                        Ok(ToolOutput::ok("unchanged").with_metadata("exit_code", json!(0)))
                    })
                }),
            )
            .await
            .unwrap();
    }
    let rendered = guard.render_delegated_turn(
        &dctx.session_id,
        5,
        &[ChatMessage::user("m14 turn")],
        false,
        None,
    );
    assert!(
        rendered.is_empty(),
        "delegated M14 session must not auto-fire standalone streaks; got: {rendered:?}"
    );
}

#[tokio::test]
async fn progressive_skills_standalone_fires_session_resume_and_zero_variance() {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use qioqio_core::{
        AgentId, BudgetLimits, ChatMessage, DefaultSessionState, EventLog, ExecutorKind,
        HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog, ModelHookContext, PluginContext,
        SessionId, SessionState, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
    };
    use crate::m02_progressive_skills::{
        M02PolicyOptions, ProgressiveSkillsConfig, ProgressiveSkillsPlugin,
    };

    let tmp = std::env::temp_dir().join(format!(
        "qioqio_m02_resume_zv_test_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    let skill_dir = tmp.join("skills/demo-live");
    std::fs::create_dir_all(&skill_dir).expect("mkdir");
    std::fs::write(
        skill_dir.join("SKILL.md"),
        r#"---
name: demo-live
description: "Demo live triggers"
imprints:
  - id: demo_resume
    priority: high
    decay_turns: 1
    max_fires_per_session: 1
    trigger:
      kind: session_resume
    body: "SESSION_RESUME_VERIFIED_BODY"
  - id: demo_zv
    priority: high
    decay_turns: 1
    trigger:
      kind: zero_variance_streak
      min_steps: 2
    body: "PROGRESSIVE_ZERO_VARIANCE_BODY"
---
Body.
"#,
    )
    .expect("write SKILL.md");

    let plugin = ProgressiveSkillsPlugin::new(ProgressiveSkillsConfig {
        skill_roots: vec![tmp.join("skills")],
        ..ProgressiveSkillsConfig::default()
    })
    .with_policy_options(
        M02PolicyOptions::default().with_force_enable(vec!["demo-live".to_owned()]),
    );
    plugin.refresh_index(&tmp, &tmp).await;

    let sid = SessionId::from_string("resumed-session-1");
    plugin.on_session_resume(&sid);

    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: sid.clone(),
        agent_id: AgentId::from_string("planner"),
        executor_kind: ExecutorKind::Native,
        workspace_root: tmp.clone(),
        work_dir: tmp.clone(),
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        session,
        event_log: log,
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let tctx = ToolContext::new(sid, AgentId::from_string("planner"), tmp.clone());

    let mut prefix = String::new();
    let mut pinned = Vec::new();
    let mut mask = None;

    // Turn 0: pending session_resume flushes after skills sync and renders SESSION_RESUME_VERIFIED_BODY.
    let mut msgs0 = vec![ChatMessage::user("continue work")];
    let mut mctx0 = ModelHookContext {
        step: 0,
        static_system_prefix: &mut prefix,
        pinned_constraints: &mut pinned,
        messages: &mut msgs0,
        tools: &[],
        visible_tool_mask: &mut mask,
        role: "worker",
    };
    plugin.before_model(&pctx, &mut mctx0).await.unwrap();
    let tail0 = msgs0.last().unwrap().content.clone();
    assert!(
        tail0.contains("SESSION_RESUME_VERIFIED_BODY"),
        "expected session_resume imprint on resumed turn 0, got: {tail0}"
    );

    // Two terse exec calls across steps 0 and 1 fire zero_variance_streak(2).
    for (step, cmd) in [(0usize, "probe_1"), (1usize, "probe_2")] {
        if step > 0 {
            let mut m = vec![ChatMessage::user("step")];
            let mut mc = ModelHookContext {
                step,
                static_system_prefix: &mut prefix,
                pinned_constraints: &mut pinned,
                messages: &mut m,
                tools: &[],
                visible_tool_mask: &mut mask,
                role: "worker",
            };
            plugin.before_model(&pctx, &mut mc).await.unwrap();
        }
        let call = ToolCallSpec {
            call_id: format!("c{step}").into(),
            name: "exec_tool".to_owned(),
            arguments: json!({ "command": cmd }),
            opaque_state: None,
        };
        let _ = plugin
            .wrap_tool_call(
                &pctx,
                &tctx,
                call,
                ToolCallNext::new(|_| {
                    Box::pin(async {
                        Ok(ToolOutput::ok("empty").with_metadata("exit_code", json!(0)))
                    })
                }),
            )
            .await
            .unwrap();
    }

    let mut msgs2 = vec![ChatMessage::user("after streak")];
    let mut mctx2 = ModelHookContext {
        step: 2,
        static_system_prefix: &mut prefix,
        pinned_constraints: &mut pinned,
        messages: &mut msgs2,
        tools: &[],
        visible_tool_mask: &mut mask,
        role: "worker",
    };
    plugin.before_model(&pctx, &mut mctx2).await.unwrap();
    let tail2 = msgs2.last().unwrap().content.clone();
    assert!(
        tail2.contains("PROGRESSIVE_ZERO_VARIANCE_BODY"),
        "expected zero_variance_streak imprint in ProgressiveSkillsPlugin, got: {tail2}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn persisted_plugin_context_messages_do_not_trigger_context_gates_or_skill_mentions() {
    let msgs = vec![
        ChatMessage::user("Audit plain local app"),
        ChatMessage::user(
            "[FactCloud M15 Catalog] read_vaults=[global]: 4 active; subjects=[@skill:fake-skill, special-cms]",
        ),
        ChatMessage::user("[AssetSpace M16 Catalog] session: 2 assets (2 host)"),
        ChatMessage::user("[Background Jobs]\n- bg_1 (`@skill:bg-skill`): RUNNING (5s)"),
        ChatMessage::plugin_context("m11_multi_agent_orchestrator", "@skill:sub-skill"),
    ];
    let ctx_text = super::extract_user_context_text(&msgs);
    assert_eq!(ctx_text, "Audit plain local app");
    assert!(
        crate::m02_progressive_skills::enforcer::extract_explicit_skill_mentions(&msgs).is_empty(),
        "internal plugin context blocks must not trigger explicit skill mentions"
    );
}

#[tokio::test]
async fn imprint_only_skills_arm_imprints_without_injecting_body_or_contracts() {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use qioqio_core::{
        AgentId, BudgetLimits, ChatMessage, DefaultSessionState, EventLog, ExecutorKind,
        HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog, ModelHookContext, PluginContext,
        SessionId, SessionState,
    };
    use crate::m02_progressive_skills::{
        M02PolicyOptions, ProgressiveSkillsConfig, ProgressiveSkillsPlugin,
    };

    let tmp = std::env::temp_dir().join(format!(
        "qioqio_imprint_only_test_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let forced_dir = tmp.join("skills/forced-ops");
    let passive_dir = tmp.join("skills/passive-playbooks");
    std::fs::create_dir_all(&forced_dir).unwrap();
    std::fs::create_dir_all(&passive_dir).unwrap();
    std::fs::write(
        forced_dir.join("SKILL.md"),
        "---\nname: forced-ops\ndescription: lean ops\n---\nLEAN_OPS_BODY\n",
    )
    .unwrap();
    std::fs::write(
        passive_dir.join("SKILL.md"),
        r#"---
name: passive-playbooks
description: heavy playbooks
iron_rules:
  - "SHOULD_NOT_BE_PINNED_FROM_IMPRINT_ONLY"
imprints:
  - id: passive_cold_start_card
    priority: high
    decay_turns: 1
    trigger:
      kind: worker_cold_start
    body: "PASSIVE_IMPRINT_FIRED"
---
HEAVY_PLAYBOOK_BODY_MUST_NOT_APPEAR
"#,
    )
    .unwrap();

    let plugin = ProgressiveSkillsPlugin::new(ProgressiveSkillsConfig {
        skill_roots: vec![tmp.join("skills")],
        ..ProgressiveSkillsConfig::default()
    })
    .with_policy_options(
        M02PolicyOptions::default()
            .with_force_enable(vec!["forced-ops".to_owned()])
            .with_imprint_only_skills(vec!["passive-playbooks".to_owned()]),
    );
    plugin.refresh_index(&tmp, &tmp).await;

    // 1. Static bundle path (subagents / Frontier workers)
    let bundle = plugin.render_forced_skills_static_bundle(&tmp, &tmp);
    assert!(bundle.prefix_block.contains("LEAN_OPS_BODY"));
    assert!(!bundle.prefix_block.contains("HEAVY_PLAYBOOK_BODY_MUST_NOT_APPEAR"));
    assert!(bundle.iron_rules.is_empty());
    assert!(bundle.imprints.iter().any(|r| r.spec.id == "passive_cold_start_card"));

    // 2. Live session before_model path
    let sid = SessionId::from_string("imprint-only-live-1");
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: sid.clone(),
        agent_id: AgentId::from_string("planner"),
        executor_kind: ExecutorKind::Native,
        workspace_root: tmp.clone(),
        work_dir: tmp.clone(),
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        session,
        event_log: log,
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let mut prefix = String::new();
    let mut pinned = Vec::new();
    let mut mask = None;
    let mut msgs = vec![ChatMessage::user("start task")];
    let mut mctx = ModelHookContext {
        step: 0,
        static_system_prefix: &mut prefix,
        pinned_constraints: &mut pinned,
        messages: &mut msgs,
        tools: &[],
        visible_tool_mask: &mut mask,
        role: "planner",
    };
    plugin.before_model(&pctx, &mut mctx).await.unwrap();
    let joined: String = msgs.iter().map(|m| m.content.as_str()).collect::<Vec<_>>().join("\n");
    assert!(joined.contains("LEAN_OPS_BODY"));
    assert!(!joined.contains("HEAVY_PLAYBOOK_BODY_MUST_NOT_APPEAR"));
    assert!(joined.contains("PASSIVE_IMPRINT_FIRED"));

    let _ = std::fs::remove_dir_all(&tmp);
}
