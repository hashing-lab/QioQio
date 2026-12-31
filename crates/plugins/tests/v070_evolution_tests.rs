//! v0.7.0 evolution loop (plugins side): M02 skill activation telemetry + physical
//! read-only lock (`pinned` / builtin), in-tree SHA-256, and M05 sticky-goal pinning
//! across repeated L2 compactions.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock as StdRwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BudgetLimits, ChatMessage, CoreResult, DefaultSessionState, EngineConfig,
    EventEnvelope, EventPayload, ExecutorKind, FinishReason, HarnessEngine, HarnessPlugin,
    HookStage, InMemoryBlackboardStore, InMemoryEventLog, LlmProvider, LlmRequest, LlmResponse,
    PluginContext, PluginManager, SessionId, SessionState, TokenUsage, ToolContext, ToolRegistry,
};
use qioqio_plugins::m02_progressive_skills::{
    ProgressiveSkillsConfig, ProgressiveSkillsPlugin, SkillActivation, SkillActivationLedger,
    parse_skill_md, sha256,
};
use qioqio_plugins::m05_context_hygiene::{
    ContextHygieneConfig, ContextHygienePlugin, STICKY_GOAL_AUDIT_DECISION, STICKY_GOAL_MAX_CHARS,
    STICKY_GOAL_TAG, current_sticky_goal, initial_user_goal, is_summary_message,
    latest_pinned_sticky_goal, latest_sticky_goal_audit, normalize_goal_text,
    parse_sticky_goal_line, render_sticky_header, sticky_goal_from_summary, sticky_goal_line,
    superseded_sticky_goals,
};
use serde_json::json;
use tempfile::TempDir;

struct NoopLlm;

#[async_trait]
impl LlmProvider for NoopLlm {
    fn provider_id(&self) -> &str {
        "noop"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        Ok(LlmResponse {
            model: request.model,
            content: "ok".to_owned(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        })
    }
}

fn workspace() -> TempDir {
    TempDir::new().unwrap()
}

fn write_skill(root: &Path, name: &str, frontmatter_extra: &str, body: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("SKILL.md");
    std::fs::write(
        &path,
        format!(
            "---\nname: {name}\ndescription: \"Skill {name}\"\ntriggers: [{name}]{frontmatter_extra}\n---\n\n{body}\n"
        ),
    )
    .unwrap();
    path
}

fn make_ctx(dir: &Path, session: Arc<dyn SessionState>) -> PluginContext {
    PluginContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("worker"),
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.to_path_buf(),
        work_dir: dir.to_path_buf(),
        event_log: session.event_log(),
        session,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    }
}

fn tool_ctx(pctx: &PluginContext, dir: &Path) -> ToolContext {
    ToolContext::new(
        pctx.session_id.clone(),
        pctx.agent_id.clone(),
        dir.to_path_buf(),
    )
}

async fn skill_load(
    m02: &ProgressiveSkillsPlugin,
    tctx: &ToolContext,
    args: serde_json::Value,
) -> CoreResult<qioqio_core::ToolOutput> {
    let tools = m02.tools();
    let tool = tools
        .into_iter()
        .find(|t| t.spec().name == "skill_load")
        .expect("skill_load tool registered");
    tool.execute(args, tctx).await
}

// ---------------------------------------------------------------------------
// SHA-256
// ---------------------------------------------------------------------------

#[test]
fn sha256_matches_fips_vectors_and_streams_consistently() {
    assert_eq!(
        sha256::sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256::sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256::sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    assert_eq!(
        sha256::sha256_hex(&vec![b'a'; 1_000_000]),
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );

    // Streaming across every block-boundary length must equal the one-shot digest.
    for len in [0usize, 1, 55, 56, 57, 63, 64, 65, 119, 120, 127, 128, 129, 1000] {
        let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let one_shot = sha256::sha256_hex(&data);
        for chunk in [1usize, 3, 7, 64, 65] {
            let mut hasher = sha256::Sha256::new();
            for piece in data.chunks(chunk) {
                hasher.update(piece);
            }
            let mut hex = String::with_capacity(64);
            for b in hasher.finish() {
                hex.push_str(&format!("{b:02x}"));
            }
            assert_eq!(hex, one_shot, "len={len} chunk={chunk}");
        }
    }
    // Same bytes -> same digest; different bytes -> different digest.
    assert_eq!(sha256::sha256_hex(b"same"), sha256::sha256_hex(b"same"));
    assert_ne!(sha256::sha256_hex(b"same"), sha256::sha256_hex(b"SamE"));
    assert_eq!(sha256::sha256_hex("中文".as_bytes()).len(), 64);
}

// ---------------------------------------------------------------------------
// M02: pinned frontmatter + builtin detection + activation telemetry
// ---------------------------------------------------------------------------

#[test]
fn m02_parses_pinned_frontmatter_and_defaults_false() {
    let (fm, _) = parse_skill_md("---\nname: a\ndescription: A\npinned: true\n---\nbody\n").unwrap();
    assert!(fm.pinned);
    let (fm, _) = parse_skill_md("---\nname: b\ndescription: B\n---\nbody\n").unwrap();
    assert!(!fm.pinned, "pinned must default to false");
    let (fm, _) = parse_skill_md("---\nname: c\ndescription: C\npinned: false\n---\nbody\n").unwrap();
    assert!(!fm.pinned);
    // Serializing the frontmatter round-trips the flag.
    let yaml = yaml_serde::to_string(&parse_skill_md("---\nname: d\ndescription: D\npinned: true\n---\n").unwrap().0).unwrap();
    assert!(yaml.contains("pinned: true"), "{yaml}");
}

#[tokio::test]
async fn m02_skill_load_records_activation_fingerprint_and_protection_flags() {
    let ws = workspace();
    let custom_root = ws.path().join(".agents/skills");
    let builtin_root = ws.path().join("builtin");
    std::fs::create_dir_all(&custom_root).unwrap();
    let custom_md = write_skill(&custom_root, "fix-build", "", "# fix-build\nrun cargo check");
    write_skill(&custom_root, "pinned-skill", "\npinned: true", "# pinned\nnever touch");
    write_skill(&builtin_root, "ctf-pentest", "", "# ctf\nscope rules");

    let cfg = ProgressiveSkillsConfig {
        skill_roots: vec![custom_root.clone(), builtin_root.clone()],
        ..ProgressiveSkillsConfig::default()
    };
    let m02 = ProgressiveSkillsPlugin::new(cfg);
    m02.set_builtin_skill_roots(vec![builtin_root.clone()]);
    m02.refresh_index(ws.path(), ws.path()).await;

    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = make_ctx(ws.path(), session.clone());
    let tctx = tool_ctx(&pctx, ws.path());

    // skill_protection reports the physical read-only lock per skill.
    let custom = m02.skill_protection("fix-build").await.unwrap();
    assert!(!custom.is_builtin && !custom.pinned && !custom.is_read_only());
    assert_eq!(custom.skill_md_path, custom_md);
    assert_eq!(custom.content_sha256.len(), 64);
    assert_eq!(
        custom.content_sha256,
        sha256::sha256_hex(&std::fs::read(&custom_md).unwrap())
    );
    let pinned = m02.skill_protection("pinned-skill").await.unwrap();
    assert!(pinned.pinned && pinned.is_read_only() && !pinned.is_builtin);
    let builtin = m02.skill_protection("ctf-pentest").await.unwrap();
    assert!(builtin.is_builtin && builtin.is_read_only() && !builtin.pinned);
    assert!(m02.skill_protection("missing").await.is_none());

    // A successful body load records exactly one activation with the fingerprint.
    let out = skill_load(&m02, &tctx, json!({"name": "fix-build"})).await.unwrap();
    assert!(!out.is_error);
    let activations = m02.activations().session_activations(&pctx.session_id);
    assert_eq!(activations.len(), 1);
    assert_eq!(
        activations[0],
        SkillActivation {
            skill_name: "fix-build".to_owned(),
            content_sha256: custom.content_sha256.clone(),
            is_builtin: false,
            pinned: false,
            skill_md_path: custom_md.clone(),
            loads: 1,
        }
    );

    // A second load of the same skill bumps `loads` but does not double-activate.
    skill_load(&m02, &tctx, json!({"name": "fix-build"})).await.unwrap();
    // An appendix load of a builtin skill and a body load of the pinned skill are tracked too.
    write_skill(&builtin_root, "ctf-pentest", "\nappendices:\n  web: references/web.md", "# ctf");
    std::fs::create_dir_all(builtin_root.join("ctf-pentest/references")).unwrap();
    std::fs::write(builtin_root.join("ctf-pentest/references/web.md"), "web").unwrap();
    m02.refresh_index(ws.path(), ws.path()).await;
    skill_load(&m02, &tctx, json!({"name": "ctf-pentest", "section": "appendix", "appendix_name": "web"})).await.unwrap();
    skill_load(&m02, &tctx, json!({"name": "pinned-skill"})).await.unwrap();
    // Unknown skills and traversal attempts never create activations.
    assert!(skill_load(&m02, &tctx, json!({"name": "does-not-exist"})).await.unwrap().is_error);
    let bad = skill_load(&m02, &tctx, json!({"name": "ctf-pentest", "section": "appendix", "appendix_name": "../SKILL.md"})).await;
    assert!(bad.is_err(), "appendix traversal must be rejected");

    let by_name: BTreeMap<String, SkillActivation> = m02
        .activations()
        .session_activations(&pctx.session_id)
        .into_iter()
        .map(|a| (a.skill_name.clone(), a))
        .collect();
    assert_eq!(by_name.len(), 3, "only successfully loaded skills are tracked");
    assert_eq!(by_name["fix-build"].loads, 2);
    assert!(by_name["ctf-pentest"].is_builtin, "builtin root flags the activation");
    assert_eq!(by_name["ctf-pentest"].loads, 1);
    assert!(by_name["pinned-skill"].pinned);

    // Activations are per session and draining is destructive.
    let other_ctx = make_ctx(ws.path(), session_in(ws.path()).0);
    assert!(m02.activations().session_activations(&other_ctx.session_id).is_empty());
    let drained = m02.activations().take_session_activations(&pctx.session_id);
    assert_eq!(drained.len(), 3);
    assert!(m02.activations().session_activations(&pctx.session_id).is_empty());
}

#[tokio::test]
async fn m02_builtin_detection_follows_symlinks_and_empty_roots() {
    let ws = workspace();
    let builtin_root = ws.path().join("builtin");
    let write_ok = write_skill(&builtin_root, "smart-contract-audit", "", "# audit");
    assert!(write_ok.exists());

    let ledger = SkillActivationLedger::default();
    assert!(!ledger.is_builtin_path(&write_ok), "no roots configured");

    ledger.set_builtin_roots(vec![builtin_root.clone()]);
    assert!(ledger.is_builtin_path(&write_ok));

    #[cfg(unix)]
    {
        let link_dir = ws.path().join(".agents/skills/smart-contract-audit");
        std::fs::create_dir_all(link_dir.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(builtin_root.join("smart-contract-audit"), &link_dir).unwrap();
        assert!(
            ledger.is_builtin_path(&link_dir.join("SKILL.md")),
            "symlinked builtin copies stay read-only"
        );
    }

    // Recording marks the activation builtin even if the caller passed is_builtin=false.
    let sid = SessionId::new();
    ledger.record(
        &sid,
        SkillActivation {
            skill_name: "smart-contract-audit".to_owned(),
            content_sha256: "x".to_owned(),
            is_builtin: false,
            pinned: false,
            skill_md_path: write_ok,
            loads: 1,
        },
    );
    assert!(ledger.session_activations(&sid)[0].is_builtin);
    ledger.forget_session(&sid);
    assert!(ledger.session_activations(&sid).is_empty());
}

// ---------------------------------------------------------------------------
// M05: sticky goal across repeated compactions
// ---------------------------------------------------------------------------

fn session_in(ws: &Path) -> (Arc<dyn SessionState>, Arc<dyn qioqio_core::EventLog>) {
    let log: Arc<dyn qioqio_core::EventLog> = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let _ = ws;
    (session, log)
}

fn compact_engine(plugins: Arc<PluginManager>, keep_recent: usize, target_tokens: usize) -> HarnessEngine {
    HarnessEngine::with_default_dispatcher(
        Arc::new(NoopLlm),
        plugins,
        Arc::new(StdRwLock::new(ToolRegistry::new())),
    )
    .with_config(EngineConfig {
        compaction_message_threshold: None,
        compaction_keep_recent: keep_recent,
        compaction_target_tokens: target_tokens,
        ..EngineConfig::default()
    })
}

fn m05_plugins(cfg: ContextHygieneConfig) -> Arc<PluginManager> {
    let pm = Arc::new(PluginManager::new(2));
    let mut reg = ToolRegistry::new();
    pm.mount(Arc::new(ContextHygienePlugin::new(cfg)), &mut reg).unwrap();
    pm
}

async fn append_user_input(session: &Arc<dyn SessionState>, content: &str) {
    session
        .append_event(EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: content.to_owned(),
                metadata: BTreeMap::new(),
            },
        ))
        .await
        .unwrap();
}

async fn latest_checkpoint_summary(log: &Arc<dyn qioqio_core::EventLog>) -> String {
    let head = log.head().await.unwrap().unwrap();
    let lineage = log.lineage(&head).await.unwrap();
    lineage
        .iter()
        .rev()
        .find_map(|ev| match &ev.payload {
            EventPayload::CompactionCheckpoint { summary, .. } => Some(summary.clone()),
            _ => None,
        })
        .expect("a compaction checkpoint in the log")
}

fn summary_message(msgs: &[ChatMessage]) -> &ChatMessage {
    msgs.iter().find(|m| is_summary_message(m)).expect("summary system message")
}

/// The M05 summary body with the engine's canonical compaction framing stripped.
fn summary_text(msgs: &[ChatMessage]) -> String {
    let framing = qioqio_core::format_compaction_summary_message("");
    summary_message(msgs)
        .content
        .strip_prefix(&framing)
        .or_else(|| summary_message(msgs).content.strip_prefix("Compaction summary:\n"))
        .unwrap_or("")
        .to_owned()
}

#[tokio::test]
async fn m05_sticky_goal_survives_repeated_compactions_verbatim() {
    let ws = workspace();
    let goal = "Ship the v0.7.0 evolution loop: /distill patch mode + /curate + sticky goal; all 8 acceptance criteria must pass.";
    let (session, log) = session_in(ws.path());
    append_user_input(&session, goal).await;
    let pctx = make_ctx(ws.path(), session.clone());
    let plugins = m05_plugins(ContextHygieneConfig {
        goal_anchor_mode: qioqio_plugins::m05_context_hygiene::GoalAnchorMode::StickyFirstPrompt,
        ..ContextHygieneConfig::default()
    });
    let engine = compact_engine(plugins, 2, 4_000);
    session.pin_constraint("[PINNED] never commit secrets".to_owned()).await.unwrap();

    // Turn-1 style message list (first user message is the initial goal).
    let mut msgs = vec![
        ChatMessage::user(goal),
        ChatMessage::assistant("step 1"),
        ChatMessage::assistant("step 2"),
        ChatMessage::assistant("step 3"),
        ChatMessage::assistant("step 4"),
    ];
    engine
        .compact_messages(&pctx, session.as_ref(), &mut msgs)
        .await
        .unwrap();
    let first = summary_text(&msgs);
    assert!(first.starts_with(&format!("{STICKY_GOAL_TAG} {goal}\n")), "{first}");
    assert!(first.contains("[Pinned Constraints]\n[PINNED] never commit secrets"));
    // No pinned goal was auto-added: the sticky goal lives in the summary head only.
    assert_eq!(latest_pinned_sticky_goal(&session.pinned_constraints().await), None);
    assert_eq!(session.pinned_constraints().await.len(), 1);

    // Follow-up compactions see the summary message (not the original prompt) and must
    // keep re-asserting the exact same goal.
    for round in 2..=5usize {
        msgs.push(ChatMessage::assistant(format!("later step {round}")));
        msgs.push(ChatMessage::assistant(format!("later step {round}b")));
        engine
            .compact_messages(&pctx, session.as_ref(), &mut msgs)
            .await
            .unwrap();
        let summary = &summary_text(&msgs);
        assert_eq!(
            sticky_goal_from_summary(summary).as_deref(),
            Some(goal),
            "round {round}"
        );
        assert!(summary.starts_with(&format!("{STICKY_GOAL_TAG} {goal}\n")), "round {round}: {summary}");
        assert!(summary.contains("[PINNED] never commit secrets"), "round {round}");
        assert!(
            summary.contains("[Compaction Mode: deterministic]")
                && summary.contains("[Latest Assistant Findings]"),
            "round {round}: {summary}"
        );
    }
    // The goal is durable in the event log checkpoint.
    assert!(latest_checkpoint_summary(&log).await.contains(&format!("{STICKY_GOAL_TAG} {goal}")));

    // Display helper: pinned > audit > first prompt.
    let lineage = log.lineage(&log.head().await.unwrap().unwrap()).await.unwrap();
    assert_eq!(current_sticky_goal(&[], &lineage).as_deref(), Some(goal));
    assert_eq!(initial_user_goal(&lineage).as_deref(), Some(goal));
}

#[tokio::test]
async fn m05_explicit_goal_update_supersedes_initial_goal() {
    let ws = workspace();
    let (session, log) = session_in(ws.path());
    append_user_input(&session, "initial goal: write the report").await;
    let pctx = make_ctx(ws.path(), session.clone());
    let plugins = m05_plugins(ContextHygieneConfig::default());
    let engine = compact_engine(plugins, 1, 4_000);

    session.pin_constraint(sticky_goal_line("NEW goal: ship the hotfix")).await.unwrap();
    // Simulate the `/goal` audit event the interactive controller appends.
    session
        .append_event(EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::HookDecision {
                stage: HookStage::PreCompact,
                plugin_id: "m05_context_hygiene".to_owned(),
                decision: STICKY_GOAL_AUDIT_DECISION.to_owned(),
                reason: Some("NEW goal: ship the hotfix".to_owned()),
            },
        ))
        .await
        .unwrap();

    let mut msgs = vec![
        ChatMessage::user("initial goal: write the report"),
        ChatMessage::assistant("a"),
        ChatMessage::assistant("b"),
    ];
    engine.compact_messages(&pctx, session.as_ref(), &mut msgs).await.unwrap();
    let summary = summary_text(&msgs);
    assert!(summary.starts_with("[STICKY_GOAL] NEW goal: ship the hotfix\n"), "{summary}");
    assert!(!summary.contains("write the report\n[Pinned"), "stale goal must not lead the summary");

    // Second update: the newest pin wins and the header names what it supersedes.
    session.pin_constraint(sticky_goal_line("FINAL goal: cut the release")).await.unwrap();
    msgs.push(ChatMessage::assistant("c"));
    engine.compact_messages(&pctx, session.as_ref(), &mut msgs).await.unwrap();
    let summary2 = &summary_text(&msgs);
    assert!(
        summary2.starts_with(
            "[STICKY_GOAL] FINAL goal: cut the release (active; supersedes earlier /goal: NEW goal: ship the hotfix)\n"
        ),
        "{summary2}"
    );
    let pinned = session.pinned_constraints().await;
    assert_eq!(
        superseded_sticky_goals(&pinned, Some("FINAL goal: cut the release")),
        vec!["NEW goal: ship the hotfix".to_owned()]
    );
    assert_eq!(latest_pinned_sticky_goal(&pinned).as_deref(), Some("FINAL goal: cut the release"));
    // The audit trail still holds the older value; a live pin outranks it.
    let lineage = log.lineage(&log.head().await.unwrap().unwrap()).await.unwrap();
    assert_eq!(
        latest_sticky_goal_audit(&lineage).as_deref(),
        Some("NEW goal: ship the hotfix")
    );
    assert_eq!(
        current_sticky_goal(&pinned, &lineage).as_deref(),
        Some("FINAL goal: cut the release")
    );
    // Fresh session (resume-like: pins are not restored) falls back to the audit event.
    assert_eq!(
        current_sticky_goal(&[], &lineage).as_deref(),
        Some("NEW goal: ship the hotfix")
    );
}

#[tokio::test]
async fn m05_goal_recovers_from_prior_summary_and_is_never_budget_truncated() {
    let ws = workspace();
    let (session, _log) = session_in(ws.path());
    let pctx = make_ctx(ws.path(), session.clone());
    // Plugin rebuilt (fresh instance) with a tight budget: the goal is exempt from truncation.
    let cfg = ContextHygieneConfig {
        max_summary_chars: 300,
        ..ContextHygieneConfig::default()
    };
    let plugins = m05_plugins(cfg);
    let engine = compact_engine(plugins, 1, 100);
    let long_goal = format!("GOAL-{}-END", "x".repeat(STICKY_GOAL_MAX_CHARS - 10));

    // Messages start with a previous summary carrying the goal (no log, no pins).
    let mut msgs = vec![
        ChatMessage::system(format!("Compaction summary:\n{STICKY_GOAL_TAG} {long_goal}\n[Pinned Constraints]\n(none)\nbody")),
        ChatMessage::assistant("a"),
        ChatMessage::assistant("b"),
    ];
    engine.compact_messages(&pctx, session.as_ref(), &mut msgs).await.unwrap();
    let summary = &summary_text(&msgs);
    assert!(summary.starts_with(&format!("{STICKY_GOAL_TAG} {long_goal}\n")), "{summary}");
    assert!(!summary.contains('…'), "goal is reproduced in full, never ellipsized");
    // Body is budgeted separately: 100 tokens * 4 = 400 chars minus the header floors at 128,
    // prefixed with the mode tag (`[Compaction Mode: deterministic]\n`), while the sticky goal
    // header itself is exempt from truncation.
    let header = format!("{STICKY_GOAL_TAG} {long_goal}\n[Pinned Constraints]\n(none)\n");
    let mode_line = "[Compaction Mode: deterministic]\n";
    let expected_prefix = format!("{header}\n{mode_line}");
    assert!(summary.starts_with(&expected_prefix), "{summary}");
    let body = summary.strip_prefix(&expected_prefix).unwrap();
    assert!(body.chars().count() <= 128, "body exceeded 128 chars: {body}");
    assert!(body.contains("Compacted 2 messages"), "digest body still present: {body}");
}

#[test]
fn m05_sticky_goal_text_helpers_are_lossless_and_bounded() {
    assert_eq!(normalize_goal_text("  a \n b\t\t c  "), "a b c");
    assert_eq!(normalize_goal_text(""), "");
    let long = "y".repeat(STICKY_GOAL_MAX_CHARS + 50);
    let norm = normalize_goal_text(&long);
    assert_eq!(
        norm.chars().count(),
        STICKY_GOAL_MAX_CHARS + 50,
        "goal normalization preserves full untruncated mission goal verbatim"
    );
    assert!(!norm.ends_with('…'));
    assert_eq!(normalize_goal_text(&long), norm, "normalization is deterministic");
    let line = sticky_goal_line("keep\nme");
    assert_eq!(line, "[STICKY_GOAL] keep me");
    assert_eq!(parse_sticky_goal_line(&line), Some("keep me"));
    assert_eq!(parse_sticky_goal_line("[STICKY_GOAL]"), None);
    assert_eq!(parse_sticky_goal_line(" [STICKY_GOAL]  "), None);
    assert_eq!(parse_sticky_goal_line("[PINNED] x"), None);
    assert_eq!(
        latest_pinned_sticky_goal(&["[STICKY_GOAL] a".to_owned(), "[PINNED] p".to_owned(), "[STICKY_GOAL] b".to_owned()]).as_deref(),
        Some("b")
    );
    assert_eq!(latest_pinned_sticky_goal(&["[PINNED] p".to_owned()]), None);
    assert_eq!(
        superseded_sticky_goals(
            &["[STICKY_GOAL] a".to_owned(), "[STICKY_GOAL] a".to_owned(), "[STICKY_GOAL] b".to_owned()],
            Some("b")
        ),
        vec!["a".to_owned()]
    );
    assert_eq!(
        sticky_goal_from_summary("[Pinned Constraints]\n(none)\n[STICKY_GOAL] from summary\nx").as_deref(),
        Some("from summary")
    );
    assert_eq!(render_sticky_header(None, &[]), "[Pinned Constraints]\n(none)\n");
    assert_eq!(
        render_sticky_header(Some("g"), &["[STICKY_GOAL] old".to_owned(), "[PINNED] keep".to_owned()]),
        "[STICKY_GOAL] g (active; supersedes earlier /goal: old)\n[Pinned Constraints]\n[PINNED] keep\n"
    );
    let verbatim = normalize_goal_text(&long);
    assert_eq!(verbatim.chars().count(), STICKY_GOAL_MAX_CHARS + 50);
    assert!(!verbatim.ends_with('…'));
}

#[tokio::test]
async fn m05_goal_falls_back_to_first_user_message_without_event_log() {
    let ws = workspace();
    let (session, _log) = session_in(ws.path());
    let pctx = make_ctx(ws.path(), session.clone());
    let plugins = m05_plugins(ContextHygieneConfig {
        goal_anchor_mode: qioqio_plugins::m05_context_hygiene::GoalAnchorMode::StickyFirstPrompt,
        ..ContextHygieneConfig::default()
    });
    let engine = compact_engine(plugins, 1, 4_000);
    let mut msgs = vec![
        ChatMessage::user("fallback goal from messages"),
        ChatMessage::assistant("a"),
        ChatMessage::assistant("assistant step"),
    ];
    engine.compact_messages(&pctx, session.as_ref(), &mut msgs).await.unwrap();
    let summary = &summary_text(&msgs);
    assert!(summary.starts_with("[STICKY_GOAL] fallback goal from messages\n"), "{summary}");
}

#[tokio::test]
async fn m02_index_freeze_pins_skills_but_keeps_re_evaluating_rules() {
    let ws = workspace();
    let root = ws.path().join(".agents/skills");
    write_skill(&root, "existing-skill", "", "# existing");
    std::fs::write(ws.path().join("CLAUDE.md"), "TRUSTED_RULE_SENTINEL").unwrap();
    let cfg = ProgressiveSkillsConfig {
        skill_roots: vec![root.clone()],
        ..ProgressiveSkillsConfig::default()
    };
    let m02 = ProgressiveSkillsPlugin::new(cfg);
    m02.refresh_index(ws.path(), ws.path()).await;
    assert!(!m02.index_frozen().await);
    assert!(m02.skill_protection("existing-skill").await.is_some());

    // Freeze, then write a late skill: the per-turn re-scan must not pick it up.
    m02.freeze_index().await;
    assert!(m02.index_frozen().await);
    write_skill(&root, "late-skill", "", "# late");
    m02.refresh_index(ws.path(), ws.path()).await;
    let catalog = m02.catalog_snapshot().await;
    assert_eq!(catalog.skills.len(), 1);
    assert!(catalog.skills.contains_key("existing-skill"));
    assert!(!catalog.skills.contains_key("late-skill"));
    assert!(m02.skill_protection("late-skill").await.is_none());

    let (session, _) = session_in(ws.path());
    let pctx = make_ctx(ws.path(), session);
    let tctx = tool_ctx(&pctx, ws.path());
    assert!(skill_load(&m02, &tctx, json!({"name": "late-skill"})).await.unwrap().is_error);
    assert!(!skill_load(&m02, &tctx, json!({"name": "existing-skill"})).await.unwrap().is_error);

    // Rule/trust evaluation is never frozen: trusted rules flow while trusted, vanish once
    // the repo flips to untrusted, and the skills index stays pinned throughout.
    let mut start = qioqio_core::AgentStartContext {
        static_system_prefix: String::new(),
        work_dir: ws.path().to_path_buf(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    m02.before_agent(&pctx, &mut start).await.unwrap();
    let mut messages = vec![ChatMessage::user("hi")];
    let tools = Vec::new();
    let mut mask = None;
    let pinned = Vec::new();
    let mut mctx = qioqio_core::ModelHookContext {
        step: 0,
        static_system_prefix: "",
        messages: &mut messages,
        tools: &tools,
        visible_tool_mask: &mut mask,
        pinned_constraints: &pinned,
        role: "worker",
    };
    m02.before_model(&pctx, &mut mctx).await.unwrap();
    assert!(messages[0].content.contains("TRUSTED_RULE_SENTINEL"));
    assert!(messages[0].content.contains("existing-skill") && !messages[0].content.contains("late-skill"));
    m02.set_untrusted_repo(true);
    m02.before_agent(&pctx, &mut start).await.unwrap();
    assert!(m02.index_frozen().await, "trust flip must not lift the freeze");
    let mut messages2 = vec![ChatMessage::user("hi")];
    let mut mask2 = None;
    let mut mctx2 = qioqio_core::ModelHookContext {
        step: 0,
        static_system_prefix: "",
        messages: &mut messages2,
        tools: &tools,
        visible_tool_mask: &mut mask2,
        pinned_constraints: &pinned,
        role: "worker",
    };
    m02.before_model(&pctx, &mut mctx2).await.unwrap();
    assert!(!messages2[0].content.contains("TRUSTED_RULE_SENTINEL"));
    assert!(messages2[0].content.contains("existing-skill") && !messages2[0].content.contains("late-skill"));

    // Unfreezing (next session boundary) lets the late skill in.
    m02.unfreeze_index().await;
    m02.refresh_index(ws.path(), ws.path()).await;
    assert!(m02.catalog_snapshot().await.skills.contains_key("late-skill"));
}
