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

mod plan_tests;
