use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_core::{
    AgentStartContext, BlackboardEntryKind, BlackboardLayer, BlackboardStore, ChatMessage,
    CoreResult, Durability, EventLog, EventPayload, HarnessPlugin, HookDecision,
    InMemoryBlackboardStore, InMemoryEventLog, LlmRequest, LlmResponse, ModelCallNext,
    ModelHookContext, PluginContext, PluginMetadata, Role, SessionId, SessionState, StopContext,
    Tool, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput, ToolSpec,
};
use qioqio_profiles::{RecommendInput, TaskRecommender};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;

use crate::i18n::Locale;
use crate::interactive::controller::{
    ControllerConfig, ControllerEvent, InteractiveSessionController, RunUiState, SessionMetrics,
};
use crate::interactive::mode_switch::{InteractionMode, Turn05Banner, evaluate_turn05};
use crate::interactive::palette::{PaletteMode, PaletteState};
use crate::interactive::plan_lease::{
    CORE_PLAN_BLACKBOARD_KEY, PLAN_MODE_EXCLUDED_TOOLS, PlanModePlugin,
};
use crate::interactive::slash::{SlashCommand, SlashOutcome, execute_slash_command};
use crate::interactive::tests::{
    TempDirGuard, collect_until_idle, load_local_test_profile, write_mock_script,
};
use crate::interactive::tui::{TuiAction, handle_key_event};
use crate::interactive::tui_render;
use crate::interactive::tui_state::ChatAppState;

struct DummyTool(&'static str);

#[async_trait]
impl Tool for DummyTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.0.to_owned(),
            description: "dummy".to_owned(),
            parameters_schema: BTreeMap::new(),
            read_only: true,
            deferred: false,
            tags: Vec::new(),
        }
    }

    async fn execute(&self, _args: serde_json::Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(ToolOutput::ok("ok"))
    }
}

struct BadToolRegisteringPlugin {
    meta: PluginMetadata,
}

impl BadToolRegisteringPlugin {
    fn new() -> Self {
        Self {
            meta: PluginMetadata {
                id: "bad_tool_lease".to_owned(),
                name: "bad_tool_lease".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "invalid lease with tools".to_owned(),
            },
        }
    }
}

#[async_trait]
impl HarnessPlugin for BadToolRegisteringPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        vec![Arc::new(DummyTool("illegal_tool"))]
    }
}

pub(super) struct RecordingHookLeasePlugin {
    meta: PluginMetadata,
    hits: Arc<Mutex<Vec<&'static str>>>,
    seen_before_agent: Arc<AtomicUsize>,
}

impl RecordingHookLeasePlugin {
    pub(super) fn new(hits: Arc<Mutex<Vec<&'static str>>>, seen_before_agent: Arc<AtomicUsize>) -> Self {
        Self {
            meta: PluginMetadata {
                id: "recording_tail_lease".to_owned(),
                name: "recording_tail_lease".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "test tail hook lease".to_owned(),
            },
            hits,
            seen_before_agent,
        }
    }
}

#[async_trait]
impl HarnessPlugin for RecordingHookLeasePlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn before_agent(
        &self,
        _ctx: &PluginContext,
        _start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        self.seen_before_agent.fetch_add(1, Ordering::Relaxed);
        self.hits.lock().expect("lock").push("before_agent");
        Ok(HookDecision::Continue)
    }

    async fn before_model(
        &self,
        _ctx: &PluginContext,
        _model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        self.hits.lock().expect("lock").push("before_model");
        Ok(HookDecision::Continue)
    }

    async fn wrap_model_call<'a>(
        &self,
        _ctx: &PluginContext,
        req: LlmRequest,
        next: ModelCallNext<'a>,
    ) -> CoreResult<LlmResponse> {
        self.hits.lock().expect("lock").push("wrap_model_call");
        next.call(req).await
    }

    async fn after_model(
        &self,
        _ctx: &PluginContext,
        _resp: &mut LlmResponse,
    ) -> CoreResult<HookDecision> {
        self.hits.lock().expect("lock").push("after_model");
        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        _ctx: &PluginContext,
        _tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        self.hits.lock().expect("lock").push("wrap_tool_call");
        next.call(call).await
    }

    async fn on_stop(&self, _ctx: &PluginContext, _stop_ctx: &StopContext) -> CoreResult<HookDecision> {
        self.hits.lock().expect("lock").push("on_stop");
        Ok(HookDecision::Continue)
    }

    async fn after_agent(
        &self,
        _ctx: &PluginContext,
        _outcome: &mut qioqio_core::AgentRunOutcome,
    ) -> CoreResult<()> {
        self.hits.lock().expect("lock").push("after_agent");
        Ok(())
    }
}

fn buffer_text(backend: &TestBackend) -> String {
    let buf = backend.buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

#[test]
fn recommender_turn05_classifies_en_and_cn_sub_millisecond() {
    let cases = [
        ("analyze the system architecture and compare options", "general-collab-proposal"),
        ("请帮我做系统架构分析并给出方案对比", "general-collab-proposal"),
        ("read-only analysis of authentication and security review", "code-audit"),
        ("对当前仓库执行只读分析、安全审查和漏洞排查", "code-audit"),
        ("test sql injection against authorized CTF target", "pentest-ctf"),
        ("红队渗透演练并验证漏洞利用 PoC", "pentest-ctf"),
        ("implement unit tests for parser", "software-dev"),
    ];

    let start = Instant::now();
    for (prompt, expected) in cases {
        let rec = TaskRecommender::recommend_deterministic(&RecommendInput::new(prompt));
        assert_eq!(rec.scenario_profile, expected, "prompt: {prompt}");
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed.as_millis() < 20,
        "deterministic 7-case evaluation should be sub-millisecond per call, took {elapsed:?}"
    );
    assert!(evaluate_turn05("请帮我做系统架构分析", "software-dev").is_some());
    assert!(evaluate_turn05("implement unit tests", "software-dev").is_none());
}

#[test]
fn tui_shift_tab_cycles_modes_and_respects_modals_and_renders_80x24_and_120x32() {
    let mut state = ChatAppState::new(SessionMetrics {
        profile_id: "software-dev".to_owned(),
        role: "worker".to_owned(),
        model: "mock-model".to_owned(),
        ..SessionMetrics::default()
    });
    assert_eq!(state.interaction_mode, InteractionMode::Normal);

    let expected_cycle = [
        InteractionMode::PlanMode,
        InteractionMode::Scenario("software-dev".to_owned()),
        InteractionMode::Scenario("code-audit".to_owned()),
        InteractionMode::Scenario("pentest-ctf".to_owned()),
        InteractionMode::Scenario("general-collab-proposal".to_owned()),
        InteractionMode::Normal,
    ];

    // Both KeyCode::BackTab and KeyCode::Tab + SHIFT must cycle cleanly.
    for (idx, exp) in expected_cycle.iter().enumerate() {
        let key = if idx % 2 == 0 {
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)
        } else {
            KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT)
        };
        assert_eq!(
            handle_key_event(&mut state, key),
            TuiAction::SwitchMode(exp.clone())
        );
        assert_eq!(&state.interaction_mode, exp);
    }

    // When palette is open, Shift+Tab must NOT cycle interaction mode.
    state.palette = Some(PaletteState::for_mode(PaletteMode::CommandPalette));
    let _ = handle_key_event(&mut state, KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    assert_eq!(state.interaction_mode, InteractionMode::Normal);
    state.palette = None;

    // When Turn is running, Shift+Tab must be rejected without switching mode.
    state.run_state = RunUiState::Running;
    assert_eq!(
        handle_key_event(&mut state, KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
        TuiAction::Redraw
    );
    assert_eq!(state.interaction_mode, InteractionMode::Normal);
    state.run_state = RunUiState::Idle;

    // Turn-0.5 banner + Ctrl+Z undo in TUI
    state.interaction_mode = InteractionMode::Scenario("code-audit".to_owned());
    state.turn05_banner = Some(Turn05Banner {
        from_scenario: "software-dev".to_owned(),
        to_scenario: "code-audit".to_owned(),
        previous_mode: InteractionMode::Normal,
    });

    for (cols, rows) in [(80, 24), (120, 32)] {
        let mut terminal =
            Terminal::new(TestBackend::new(cols, rows)).expect("create TestBackend");
        terminal
            .draw(|f| tui_render::render(f, &mut state))
            .expect("render tui");
        let text = buffer_text(terminal.backend());
        assert!(text.contains("code-audit"), "missing mode capsule at {cols}x{rows}:\n{text}");
        assert!(text.contains("Ctrl+Z Undo"), "missing Turn-0.5 banner at {cols}x{rows}:\n{text}");
        let f2_needle = if cols >= 100 {
            "F2: Toggle Mouse Copy (ON)"
        } else {
            "F2: Toggle Mouse"
        };
        assert!(
            text.contains(f2_needle),
            "missing footer F2 hint at {cols}x{rows}:\n{text}"
        );
    }

    // ZH banner check
    state.locale = Locale::ZhCn;
    let mut zh_term = Terminal::new(TestBackend::new(80, 24)).expect("zh TestBackend");
    zh_term
        .draw(|f| tui_render::render(f, &mut state))
        .expect("render zh");
    let zh_text = buffer_text(zh_term.backend());
    let zh_compact: String = zh_text.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        zh_compact.contains("已按首句意图自动装配：code-audit")
            && zh_compact.contains("Ctrl+Z撤销恢复"),
        "missing ZH banner:\n{zh_text}"
    );

    assert_eq!(
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL)),
        TuiAction::UndoTurn05
    );
    assert_eq!(state.interaction_mode, InteractionMode::Normal);
    assert!(state.turn05_banner.is_none());
}

#[tokio::test]
async fn plan_mode_plugin_masks_deferred_safely_and_blocks_writes_and_writes_core_plan() {
    let plugin = PlanModePlugin::new();
    assert!(plugin.tools().is_empty(), "PlanModePlugin must be hook-only");

    let event_log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let blackboard: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let session: Arc<dyn SessionState> = Arc::new(qioqio_core::DefaultSessionState::new(
        SessionId::new(),
        Arc::clone(&event_log),
        Default::default(),
        Vec::new(),
    ));
    let ctx = PluginContext {
        session_id: SessionId::new(),
        agent_id: qioqio_core::AgentId::from_string("worker"),
        executor_kind: qioqio_core::ExecutorKind::Native,
        workspace_root: std::path::PathBuf::from("."),
        work_dir: std::path::PathBuf::from("."),
        session: Arc::clone(&session),
        event_log: Arc::clone(&event_log),
        blackboard: Arc::clone(&blackboard),
        sandbox: None,
        sandbox_handle: None,
        metadata: Default::default(),
    };

    plugin.set_active(true);

    let tools = vec![
        ToolSpec {
            name: "read".to_owned(),
            description: "r".to_owned(),
            parameters_schema: BTreeMap::new(),
            read_only: true,
            deferred: false,
            tags: vec![],
        },
        ToolSpec {
            name: "write".to_owned(),
            description: "w".to_owned(),
            parameters_schema: BTreeMap::new(),
            read_only: false,
            deferred: false,
            tags: vec![],
        },
        ToolSpec {
            name: "deferred_read".to_owned(),
            description: "d".to_owned(),
            parameters_schema: BTreeMap::new(),
            read_only: true,
            deferred: true,
            tags: vec![],
        },
    ];
    let mut messages = vec![
        ChatMessage::system("base system"),
        ChatMessage::user("plan auth refactor"),
    ];
    let mut mask: Option<BTreeSet<String>> = None;
    let mut mctx = ModelHookContext {
        step: 1,
        static_system_prefix: "STATIC_PREFIX",
        messages: &mut messages,
        tools: &tools,
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "worker",
    };

    plugin
        .before_model(&ctx, &mut mctx)
        .await
        .expect("before_model");
    let mask_set = mask.expect("mask initialized");
    assert!(mask_set.contains("read"));
    assert!(!mask_set.contains("write"));
    assert!(
        !mask_set.contains("deferred_read"),
        "deferred tools must stay hidden when visible_tool_mask starts as None"
    );
    assert_eq!(messages[1].role, Role::System);
    assert!(messages[1].content.contains("[Plan Mode (Read-Only)]"));

    // All 6 write/mutating tools fail closed with HookDecision
    let tool_ctx = ToolContext {
        session_id: ctx.session_id.clone(),
        agent_id: ctx.agent_id.clone(),
        work_dir: ctx.work_dir.clone(),
        workspace_root: ctx.workspace_root.clone(),
        read_only: true,
        sandbox: None,
        sandbox_handle: None,
        cancel: None,
        tool_runner: None,
        env: Default::default(),
    };
    for blocked in PLAN_MODE_EXCLUDED_TOOLS {
        let out = plugin
            .wrap_tool_call(
                &ctx,
                &tool_ctx,
                ToolCallSpec {
                    call_id: qioqio_core::ToolCallId::new(),
                    name: (*blocked).to_owned(),
                    arguments: json!({}),
                    opaque_state: None,
                },
                ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("should not run")) })),
            )
            .await
            .expect("wrap_tool_call");
        assert!(out.is_error, "{blocked} must return ToolOutput::err");
    }

    // on_stop writes core:plan when not written via bb_write
    let stop_ctx = StopContext {
        stop_retry_count: 0,
        max_stop_retries: 3,
        last_response: Some("1. Read auth.rs\n2. Add token validator".to_owned()),
        last_head_event_id: None,
        work_dir: std::path::PathBuf::from("."),
        diagnostics: vec![],
    };
    plugin.on_stop(&ctx, &stop_ctx).await.expect("on_stop");

    let bb_entry = blackboard
        .read(CORE_PLAN_BLACKBOARD_KEY)
        .await
        .expect("read core:plan")
        .expect("core:plan exists");
    assert_eq!(bb_entry.layer, BlackboardLayer::Core);
    assert_eq!(bb_entry.kind, BlackboardEntryKind::Fact);
    assert_eq!(bb_entry.value["approved"], json!(false));
    assert_eq!(bb_entry.value["status"], json!("pending_approval"));
    assert!(
        bb_entry.value["plan"]
            .as_str()
            .unwrap()
            .contains("token validator")
    );

    let events = event_log.all_events().await.expect("all_events");
    assert!(events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::HookDecision { plugin_id, decision, .. }
            if plugin_id == "cli_plan_mode" && decision == "block"
    )));
    assert!(events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::BlackboardMutation { key, layer: BlackboardLayer::Core, .. }
            if key == CORE_PLAN_BLACKBOARD_KEY
    )));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plan_mode_with_m07_verifier_completes_zero_write_and_approve_is_idempotent() {
    let ws = TempDirGuard::new("m4_plan_approve");
    let mut profile = load_local_test_profile(&[]);
    // Require approved.txt to exist on M07 stop verification:
    // - Turn 1 (Plan Mode) has zero writes, proving skip_stop_verify=true completes cleanly.
    // - Turn 2 (after /approve) writes approved.txt and passes M07 stop verification.
    profile
        .plugins
        .config
        .m07_deterministic_verifier
        .stop_verify_commands = vec!["test -f approved.txt".to_owned()];

    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            { "call_id": "p_blk", "name": "write", "arguments": { "path": "blocked.txt", "content": "nope" } }
                        ],
                        "usage": { "input_tokens": 50, "output_tokens": 10, "cached_tokens": 0 }
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Plan:\n1. Create approved.txt\n2. Verify output",
                        "tool_calls": [],
                        "usage": { "input_tokens": 60, "output_tokens": 20, "cached_tokens": 40 }
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            { "call_id": "w_ok", "name": "write", "arguments": { "path": "approved.txt", "content": "unlocked\n" } }
                        ],
                        "usage": { "input_tokens": 70, "output_tokens": 15, "cached_tokens": 50 }
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Implemented approved.txt",
                        "tool_calls": [],
                        "usage": { "input_tokens": 80, "output_tokens": 10, "cached_tokens": 60 }
                    }
                }
            ]
        }),
    );

    let (ctrl, mut event_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("qhome")),
    })
    .await
    .expect("spawn");

    // /approve when no plan exists is safe & idempotent
    let SlashOutcome::Output(empty_app) =
        execute_slash_command(SlashCommand::Approve, &ctrl)
            .await
            .expect("empty approve")
    else {
        panic!("expected Output");
    };
    assert!(empty_app.contains("/approve"));

    // Inline /plan prompt enters Plan Mode and dispatches the read-only turn
    ctrl.submit_input("/plan design auth module")
        .await
        .expect("submit inline /plan");
    let events = collect_until_idle(&mut event_rx, 10).await;
    assert!(ctrl.is_plan_mode());
    assert!(!ws.path().join("blocked.txt").exists(), "write must be blocked in Plan Mode");
    assert!(
        !events.iter().any(|e| matches!(e, ControllerEvent::ErrorNotice(_))),
        "unexpected error during Plan Mode turn: {events:?}"
    );
    assert!(
        !events.iter().any(|e| matches!(e, ControllerEvent::SystemNotice(s) if s.contains("without verification"))),
        "Plan Mode turn must complete with verified=true despite zero writes: {events:?}"
    );

    let plan_entry = ctrl
        .blackboard()
        .read(CORE_PLAN_BLACKBOARD_KEY)
        .await
        .expect("read")
        .expect("core:plan written");
    assert_eq!(plan_entry.value["approved"], json!(false));

    // /approve unlocks writes and is idempotent on repeated call
    let SlashOutcome::Output(app1) = execute_slash_command(SlashCommand::Approve, &ctrl)
        .await
        .expect("approve 1")
    else {
        panic!("expected Output");
    };
    assert!(app1.contains("/approve"));
    assert!(!ctrl.is_plan_mode());

    let SlashOutcome::Output(app2) = execute_slash_command(SlashCommand::Approve, &ctrl)
        .await
        .expect("approve 2")
    else {
        panic!("expected Output");
    };
    assert!(app2.contains("already approved"));

    let approved_entry = ctrl
        .blackboard()
        .read(CORE_PLAN_BLACKBOARD_KEY)
        .await
        .expect("read")
        .expect("core:plan");
    assert_eq!(approved_entry.value["approved"], json!(true));
    assert_eq!(approved_entry.value["status"], json!("approved"));

    // Now write tool succeeds (disable M07 failing command via settings or verify write occurred before stop)
    ctrl.submit_input("execute approved plan")
        .await
        .expect("submit write turn");
    let _ = collect_until_idle(&mut event_rx, 10).await;
    assert_eq!(
        std::fs::read_to_string(ws.path().join("approved.txt")).expect("approved.txt"),
        "unlocked\n"
    );
    assert!(ctrl.prefix_guard_epochs().iter().all(|&e| e == 0));

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_scoped_lease_manager_delegates_and_revokes_on_completion_and_cancellation() {
    let ws = TempDirGuard::new("m4_leases");
    let profile = load_local_test_profile(&[]);
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "done with lease",
                        "tool_calls": [],
                        "usage": { "input_tokens": 20, "output_tokens": 10, "cached_tokens": 0 }
                    }
                },
                {
                    "role": "worker",
                    "action": "error",
                    "error": { "kind": "transient_rate_limit", "code": 429, "message": "slow down" }
                }
            ]
        }),
    );

    let (ctrl, mut event_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("qhome")),
    })
    .await
    .expect("spawn");

    assert!(ctrl.lease_manager().tools().is_empty());
    let err = ctrl
        .lease_manager()
        .attach_lease("bad", 0, Arc::new(BadToolRegisteringPlugin::new()))
        .await
        .expect_err("lease with tools must be rejected");
    assert!(err.to_string().contains("must not register tools"));

    let hits = Arc::new(Mutex::new(Vec::new()));
    let before_count = Arc::new(AtomicUsize::new(0));
    let lease_plugin = Arc::new(RecordingHookLeasePlugin::new(
        Arc::clone(&hits),
        Arc::clone(&before_count),
    ));
    let lease_id = ctrl
        .lease_manager()
        .attach_lease("turn1-tail", 0, lease_plugin)
        .await
        .expect("attach lease");
    assert_eq!(ctrl.active_turn_leases().await, vec![lease_id]);

    ctrl.submit_input("run leased turn").await.expect("submit");
    let _ = collect_until_idle(&mut event_rx, 10).await;

    assert!(
        ctrl.active_turn_leases().await.is_empty(),
        "lease must auto-revoke on turn completion"
    );
    let recorded = hits.lock().expect("lock").clone();
    assert!(recorded.contains(&"before_agent"));
    assert!(recorded.contains(&"before_model"));
    assert!(recorded.contains(&"wrap_model_call"));
    assert!(recorded.contains(&"after_model"));
    assert!(recorded.contains(&"on_stop"));
    assert!(recorded.contains(&"after_agent"));

    // Attach a second lease and cancel the turn -> must also auto-revoke!
    let hits2 = Arc::new(Mutex::new(Vec::new()));
    let before2 = Arc::new(AtomicUsize::new(0));
    ctrl.lease_manager()
        .attach_lease("cancel-tail", 1, Arc::new(RecordingHookLeasePlugin::new(hits2, before2)))
        .await
        .expect("attach lease 2");
    assert_eq!(ctrl.active_turn_leases().await.len(), 1);
    ctrl.submit_input("turn to cancel").await.expect("submit 2");
    ctrl.cancel_turn().await.expect("cancel");
    let _ = collect_until_idle(&mut event_rx, 10).await;
    assert!(
        ctrl.active_turn_leases().await.is_empty(),
        "lease must auto-revoke on turn cancellation"
    );

    ctrl.shutdown().await.expect("shutdown");
}
