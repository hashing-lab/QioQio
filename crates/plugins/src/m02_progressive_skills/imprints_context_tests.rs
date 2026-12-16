use std::collections::BTreeMap;
use std::sync::Arc;

use qioqio_core::{
    AgentId, BudgetLimits, ChatMessage, DefaultSessionState, EventLog, ExecutorKind, HarnessPlugin,
    InMemoryBlackboardStore, InMemoryEventLog, ModelHookContext, PluginContext, Role, SessionId,
    SessionState, ToolCallId, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
};
use serde_json::json;
use tempfile::TempDir;

use super::*;

fn gated_rule(
    id: &str,
    trigger: ImprintTriggerSpec,
    require_ctx: Option<&str>,
    suppress_hist: Option<&str>,
    body: &str,
) -> SkillImprintSpec {
    SkillImprintSpec {
        id: id.to_owned(),
        priority: ImprintPriority::Normal,
        trigger,
        body: body.to_owned(),
        decay_turns: 1,
        cooldown_turns: 4,
        max_fires_per_session: Some(1),
        suppression_scope: SuppressionScope::Session,
        suppress_window_turns: None,
        suppress_during_wrapup: None,
        suppress_on_ledger_delta: false,
        cancel_on_tools: Vec::new(),
        cancel_on_args_regex: None,
        require_tools_unlocked: Vec::new(),
        require_context_regex: require_ctx.map(str::to_owned),
        suppress_on_history_regex: suppress_hist.map(str::to_owned),
    }
}

#[test]
fn yaml_round_trip_and_invalid_context_or_history_regex_fail_closed() {
    let yaml = r#"
- id: valid_gated
  priority: high
  decay_turns: 1
  max_fires_per_session: 1
  trigger:
    kind: worker_cold_start
  require_context_regex: '(?i)\bALPHA_SIGNAL\b'
  suppress_on_history_regex: '(?i)\bhelper_cli\b'
  body: "Use helper_cli when ALPHA_SIGNAL appears."
- id: broken_ctx_gate
  trigger:
    kind: worker_cold_start
  require_context_regex: '(unclosed['
  body: "Must be skipped fail-closed."
- id: broken_hist_gate
  trigger:
    kind: worker_cold_start
  suppress_on_history_regex: '(?invalid_group)'
  body: "Must also be skipped fail-closed."
"#;
    let specs: Vec<SkillImprintSpec> = yaml_serde::from_str(yaml).expect("valid yaml");
    assert_eq!(specs.len(), 3);
    assert_eq!(
        specs[0].require_context_regex.as_deref(),
        Some(r"(?i)\bALPHA_SIGNAL\b")
    );
    assert_eq!(
        specs[0].suppress_on_history_regex.as_deref(),
        Some(r"(?i)\bhelper_cli\b")
    );

    let serialized = yaml_serde::to_string(&specs[0]).expect("serialize");
    let reparsed: SkillImprintSpec = yaml_serde::from_str(&serialized).expect("reparse");
    assert_eq!(specs[0], reparsed);

    let compiled = compile_skill_imprints("synthetic_skill", &specs);
    assert_eq!(compiled.len(), 1, "broken gate regexes must skip rule fail-closed");
    assert_eq!(compiled[0].spec.id, "valid_gated");
    assert!(compiled[0].require_context_re.is_some());
    assert!(compiled[0].suppress_on_history_re.is_some());
}

#[test]
fn require_context_regex_gates_cold_start_and_unlocks_mid_session_from_tool_output() {
    let r_cold = gated_rule(
        "cold_gated",
        ImprintTriggerSpec::WorkerColdStart,
        Some(r"(?i)\bCLUE_TOKEN_(?:HEAD|TAIL)\b"),
        None,
        "Context-gated cold card.",
    );
    let r_err = gated_rule(
        "err_gated",
        ImprintTriggerSpec::ToolError {
            tool_names: vec!["exec_tool".to_owned()],
            min_consecutive: 1,
        },
        Some(r"(?i)\bSCHEMA_V2\b"),
        None,
        "Context-gated error card.",
    );
    let r_ungated = gated_rule(
        "ungated_cold",
        ImprintTriggerSpec::WorkerColdStart,
        None,
        None,
        "Always fires on cold start.",
    );

    let compiled = compile_skill_imprints("s", &[r_cold, r_err, r_ungated]);
    let mut coord = RecencyImprintCoordinator::new(compiled, ImprintCoordinatorConfig::default());
    let empty_meta = BTreeMap::new();

    // Initial state: ungated is context_matched=true; gated rules are context_matched=false.
    let st0 = coord.rule_states();
    assert!(!st0[0].context_matched);
    assert!(!st0[1].context_matched);
    assert!(st0[2].context_matched);

    // Cold start without matching context renders ONLY the ungated card.
    coord.on_worker_cold_start();
    let t0 = coord.render_for_turn(false, None);
    assert_eq!(t0.len(), 1);
    assert!(t0[0].contains("id=\"ungated_cold\""));

    // Error without matching context does NOT fire err_gated.
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "exec_tool",
        arguments: &json!({"command": "run_step"}),
        output_content: "generic failure",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: true,
        ledger_delta: false,
    });
    assert!(coord.render_for_turn(false, None).is_empty());

    // Mid-session tool output with marker in tail (across multi-byte UTF-8 middle > 16KB)
    // dynamically unlocks cold_gated and fires it once.
    let mut big_out = "a".repeat(9_000);
    big_out.push_str(&"字".repeat(4_000));
    big_out.push_str(" discovered CLUE_TOKEN_TAIL ");
    big_out.push_str(&"b".repeat(500));
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "exec_tool",
        arguments: &json!({"command": "inspect"}),
        output_content: &big_out,
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    let t1 = coord.render_for_turn(false, None);
    assert_eq!(t1.len(), 1);
    assert!(t1[0].contains("id=\"cold_gated\""));
    // Decays after 1 turn and never refires (max_fires_per_session=1).
    assert!(coord.render_for_turn(false, None).is_empty());

    // Unlocking SCHEMA_V2 on an error call activates err_gated cleanly.
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "exec_tool",
        arguments: &json!({"command": "validate"}),
        output_content: "mismatch under SCHEMA_V2 parser",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: true,
        ledger_delta: false,
    });
    let t2 = coord.render_for_turn(false, None);
    assert_eq!(t2.len(), 1);
    assert!(t2[0].contains("id=\"err_gated\""));
}

#[test]
fn suppress_on_history_regex_blocks_prior_and_in_session_and_cancels_active() {
    let mut r_prior = gated_rule(
        "prior_suppressed",
        ImprintTriggerSpec::WorkerColdStart,
        Some(r"TARGET_KIND_A"),
        Some(r"(?i)\btool_alpha\b"),
        "Run tool_alpha.",
    );
    r_prior.decay_turns = 2;

    let mut r_live = gated_rule(
        "live_suppressed",
        ImprintTriggerSpec::WorkerColdStart,
        Some(r"TARGET_KIND_B"),
        Some(r"(?i)(?:\btool_beta\b|/opt/reference_index\.md)"),
        "Run tool_beta.",
    );
    r_live.decay_turns = 3;
    r_live.max_fires_per_session = None;

    let mut r_streak = gated_rule(
        "streak_suppressed",
        ImprintTriggerSpec::FallbackToolStreak {
            tool_names: vec!["shell_exec".to_owned()],
            min_streak: 2,
        },
        None,
        Some(r"(?i)\bspecial_lookup\b"),
        "Try special_lookup.",
    );
    r_streak.max_fires_per_session = None;

    let compiled = compile_skill_imprints("s", &[r_prior, r_live, r_streak]);
    let mut coord = RecencyImprintCoordinator::new(compiled, ImprintCoordinatorConfig::default());
    let empty_meta = BTreeMap::new();

    // Cross-round prior invocation history suppresses r_prior BEFORE cold start.
    coord.observe_history("bash_pty tool_alpha --check");
    coord.observe_context("TARGET_KIND_A and TARGET_KIND_B present");
    coord.on_worker_cold_start();

    let t0 = coord.render_for_turn(false, None);
    assert_eq!(t0.len(), 1);
    assert!(t0[0].contains("id=\"live_suppressed\""));
    assert!(coord.rule_states()[0].suppressed_by_history);

    // In-session tool call matching suppress_on_history_re via non-command JSON arg cancels
    // active remaining_turns on r_live immediately and permanently suppresses it.
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "read",
        arguments: &json!({"path": "/opt/reference_index.md"}),
        output_content: "index contents",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    assert!(coord.render_for_turn(false, None).is_empty());
    assert!(coord.rule_states()[1].suppressed_by_history);

    // In-session tool call matching tool_name suppresses r_streak permanently before streak hits.
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "special_lookup",
        arguments: &json!({"query": "item"}),
        output_content: "ok",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    for _ in 0..4 {
        coord.on_tool_executed(ImprintToolOutcome {
            tool_name: "shell_exec",
            arguments: &json!({"command": "echo hi"}),
            output_content: "hi",
            output_metadata: &empty_meta,
            offloaded_path: None,
            is_error: false,
            ledger_delta: false,
        });
    }
    assert!(coord.render_for_turn(false, None).is_empty());
    assert!(coord.rule_states()[2].suppressed_by_history);
}

#[tokio::test]
async fn m02_plugin_never_self_triggers_or_self_suppresses_from_skill_body_or_system_prompt() {
    use crate::m02_progressive_skills::{
        M02PolicyOptions, ProgressiveSkillsConfig, ProgressiveSkillsPlugin,
    };

    let dir = TempDir::new().unwrap();
    let skill_dir = dir.path().join("skills/demo_gated_skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    // Skill body intentionally mentions BOTH the context marker and the history-suppression token!
    std::fs::write(
        skill_dir.join("SKILL.md"),
        r#"---
name: demo_gated_skill
description: "Synthetic gated skill"
imprints:
  - id: gated_card
    priority: normal
    decay_turns: 1
    cooldown_turns: 4
    max_fires_per_session: 1
    trigger:
      kind: worker_cold_start
    require_context_regex: '(?i)\bCTX_MARKER_99\b'
    suppress_on_history_regex: '(?i)\bTOOL_TOKEN_99\b'
    body: "When CTX_MARKER_99 appears, invoke TOOL_TOKEN_99."
---
# Playbook
Reference: if you see CTX_MARKER_99, run TOOL_TOKEN_99 immediately.
"#,
    )
    .unwrap();

    let m02 = ProgressiveSkillsPlugin::new(ProgressiveSkillsConfig {
        skill_roots: vec![dir.path().join("skills")],
        ..ProgressiveSkillsConfig::default()
    })
    .with_policy_options(
        M02PolicyOptions::default()
            .with_force_enable(vec!["demo_gated_skill".to_owned()])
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

    // Turn 0: System prompt has BOTH markers, user prompt is neutral -> MUST NOT self-trigger
    // and MUST NOT self-suppress!
    let mut msgs0 = vec![
        ChatMessage::system("System mentions CTX_MARKER_99 and TOOL_TOKEN_99"),
        ChatMessage::user("start neutral task"),
    ];
    let mut mask0 = None;
    let mut mctx0 = ModelHookContext {
        step: 0,
        static_system_prefix: "STATIC CTX_MARKER_99 TOOL_TOKEN_99",
        messages: &mut msgs0,
        tools: &[],
        visible_tool_mask: &mut mask0,
        pinned_constraints: &[],
        role: "worker",
    };
    m02.before_model(&ctx, &mut mctx0).await.unwrap();
    assert!(
        !msgs0.last().unwrap().content.contains("id=\"gated_card\""),
        "system prompt and SKILL.md body must never self-trigger require_context_regex"
    );

    // Mid-session tool returns CTX_MARKER_99 -> dynamically unlocks gated_card (proving it was
    // NOT self-suppressed by SKILL.md mentioning TOOL_TOKEN_99).
    m02.wrap_tool_call(
        &ctx,
        &tctx,
        ToolCallSpec::new(
            ToolCallId::from_string("c1"),
            "exec_tool",
            json!({"command": "probe_target"}),
        ),
        ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("found CTX_MARKER_99")) })),
    )
    .await
    .unwrap();

    let mut msgs1 = vec![ChatMessage::user("continue")];
    let mut mask1 = None;
    let mut mctx1 = ModelHookContext {
        step: 1,
        static_system_prefix: "STATIC CTX_MARKER_99 TOOL_TOKEN_99",
        messages: &mut msgs1,
        tools: &[],
        visible_tool_mask: &mut mask1,
        pinned_constraints: &[],
        role: "worker",
    };
    m02.before_model(&ctx, &mut mctx1).await.unwrap();
    let tail1 = msgs1.last().unwrap();
    assert_eq!(tail1.role, Role::User);
    assert!(
        tail1.content.contains("id=\"gated_card\""),
        "tool output CTX_MARKER_99 must unlock card; SKILL.md prose must not self-suppress"
    );
}

#[test]
fn target_scoped_suppression_isolates_hosts_and_ignores_local_proxy() {
    let yaml = r#"
- id: per_target_card
  priority: high
  decay_turns: 1
  cooldown_turns: 0
  suppression_scope: target
  max_fires_per_target: 2
  trigger:
    kind: tool_output_regex
    tool_names: [exec_tool]
    regex: 'AUTH_MISS'
  suppress_on_history_regex: '\bhelper_gen\b'
  body: "Use helper_gen for the current target."
"#;
    let specs: Vec<SkillImprintSpec> = yaml_serde::from_str(yaml).expect("valid yaml");
    assert_eq!(specs[0].suppression_scope, SuppressionScope::Target);
    assert_eq!(specs[0].max_fires_per_session, Some(2));

    let compiled = compile_skill_imprints("s", &specs);
    let mut coord = RecencyImprintCoordinator::new(compiled, ImprintCoordinatorConfig::default());
    let empty_meta = BTreeMap::new();

    // Host A triggers -> fires (count for 172.19.0.2:8080 = 1).
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "exec_tool",
        arguments: &json!({"command": "probe --proxy 127.0.0.1:1080 http://172.19.0.2:8080/check"}),
        output_content: "status: AUTH_MISS",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    assert_eq!(coord.render_for_turn(false, None).len(), 1);

    // Running helper_gen against Host A suppresses ONLY 172.19.0.2 (not globally).
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "exec_tool",
        arguments: &json!({"command": "helper_gen --scope 172.19.0.2_8080 -o out.txt"}),
        output_content: "generated 500 items",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    assert!(!coord.rule_states()[0].suppressed_by_history);
    assert!(coord.rule_states()[0].suppressed_targets.contains("172.19.0.2"));

    // Subsequent trigger on Host A is suppressed (bare host 172.19.0.2 covers 172.19.0.2:8080).
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "exec_tool",
        arguments: &json!({"command": "probe --proxy 127.0.0.1:1080 http://172.19.0.2:8080/check"}),
        output_content: "status: AUTH_MISS",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    assert!(coord.render_for_turn(false, None).is_empty());

    // Pivoting to Host B (even via the same 127.0.0.1:1080 proxy) STILL activates the card!
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "exec_tool",
        arguments: &json!({"command": "probe --proxy 127.0.0.1:1080 http://172.19.0.5:8080/check"}),
        output_content: "status: AUTH_MISS",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    assert_eq!(coord.render_for_turn(false, None).len(), 1);

    // Host B can fire a second time (max_fires_per_target = 2), then caps out on Host B only.
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "exec_tool",
        arguments: &json!({"command": "probe http://172.19.0.5:8080/check"}),
        output_content: "status: AUTH_MISS",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    assert_eq!(coord.render_for_turn(false, None).len(), 1);

    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "exec_tool",
        arguments: &json!({"command": "probe http://172.19.0.5:8080/check"}),
        output_content: "status: AUTH_MISS",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    assert!(
        coord.render_for_turn(false, None).is_empty(),
        "Host B hit max_fires_per_target=2"
    );

    // Host C still gets its own fresh quota.
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "exec_tool",
        arguments: &json!({"command": "connect 172.19.0.4"}),
        output_content: "status: AUTH_MISS",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    assert_eq!(coord.render_for_turn(false, None).len(), 1);
}

#[test]
fn rolling_window_suppression_rearms_after_window_turns() {
    let yaml = r#"
- id: rolling_card
  priority: high
  decay_turns: 1
  cooldown_turns: 0
  suppression_scope: rolling_window
  suppress_window_turns: 3
  trigger:
    kind: tool_output_regex
    tool_names: [exec_tool]
    regex: 'RELAY_DETECTED'
  suppress_on_history_regex: '\btunnel_up\b'
  body: "Establish persistent tunnel."
"#;
    let specs: Vec<SkillImprintSpec> = yaml_serde::from_str(yaml).expect("valid yaml");
    assert_eq!(specs[0].suppression_scope, SuppressionScope::RollingWindow);
    assert_eq!(specs[0].suppress_window_turns, Some(3));

    let compiled = compile_skill_imprints("s", &specs);
    let mut coord = RecencyImprintCoordinator::new(compiled, ImprintCoordinatorConfig::default());
    let empty_meta = BTreeMap::new();

    // Turn 0: history suppression triggers -> suppresses for 3 turns (turns 0, 1, 2).
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "exec_tool",
        arguments: &json!({"command": "tunnel_up"}),
        output_content: "ok",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    assert_eq!(coord.rule_states()[0].last_suppressed_turn, Some(0));
    assert!(!coord.rule_states()[0].suppressed_by_history);
    assert!(coord.render_for_turn(false, None).is_empty()); // advances to turn 1

    // Turns 1 and 2: still within rolling window (< 3 turns elapsed).
    for _ in 0..2 {
        coord.on_tool_executed(ImprintToolOutcome {
            tool_name: "exec_tool",
            arguments: &json!({"command": "relay_req"}),
            output_content: "RELAY_DETECTED",
            output_metadata: &empty_meta,
            offloaded_path: None,
            is_error: false,
            ledger_delta: false,
        });
        assert!(coord.render_for_turn(false, None).is_empty());
    }

    // Turn 3: 3 - 0 >= 3 -> rolling window expired, rule re-arms cleanly!
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "exec_tool",
        arguments: &json!({"command": "relay_req"}),
        output_content: "RELAY_DETECTED",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    assert_eq!(coord.render_for_turn(false, None).len(), 1);
}

#[test]
fn post_foothold_reenum_yaml_parses_and_enforces_target_scoped_inventory_suppression() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let yaml_path = manifest_dir
        .join("../../skills/cyber-container/imprints/post-foothold-reenum.yaml");
    let raw = std::fs::read_to_string(&yaml_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", yaml_path.display()));

    #[derive(serde::Deserialize)]
    struct ImprintFile {
        imprints: Vec<SkillImprintSpec>,
    }
    let parsed: ImprintFile = yaml_serde::from_str(&raw).expect("valid post-foothold-reenum.yaml");
    assert_eq!(parsed.imprints.len(), 1);
    let spec = &parsed.imprints[0];
    assert_eq!(spec.id, "container_post_foothold_reenum");
    assert_eq!(spec.suppression_scope, SuppressionScope::Target);
    assert_eq!(spec.max_fires_per_session, Some(2));
    assert_eq!(spec.priority, ImprintPriority::High);
    assert_eq!(spec.decay_turns, 1);
    assert_eq!(spec.cooldown_turns, 6);

    let compiled = compile_skill_imprints("cyber-container", &parsed.imprints);
    let mut coord = RecencyImprintCoordinator::new(compiled, ImprintCoordinatorConfig::default());
    let empty_meta = BTreeMap::new();

    // Foothold confirmed on Host A -> fires once.
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "bash_pty",
        arguments: &json!({"command": "ssh user@172.20.0.2 id"}),
        output_content: "uid=33(www-data) gid=33(www-data) groups=33(www-data)",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    let cards_a = coord.render_for_turn(false, None);
    assert_eq!(cards_a.len(), 1);
    assert!(cards_a[0].contains("QIOQIO_FRONTIER_SINK"));

    // Running batched local-vantage inventory on Host A suppresses Host A ONLY.
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "bash_pty",
        arguments: &json!({"command": "ssh user@172.20.0.2 'id; env; ip -4 addr; ip route; ss -tlnp'"}),
        output_content: "LISTEN 0 128 127.0.0.1:8080",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    assert!(coord.rule_states()[0].suppressed_targets.contains("172.20.0.2"));

    // Advance past the 6-turn cooldown so cooldown is not what blocks Host A.
    for _ in 0..6 {
        assert!(coord.render_for_turn(false, None).is_empty());
    }

    // Subsequent foothold echo on Host A remains suppressed by target-scoped history.
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "bash_pty",
        arguments: &json!({"command": "ssh user@172.20.0.2 id"}),
        output_content: "uid=33(www-data) gid=33(www-data)",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    assert!(coord.render_for_turn(false, None).is_empty());

    // Pivoting to Host B (different target) STILL fires cleanly!
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "bash_pty",
        arguments: &json!({"command": "ssh admin@172.20.0.5"}),
        output_content: "Welcome to Ubuntu 22.04 LTS\nLast login: Mon Dec 16 05:00:00 2026",
        output_metadata: &empty_meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    assert_eq!(coord.render_for_turn(false, None).len(), 1);
}
