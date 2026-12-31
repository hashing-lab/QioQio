//! v0.7.1 · Interactive side of the adaptive output ceiling:
//! `/settings set model.max_tokens` (🟢 Live, `0`/`auto` = adaptive) and
//! `/compact [target_tokens]` (one-shot compaction target). The transport half is covered
//! by `crates/llm/tests/future_model_ceiling_tests.rs`.

use std::fs;
use std::path::PathBuf;

use qioqio_core::EventPayload;
use qioqio_profiles::{ProfileConfig, ProfileLoader, ProfileSource, UserAuxConfig};
use serde_json::json;

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::controller::{ControllerConfig, InteractiveSessionController};
use crate::interactive::settings::{
    KvCacheImpact, apply_changes_to_candidate, build_setting_change, current_setting_value,
    persist_changes_to_scope, toggle_setting_change,
};
use crate::interactive::settings_nl::parse_nl_settings_instruction;
use crate::interactive::settings_catalog::{catalog_meta, resolve_setting_key};
use crate::interactive::slash::{SlashCommand, SlashOutcome, execute_slash_command, parse_slash_command};
use crate::interactive::tests::{
    TempDirGuard, collect_until_idle, load_local_test_profile, write_mock_script,
};

fn profiles() -> (ProfileConfig, UserAuxConfig) {
    (
        load_local_test_profile(&[]),
        UserAuxConfig::default(),
    )
}

#[test]
fn model_max_tokens_is_a_live_setting_that_accepts_auto() {
    let (profile, aux) = profiles();
    // Auto is the shipped default: no 8192 shackle anywhere in the stack.
    assert_eq!(profile.model.max_tokens, None);
    assert_eq!(
        current_setting_value("model.max_tokens", &profile, &aux, Locale::EnUs),
        "auto"
    );
    let meta = catalog_meta("model.max_tokens").expect("catalog entry");
    assert_eq!(meta.kv_impact, KvCacheImpact::Live);
    assert_eq!(resolve_setting_key("max_output_tokens"), Some("model.max_tokens"));
    assert!(!meta.desc(Locale::ZhCn).is_empty() && !meta.desc(Locale::EnUs).is_empty());

    let change = |raw: &str, profile: &ProfileConfig| {
        build_setting_change(
            "model.max_tokens",
            raw,
            profile,
            &UserAuxConfig::default(),
            crate::interactive::settings::SettingScope::Session,
            Locale::EnUs,
        )
    };
    let pinned = change("12000", &profile).expect("positive integer");
    assert_eq!(pinned.new_value, "12000");
    assert_eq!(pinned.old_value, "auto");
    assert_eq!(pinned.kv_impact, KvCacheImpact::Live);
    for auto in ["0", "auto", "AUTO", "自动"] {
        assert_eq!(change(auto, &profile).expect("auto").new_value, "auto", "{auto}");
    }
    for bad in ["-1", "abc", "", "8k", "4294967296"] {
        assert!(change(bad, &profile).is_err(), "{bad} must be rejected");
    }

    // Apply: pin, then release. Both are Live: the KV-cache prefix is never reset.
    let (mut candidate, mut aux, mut locale) = (profile.clone(), aux.clone(), Locale::EnUs);
    let applied = apply_changes_to_candidate(
        &[pinned],
        &mut candidate,
        &mut aux,
        &mut locale,
    )
    .expect("apply");
    assert_eq!(candidate.model.max_tokens, Some(12000));
    assert!(!applied.reset_prefix, "🟢 Live must not reset the prefix");
    assert_eq!(
        current_setting_value("model.max_tokens", &candidate, &aux, Locale::EnUs),
        "12000"
    );
    let release = change("0", &candidate).expect("auto");
    assert_eq!(release.old_value, "12000");
    apply_changes_to_candidate(&[release], &mut candidate, &mut aux, &mut locale)
        .expect("release");
    assert_eq!(candidate.model.max_tokens, None, "auto clears the cap");
    // A hand-edited `0` in a profile reads as auto as well.
    candidate.model.max_tokens = Some(0);
    assert_eq!(
        current_setting_value("model.max_tokens", &candidate, &aux, Locale::EnUs),
        "auto"
    );

    // Console toggle: auto -> a neutral manual cap -> auto.
    let (mut toggled, toggled_aux, toggle_locale) = (profile, aux, Locale::EnUs);
    let on = toggle_setting_change(
        "model.max_tokens",
        &toggled,
        &toggled_aux,
        crate::interactive::settings::SettingScope::Session,
        toggle_locale,
    )
    .expect("toggle on");
    assert_eq!((on.old_value.as_str(), on.new_value.as_str()), ("auto", "32768"));
    toggled.model.max_tokens = Some(12000);
    let off = toggle_setting_change(
        "model.max_tokens",
        &toggled,
        &toggled_aux,
        crate::interactive::settings::SettingScope::Session,
        toggle_locale,
    )
    .expect("toggle off");
    assert_eq!((off.old_value.as_str(), off.new_value.as_str()), ("12000", "auto"));
}

#[test]
fn model_max_tokens_persists_as_unset_for_auto_and_the_loader_reads_it_back() {
    let ws = TempDirGuard::new("ceiling_persist");
    let qhome = ws.path().join(".qioqio");
    fs::create_dir_all(&qhome).expect("home");
    let (mut profile, aux) = profiles();
    let (mut aux, mut locale) = (aux, Locale::EnUs);

    let pin = build_setting_change(
        "model.max_tokens",
        "12000",
        &profile,
        &aux,
        crate::interactive::settings::SettingScope::User,
        locale,
    )
    .expect("pin");
    apply_changes_to_candidate(std::slice::from_ref(&pin), &mut profile, &mut aux, &mut locale)
        .expect("apply pin");
    persist_changes_to_scope(&[pin], &profile, &aux, locale, &qhome, ws.path(), true)
        .expect("persist pin");
    let text = fs::read_to_string(qhome.join("config.toml")).expect("config.toml");
    assert!(text.contains("max_tokens = 12000"), "{text}");

    // `auto` is written as the loader's `$unset` sentinel so no layer keeps a pinned cap.
    let release = build_setting_change(
        "model.max_tokens",
        "auto",
        &profile,
        &aux,
        crate::interactive::settings::SettingScope::User,
        locale,
    )
    .expect("auto");
    apply_changes_to_candidate(std::slice::from_ref(&release), &mut profile, &mut aux, &mut locale)
        .expect("apply auto");
    persist_changes_to_scope(&[release], &profile, &aux, locale, &qhome, ws.path(), true)
        .expect("persist auto");
    let text = fs::read_to_string(qhome.join("config.toml")).expect("config.toml");
    assert!(text.contains("max_tokens = \"$unset\""), "{text}");

    // The 5-layer loader turns that sentinel back into `None`.
    let loaded = ProfileLoader::load(
        Some(&ProfileSource::file(qhome.join("config.toml"))),
        None,
        None,
        None,
    )
    .expect("load");
    assert_eq!(loaded.model.max_tokens, None);
}

#[test]
fn nl_settings_route_output_cap_phrases_to_model_max_tokens_not_the_budget() {
    let cases = [
        ("set model max_tokens to 8000", "8000"),
        ("set model max tokens to 8000", "8000"),
        ("model.max_tokens = 65536", "65536"),
        ("set max output tokens to 4096", "4096"),
        ("set model.max_tokens to auto", "auto"),
        ("set model.max_tokens to 0", "auto"),
        ("把单次输出上限设为 4096", "4096"),
    ];
    for (text, expected) in cases {
        let diff = parse_nl_settings_instruction(text)
            .unwrap_or_else(|err| panic!("{text}: {err}"));
        assert_eq!(diff.changes.len(), 1, "{text}");
        assert_eq!(diff.changes[0].key, "model.max_tokens", "{text}");
        assert_eq!(diff.changes[0].new_value, expected, "{text}");
    }
    assert!(parse_nl_settings_instruction("set model.max_tokens to -1").is_err());
    assert!(parse_nl_settings_instruction("make model max tokens bigger").is_err());

    // The session-wide token budget keeps its own phrase.
    let budget = parse_nl_settings_instruction("set max_tokens to 5000").expect("budget");
    assert_eq!(budget.changes[0].key, "max_tokens");
    assert_eq!(budget.changes[0].new_value, "5000");
}

#[test]
fn compact_parses_an_optional_positive_target_with_bilingual_usage() {
    assert_eq!(parse_slash_command("/compact"), Ok(Some(SlashCommand::Compact(None))));
    assert_eq!(
        parse_slash_command("/compact 8000"),
        Ok(Some(SlashCommand::Compact(Some(8000))))
    );
    for bad in ["/compact 0", "/compact abc", "/compact -5", "/compact 8000 1"] {
        assert!(parse_slash_command(bad).is_err(), "{bad}");
    }
    for locale in [Locale::EnUs, Locale::ZhCn] {
        let usage = tr(locale, TextKey::CompactUsage);
        assert!(usage.contains("/compact [target_tokens]"), "{usage}");
        assert!(
            crate::interactive::slash::parse_slash_command_localized("/compact x", locale)
                .unwrap_err()
                .contains("/compact [target_tokens]")
        );
        assert!(!tr(locale, TextKey::CmdCompact).is_empty());
    }
}

async fn slash_output(cmd: SlashCommand, ctrl: &InteractiveSessionController) -> String {
    match execute_slash_command(cmd, ctrl).await.expect("slash") {
        SlashOutcome::Output(text) => text,
        other => panic!("expected Output, got {other:?}"),
    }
}

/// The `model.max_tokens` row of a `/settings` listing.
fn setting_line(listing: &str) -> String {
    listing
        .lines()
        .find(|line| line.contains("- model.max_tokens"))
        .unwrap_or_else(|| panic!("no model.max_tokens row:\n{listing}"))
        .to_owned()
}

/// Contents of the `ModelResponse` events in the session log, in order.
async fn model_responses(ctrl: &InteractiveSessionController) -> Vec<String> {
    ctrl.event_log()
        .all_events()
        .await
        .expect("all events")
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::ModelResponse { content, .. } => Some(content),
            _ => None,
        })
        .collect()
}

async fn compact_summary_of(ctrl: &InteractiveSessionController) -> String {
    ctrl.active_history_snapshot()
        .await
        .iter()
        .find(|m| m.content.starts_with("Compaction summary:\n"))
        .map(|m| m.content.clone())
        .expect("compaction summary")
}

/// Digest body of a compaction summary: the bounded part after the pinned-constraints
/// header (the header itself is exempt from the char budget).
fn digest_body(summary: &str) -> String {
    let rest = summary
        .strip_prefix("Compaction summary:\n")
        .expect("summary prefix");
    let (_, after_pinned) = rest
        .split_once("[Pinned Constraints]\n")
        .expect("pinned-constraints header");
    let body = after_pinned
        .split_once("\n\n")
        .map(|(_, body)| body)
        .expect("header is followed by the digest body");
    if let Some(after_mode) = body
        .strip_prefix("[Compaction Mode: ")
        .and_then(|s| s.split_once('\n').map(|(_, tail)| tail))
    {
        after_mode.to_owned()
    } else {
        body.to_owned()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compact_target_overrides_one_run_and_leaves_the_profile_default_alone() {
    let ws = TempDirGuard::new("compact_target");
    let pinned_overlay = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/overlay_compact_pinned.toml");
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/chat_compact_spill.json");
    fs::write(ws.path().join("large_input.txt"), "hello world\n".repeat(100))
        .expect("write large_input");
    let profile = load_local_test_profile(&[pinned_overlay]);
    assert_eq!(
        profile.plugins.config.m05_context_hygiene.compaction_target_tokens,
        1200,
        "profile default the plain /compact must keep using"
    );
    let (ctrl, mut event_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: Some("[PINNED] Keep architecture clean.\nRead large_input.txt".to_owned()),
        mock_script: Some(script),
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: None,
    })
    .await
    .expect("spawn");
    collect_until_idle(&mut event_rx, 10).await;
    ctrl.submit_input("Write summary.txt").await.expect("turn 2");
    collect_until_idle(&mut event_rx, 10).await;
    let epochs = ctrl.prefix_guard_epochs();
    assert!(!epochs.is_empty() && epochs.iter().all(|&e| e == 0));

    // `/compact 1`: M05 bounds the digest body to max(128, target * 4) characters, so a
    // one-token target squeezes it down to the 128-character floor.
    let SlashOutcome::Output(msg) = execute_slash_command(
        SlashCommand::Compact(Some(1)),
        &ctrl,
    )
    .await
    .expect("/compact 1")
    else {
        panic!("expected Output");
    };
    assert!(msg.contains("target_tokens=1, "), "{msg}");
    assert!(msg.contains("pinned constraint(s)"), "{msg}");
    let tight = digest_body(&compact_summary_of(&ctrl).await);
    assert!(
        tight.chars().count() <= 128,
        "one-shot target must bound the summary: {} chars\n{tight}",
        tight.chars().count()
    );
    assert_eq!(ctrl.prefix_guard_epochs(), epochs, "compaction resets no guard");

    // The next turn and a plain `/compact` are back on the profile default.
    ctrl.submit_input("Final post-compact check").await.expect("turn 3");
    collect_until_idle(&mut event_rx, 10).await;
    let SlashOutcome::Output(msg) =
        execute_slash_command(SlashCommand::Compact(None), &ctrl).await.expect("/compact")
    else {
        panic!("expected Output");
    };
    assert!(!msg.contains("target_tokens="), "{msg}");
    let roomy = digest_body(&compact_summary_of(&ctrl).await);
    assert!(
        roomy.chars().count() > 128,
        "profile default must not inherit the one-shot target: {} chars",
        roomy.chars().count()
    );

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_model_max_tokens_hot_updates_a_live_session_without_resetting_the_guard() {
    let ws = TempDirGuard::new("ceiling_live");
    let qhome = ws.path().join(".qioqio");
    fs::create_dir_all(&qhome).expect("home");
    fs::write(qhome.join("config.toml"), "[ui]\nlanguage = \"en-US\"\n").expect("config");
    let usage = json!({"input_tokens": 100, "output_tokens": 15, "cached_tokens": 50, "cache_creation_tokens": 0, "reasoning_tokens": 0});
    let turn = |content: &str| {
        json!({"role": "worker", "action": "response", "response": {
            "model": "mock-model", "content": content, "tool_calls": [], "usage": usage, "finish_reason": "stop"
        }})
    };
    let mock_path = write_mock_script(
        ws.path(),
        "ceiling_mock.json",
        json!({"turns": [turn("Turn 1 ok"), turn("Turn 2 ok"), turn("Turn 3 ok")]}),
    );
    let (ctrl, mut event_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile: load_local_test_profile(&[]),
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock_path),
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(qhome.clone()),
    })
    .await
    .expect("spawn");

    // Turn 1 establishes the KV-cache prefix baseline.
    ctrl.submit_input("hello turn 1").await.expect("turn 1");
    collect_until_idle(&mut event_rx, 10).await;
    assert!(ctrl.prefix_guard_epochs().iter().all(|&e| e == 0));
    assert_eq!(model_responses(&ctrl).await, vec!["Turn 1 ok".to_owned()]);

    // Hot override on the live session.
    let text = slash_output(SlashCommand::Settings("set model.max_tokens 12000".to_owned()), &ctrl).await;
    assert!(text.contains("model.max_tokens: auto -> 12000"), "{text}");
    assert!(text.contains(tr(Locale::EnUs, TextKey::KvBadgeLive)), "{text}");
    let listing = slash_output(SlashCommand::Settings(String::new()), &ctrl).await;
    assert!(setting_line(&listing).contains("= 12000"), "{}", setting_line(&listing));
    assert!(
        ctrl.prefix_guard_epochs().iter().all(|&e| e == 0),
        "a Live setting must not reset the prefix guard"
    );

    // `0` releases the override back to the adaptive manager; junk is rejected.
    let text = slash_output(SlashCommand::Settings("set model.max_tokens 0".to_owned()), &ctrl).await;
    assert!(text.contains("model.max_tokens: 12000 -> auto"), "{text}");
    assert!(
        execute_slash_command(SlashCommand::Settings("set model.max_tokens -1".to_owned()), &ctrl)
            .await
            .is_err()
    );
    assert!(ctrl.prefix_guard_epochs().iter().all(|&e| e == 0));

    // Alias and the natural-language path land on the same setting.
    let text = slash_output(SlashCommand::Settings("max_output_tokens=65536".to_owned()), &ctrl).await;
    assert!(text.contains("model.max_tokens: auto -> 65536"), "{text}");
    let listing = slash_output(SlashCommand::Settings(String::new()), &ctrl).await;
    assert!(setting_line(&listing).contains("= 65536"), "{}", setting_line(&listing));
    let diff = parse_nl_settings_instruction("set model max tokens to auto").expect("nl");
    slash_output(SlashCommand::ApplySettingsDiff(diff), &ctrl).await;
    let listing = slash_output(SlashCommand::Settings(String::new()), &ctrl).await;
    assert!(setting_line(&listing).contains("= auto"), "{}", setting_line(&listing));

    // The session keeps working on the same prefix afterwards.
    ctrl.submit_input("hello turn 2").await.expect("turn 2");
    collect_until_idle(&mut event_rx, 10).await;
    assert_eq!(model_responses(&ctrl).await, vec!["Turn 1 ok".to_owned(), "Turn 2 ok".to_owned()]);
    assert!(ctrl.prefix_guard_epochs().iter().all(|&e| e == 0));

    ctrl.shutdown().await.expect("shutdown");
}
