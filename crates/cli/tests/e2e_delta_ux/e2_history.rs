use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_core::{EventPayload, FinishReason, TokenUsage};

use qioqio_cli::i18n::{Locale, TextKey, tr};
use qioqio_cli::interactive::controller::InteractiveSessionController;
use qioqio_cli::interactive::memory_history::{HistoryFtsIndex, sanitize_fts5_query};
use qioqio_cli::interactive::palette::PaletteMode;
use qioqio_cli::interactive::plain::{PlainInputDriver, run_plain_with_driver};
use qioqio_cli::interactive::slash::{
    SlashCommand, SlashOutcome, execute_slash_command, parse_slash_command_localized,
};
use qioqio_cli::interactive::tui::{TuiAction, handle_key_event};
use qioqio_cli::interactive::tui_palette::execute_composer_submission;

use crate::common::{
    MockScriptBuilder, TestDir, read_events_jsonl, read_head_file, walk_lineage,
};
use crate::helpers::{
    ScriptedPlainReader, controller_cfg, drain_tui_events, load_local_dev_profile,
    new_isolated_tui_state, render_tui, run_async, seed_session_events, type_str,
};

#[test]
fn t1_e2_fts_index_created_in_qioqio_home() {
    run_async(async {
        let dir = TestDir::new("e2_fts_home");
        let prior = dir.qioqio_home().join("sessions/prior_s1");
        seed_session_events(
            &prior,
            vec![
                EventPayload::UserInput {
                    content: "Index bootstrap token alpha".to_owned(),
                    metadata: BTreeMap::new(),
                },
                EventPayload::ModelResponse {
                    model: "mock-model".to_owned(),
                    content: "Indexed ok".to_owned(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                },
            ],
        )
        .await;

        let profile = load_local_dev_profile("software-dev");
        let (ctrl, _, _) = InteractiveSessionController::spawn(controller_cfg(
            &dir,
            dir.child("sess_cur"),
            profile,
            None,
            Locale::EnUs,
        ))
        .await
        .expect("spawn controller");

        let SlashOutcome::OpenHistorySearch { hits, .. } =
            execute_slash_command(SlashCommand::History(None), &ctrl)
                .await
                .expect("/history")
        else {
            panic!("expected OpenHistorySearch");
        };
        assert_eq!(hits.len(), 1);
        assert!(dir.qioqio_home().join("history_fts.sqlite").is_file());
        ctrl.shutdown().await.expect("shutdown");
    });
}

#[test]
fn t1_e2_en_keyword_hit_and_session_switch() {
    run_async(async {
        let dir = TestDir::new("e2_en_hit_switch");
        let s_oauth = dir.qioqio_home().join("sessions/sess_oauth");
        let s_build = dir.qioqio_home().join("sessions/sess_build");
        seed_session_events(
            &s_oauth,
            vec![
                EventPayload::UserInput {
                    content: "Debug oauth_pkce_callback verifier exchange".to_owned(),
                    metadata: BTreeMap::new(),
                },
                EventPayload::ModelResponse {
                    model: "mock-model".to_owned(),
                    content: "Fixed oauth_pkce_callback state check".to_owned(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                },
            ],
        )
        .await;
        seed_session_events(
            &s_build,
            vec![EventPayload::UserInput {
                content: "unrelated_build workspace cargo check".to_owned(),
                metadata: BTreeMap::new(),
            }],
        )
        .await;

        let profile = load_local_dev_profile("software-dev");
        let (ctrl, _, _) = InteractiveSessionController::spawn(controller_cfg(
            &dir,
            dir.child("sess_cur"),
            profile,
            None,
            Locale::EnUs,
        ))
        .await
        .expect("spawn controller");

        let SlashOutcome::OpenHistorySearch { hits, .. } =
            execute_slash_command(SlashCommand::History(Some("oauth_pkce".to_owned())), &ctrl)
                .await
                .expect("/history oauth_pkce")
        else {
            panic!("expected OpenHistorySearch");
        };
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "sess_oauth");

        let resume_arg = hits[0].session_dir.display().to_string();
        let SlashOutcome::HistorySynced { entries, metrics, .. } =
            execute_slash_command(SlashCommand::Resume(Some(resume_arg)), &ctrl)
                .await
                .expect("resume matched session")
        else {
            panic!("expected HistorySynced");
        };
        assert_eq!(metrics.step_count, 1);
        assert!(entries.iter().any(|e| e.content.contains("oauth_pkce_callback")));
        assert_eq!(ctrl.metrics_snapshot().step_count, 1);

        ctrl.shutdown().await.expect("shutdown");
    });
}

#[test]
fn t1_e2_cjk_keyword_hit() {
    run_async(async {
        let dir = TestDir::new("e2_cjk_hit");
        let s_cjk = dir.qioqio_home().join("sessions/sess_cjk_gw");
        let s_other = dir.qioqio_home().join("sessions/sess_other");
        seed_session_events(
            &s_cjk,
            vec![EventPayload::UserInput {
                content: "重构鉴权网关与令牌轮换".to_owned(),
                metadata: BTreeMap::new(),
            }],
        )
        .await;
        seed_session_events(
            &s_other,
            vec![EventPayload::UserInput {
                content: "CSS grid alignment fix".to_owned(),
                metadata: BTreeMap::new(),
            }],
        )
        .await;

        let profile = load_local_dev_profile("software-dev");
        let (ctrl, _, _) = InteractiveSessionController::spawn(controller_cfg(
            &dir,
            dir.child("sess_cur"),
            profile,
            None,
            Locale::ZhCn,
        ))
        .await
        .expect("spawn controller");

        let SlashOutcome::OpenHistorySearch { hits, .. } =
            execute_slash_command(SlashCommand::History(Some("鉴权网关".to_owned())), &ctrl)
                .await
                .expect("/history cjk")
        else {
            panic!("expected OpenHistorySearch");
        };
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "sess_cjk_gw");
        ctrl.shutdown().await.expect("shutdown");
    });
}

#[test]
fn t1_e2_tui_palette_history_search_and_enter() {
    run_async(async {
        let dir = TestDir::new("e2_tui_palette");
        let alpha_dir = dir.qioqio_home().join("sessions/hist_alpha");
        let beta_dir = dir.qioqio_home().join("sessions/hist_beta");
        seed_session_events(
            &alpha_dir,
            vec![
                EventPayload::UserInput {
                    content: "Alpha FTS5 search investigation".to_owned(),
                    metadata: BTreeMap::new(),
                },
                EventPayload::ModelResponse {
                    model: "mock-model".to_owned(),
                    content: "Alpha analysis complete".to_owned(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                },
            ],
        )
        .await;
        seed_session_events(
            &beta_dir,
            vec![EventPayload::UserInput {
                content: "Beta unrelated task".to_owned(),
                metadata: BTreeMap::new(),
            }],
        )
        .await;

        let mut state = new_isolated_tui_state(&dir, Locale::EnUs);
        assert_eq!(
            execute_composer_submission(&mut state, "/history".to_owned()),
            TuiAction::Redraw
        );
        assert_eq!(state.active_palette_mode(), Some(PaletteMode::HistorySearch));

        let screen = render_tui(&mut state, 120, 32);
        assert!(screen.contains("Alpha FTS5"), "palette missing hit:\n{screen}");

        type_str(&mut state, "Alpha");
        let items = state.palette.as_ref().expect("palette open").filtered_items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "history:hist_alpha");

        let TuiAction::SubmitInput(resume_cmd) =
            handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected SubmitInput(/resume ...)");
        };
        let parsed = parse_slash_command_localized(&resume_cmd, Locale::EnUs)
            .expect("parse")
            .expect("some");
        assert!(matches!(parsed, SlashCommand::Resume(Some(_))));

        let profile = load_local_dev_profile("software-dev");
        let (ctrl, mut rx, _) = InteractiveSessionController::spawn(controller_cfg(
            &dir,
            dir.child("sess_cur"),
            profile,
            None,
            Locale::EnUs,
        ))
        .await
        .expect("spawn controller");

        let outcome = execute_slash_command(parsed, &ctrl)
            .await
            .expect("execute /resume");
        if let SlashOutcome::HistorySynced {
            notice, entries, metrics,
        } = outcome
        {
            state.replace_history(entries);
            state.metrics = metrics;
            state.push_system_notice(notice);
        } else {
            panic!("expected HistorySynced");
        }
        drain_tui_events(&mut state, &mut rx);
        let after_screen = render_tui(&mut state, 120, 32);
        assert!(
            after_screen.contains("Alpha analysis complete"),
            "transcript not updated:\n{after_screen}"
        );
        ctrl.shutdown().await.expect("shutdown");
    });
}

#[test]
fn t1_e2_plain_history_select_and_continue() {
    run_async(async {
        let dir = TestDir::new("e2_plain_continue");
        let target_dir = dir.qioqio_home().join("sessions/hist_plain_target");
        seed_session_events(
            &target_dir,
            vec![
                EventPayload::UserInput {
                    content: "Plain FTS5 target session".to_owned(),
                    metadata: BTreeMap::new(),
                },
                EventPayload::ModelResponse {
                    model: "mock-model".to_owned(),
                    content: "Initial target response".to_owned(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                },
            ],
        )
        .await;

        let mock = MockScriptBuilder::new()
            .push_text("worker", "Continued after history resume")
            .write_to(&dir, "mock.json");
        let profile = load_local_dev_profile("software-dev");
        let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn(controller_cfg(
            &dir,
            dir.child("cur_sess"),
            profile,
            Some(mock),
            Locale::EnUs,
        ))
        .await
        .expect("spawn controller");

        let (reader, prompts, _) = ScriptedPlainReader::new(vec![
            Ok("/history Plain".to_owned()),
            Ok("1".to_owned()),
            Ok("follow up prompt".to_owned()),
            Ok("/quit".to_owned()),
        ]);
        let driver = PlainInputDriver::from_reader(Box::new(reader));
        run_plain_with_driver(ctrl.clone(), event_rx, hitl_rx, driver, None, false)
            .await
            .expect("run_plain_with_driver");

        assert!(
            prompts
                .lock()
                .expect("lock")
                .iter()
                .any(|p| p.contains("Select session # or ID"))
        );
        assert_eq!(ctrl.metrics_snapshot().step_count, 2);

        // Verify follow-up events persisted to target_dir/events.jsonl on disk
        let target_log = target_dir.join("events.jsonl");
        let events = read_events_jsonl(&target_log);
        let head = read_head_file(&target_log).expect("target head sidecar");
        let lineage = walk_lineage(&events, &head);
        assert!(
            lineage.iter().any(|e| {
                e.pointer("/payload/content").and_then(serde_json::Value::as_str)
                    == Some("Plain FTS5 target session")
            }) && lineage.iter().any(|e| {
                e.pointer("/payload/content").and_then(serde_json::Value::as_str)
                    == Some("Continued after history resume")
            }),
            "target session lineage must span prior + follow-up turns"
        );
    });
}

#[test]
fn t2_e2_empty_and_whitespace_history_query() {
    run_async(async {
        let dir = TestDir::new("e2_empty_query");
        seed_session_events(
            &dir.qioqio_home().join("sessions/s1"),
            vec![EventPayload::UserInput {
                content: "Recent session one".to_owned(),
                metadata: BTreeMap::new(),
            }],
        )
        .await;
        seed_session_events(
            &dir.qioqio_home().join("sessions/s2"),
            vec![EventPayload::UserInput {
                content: "Recent session two".to_owned(),
                metadata: BTreeMap::new(),
            }],
        )
        .await;

        let profile = load_local_dev_profile("software-dev");
        let (ctrl, _, _) = InteractiveSessionController::spawn(controller_cfg(
            &dir,
            dir.child("cur"),
            profile,
            None,
            Locale::EnUs,
        ))
        .await
        .expect("spawn controller");

        for cmd in [
            SlashCommand::History(None),
            SlashCommand::History(Some("   ".to_owned())),
        ] {
            let SlashOutcome::OpenHistorySearch { hits, .. } =
                execute_slash_command(cmd, &ctrl).await.expect("empty query")
            else {
                panic!("expected OpenHistorySearch");
            };
            assert_eq!(hits.len(), 2);
        }
        ctrl.shutdown().await.expect("shutdown");
    });
}

#[test]
fn t2_e2_fts5_special_chars_sanitized() {
    run_async(async {
        let dir = TestDir::new("e2_fts_sanitize");
        let s1 = dir.qioqio_home().join("sessions/s1");
        seed_session_events(
            &s1,
            vec![EventPayload::UserInput {
                content: "auth token verification".to_owned(),
                metadata: BTreeMap::new(),
            }],
        )
        .await;

        let idx = HistoryFtsIndex::open(&dir.qioqio_home().join("history_fts.sqlite")).expect("open");
        idx.index_session_dirs(&[dir.qioqio_home().join("sessions")])
            .expect("index");

        for nasty in [
            "\"auth* OR (NEAR/2 \\\"token\\\")\"",
            "***\"\"()",
            "(a OR b) AND NOT c:^1",
            "-+{}[]/\\ NEAR",
            "AND OR NOT",
        ] {
            assert!(idx.search(nasty, 10).is_ok(), "nasty query failed: {nasty}");
        }
        assert_eq!(sanitize_fts5_query("***\"\"()"), None);
    });
}

#[test]
fn t2_e2_no_match_query_returns_empty_gracefully() {
    run_async(async {
        let dir = TestDir::new("e2_no_match");
        seed_session_events(
            &dir.qioqio_home().join("sessions/s1"),
            vec![EventPayload::UserInput {
                content: "Regular workspace task".to_owned(),
                metadata: BTreeMap::new(),
            }],
        )
        .await;

        for locale in [Locale::EnUs, Locale::ZhCn] {
            let profile = load_local_dev_profile("software-dev");
            let (ctrl, _, _) = InteractiveSessionController::spawn(controller_cfg(
                &dir,
                dir.child("cur"),
                profile,
                None,
                locale,
            ))
            .await
            .expect("spawn controller");

            let SlashOutcome::Output(out) = execute_slash_command(
                SlashCommand::History(Some("zzz_nonexistent_token_999".to_owned())),
                &ctrl,
            )
            .await
            .expect("no-match /history")
            else {
                panic!("expected SlashOutcome::Output for empty results");
            };
            assert_eq!(out, tr(locale, TextKey::HistoryEmptyFtsNotice));
            ctrl.shutdown().await.expect("shutdown");
        }
    });
}

#[test]
fn t2_e2_corrupt_or_missing_session_dir_handled() {
    run_async(async {
        let dir = TestDir::new("e2_corrupt_dir");
        let sessions_root = dir.qioqio_home().join("sessions");

        let valid_dir = sessions_root.join("valid_sess");
        seed_session_events(
            &valid_dir,
            vec![EventPayload::UserInput {
                content: "Valid session keyword phoenix".to_owned(),
                metadata: BTreeMap::new(),
            }],
        )
        .await;

        // Corrupt JSON + non-UTF8 bytes appended to a second session
        let corrupt_dir = sessions_root.join("corrupt_sess");
        seed_session_events(
            &corrupt_dir,
            vec![EventPayload::UserInput {
                content: "Partial valid line".to_owned(),
                metadata: BTreeMap::new(),
            }],
        )
        .await;
        {
            let mut f = fs::OpenOptions::new()
                .append(true)
                .open(corrupt_dir.join("events.jsonl"))
                .expect("open corrupt log");
            writeln!(f, "{{not_json").expect("write corrupt");
            f.write_all(b"\xff\xfe\xfd\n").expect("write non-utf8");
        }

        // Empty session dir without events.jsonl + nonexistent root
        fs::create_dir_all(sessions_root.join("missing_events_dir")).expect("mkdir");
        let missing_root = dir.child("does_not_exist");

        let idx = HistoryFtsIndex::open(&dir.qioqio_home().join("history_fts.sqlite")).expect("open");
        let indexed = idx
            .index_session_dirs(&[sessions_root, missing_root])
            .expect("index skips missing/corrupt cleanly");
        assert_eq!(indexed, 2);

        let hits = idx.search("phoenix", 10).expect("search valid");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "valid_sess");
    });
}

#[test]
fn t2_e2_palette_esc_cancels_without_switching() {
    run_async(async {
        let dir = TestDir::new("e2_esc_cancel");
        seed_session_events(
            &dir.qioqio_home().join("sessions/s1"),
            vec![EventPayload::UserInput {
                content: "Cancel target session".to_owned(),
                metadata: BTreeMap::new(),
            }],
        )
        .await;

        let mut state = new_isolated_tui_state(&dir, Locale::EnUs);
        let original_dir = state.session_dir.clone();
        execute_composer_submission(&mut state, "/history".to_owned());
        assert_eq!(state.active_palette_mode(), Some(PaletteMode::HistorySearch));

        let act = handle_key_event(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(act, TuiAction::Redraw);
        assert!(state.palette.is_none());
        assert_eq!(state.session_dir, original_dir);
    });
}

#[test]
fn t4_s4_cross_session_fts5_en_cjk_continuity() {
    run_async(async {
        let dir = TestDir::new("s4_continuity");
        let sessions_dir = dir.qioqio_home().join("sessions");

        let s_en = sessions_dir.join("s_en_auth");
        seed_session_events(
            &s_en,
            vec![
                EventPayload::UserInput {
                    content: "Refactor OAuth PKCE callback handler".to_owned(),
                    metadata: BTreeMap::new(),
                },
                EventPayload::ModelResponse {
                    model: "mock-model".to_owned(),
                    content: "OAuth PKCE refactor done".to_owned(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                },
            ],
        )
        .await;

        let s_cjk = sessions_dir.join("s_cjk_audit");
        seed_session_events(
            &s_cjk,
            vec![
                EventPayload::UserInput {
                    content: "执行智能合约安全审计与重入漏洞核查".to_owned(),
                    metadata: BTreeMap::new(),
                },
                EventPayload::ModelResponse {
                    model: "mock-model".to_owned(),
                    content: "已记录合约安全审计基线".to_owned(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                },
            ],
        )
        .await;

        let s_mix = sessions_dir.join("s_mix_release");
        seed_session_events(
            &s_mix,
            vec![EventPayload::UserInput {
                content: "v0.5.0 release checklist 发布前检查".to_owned(),
                metadata: BTreeMap::new(),
            }],
        )
        .await;

        let mock = MockScriptBuilder::new()
            .push_text("worker", "继续核查：重入锁验证完成")
            .write_to(&dir, "mock.json");
        let profile = load_local_dev_profile("software-dev");
        let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn(controller_cfg(
            &dir,
            dir.child("s_active"),
            profile,
            Some(mock),
            Locale::ZhCn,
        ))
        .await
        .expect("spawn controller");

        // Verify EN search finds only s_en_auth before interactive CJK switch
        let SlashOutcome::OpenHistorySearch { hits: en_hits, .. } =
            execute_slash_command(SlashCommand::History(Some("OAuth PKCE".to_owned())), &ctrl)
                .await
                .expect("en query")
        else {
            panic!("expected OpenHistorySearch");
        };
        assert_eq!(en_hits.len(), 1);
        assert_eq!(en_hits[0].session_id, "s_en_auth");

        // Now via Plain REPL: search CJK "合约安全审计", pick #1, and continue conversation
        let (reader, _, _) = ScriptedPlainReader::new(vec![
            Ok("/history 合约安全审计".to_owned()),
            Ok("1".to_owned()),
            Ok("请继续检查重入锁".to_owned()),
            Ok("/quit".to_owned()),
        ]);
        let driver = PlainInputDriver::from_reader(Box::new(reader));
        run_plain_with_driver(ctrl.clone(), event_rx, hitl_rx, driver, None, false)
            .await
            .expect("run_plain_with_driver");

        assert!(dir.qioqio_home().join("history_fts.sqlite").is_file());
        assert_eq!(ctrl.metrics_snapshot().step_count, 2);

        let cjk_log = s_cjk.join("events.jsonl");
        let events = read_events_jsonl(&cjk_log);
        let head = read_head_file(&cjk_log).expect("cjk head");
        let lineage = walk_lineage(&events, &head);
        assert!(lineage.iter().any(|e| {
            e.pointer("/payload/content").and_then(serde_json::Value::as_str)
                == Some("已记录合约安全审计基线")
        }));
        assert!(lineage.iter().any(|e| {
            e.pointer("/payload/content").and_then(serde_json::Value::as_str)
                == Some("继续核查：重入锁验证完成")
        }));
    });
}
