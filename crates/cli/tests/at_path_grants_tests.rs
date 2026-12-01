//! Tests for dual-mode `@` single-level path completion (`../`, `./`, `/`, `~/`)
//! and explicit `@<path>` session read-permission auto-grant (read 0-prompt,
//! write still guarded, `<referenced_file>` mounting, clean UI prompt bubble).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use iocraft::prelude::{KeyCode, KeyEvent, KeyEventKind, TerminalEvent};
use qioqio_cli::interactive::controller::{
    ControllerConfig, ControllerSpawnOptions, InteractiveSessionController,
};
use qioqio_cli::interactive::file_picker::extract_and_expand_at_references;
use qioqio_cli::policy::AuditedRgBridgeTool;
use qioqio_cli::ui_core::composer_core::list_single_level_fs_entries;
use qioqio_cli::ui_core::{
    ComposerCore, SemanticBlock, UiAction, UiController, UiEvent, WorkspaceFileCompleter,
};
use qioqio_cli::ui_iocraft::composer_view::{ComposerKeyOutcome, handle_composer_terminal_event};
use qioqio_core::{
    AgentId, DefaultSessionState, EventLog, ExecutorKind, HarnessPlugin, InMemoryBlackboardStore,
    InMemoryEventLog, PluginContext, SessionId, SessionState, Tool, ToolCallId, ToolCallNext,
    ToolCallSpec, ToolContext,
};
use qioqio_plugins::m10_safety_guard::{SafetyGuardConfig, SafetyGuardPlugin};
use qioqio_profiles::{CliOverrides, UserAuxConfig};
use qioqio_tools::explicit_read_grants::{
    clear_session_read_grants, grant_session_read_paths, is_session_read_granted,
};
use qioqio_tools::{ReadTool, WriteTool};
use serde_json::json;

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_at_grants_{tag}_{}_{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir temp root");
        Self(dir)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn press(code: KeyCode) -> KeyEvent {
    KeyEvent::new(KeyEventKind::Press, code)
}

#[test]
fn dual_mode_at_completion_supports_single_level_parent_root_home_and_dir_drilldown() {
    let root = TempRoot::new("dual_complete");
    let ws = root.0.join("workspace");
    let sibling = root.0.join("sibling_repo");
    let nested = sibling.join("deep");
    let fake_home = root.0.join("fake_home");
    std::fs::create_dir_all(&ws).expect("mkdir ws");
    std::fs::create_dir_all(&nested).expect("mkdir nested");
    std::fs::create_dir_all(fake_home.join(".ssh")).expect("mkdir .ssh");

    std::fs::write(ws.join("main.rs"), "fn main() {}\n").expect("write main.rs");
    std::fs::write(ws.join(".env"), "API_KEY=demo\n").expect("write .env");
    std::fs::write(sibling.join("notes.txt"), "sibling notes\n").expect("write notes.txt");
    std::fs::write(nested.join("hidden_grandchild.rs"), "// deep\n").expect("write deep");
    std::fs::write(fake_home.join("readme.md"), "# home\n").expect("write readme");

    // 1. Mode A: normal `@main` stays fuzzy workspace search.
    let mut composer =
        ComposerCore::new().with_file_completer(Arc::new(WorkspaceFileCompleter::new(ws.clone())));
    composer.insert_str("open @main");
    let pop_fuzzy = composer.popup().expect("fuzzy popup");
    assert!(pop_fuzzy.items.iter().any(|i| i.title == "main.rs"));

    // 2. Mode B: `@../` lists ONLY single-level siblings (no recursive grandchild!).
    let mut c_parent =
        ComposerCore::new().with_file_completer(Arc::new(WorkspaceFileCompleter::new(ws.clone())));
    c_parent.insert_str("check @../sib");
    let pop1 = c_parent.popup().expect("parent popup");
    assert_eq!(pop1.items.len(), 1, "expected only sibling_repo/: {:?}", pop1.items);
    assert_eq!(pop1.items[0].title, "../sibling_repo/");
    assert!(
        !pop1.items.iter().any(|i| i.title.contains("hidden_grandchild")),
        "single-level read_dir must not recurse into grandchildren"
    );

    // Tab on a directory commits trailing `/` AND keeps popup open with next-level entries!
    assert_eq!(
        handle_composer_terminal_event(&mut c_parent, &TerminalEvent::Key(press(KeyCode::Tab)), false),
        ComposerKeyOutcome::Handled
    );
    assert_eq!(c_parent.text(), "check @../sibling_repo/");
    let pop2 = c_parent.popup().expect("popup must stay open for directory drill-down");
    assert!(pop2.items.iter().any(|i| i.title == "../sibling_repo/deep/"));
    assert!(pop2.items.iter().any(|i| i.title == "../sibling_repo/notes.txt"));

    // Select `notes.txt` and press Enter: confirms completion (NOT submit!) and closes popup.
    while c_parent
        .popup()
        .and_then(|p| p.selected_item())
        .is_some_and(|i| i.title != "../sibling_repo/notes.txt")
    {
        c_parent.popup_next();
    }
    assert_eq!(
        handle_composer_terminal_event(&mut c_parent, &TerminalEvent::Key(press(KeyCode::Enter)), false),
        ComposerKeyOutcome::Handled,
        "Enter while file popup is open must commit completion instead of submitting"
    );
    assert_eq!(c_parent.text(), "check @../sibling_repo/notes.txt");
    assert!(c_parent.popup().is_none(), "committing a concrete file must close the popup");

    // 3. Mode B: root `/` single-level listing.
    let abs_prefix = format!("{}/", sibling.to_string_lossy());
    let root_items = list_single_level_fs_entries(&abs_prefix, Some(&ws), Some(&fake_home));
    assert!(root_items.iter().any(|i| i.title.ends_with("/deep/")));
    assert!(root_items.iter().any(|i| i.title.ends_with("/notes.txt")));
    assert!(!root_items.iter().any(|i| i.title.contains("hidden_grandchild")));

    // 4. Mode B: home `~/` single-level listing.
    let home_items = list_single_level_fs_entries("~/", Some(&ws), Some(&fake_home));
    assert!(home_items.iter().any(|i| i.title == "~/.ssh/"));
    assert!(home_items.iter().any(|i| i.title == "~/readme.md"));

    // 5. Mode B: workspace `./` single-level listing includes dotfiles (e.g. `.env`).
    let dot_items = list_single_level_fs_entries("./", Some(&ws), Some(&fake_home));
    assert!(dot_items.iter().any(|i| i.title == "./.env"));
    assert!(dot_items.iter().any(|i| i.title == "./main.rs"));
}

#[test]
fn extract_at_references_ignores_emails_handles_large_files_dirs_and_mounts_xml() {
    let root = TempRoot::new("extract_refs");
    let ws = root.0.join("ws");
    let outside = root.0.join("outside");
    std::fs::create_dir_all(&ws).expect("mkdir ws");
    std::fs::create_dir_all(&outside).expect("mkdir outside");

    let small_outside = outside.join("small.txt");
    let large_outside = outside.join("large.log");
    std::fs::write(&small_outside, "hello from outside\n").expect("write small");
    std::fs::write(&large_outside, "L".repeat(40_000)).expect("write large");
    std::fs::write(ws.join(".env"), "SECRET=123\n").expect("write .env");

    let prompt = format!(
        "email alice@example.com check @../outside/small.txt @{} @../outside @.env @nonexistent.txt",
        large_outside.display()
    );
    let exp = extract_and_expand_at_references(&ws, &prompt);

    assert_eq!(exp.references.len(), 4, "expected 4 real targets: {:?}", exp.references);
    assert!(!exp.expanded_prompt.contains("<referenced_file path=\"example.com"));
    assert!(
        exp.expanded_prompt.contains("<referenced_file path=")
            && exp.expanded_prompt.contains("hello from outside"),
        "small file should mount inline:\n{}",
        exp.expanded_prompt
    );
    assert!(
        exp.expanded_prompt.contains("SECRET=123"),
        "explicit @.env should mount inline:\n{}",
        exp.expanded_prompt
    );
    assert!(
        exp.expanded_prompt.contains("kind=\"large_file\""),
        "large >32KB file should mount metadata summary only:\n{}",
        exp.expanded_prompt
    );
    assert!(
        !exp.expanded_prompt.contains(&"L".repeat(1000)),
        "large file body must not flood prompt"
    );
    assert!(
        exp.expanded_prompt.contains("kind=\"directory\""),
        "directory should mount metadata summary:\n{}",
        exp.expanded_prompt
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explicit_at_reference_grants_read_passthrough_while_keeping_writes_blocked() {
    let root = TempRoot::new("rw_separation");
    let ws = root.0.join("ws");
    let outside = root.0.join("outside");
    std::fs::create_dir_all(&ws).expect("mkdir ws");
    std::fs::create_dir_all(&outside).expect("mkdir outside");

    let outside_file = outside.join("ext_notes.txt");
    let env_file = ws.join(".env");
    std::fs::write(&outside_file, "cross_workspace_marker=42\n").expect("write outside");
    std::fs::write(&env_file, "SENSITIVE_TOKEN=top_secret_value\n").expect("write .env");

    // 1. Verify UI bubble stays clean (`@path` only) while explicit_read_grants are populated.
    let mock_path = ws.join("mock.json");
    std::fs::write(
        &mock_path,
        json!({
            "schema_version": 1,
            "turns": [{
                "role": "worker",
                "action": "response",
                "response": {
                    "model": "mock-model",
                    "content": "Read both files.",
                    "tool_calls": [],
                    "usage": { "input_tokens": 50, "output_tokens": 10 },
                    "finish_reason": "stop"
                }
            }]
        })
        .to_string(),
    )
    .expect("write mock");

    let profiles_dir = qioqio_cli::wiring::resolve_profiles_dir(None);
    let overlays = [PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/overlay_local_dev.toml")];
    let profile = qioqio_cli::wiring::load_effective_profile(
        &profiles_dir,
        None,
        Some("software-dev"),
        &overlays,
        Some(&CliOverrides::default()),
    )
    .expect("load profile");

    let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn_with_options(
        ControllerConfig {
            profile: profile.clone(),
            workdir: ws.clone(),
            session_dir: Some(ws.join("sess")),
            resume: None,
            initial_prompt: None,
            mock_script: Some(mock_path),
            run_stop_without_writes: true,
            locale: qioqio_cli::i18n::Locale::EnUs,
            qioqio_home: Some(root.0.join("home")),
        },
        ControllerSpawnOptions {
            user_aux: Some(UserAuxConfig::default()),
            ..ControllerSpawnOptions::default()
        },
    )
    .await
    .expect("spawn controller");

    let mut ui = UiController::spawn(ctrl.clone(), event_rx, hitl_rx)
        .await
        .expect("spawn ui");
    let raw_prompt = "inspect @../outside/ext_notes.txt and @.env".to_owned();
    ui.action_tx
        .send(UiAction::SubmitInput {
            raw_text: raw_prompt.clone(),
        })
        .expect("submit");

    let bubble = loop {
        let ev = tokio::time::timeout(Duration::from_secs(15), ui.event_rx.recv())
            .await
            .expect("timeout")
            .expect("open");
        if let UiEvent::CommitBlock(SemanticBlock::UserPromptBlock { display_text, .. }) = ev {
            break display_text;
        }
    };
    assert_eq!(bubble, raw_prompt, "UI bubble must show concise @path, never raw file content");
    assert!(!bubble.contains("<referenced_file"));

    let session_id = ctrl.session_id().clone();
    assert!(is_session_read_granted(&session_id, &outside_file));
    assert!(is_session_read_granted(&session_id, &env_file));

    // 2. Directly exercise ReadTool, AuditedRgBridgeTool, M10 SafetyGuardPlugin, and WriteTool
    //    under the same session_id: reads pass 0-prompt; writes remain strictly blocked!
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let sess: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        session_id.clone(),
        Arc::clone(&log),
        profile.safety.budget.to_budget_limits(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: session_id.clone(),
        agent_id: AgentId::from_string("worker"),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.clone(),
        work_dir: ws.clone(),
        session: sess,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let tool_ctx = ToolContext::new(session_id.clone(), AgentId::from_string("worker"), ws.clone());

    let sg = SafetyGuardPlugin::try_new(
        SafetyGuardConfig {
            allowed_paths: vec![PathBuf::from(".")],
            writable_paths: Some(vec![PathBuf::from(".")]),
            ..SafetyGuardConfig::default()
        },
        None,
    )
    .expect("build safety guard");

    // 2a. Read cross-workspace file via M10 + ReadTool -> 0-prompt passthrough!
    let read_tool = Arc::new(ReadTool::new());
    let run_read = |id: &str, path: String| {
        let sg = &sg;
        let pctx = &pctx;
        let tctx = tool_ctx.clone();
        let rt = Arc::clone(&read_tool);
        let id = id.to_owned();
        async move {
            let call = ToolCallSpec::new(ToolCallId::from_string(id), "read", json!({ "path": path }));
            let tctx_outer = tctx.clone();
            sg.wrap_tool_call(
                pctx,
                &tctx_outer,
                call,
                ToolCallNext::new(move |c| {
                    let t = tctx.clone();
                    let r = Arc::clone(&rt);
                    Box::pin(async move { r.execute(c.arguments, &t).await })
                }),
            )
            .await
        }
    };
    let read_ext_res = run_read("r1", outside_file.to_string_lossy().into_owned())
        .await
        .expect("M10 must allow explicitly @-granted cross-workspace read");
    assert!(!read_ext_res.is_error && read_ext_res.content.contains("cross_workspace_marker=42"));

    // 2b. Read sensitive `.env` via M10 + ReadTool -> 0-prompt passthrough!
    let read_env_res = run_read("r2", ".env".to_owned())
        .await
        .expect("M10 must allow explicitly @-granted .env read");
    assert!(!read_env_res.is_error && read_env_res.content.contains("SENSITIVE_TOKEN"));

    // 2c. AuditedRgBridgeTool allows searching granted `.env`!
    let rg_bridge = AuditedRgBridgeTool::new(&profile);
    let rg_out = rg_bridge
        .execute(json!({ "pattern": "SENSITIVE_TOKEN", "path": ".env", "mode": "content" }), &tool_ctx)
        .await
        .expect("rg execute");
    assert!(!rg_out.is_error && rg_out.content.contains("SENSITIVE_TOKEN"), "rg out: {:?}", rg_out);

    // 2d. WRITE to the EXACT SAME `@`-granted files MUST STILL BE BLOCKED!
    let write_tool = Arc::new(WriteTool::new());
    let run_write = |id: &str, path: String, content: &str| {
        let sg = &sg;
        let pctx = &pctx;
        let tctx = tool_ctx.clone();
        let wt = Arc::clone(&write_tool);
        let id = id.to_owned();
        let content = content.to_owned();
        async move {
            let call = ToolCallSpec::new(
                ToolCallId::from_string(id),
                "write",
                json!({ "path": path, "content": content }),
            );
            let tctx_outer = tctx.clone();
            sg.wrap_tool_call(
                pctx,
                &tctx_outer,
                call,
                ToolCallNext::new(move |c| {
                    let t = tctx.clone();
                    let w = Arc::clone(&wt);
                    Box::pin(async move { w.execute(c.arguments, &t).await })
                }),
            )
            .await
        }
    };
    let write_ext_err = run_write("w1", outside_file.to_string_lossy().into_owned(), "hacked").await;
    assert!(write_ext_err.is_err(), "writing cross-workspace @-granted file must stay blocked");

    let write_env_err = run_write("w2", ".env".to_owned(), "OVERWRITTEN=1").await;
    assert!(write_env_err.is_err(), "writing @-granted sensitive .env must stay blocked");

    // 2e. Also verify grant_session_read_paths + clear_session_read_grants isolation.
    let other_sid = SessionId::from_string("isolated-sid");
    assert!(!is_session_read_granted(&other_sid, &outside_file));
    grant_session_read_paths(&other_sid, [outside_file.clone()]);
    assert!(is_session_read_granted(&other_sid, &outside_file));
    clear_session_read_grants(&other_sid);
    assert!(!is_session_read_granted(&other_sid, &outside_file));

    ui.action_tx.send(UiAction::Quit).expect("quit");
    let _ = ctrl.shutdown().await;
    clear_session_read_grants(&session_id);
}

#[allow(dead_code)]
fn _assert_path_ref(_p: &Path) {}
