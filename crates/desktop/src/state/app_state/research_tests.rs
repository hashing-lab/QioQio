use super::*;
use crate::domain::{ResearchTier, RightDockTab, SessionStatus, TimelineItem};
use crate::infra::config::WebResearchDesktopSettings;
use crate::state::app_state::TracingRingBuffer;
use crate::state::research::ResearchSubTab;

fn test_store_with_dir() -> (tempfile::TempDir, DesktopStore) {
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime"),
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("desktop.toml");
    let db_path = dir.path().join("desktop.db");
    let store = DesktopStore::bootstrap(rt, cfg_path, db_path, true, TracingRingBuffer::new());
    (dir, store)
}

#[test]
fn research_tier_selection_updates_active_thread_and_persists_to_sqlite() {
    let (_dir, mut store) = test_store_with_dir();
    let tid = store.active_thread_id.clone().expect("active thread");
    assert_eq!(store.active_research_tier(), ResearchTier::Off);

    store.set_active_research_tier(ResearchTier::Fast);
    assert_eq!(store.active_research_tier(), ResearchTier::Fast);
    assert_eq!(
        store.active_thread().and_then(|t| t.scenario_id.as_deref()),
        Some("research-fast")
    );

    store.set_active_research_tier(ResearchTier::Deep);
    assert_eq!(store.active_research_tier(), ResearchTier::Deep);
    assert_eq!(
        store.active_thread().and_then(|t| t.scenario_id.as_deref()),
        Some("deep-research")
    );

    let reloaded = store
        .db
        .load_workspace()
        .expect("reload workspace")
        .expect("workspace snapshot")
        .threads
        .into_iter()
        .find(|t| t.id == tid)
        .expect("persisted thread");
    assert_eq!(reloaded.scenario_id.as_deref(), Some("deep-research"));

    store.set_active_research_tier(ResearchTier::Off);
    assert_eq!(store.active_research_tier(), ResearchTier::Off);
    assert_eq!(
        store.active_thread().and_then(|t| t.scenario_id.as_deref()),
        Some(DEFAULT_DESKTOP_SCENARIO_ID)
    );
}

#[test]
fn tier2_auto_opens_report_dock_while_tier1_stays_inline() {
    let (dir, mut store) = test_store_with_dir();
    let tid = store.active_thread_id.clone().expect("active thread");
    let workdir = dir.path().join("repo");
    let research_dir = workdir.join(".qioqio").join("research").join(&tid);
    std::fs::create_dir_all(&research_dir).expect("create research dir");
    let report_path = research_dir.join("report.md");
    std::fs::write(&report_path, "# Deep Research Report\n\nVerified claim [1].")
        .expect("write report");

    let active_proj_id = store
        .active_thread()
        .expect("active thread")
        .project_id
        .clone();
    if let Some(proj) = store.projects.iter_mut().find(|p| p.id == active_proj_id) {
        proj.root_path = workdir.to_string_lossy().into_owned();
    }

    // Tier 1 (research-fast): MUST NOT auto-open right dock.
    store.right_dock_open = false;
    store.set_active_research_tier(ResearchTier::Fast);
    store.maybe_auto_open_deep_research_report(&tid);
    assert!(!store.right_dock_open);

    // Tier 2 (deep-research): MUST auto-open RightDockTab::Research on Report sub-tab.
    store.set_active_research_tier(ResearchTier::Deep);
    store.maybe_auto_open_deep_research_report(&tid);
    assert!(store.right_dock_open);
    assert_eq!(store.right_dock_tab, RightDockTab::Research);
    assert_eq!(store.research_ui.sub_tab, ResearchSubTab::Report);

    // Same file without modification does not force-reopen after user closes dock.
    store.right_dock_open = false;
    store.maybe_auto_open_deep_research_report(&tid);
    assert!(!store.right_dock_open);
}

#[test]
fn mid_run_steering_note_records_without_interrupting_active_turn() {
    let (_dir, mut store) = test_store_with_dir();
    let tid = store.active_thread_id.clone().expect("active thread");
    if let Some(th) = store.threads.iter_mut().find(|t| t.id == tid) {
        th.status = SessionStatus::Streaming;
    }
    store
        .timelines
        .entry(tid.clone())
        .or_default()
        .push(TimelineItem::AssistantTurn {
            id: "turn-active".to_owned(),
            model_id: "deepseek-reasoner".to_owned(),
            agent_backend: None,
            participant: None,
            task_worktree_id: None,
            thinking: None,
            work_log: Vec::new(),
            work_log_collapsed: false,
            markdown: String::new(),
            segments: Vec::new(),
            is_streaming: true,
            duration_ms: 0,
            tokens_in: 0,
            tokens_out: 0,
            cached_tokens: 0,
            cost_usd: 0.0,
        });

    assert!(store.record_mid_run_steer_note(&tid, "Skip benchmarks older than 2025"));
    assert_eq!(
        store.active_thread().expect("thread").status,
        SessionStatus::Streaming
    );
    let items = store.timelines.get(&tid).expect("timeline");
    let turn = items.last().expect("active turn");
    match turn {
        TimelineItem::AssistantTurn {
            is_streaming,
            work_log,
            ..
        } => {
            assert!(*is_streaming);
            assert!(
                work_log
                    .iter()
                    .any(|w| w.detail_output == "Skip benchmarks older than 2025")
            );
        }
        other => panic!("expected AssistantTurn, got {other:?}"),
    }
}

#[test]
fn open_research_source_jumps_to_sources_tab_and_focuses_citation_index() {
    let (_dir, mut store) = test_store_with_dir();
    store.right_dock_open = false;
    store.open_research_source(3);
    assert!(store.right_dock_open);
    assert_eq!(store.right_dock_tab, RightDockTab::Research);
    assert_eq!(store.research_ui.sub_tab, ResearchSubTab::Sources);
    assert_eq!(store.research_ui.highlighted_source_index, Some(3));
    assert_eq!(store.research_ui.expanded_source_index, Some(3));
}

#[test]
fn research_overlay_and_env_vars_enforce_antigravity_redline_and_emit_valid_toml() {
    let (_dir, mut store) = test_store_with_dir();
    let tid = store.active_thread_id.clone().expect("active thread");

    // Default non-research thread does not materialize an overlay file.
    assert!(store.materialize_thread_web_research_overlay(&tid).is_none());

    let cfg = WebResearchDesktopSettings {
        primary_search_provider: "deepseek".to_owned(),
        deepseek_search_base_url: Some("https://api.deepseek.com".to_owned()),
        searxng_url: Some("http://127.0.0.1:8888".to_owned()),
        custom_search_url: None,
        browser_research_enabled: true,
        browser_web_ai_enabled: true,
        allowed_web_ai_sites: vec![
            "chatgpt".to_owned(),
            "antigravity".to_owned(),
            "agy".to_owned(),
            "perplexity".to_owned(),
        ],
        blocked_domains: vec!["paywall.example".to_owned()],
    };
    store.save_web_research_settings(cfg);
    assert!(
        !store
            .config
            .web_research
            .allowed_web_ai_sites
            .iter()
            .any(|s| s.contains("antigravity") || s == "agy")
    );

    let envs = store.collect_web_research_env_vars();
    assert!(
        envs.iter()
            .any(|(k, v)| k == "QIOQIO_SEARCH_DEEPSEEK_BASE_URL" && v == "https://api.deepseek.com")
    );
    assert!(
        envs.iter()
            .any(|(k, v)| k == "SEARXNG_URL" && v == "http://127.0.0.1:8888")
    );

    // Research scenario writes a valid TOML overlay without Antigravity.
    store.set_active_research_tier(ResearchTier::Deep);
    let overlay_path = store
        .materialize_thread_web_research_overlay(&tid)
        .expect("overlay path");
    let raw = std::fs::read_to_string(&overlay_path).expect("read overlay");
    let parsed: toml::Value = toml::from_str(&raw).expect("valid toml overlay");
    assert_eq!(
        parsed
            .get("plugins")
            .and_then(|p| p.get("config"))
            .and_then(|c| c.get("web_research"))
            .and_then(|w| w.get("primary_provider"))
            .and_then(|v| v.as_str()),
        Some("deepseek")
    );
    assert!(!raw.to_ascii_lowercase().contains("antigravity"));
}

#[test]
fn browser_challenge_notice_records_and_dismisses_cleanly() {
    let (_dir, mut store) = test_store_with_dir();
    let tid = store.active_thread_id.clone().expect("active thread");
    assert!(store.active_research_challenges().is_empty());

    store.record_research_challenge_if_any(
        &tid,
        "browser_research",
        "human_action_required: Cloudflare verification at https://site.example/check",
    );
    let notices = store.active_research_challenges();
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].url.as_deref(),
        Some("https://site.example/check")
    );

    let notice_id = notices[0].id.clone();
    store.dismiss_research_challenge(&notice_id);
    assert!(store.active_research_challenges().is_empty());
}

#[test]
fn fast_sources_follow_only_the_hosted_turn_owner_after_lock_release() {
    use crate::state::research::{bind_fast_owner, fast_runtime_id};
    use qioqio_core::{SessionId, SessionOwnerInfo, SessionWriteLock};
    use std::fs;

    let (dir, mut store) = test_store_with_dir();
    let tid = store.active_thread_id.clone().unwrap();
    let workdir = dir.path().join("workspace");
    let session = store.thread_session_dir(&tid);
    fs::create_dir_all(&session).unwrap();
    let log = session.join("events.jsonl");
    fs::write(&log, "").unwrap();
    let id = SessionId::new();
    let sources = workdir.join(".qioqio/research").join(id.as_str()).join("sources");
    fs::create_dir_all(&sources).unwrap();
    fs::write(sources.join("paper.meta.json"), r#"{"source_id":"paper"}"#).unwrap();
    let project = store.active_thread().unwrap().project_id.clone();
    store.projects.iter_mut().find(|p| p.id == project).unwrap().root_path =
        workdir.to_string_lossy().into_owned();
    store.set_active_research_tier(ResearchTier::Fast);
    assert!(store.active_research_snapshot().sources.is_empty());

    let owner = SessionOwnerInfo::current("cli-interactive", Some(id.as_str()));
    let lock = SessionWriteLock::try_acquire(&log, owner.clone()).unwrap();
    assert!(!bind_fast_owner(&session, &tid, owner.pid.wrapping_add(1)));
    assert!(bind_fast_owner(&session, &tid, owner.pid));
    drop(lock);
    assert!(!bind_fast_owner(&session, &tid, owner.pid));
    assert!(fast_runtime_id(&session, "other-thread").is_none());
    store.invalidate_research_snapshot();
    let snap = store.active_research_snapshot();
    assert_eq!(snap.sources.len(), 1);
    assert_eq!(snap.sources[0].source_id, "paper");
    store.set_active_research_tier(ResearchTier::Deep);
    assert!(store.active_research_snapshot().sources.is_empty());
}
