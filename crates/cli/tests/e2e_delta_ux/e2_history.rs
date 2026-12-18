use std::collections::BTreeMap;

use qioqio_core::{EventPayload, FinishReason, TokenUsage};

use qioqio_cli::i18n::{Locale, TextKey, tr};
use qioqio_cli::interactive::controller::InteractiveSessionController;
use qioqio_cli::interactive::memory_history::{HistoryFtsIndex, sanitize_fts5_query};
use qioqio_cli::interactive::plain::{PlainInputDriver, run_plain_with_driver};
use qioqio_cli::interactive::slash::{
    SlashCommand, SlashOutcome, execute_slash_command,
};

use crate::common::{
    MockScriptBuilder, TestDir, read_events_jsonl, read_head_file, walk_lineage,
};
use crate::helpers::{
    ScriptedPlainReader, controller_cfg, load_local_dev_profile,
    run_async, seed_session_events, };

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
                    reasoning_content: None,
                    opaque_state: None,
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
                    reasoning_content: None,
                    opaque_state: None,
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
                    reasoning_content: None,
                    opaque_state: None,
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

