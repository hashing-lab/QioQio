//! End-to-end offline tests for the default `minimal` scenario, LLM-driven
//! zero-KV-cache-breakage `switch_scenario` hot-switching, user-lock /
//! downgrade HITL guards, `/scenario` slash command, and HUD short badges.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use clap::Parser;
use qioqio_cli::commands::{Cli, Commands};
use qioqio_cli::interactive::controller::{
    ControllerConfig, ControllerSpawnOptions, InteractiveSessionController,
};
use qioqio_cli::interactive::slash::{SlashCommand, parse_slash_command};
use qioqio_cli::policy::format_harness_hud_tag;
use qioqio_cli::ui_core::{
    ApprovalDecision, NoticeLevel, SemanticBlock, TurnPhase, UiAction, UiController, UiEvent,
    UiViewSnapshot, WorkMode,
};
use qioqio_cli::ui_iocraft::hud::render_hud_bar;
use qioqio_cli::ui_iocraft::theme::render_element_to_plain;
use qioqio_profiles::{CliOverrides, ProfileConfig, UserAuxConfig};
use serde_json::json;
use tokio::sync::mpsc;

const TIMEOUT: Duration = Duration::from_secs(30);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_scenario_switch_{prefix}_{}_{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn load_scenario_profile(name: &str) -> ProfileConfig {
    let profiles_dir = qioqio_cli::wiring::resolve_profiles_dir(None);
    let overlays = [PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/overlay_local_dev.toml")];
    qioqio_cli::wiring::load_effective_profile(
        &profiles_dir,
        None,
        Some(name),
        &overlays,
        Some(&CliOverrides::default()),
    )
    .expect("load scenario profile")
}

fn write_mock(dir: &Path, name: &str, body: serde_json::Value) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, serde_json::to_string_pretty(&body).unwrap()).unwrap();
    p
}

async fn drain_until_idle(rx: &mut mpsc::UnboundedReceiver<UiEvent>) -> Vec<UiEvent> {
    let mut out = Vec::new();
    let mut active = false;
    loop {
        let ev = tokio::time::timeout(TIMEOUT, rx.recv())
            .await
            .expect("timed out waiting for turn idle")
            .expect("ui event channel closed");
        let is_idle = matches!(&ev, UiEvent::TurnPhase(TurnPhase::Idle));
        active |= matches!(&ev, UiEvent::TurnPhase(p) if !matches!(p, TurnPhase::Idle));
        out.push(ev);
        if active && is_idle {
            break;
        }
    }
    out
}

#[test]
fn default_cli_launches_minimal_profile_with_lightweight_modules_and_restricted_mask() {
    let cli = Cli::try_parse_from(["qioqio-harness"]).expect("parse bare cli");
    assert!(cli.command.is_none());
    assert_eq!(cli.chat.profile, "minimal");

    let run_cli = Cli::try_parse_from(["qioqio-harness", "run", "--prompt", "hi"]).unwrap();
    let Some(Commands::Run(run_args)) = run_cli.command else {
        panic!("expected run");
    };
    assert_eq!(run_args.profile, "minimal");

    let prof = load_scenario_profile("minimal");
    assert_eq!(prof.scenario.id, "minimal");
    let enabled = prof.plugins.effective_enabled();
    for expected in [
        "m02_progressive_skills",
        "m05_context_hygiene",
        "m06_sandbox_isolation",
        "m10_safety_guard",
        "m13_output_compressor",
    ] {
        assert!(enabled.iter().any(|e| e == expected), "missing {expected} in {enabled:?}");
    }
    for heavy in [
        "m04_state_blackboard",
        "m07_deterministic_verifier",
        "m11_multi_agent_orchestrator",
    ] {
        assert!(!enabled.iter().any(|e| e == heavy), "minimal must not enable {heavy}");
    }
    let visible = prof
        .roles
        .get("worker")
        .and_then(|r| r.visible_tools.as_ref())
        .expect("minimal worker visible_tools");
    assert!(visible.iter().any(|t| t == "harness_status"));
    assert!(visible.iter().any(|t| t == "switch_scenario"));
    assert!(!visible.iter().any(|t| t == "spawn_subagent"));
    assert!(!visible.iter().any(|t| t == "mux_session"));
}

#[test]
fn hud_displays_compact_scenario_short_tags_and_omits_tag_for_minimal() {
    let make = |scenario: &str, mode: WorkMode| {
        let snap = UiViewSnapshot {
            scenario_id: scenario.to_owned(),
            work_mode: mode,
            model_id: "claude-sonnet-4".to_owned(),
            context_usage_pct: Some(18.0),
            ..UiViewSnapshot::default()
        };
        let mut el = render_hud_bar(&snap, 110);
        render_element_to_plain(&mut el, 110)
    };

    let minimal = make("minimal", WorkMode::Act);
    assert!(minimal.contains("⏵ act"), "{minimal}");
    assert!(!minimal.contains("[dev]") && !minimal.contains("[minimal]"), "{minimal}");

    assert!(make("software-dev", WorkMode::Act).contains("⏵ act [dev]"));
    assert!(make("code-audit", WorkMode::Act).contains("⏵ act [audit]"));
    assert!(make("pentest-ctf", WorkMode::Act).contains("⏵ act [ctf]"));
    assert!(make("general-collab-proposal", WorkMode::Plan).contains("⏸ plan [collab]"));

    assert_eq!(
        parse_slash_command("/scenario code-audit").unwrap(),
        Some(SlashCommand::Scenario(Some("code-audit".to_owned())))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn llm_switch_scenario_hot_updates_modules_mask_hud_with_zero_prefix_reset() {
    let ws = TempDir::new("hot_switch");
    let mock = write_mock(
        ws.path(),
        "switch_to_dev.json",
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
                            {
                                "call_id": "sc-1",
                                "name": "switch_scenario",
                                "arguments": {
                                    "scenario": "software-dev",
                                    "reason": "user requested bugfix"
                                }
                            }
                        ],
                        "usage": {"input_tokens": 120, "output_tokens": 20, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Switched to software-dev and ready to patch.",
                        "tool_calls": [],
                        "usage": {"input_tokens": 200, "output_tokens": 16, "cached_tokens": 100, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn_with_options(
        ControllerConfig {
            profile: load_scenario_profile("minimal"),
            workdir: ws.path().to_path_buf(),
            session_dir: Some(ws.path().join("sess")),
            resume: None,
            initial_prompt: None,
            mock_script: Some(mock),
            run_stop_without_writes: false,
            locale: qioqio_cli::i18n::Locale::EnUs,
            qioqio_home: Some(ws.path().join("home")),
        },
        ControllerSpawnOptions {
            user_aux: Some(UserAuxConfig::default()),
            explicit_profile: false,
            ..ControllerSpawnOptions::default()
        },
    )
    .await
    .expect("spawn minimal session");

    let initial_tel = ctrl.collect_telemetry().await;
    assert_eq!(initial_tel.modules.scenario, "minimal");
    let initial_hud = format_harness_hud_tag(&initial_tel);
    assert!(initial_hud.contains("scenario=\"minimal\""), "{initial_hud}");
    assert!(initial_hud.contains("available_scenarios=\"software-dev,code-audit,pentest-ctf,general-collab-proposal\""), "{initial_hud}");

    let mut ui = UiController::spawn(ctrl.clone(), event_rx, hitl_rx)
        .await
        .expect("spawn ui controller");

    ui.action_tx
        .send(UiAction::SubmitInput {
            raw_text: "fix the auth bug in src/lib.rs".to_owned(),
        })
        .unwrap();
    let events = drain_until_idle(&mut ui.event_rx).await;

    // 1) Compact single-line scenario switch notice surfaced in conversation flow.
    let saw_notice = events.iter().any(|ev| {
        matches!(
            ev,
            UiEvent::CommitBlock(SemanticBlock::SystemNoticeBlock {
                level: NoticeLevel::Info,
                message,
            }) if message.contains("⚡ Scenario → software-dev")
                && message.contains("user requested bugfix")
        )
    });
    assert!(saw_notice, "expected ⚡ Scenario notice in events: {events:?}");

    // 2) Telemetry modules, visible tool mask, and HUD snapshot hot-updated.
    let after_tel = ctrl.collect_telemetry().await;
    assert_eq!(after_tel.modules.scenario, "software-dev");
    assert!(after_tel.modules.active_short_ids.iter().any(|m| m == "m07"));
    assert!(after_tel.tools_and_mcp.visible_tool_count > initial_tel.tools_and_mcp.visible_tool_count);
    assert_eq!(ui.snapshot_rx.borrow().scenario_id, "software-dev");

    // 3) Zero PrefixStabilityGuard resets (epoch stays 0 across both LLM calls in the turn).
    assert!(after_tel.context.prefix_cache_stable);
    assert!(
        after_tel.context.prefix_guard_epochs.iter().all(|&e| e == 0),
        "prefix guard epochs must remain 0: {:?}",
        after_tel.context.prefix_guard_epochs
    );

    let _ = ui.action_tx.send(UiAction::Quit);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn user_locked_or_downgrade_scenario_switch_requires_hitl_approval() {
    // 1) Starting with explicit `--profile pentest-ctf` locks scenario AND switching to
    //    `minimal` is a security downgrade -> MUST prompt HITL approval; denying blocks mutation.
    let ws = TempDir::new("locked_downgrade");
    let mock = write_mock(
        ws.path(),
        "downgrade.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "planner",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            {
                                "call_id": "sc-down",
                                "name": "switch_scenario",
                                "arguments": {
                                    "scenario": "minimal",
                                    "reason": "relax sandbox"
                                }
                            }
                        ],
                        "usage": {"input_tokens": 100, "output_tokens": 18, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "planner",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Understood, staying in pentest-ctf.",
                        "tool_calls": [],
                        "usage": {"input_tokens": 150, "output_tokens": 12, "cached_tokens": 80, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn_with_options(
        ControllerConfig {
            profile: load_scenario_profile("pentest-ctf"),
            workdir: ws.path().to_path_buf(),
            session_dir: Some(ws.path().join("sess")),
            resume: None,
            initial_prompt: None,
            mock_script: Some(mock),
            run_stop_without_writes: false,
            locale: qioqio_cli::i18n::Locale::EnUs,
            qioqio_home: Some(ws.path().join("home")),
        },
        ControllerSpawnOptions {
            user_aux: Some(UserAuxConfig::default()),
            explicit_profile: true,
            ..ControllerSpawnOptions::default()
        },
    )
    .await
    .expect("spawn pentest-ctf session");

    let mut ui = UiController::spawn(ctrl.clone(), event_rx, hitl_rx)
        .await
        .expect("spawn ui controller");

    ui.action_tx
        .send(UiAction::SubmitInput {
            raw_text: "just chat".to_owned(),
        })
        .unwrap();

    let mut saw_approval = false;
    loop {
        let ev = tokio::time::timeout(TIMEOUT, ui.event_rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        match ev {
            UiEvent::ApprovalRequested(prompt) => {
                assert_eq!(prompt.tool_name, "switch_scenario");
                assert!(prompt.target.contains("pentest-ctf -> minimal"), "{prompt:?}");
                saw_approval = true;
                ui.action_tx
                    .send(UiAction::ResolveApproval {
                        id: prompt.id,
                        decision: ApprovalDecision::Deny,
                    })
                    .unwrap();
            }
            UiEvent::TurnPhase(TurnPhase::Idle) if saw_approval => break,
            _ => {}
        }
    }
    assert!(saw_approval, "downgrade / user-locked switch must trigger HITL approval");
    let tel = ctrl.collect_telemetry().await;
    assert_eq!(tel.modules.scenario, "pentest-ctf", "denied switch must not mutate scenario");

    let _ = ui.action_tx.send(UiAction::Quit);
}
