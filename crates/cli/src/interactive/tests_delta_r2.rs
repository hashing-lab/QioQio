use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_core::{
    AgentId, AgentTask, ChatMessage, CoreResult, DefaultSessionState, EventEnvelope, EventId,
    EventLog, EventPayload, ExecutionContext, ExecutorKind, FinishReason, HarnessEngine,
    HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog, JsonlTreeEventLog, LlmProvider,
    LlmRequest, LlmResponse, PluginManager, Role, SessionId, SessionState, TokenUsage,
    ToolRegistry,
};
use qioqio_llm::PrefixStabilityGuard;
use qioqio_profiles::UserAuxConfig;
use qioqio_tools::ToolScheduler;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use rustyline::error::ReadlineError;
use serde_json::json;
use unicode_width::UnicodeWidthStr;

use crate::i18n::Locale;
use crate::interactive::controller::{
    ControllerConfig, ControllerEvent, ControllerSpawnOptions, InteractiveSessionController,
    RunUiState, SessionMetrics, is_untrusted_user_aux,
};
use crate::interactive::history::InteractiveHistoryPlugin;
use crate::interactive::memory_history::{
    HistoryFtsIndex, MEMORY_MAX_CHARS, MemoryAppendResult, MemoryCommand, append_project_memory,
    is_untrusted_mode, load_project_memory_for_prompt, parse_memory_command, sanitize_fts5_query,
};
use crate::interactive::palette::PaletteMode;
use crate::interactive::plain::{PlainInputDriver, PlainLineReader, run_plain_with_driver};
use crate::interactive::slash::{
    SlashCommand, SlashOutcome, execute_slash_command, parse_slash_command_localized,
};
use crate::interactive::tests::{
    TempDirGuard, collect_until_idle, load_local_test_profile, write_mock_script,
};
use crate::interactive::tui::{TuiAction, handle_key_event};
use crate::interactive::tui_palette::execute_composer_submission;
use crate::interactive::tui_render;
use crate::interactive::tui_state::ChatAppState;

type SharedLines = Arc<Mutex<Vec<String>>>;

struct ScriptedPlainReader {
    responses: VecDeque<rustyline::Result<String>>,
    prompts: SharedLines,
    history: SharedLines,
}

impl ScriptedPlainReader {
    fn new(responses: Vec<rustyline::Result<String>>) -> (Self, SharedLines, SharedLines) {
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let history = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                responses: responses.into(),
                prompts: Arc::clone(&prompts),
                history: Arc::clone(&history),
            },
            prompts,
            history,
        )
    }
}

impl PlainLineReader for ScriptedPlainReader {
    fn read_line(&mut self, prompt: &str) -> rustyline::Result<String> {
        self.prompts.lock().expect("lock").push(prompt.to_owned());
        self.responses.pop_front().unwrap_or(Err(ReadlineError::Eof))
    }

    fn add_history(&mut self, line: &str) {
        self.history.lock().expect("lock").push(line.to_owned());
    }

    fn clear_screen(&mut self) {}
}

struct RecordingLlm(Arc<Mutex<Vec<LlmRequest>>>);

#[async_trait]
impl LlmProvider for RecordingLlm {
    fn provider_id(&self) -> &str {
        "recording-r2"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        self.0.lock().expect("lock").push(request.clone());
        Ok(LlmResponse {
            model: request.model,
            content: "ack".to_owned(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        })
    }
}

fn buffer_text(backend: &TestBackend) -> String {
    let buf = backend.buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        let mut x = 0;
        while x < buf.area.width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            let w = UnicodeWidthStr::width(sym);
            x += w.max(1) as u16;
        }
        out.push('\n');
    }
    out
}

fn type_str_and_enter(state: &mut ChatAppState, text: &str) -> TuiAction {
    for ch in text.chars() {
        handle_key_event(state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    handle_key_event(state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
}

async fn seed_session_events(dir: &Path, entries: Vec<EventPayload>) {
    std::fs::create_dir_all(dir).expect("create session dir");
    let log = JsonlTreeEventLog::open(dir.join("events.jsonl")).expect("open event log");
    let mut parent: Option<EventId> = None;
    for payload in entries {
        let env = EventEnvelope::new(
            parent.clone(),
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            payload,
        );
        parent = Some(env.id.clone());
        log.append(env).await.expect("append event");
    }
}

#[test]
fn memory_hash_parser_exact_1500_cap_and_overflow_preserves_bytes() {
    assert_eq!(parse_memory_command("#"), Some(MemoryCommand::Empty));
    assert_eq!(parse_memory_command("  #   \t "), Some(MemoryCommand::Empty));
    assert_eq!(
        parse_memory_command("# use cargo nextest"),
        Some(MemoryCommand::Entry("use cargo nextest"))
    );
    assert_eq!(
        parse_memory_command("#\tprefer sqlite wal"),
        Some(MemoryCommand::Entry("prefer sqlite wal"))
    );
    assert_eq!(parse_memory_command("#123"), None);
    assert_eq!(parse_memory_command("#Heading"), None);
    assert_eq!(parse_memory_command("plain # tag"), None);

    let ws = TempDirGuard::new("r2_mem_cap");
    let mem_path = ws.path().join(".qioqio").join("MEMORY.md");

    let bare_en = append_project_memory(ws.path(), "", Locale::EnUs, false).expect("bare en");
    assert!(matches!(bare_en, MemoryAppendResult::Empty { .. }));
    let bare_zh = append_project_memory(ws.path(), "   ", Locale::ZhCn, false).expect("bare zh");
    assert!(matches!(bare_zh, MemoryAppendResult::Empty { ref message } if message.contains("用法")));
    assert!(!mem_path.exists(), "bare # must not create MEMORY.md");

    let over_init = "a".repeat(MEMORY_MAX_CHARS + 1);
    let rej_init = append_project_memory(ws.path(), &over_init, Locale::EnUs, false).expect("overflow");
    assert!(matches!(
        rej_init,
        MemoryAppendResult::RejectedOverflow { current_chars: 0, attempted_chars: 1501, ref message }
            if message.contains("Compress or clean up")
    ));
    assert!(!mem_path.exists(), "rejected overflow must not create MEMORY.md");

    let exact_1500 = "中".repeat(MEMORY_MAX_CHARS);
    let ok_exact = append_project_memory(ws.path(), &exact_1500, Locale::ZhCn, false).expect("exact 1500");
    assert!(matches!(
        ok_exact,
        MemoryAppendResult::Appended { total_chars: 1500, ref message } if message.contains("1500/1500")
    ));
    let original_bytes = std::fs::read(&mem_path).expect("read 1500 bytes");
    assert_eq!(std::fs::read_to_string(&mem_path).expect("read str").chars().count(), 1500);

    let rej_append = append_project_memory(ws.path(), "x", Locale::ZhCn, false).expect("reject overflow");
    assert!(matches!(
        rej_append,
        MemoryAppendResult::RejectedOverflow { current_chars: 1500, attempted_chars: 1502, ref message }
            if message.contains("压缩或清理") && message.contains("1500")
    ));
    assert_eq!(
        std::fs::read(&mem_path).expect("re-read bytes"),
        original_bytes,
        "overflow rejection must preserve MEMORY.md byte-for-byte"
    );

    let ws2 = TempDirGuard::new("r2_mem_multiline");
    append_project_memory(ws2.path(), "line1\n  line2", Locale::EnUs, false).expect("line1");
    append_project_memory(ws2.path(), "second entry", Locale::EnUs, false).expect("line2");
    assert_eq!(
        std::fs::read_to_string(ws2.path().join(".qioqio/MEMORY.md")).expect("read"),
        "line1 line2\nsecond entry"
    );
}

#[test]
fn memory_tui_interception_writes_without_llm_and_renders_bottom_toast() {
    let ws = TempDirGuard::new("r2_mem_tui");
    let mut state = ChatAppState::new(SessionMetrics::default());
    state.set_workdir(ws.path().to_path_buf());
    state.set_locale(Locale::ZhCn);
    state.set_untrusted_repo(false);

    let act = type_str_and_enter(&mut state, "# 永远先跑 cargo clippy");
    assert_eq!(act, TuiAction::Redraw);
    assert_eq!(state.run_state, RunUiState::Idle);
    let toast = state.transient_notice.clone().expect("bottom toast set");
    assert!(toast.contains(".qioqio/MEMORY.md") && toast.contains("1500"), "toast={toast}");

    let backend = TestBackend::new(100, 20);
    let mut terminal = Terminal::new(backend).expect("test terminal");
    terminal.draw(|f| tui_render::render(f, &mut state)).expect("render tui");
    let rendered = buffer_text(terminal.backend());
    assert!(rendered.contains("MEMORY.md"), "bottom toast missing in TUI render:\n{rendered}");

    let bare_act = type_str_and_enter(&mut state, "#   ");
    assert_eq!(bare_act, TuiAction::Redraw);
    assert!(state.transient_notice.as_deref().is_some_and(|n| n.contains("用法")));
    assert_eq!(
        std::fs::read_to_string(ws.path().join(".qioqio/MEMORY.md")).expect("read"),
        "永远先跑 cargo clippy"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn memory_plain_repl_and_controller_intercept_hash_with_zero_llm_calls() {
    let ws = TempDirGuard::new("r2_mem_plain_ctrl");
    let qhome = ws.path().join("qhome");
    let mock = write_mock_script(
        ws.path(),
        "trap_mock.json",
        json!({
            "schema_version": 1,
            "turns": [{
                "role": "worker",
                "action": "response",
                "response": {
                    "model": "mock-model",
                    "content": "SHOULD NOT BE CALLED",
                    "tool_calls": [],
                    "usage": { "input_tokens": 1, "output_tokens": 1, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                    "finish_reason": "stop"
                }
            }]
        }),
    );

    let profile = load_local_test_profile(&[]);
    let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile: profile.clone(),
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess1")),
        resume: None,
        initial_prompt: Some("# initial prompt memory".to_owned()),
        mock_script: Some(mock.clone()),
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(qhome.clone()),
    })
    .await
    .expect("spawn ctrl");

    ctrl.submit_input("# direct controller memory").await.expect("submit direct #");
    let (reader, _prompts, history) = ScriptedPlainReader::new(vec![
        Ok("#".to_owned()),
        Ok("# plain repl memory note".to_owned()),
        Ok("/quit".to_owned()),
    ]);
    let driver = PlainInputDriver::from_reader(Box::new(reader));
    run_plain_with_driver(
        ctrl.clone(),
        event_rx,
        hitl_rx,
        driver,
        Some("# initial prompt memory".to_owned()),
        false,
    )
    .await
    .expect("run_plain_with_driver");

    let events = ctrl.event_log().all_events().await.expect("all events");
    assert!(
        events.iter().all(|e| !matches!(e.payload, EventPayload::ModelRequest { .. } | EventPayload::ModelResponse { .. })),
        "# commands must trigger zero LLM calls"
    );
    assert!(history.lock().expect("lock").is_empty());
    let mem = std::fs::read_to_string(ws.path().join(".qioqio/MEMORY.md")).expect("read MEMORY.md");
    assert!(mem.contains("initial prompt memory"));
    assert!(mem.contains("direct controller memory"));
    assert!(mem.contains("plain repl memory note"));

    let (ctrl2, mut rx2, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess2")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(qhome),
    })
    .await
    .expect("spawn ctrl2");
    ctrl2.submit_input("# second check").await.expect("submit");
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    while let Ok(ev) = rx2.try_recv() {
        assert!(!matches!(ev, ControllerEvent::StatusChanged(RunUiState::Running)));
    }
    ctrl2.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn untrusted_mode_excludes_memory_from_prompt_and_trusted_injects_safely() {
    assert!(!is_untrusted_mode("software-dev", false, false, false));
    assert!(is_untrusted_mode("code-audit", false, false, false));
    assert!(is_untrusted_mode("pentest-ctf", false, false, false));
    assert!(is_untrusted_mode("software-dev", true, false, false));
    assert!(is_untrusted_mode("software-dev", false, true, false));
    assert!(is_untrusted_mode("software-dev", false, false, true));

    let ws = TempDirGuard::new("r2_untrusted_vs_trusted");
    let qhome = ws.path().join("qhome");
    append_project_memory(ws.path(), "SECRET_MEMORY_SENTINEL", Locale::EnUs, true).expect("write");
    assert_eq!(load_project_memory_for_prompt(ws.path(), true), None);
    assert_eq!(load_project_memory_for_prompt(ws.path(), false).as_deref(), Some("SECRET_MEMORY_SENTINEL"));

    // End-to-end HarnessEngine + PrefixStabilityGuard check on untrusted vs trusted Turn 1 & Turn 2.
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let guard = Arc::new(PrefixStabilityGuard::from_provider(RecordingLlm(Arc::clone(&recorded))));
    let shared_untrusted = Arc::new(AtomicBool::new(true));
    let history_plugin = Arc::new(
        InteractiveHistoryPlugin::new(Vec::new())
            .with_project_memory(ws.path().to_path_buf(), Arc::clone(&shared_untrusted)),
    );
    let mut reg = ToolRegistry::new();
    let pm = Arc::new(PluginManager::new(0));
    pm.mount(Arc::clone(&history_plugin) as Arc<dyn HarnessPlugin>, &mut reg).expect("mount");
    let reg = Arc::new(std::sync::RwLock::new(reg));
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        Arc::clone(&log),
        Default::default(),
        Vec::new(),
    ));
    let engine = HarnessEngine::new(
        Arc::clone(&guard) as Arc<dyn LlmProvider>,
        Arc::clone(&pm),
        Arc::clone(&reg),
        Arc::new(ToolScheduler::new()),
    );
    let ctx = ExecutionContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("worker"),
        workspace_root: ws.path().to_path_buf(),
        work_dir: ws.path().to_path_buf(),
        session: Arc::clone(&session),
        event_log: Arc::clone(&log),
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: Some(Arc::clone(&pm)),
        tool_registry: Some(reg),
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: None,
    };

    let make_task = |prompt: &str| AgentTask {
        task_id: Default::default(),
        prompt: prompt.to_owned(),
        role: "worker".to_owned(),
        static_system_prefix: "STATIC_PREFIX_INVARIANT".to_owned(),
        model: "mock-model".to_owned(),
        budget: Default::default(),
        metadata: BTreeMap::new(),
    };

    // Untrusted Turn 1: MEMORY.md excluded.
    engine.run(make_task("untrusted t1"), &ctx).await.expect("untrusted t1");
    // Trusted Turn 1 (history empty): MEMORY.md dynamically injected.
    shared_untrusted.store(false, Ordering::Relaxed);
    engine.run(make_task("trusted t1"), &ctx).await.expect("trusted t1");
    // Trusted Turn 2 (new # memory added + active_history populated).
    append_project_memory(ws.path(), "TURN2_MEMORY_ENTRY", Locale::EnUs, false).expect("append t2");
    *history_plugin.history_handle().write().await = vec![
        ChatMessage::user("trusted t1"),
        ChatMessage::assistant("ack"),
    ];
    engine.run(make_task("trusted t2"), &ctx).await.expect("trusted t2");

    {
        let reqs = recorded.lock().expect("lock reqs");
        assert_eq!(reqs.len(), 3);
        assert!(!reqs[0].messages.iter().any(|m| m.content.contains("SECRET_MEMORY_SENTINEL")));
        assert!(reqs[1].messages.iter().any(|m| m.role == Role::System && m.content.contains("SECRET_MEMORY_SENTINEL")));
        assert!(reqs[2].messages.iter().any(|m| m.role == Role::System && m.content.contains("TURN2_MEMORY_ENTRY")));
    }
    assert_eq!(guard.epoch(), 0, "PrefixStabilityGuard must never reset");

    // Full controller verification: [ux].untrusted_repo = true, software-dev, and code-audit.
    let ux_tbl: toml::Table = toml::from_str("untrusted_repo = true").expect("toml");
    let aux_untrusted = UserAuxConfig { ux: Some(ux_tbl), ..UserAuxConfig::default() };
    assert!(is_untrusted_user_aux(&aux_untrusted));

    let mock = write_mock_script(
        ws.path(),
        "two_turns.json",
        json!({
            "schema_version": 1,
            "turns": [
                { "role": "worker", "action": "response", "response": { "model": "mock-model", "content": "r1", "tool_calls": [], "usage": { "input_tokens": 20, "output_tokens": 5, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 }, "finish_reason": "stop" } },
                { "role": "worker", "action": "response", "response": { "model": "mock-model", "content": "r2", "tool_calls": [], "usage": { "input_tokens": 20, "output_tokens": 5, "cached_tokens": 15, "cache_creation_tokens": 0, "reasoning_tokens": 0 }, "finish_reason": "stop" } }
            ]
        }),
    );

    let (u_ctrl, mut u_rx, _) = InteractiveSessionController::spawn_with_options(
        ControllerConfig {
            profile: load_local_test_profile(&[]),
            workdir: ws.path().to_path_buf(),
            session_dir: Some(ws.path().join("sess_untrusted_ux")),
            resume: None,
            initial_prompt: None,
            mock_script: Some(mock.clone()),
            run_stop_without_writes: true,
            locale: Locale::EnUs,
            qioqio_home: Some(qhome.clone()),
        },
        ControllerSpawnOptions { user_aux: Some(aux_untrusted), ..ControllerSpawnOptions::default() },
    )
    .await
    .expect("spawn untrusted ux");
    assert!(u_ctrl.is_untrusted_repo());
    u_ctrl.submit_input("hello untrusted").await.expect("submit");
    let _ = collect_until_idle(&mut u_rx, 10).await;
    let u_msg_count = u_ctrl.event_log().all_events().await.expect("u events").into_iter().find_map(|e| match e.payload {
        EventPayload::ModelRequest { message_count, .. } => Some(message_count),
        _ => None,
    }).expect("u ModelRequest");
    u_ctrl.shutdown().await.expect("shutdown");

    let (t_ctrl, mut t_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile: load_local_test_profile(&[]),
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess_trusted")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(qhome),
    })
    .await
    .expect("spawn trusted");
    assert!(!t_ctrl.is_untrusted_repo());
    t_ctrl.submit_input("turn 1").await.expect("t1");
    let _ = collect_until_idle(&mut t_rx, 10).await;
    t_ctrl.submit_input("# DYNAMIC_T2_NOTE").await.expect("# t2");
    t_ctrl.submit_input("turn 2").await.expect("t2");
    let _ = collect_until_idle(&mut t_rx, 10).await;

    let t_reqs: Vec<(String, usize)> = t_ctrl.event_log().all_events().await.expect("t events").into_iter().filter_map(|e| match e.payload {
        EventPayload::ModelRequest { static_prefix_hash, message_count, .. } => Some((static_prefix_hash, message_count)),
        _ => None,
    }).collect();
    assert_eq!(t_reqs.len(), 2);
    assert_eq!(t_reqs[0].0, t_reqs[1].0);
    assert!(
        t_reqs[0].1 >= u_msg_count,
        "trusted={} untrusted={}",
        t_reqs[0].1,
        u_msg_count
    );
    let epochs = t_ctrl.prefix_guard_epochs();
    assert!(!epochs.is_empty() && epochs.iter().all(|&e| e == 0), "epochs={epochs:?}");
    t_ctrl.shutdown().await.expect("shutdown");

    let mut audit_profile = load_local_test_profile(&[]);
    audit_profile.scenario.id = "code-audit".to_owned();
    let (a_ctrl, _, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile: audit_profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess_audit")),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("qhome_audit")),
    })
    .await
    .expect("spawn code-audit");
    assert!(a_ctrl.is_untrusted_repo());
    a_ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fts5_history_index_en_cjk_bm25_sanitization_and_corrupt_jsonl_resilience() {
    let ws = TempDirGuard::new("r2_fts5_index");
    let qhome_sessions = ws.path().join("qhome").join("sessions");
    let workdir_sessions = ws.path().join("repo").join(".qioqio").join("sessions");

    let s1 = qhome_sessions.join("sess_fts_en");
    seed_session_events(&s1, vec![
        EventPayload::UserInput { content: "Investigate rusqlite FTS5 bm25 ranking performance".to_owned(), metadata: BTreeMap::new() },
        EventPayload::ModelResponse { model: "m".to_owned(), content: "Configured unicode61 tokenizer and incremental indexing".to_owned(), tool_calls: Vec::new(), usage: TokenUsage::default(), finish_reason: FinishReason::Stop },
    ]).await;
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(s1.join("events.jsonl")).expect("open");
        writeln!(f, "{{corrupt_json_line").expect("corrupt");
        f.write_all(b"\xff\xfe\xfd\n").expect("non-utf8");
    }

    let s2 = qhome_sessions.join("sess_fts_cjk");
    seed_session_events(&s2, vec![
        EventPayload::UserInput { content: "修复数据库连接池泄漏问题".to_owned(), metadata: BTreeMap::new() },
        EventPayload::SteeringInject { content: "请优先排查 tokio 互斥锁".to_owned(), source: "user".to_owned() },
        EventPayload::CompactionCheckpoint { summary: "阶段总结：连接池阈值调整完成".to_owned(), pruned_up_to: EventId::from_string("e0"), pinned_constraints_hash: "h".to_owned(), kept_messages: Vec::new() },
        EventPayload::ExternalAgentOutput { executor_id: "codex".to_owned(), stream: "stdout".to_owned(), content: "外部审计结论：内存安全通过".to_owned(), is_final: true },
    ]).await;

    let s3 = qhome_sessions.join("sess_css_noise");
    seed_session_events(&s3, vec![
        EventPayload::UserInput { content: "Refactor CSS flexbox sidebar".to_owned(), metadata: BTreeMap::new() },
    ]).await;

    let s4 = workdir_sessions.join("sess_workdir_audit");
    seed_session_events(&s4, vec![
        EventPayload::UserInput { content: "Check Solidity reentrancy guard".to_owned(), metadata: BTreeMap::new() },
    ]).await;

    let db_path = ws.path().join("qhome").join("history_fts.sqlite");
    let idx = HistoryFtsIndex::open(&db_path).expect("open fts db");
    let t0 = Instant::now();
    assert_eq!(idx.index_session_dirs(&[qhome_sessions.clone(), workdir_sessions.clone()]).expect("index"), 4);
    assert_eq!(idx.index_session_dirs(&[qhome_sessions.clone(), workdir_sessions]).expect("incremental"), 0);

    let en_hits = idx.search("fts5 bm25", 10).expect("en search");
    assert_eq!(en_hits.len(), 1);
    assert_eq!(en_hits[0].session_id, "sess_fts_en");
    assert!(en_hits[0].score < 0.0);

    assert_eq!(idx.search("数据库连接", 10).expect("cjk").len(), 1);
    assert_eq!(idx.search("锁", 10).expect("single cjk").len(), 1);
    assert_eq!(idx.search("阈值", 10).expect("compaction cjk").len(), 1);
    assert_eq!(idx.search("内存安全", 10).expect("ext cjk").len(), 1);
    assert_eq!(idx.search("reentrancy", 10).expect("workdir hit").len(), 1);
    assert!(t0.elapsed().as_millis() < 1500);

    for nasty in ["*", "\"unterminated", "(a OR b) AND NOT c:^1", "-+{}[]/\\ NEAR", "AND OR NOT", "\"\"\"***:::"] {
        assert!(idx.search(nasty, 10).is_ok(), "query '{nasty}' must not error");
    }
    assert_eq!(sanitize_fts5_query("***\"\"()"), None);

    assert_eq!(idx.search("", 10).expect("recent").len(), 4);
    std::fs::remove_dir_all(&s3).expect("remove s3");
    idx.index_session_dirs(&[qhome_sessions]).expect("prune s3");
    assert!(idx.search("flexbox", 10).expect("pruned").is_empty());
    assert_eq!(idx.search("", 10).expect("recent after prune").len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tui_palette_history_search_live_filter_enter_resume_and_esc_cancel() {
    let ws = TempDirGuard::new("r2_tui_history");
    let qhome = ws.path().join("qhome");
    let alpha_dir = qhome.join("sessions").join("hist alpha spaced");
    seed_session_events(&alpha_dir, vec![
        EventPayload::UserInput { content: "Alpha FTS5 sqlite investigation".to_owned(), metadata: BTreeMap::new() },
        EventPayload::ModelResponse { model: "mock-model".to_owned(), content: "Found alpha root cause".to_owned(), tool_calls: Vec::new(), usage: TokenUsage::default(), finish_reason: FinishReason::Stop },
    ]).await;
    let beta_dir = ws.path().join(".qioqio").join("sessions").join("hist_beta");
    seed_session_events(&beta_dir, vec![
        EventPayload::UserInput { content: "Beta 中文检索会话".to_owned(), metadata: BTreeMap::new() },
    ]).await;

    let mut state = ChatAppState::new(SessionMetrics::default());
    state.set_qioqio_home(qhome.clone());
    state.set_workdir(ws.path().to_path_buf());

    assert_eq!(execute_composer_submission(&mut state, "/history".to_owned()), TuiAction::Redraw);
    assert_eq!(state.active_palette_mode(), Some(PaletteMode::HistorySearch));
    assert_eq!(state.palette.as_ref().expect("pal").filtered_items().len(), 2);

    for ch in "Alpha".chars() {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let filtered_alpha = state.palette.as_ref().expect("pal").filtered_items();
    assert_eq!(filtered_alpha.len(), 1);
    assert_eq!(filtered_alpha[0].id, "history:hist alpha spaced");

    assert_eq!(handle_key_event(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)), TuiAction::Redraw);
    assert!(state.palette.is_none());

    execute_composer_submission(&mut state, "/history Alpha".to_owned());
    let TuiAction::SubmitInput(resume_cmd) = handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)) else {
        panic!("expected SubmitInput(/resume ...)");
    };
    let parsed = parse_slash_command_localized(&resume_cmd, Locale::EnUs).expect("parse").expect("some");
    assert!(matches!(parsed, SlashCommand::Resume(Some(_))));

    let (ctrl, _rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile: load_local_test_profile(&[]),
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join(".qioqio/sessions/current_tui")),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(qhome),
    })
    .await
    .expect("spawn ctrl");

    let SlashOutcome::HistorySynced { entries, metrics, .. } =
        execute_slash_command(parsed, &ctrl).await.expect("resume via history hit")
    else {
        panic!("expected HistorySynced");
    };
    assert_eq!(metrics.step_count, 1);
    assert!(entries.iter().any(|e| e.content.contains("Alpha FTS5")));
    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_slash_history_picker_cancel_and_session_switch() {
    let ws = TempDirGuard::new("r2_plain_history");
    let qhome = ws.path().join("qhome");
    let target_dir = qhome.join("sessions").join("hist_plain_target");
    seed_session_events(&target_dir, vec![
        EventPayload::UserInput { content: "Plain FTS5 target prompt".to_owned(), metadata: BTreeMap::new() },
        EventPayload::ModelResponse { model: "mock-model".to_owned(), content: "Plain target response".to_owned(), tool_calls: Vec::new(), usage: TokenUsage::default(), finish_reason: FinishReason::Stop },
    ]).await;

    let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile: load_local_test_profile(&[]),
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("cur_sess")),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(qhome),
    })
    .await
    .expect("spawn ctrl");

    let (reader, prompts, _) = ScriptedPlainReader::new(vec![
        Ok("/history Plain".to_owned()),
        Ok("cancel".to_owned()),
        Ok("/history Plain".to_owned()),
        Ok("1".to_owned()),
        Ok("/quit".to_owned()),
    ]);
    let driver = PlainInputDriver::from_reader(Box::new(reader));
    run_plain_with_driver(ctrl.clone(), event_rx, hitl_rx, driver, None, false)
        .await
        .expect("run_plain_with_driver");

    let metrics = ctrl.metrics_snapshot();
    assert_eq!(metrics.step_count, 1);
    assert!(metrics.head_event_id.is_some());
    assert!(prompts
        .lock()
        .expect("lock prompts")
        .iter()
        .any(|p| p.contains("Select session # or ID")));
}
