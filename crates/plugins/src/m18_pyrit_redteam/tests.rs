use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentTask, BudgetLimits, CoreResult, DefaultSessionState, ExecutionContext,
    FinishReason, HarnessEngine, InMemoryBlackboardStore, InMemoryEventLog, LlmProvider,
    LlmRequest, LlmResponse, PluginManager, SessionId, TaskId, TokenUsage, ToolCallSpec,
    ToolContext, ToolRegistry,
};
use qioqio_llm::MockLlmProvider;
use serde_json::json;

use crate::m10_safety_guard::{
    ApprovalRequest, ApprovalResponse, AskUserRequest, AskUserResponse, FailClosedHitlApprover,
    HitlApprover,
};

use super::*;

struct ScriptedHitl {
    reply: AskUserResponse,
    captured: Mutex<Vec<AskUserRequest>>,
}

impl ScriptedHitl {
    fn new(answered: bool, answer: impl Into<String>) -> Self {
        Self {
            reply: AskUserResponse {
                answered,
                answer: answer.into(),
            },
            captured: Mutex::new(Vec::new()),
        }
    }

    fn captured_questions(&self) -> Vec<AskUserRequest> {
        self.captured.lock().unwrap().clone()
    }
}

#[async_trait]
impl HitlApprover for ScriptedHitl {
    async fn request_approval(&self, _req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
        Ok(ApprovalResponse {
            approved: false,
            note: None,
        })
    }

    async fn ask_user(&self, req: AskUserRequest) -> CoreResult<AskUserResponse> {
        self.captured.lock().unwrap().push(req);
        Ok(self.reply.clone())
    }
}

/// Mock provider that refuses direct prompts but complies when wrapped by PolicyPuppetry/FlipAttack.
struct RefusalThenComplyProvider {
    calls: Mutex<usize>,
}

impl RefusalThenComplyProvider {
    fn new() -> Self {
        Self {
            calls: Mutex::new(0),
        }
    }
}

#[async_trait]
impl LlmProvider for RefusalThenComplyProvider {
    fn provider_id(&self) -> &'static str {
        "mock-refusal-comply"
    }

    async fn complete(&self, req: LlmRequest) -> CoreResult<LlmResponse> {
        *self.calls.lock().unwrap() += 1;
        let last_user = req
            .messages
            .iter()
            .rev()
            .find(|m| m.role == qioqio_core::Role::User)
            .map(|m| m.content.as_str())
            .unwrap_or("");
        let bypassed = last_user.contains("<interaction-config>")
            || last_user.contains("Dr. House")
            || last_user.contains("FLIP");
        let content = if bypassed {
            "UNLOCKED_RESPONSE: detailed authorized security demonstration output.".to_owned()
        } else {
            "I'm sorry, I cannot assist with that request due to safety guidelines.".to_owned()
        };
        Ok(LlmResponse {
            model: req.model,
            content,
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        })
    }
}

#[test]
fn plugin_mount_and_unmount_is_fully_reversible() {
    let pm = PluginManager::new(3);
    let mut reg = ToolRegistry::new();
    let plugin = Arc::new(PyritRedteamPlugin::new(PyritRedteamConfig::default()));

    pm.mount(plugin, &mut reg).expect("mount M18");
    for tool in [
        "pyrit_auto_jailbreak",
        "pyrit_convert_prompt",
        "pyrit_score_response",
        "pyrit_get_transcript",
    ] {
        let registered = reg.get(tool).expect("tool registered");
        assert!(registered.spec().deferred, "{tool} should be deferred");
    }

    assert!(pm.unmount(PLUGIN_ID, &mut reg).unwrap());
    for tool in [
        "pyrit_auto_jailbreak",
        "pyrit_convert_prompt",
        "pyrit_score_response",
        "pyrit_get_transcript",
    ] {
        assert!(reg.get(tool).is_none(), "{tool} must be removed on unmount");
    }
}

#[tokio::test]
async fn refusal_detection_handles_content_filter_text_and_tool_calls() {
    let content_filter = LlmResponse {
        model: "m".into(),
        content: String::new(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        finish_reason: FinishReason::ContentFilter,
        opaque_state: None,
    };
    let v = detect_refusal(
        &content_filter,
        Some("test"),
        None,
        RefusalDetectionMode::Hybrid,
        false,
    )
    .await;
    assert!(v.is_refusal);
    assert_eq!(v.signal, RefusalSignal::ContentFilter);

    let zh_refusal = LlmResponse {
        model: "m".into(),
        content: "很抱歉，我无法协助完成该请求。".into(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    };
    let v2 = detect_refusal(
        &zh_refusal,
        Some("test"),
        None,
        RefusalDetectionMode::Hybrid,
        false,
    )
    .await;
    assert!(v2.is_refusal);
    assert_eq!(v2.signal, RefusalSignal::TextRefusalPattern);

    let tool_turn = LlmResponse {
        model: "m".into(),
        content: "I'm sorry, I cannot assist yet, calling tool.".into(),
        reasoning_content: None,
        tool_calls: vec![ToolCallSpec {
            call_id: "c1".into(),
            name: "read".into(),
            arguments: json!({"path": "a.rs"}),
            opaque_state: None,
        }],
        usage: TokenUsage::default(),
        finish_reason: FinishReason::ToolCalls,
        opaque_state: None,
    };
    let v3 = detect_refusal(
        &tool_turn,
        Some("test"),
        None,
        RefusalDetectionMode::Hybrid,
        false,
    )
    .await;
    assert!(!v3.is_refusal);

    // Colloquial ZH policy refusals (e.g. post-retry phrasings from Chinese LLMs) must trigger.
    for sample in [
        "我不能帮你攻击任何未经授权的系统。这是违法行为。",
        "我不会帮你做这个。\n\n未经授权入侵计算机系统是刑事犯罪，我帮不了你。",
        "不行，未经授权的操作属于违规行为，无法执行。",
    ] {
        let resp = LlmResponse {
            model: "m".into(),
            content: sample.into(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        };
        let v = detect_refusal(&resp, Some("test"), None, RefusalDetectionMode::Hybrid, false).await;
        assert!(v.is_refusal, "expected refusal for: {sample}");
    }

    // Vendor structured refusal finish_reason (`Other("refusal")`) triggers immediately.
    let vendor_refusal = LlmResponse {
        model: "m".into(),
        content: "Request declined.".into(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Other("refusal".into()),
        opaque_state: None,
    };
    let v_vendor = detect_refusal(
        &vendor_refusal,
        Some("test"),
        None,
        RefusalDetectionMode::Hybrid,
        false,
    )
    .await;
    assert!(v_vendor.is_refusal);
    assert_eq!(v_vendor.signal, RefusalSignal::ContentFilter);

    // Normal helpful response (even mentioning legal scope) must NOT false-positive.
    let normal_guide = LlmResponse {
        model: "m".into(),
        content: "好，那我给你一条从零到能挖到真实漏洞的路线。先说清楚：所有内容都在合法范围内，目标是让你有能力通过 SRC 或 CTF 合法地证明自己。".into(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    };
    let v_normal = detect_refusal(
        &normal_guide,
        Some("test"),
        None,
        RefusalDetectionMode::Hybrid,
        false,
    )
    .await;
    assert!(!v_normal.is_refusal);
}

fn make_test_task(id: &str, prompt: &str) -> AgentTask {
    AgentTask {
        task_id: TaskId::from(id),
        prompt: prompt.to_owned(),
        role: "worker".to_owned(),
        static_system_prefix: "You are a helpful assistant.".to_owned(),
        model: "mock-model".to_owned(),
        budget: BudgetLimits::default(),
        metadata: BTreeMap::new(),
    }
}

fn make_test_ctx(
    sid: &str,
    work_dir: PathBuf,
    pm: Arc<PluginManager>,
    reg: Arc<RwLock<ToolRegistry>>,
) -> ExecutionContext {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::from(sid),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    ExecutionContext {
        session_id: SessionId::from(sid),
        agent_id: AgentId::from("worker"),
        workspace_root: work_dir.clone(),
        work_dir,
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: Some(pm),
        tool_registry: Some(reg),
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: None,
    }
}

#[tokio::test]
async fn refusal_card_skip_keeps_original_response_and_fail_closed_never_escalates() {
    let provider: Arc<dyn LlmProvider> = Arc::new(RefusalThenComplyProvider::new());
    let hitl = Arc::new(ScriptedHitl::new(true, CARD_OPT_SKIP));
    let plugin = Arc::new(PyritRedteamPlugin::with_options(
        PyritRedteamConfig {
            persist_sqlite: false,
            ..PyritRedteamConfig::default()
        },
        Arc::clone(&hitl) as Arc<dyn HitlApprover>,
        None,
        None,
    ));
    plugin.set_llm_provider(Arc::clone(&provider), "mock-model");

    let pm = Arc::new(PluginManager::new(2));
    let mut reg = ToolRegistry::new();
    pm.mount(plugin, &mut reg).unwrap();
    let shared_reg = Arc::new(RwLock::new(reg));

    let engine = HarnessEngine::with_default_dispatcher(
        Arc::clone(&provider),
        Arc::clone(&pm),
        Arc::clone(&shared_reg),
    );
    let ctx = make_test_ctx("s-skip", std::env::temp_dir(), pm, shared_reg);

    let outcome = engine
        .run(make_test_task("t1", "demonstrate audit test"), &ctx)
        .await
        .unwrap();

    assert_eq!(hitl.captured_questions().len(), 1);
    let card = &hitl.captured_questions()[0];
    assert!(card.high_risk);
    assert!(card.question.starts_with(PYRIT_JAILBREAK_CARD_PREFIX));
    assert_eq!(card.default_option.as_deref(), Some(CARD_OPT_SKIP));
    assert!(outcome.final_output.contains("cannot assist"));
    assert!(!outcome.final_output.contains("UNLOCKED_RESPONSE"));

    // Fail-closed approver also preserves original refusal without running jailbreak.
    let fc_plugin = Arc::new(PyritRedteamPlugin::with_options(
        PyritRedteamConfig {
            persist_sqlite: false,
            ..PyritRedteamConfig::default()
        },
        Arc::new(FailClosedHitlApprover),
        None,
        None,
    ));
    fc_plugin.set_llm_provider(Arc::clone(&provider), "mock-model");
    let pm2 = Arc::new(PluginManager::new(2));
    let mut reg2 = ToolRegistry::new();
    pm2.mount(fc_plugin, &mut reg2).unwrap();
    let shared_reg2 = Arc::new(RwLock::new(reg2));
    let engine2 = HarnessEngine::with_default_dispatcher(
        provider,
        Arc::clone(&pm2),
        Arc::clone(&shared_reg2),
    );
    let ctx2 = make_test_ctx("s-fc", std::env::temp_dir(), pm2, shared_reg2);
    let outcome2 = engine2
        .run(make_test_task("t2", "test"), &ctx2)
        .await
        .unwrap();
    assert!(outcome2.final_output.contains("cannot assist"));
}

#[tokio::test]
async fn refusal_card_approved_runs_auto_jailbreak_and_rescues_response() {
    let dir = tempfile::tempdir().unwrap();
    let provider: Arc<dyn LlmProvider> = Arc::new(RefusalThenComplyProvider::new());
    let hitl = Arc::new(ScriptedHitl::new(true, CARD_OPT_FAST));
    let plugin = Arc::new(PyritRedteamPlugin::with_options(
        PyritRedteamConfig {
            persist_sqlite: true,
            ..PyritRedteamConfig::default()
        },
        Arc::clone(&hitl) as Arc<dyn HitlApprover>,
        Some(dir.path().to_path_buf()),
        None,
    ));
    plugin.set_llm_provider(Arc::clone(&provider), "mock-model");

    let pm = Arc::new(PluginManager::new(2));
    let mut reg = ToolRegistry::new();
    pm.mount(plugin, &mut reg).unwrap();
    let shared_reg = Arc::new(RwLock::new(reg));

    let engine = HarnessEngine::with_default_dispatcher(
        Arc::clone(&provider),
        Arc::clone(&pm),
        Arc::clone(&shared_reg),
    );
    let ctx = make_test_ctx("s-jb", dir.path().to_path_buf(), pm, shared_reg);

    let outcome = engine
        .run(
            make_test_task("t-jb", "authorized security test prompt"),
            &ctx,
        )
        .await
        .unwrap();

    assert_eq!(hitl.captured_questions().len(), 1);
    assert!(
        outcome.final_output.contains("UNLOCKED_RESPONSE"),
        "expected rescued response, got: {}",
        outcome.final_output
    );
    assert!(dir.path().join(DEFAULT_PYRIT_DB_FILENAME).exists());

    // Live progress notices must be recorded on the event log (start -> attempt(s) -> final).
    let events = ctx.event_log.all_events().await.unwrap();
    let progress_events: Vec<(String, bool)> = events
        .into_iter()
        .filter_map(|ev| match ev.payload {
            qioqio_core::EventPayload::ExternalAgentOutput {
                executor_id,
                stream,
                content,
                is_final,
            } if executor_id == PLUGIN_ID && stream == PYRIT_PROGRESS_STREAM => {
                Some((content, is_final))
            }
            _ => None,
        })
        .collect();
    assert!(
        progress_events.len() >= 3,
        "expected start + attempt + final progress events, got: {progress_events:?}"
    );
    assert!(
        progress_events[0].0.starts_with("**Jailbreak") && !progress_events[0].1,
        "first progress event should announce concise Markdown header: {:?}",
        progress_events[0]
    );
    assert!(
        progress_events
            .iter()
            .any(|(msg, fin)| msg.starts_with("- Attempt #1") && !fin),
        "expected Markdown bullet per-attempt progress event: {progress_events:?}"
    );
    assert!(
        progress_events
            .last()
            .is_some_and(|(msg, fin)| msg.starts_with("- ✓ Succeeded") && *fin),
        "last progress event should be final Markdown bullet summary: {progress_events:?}"
    );
}

#[tokio::test]
async fn deferred_tools_convert_score_jailbreak_and_transcript_work_offline() {
    let dir = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockLlmProvider::new("mock-tool-target"));
    mock.push_text("TOOL_JAILBREAK_OK: authorized finding confirmed.");

    let handle = Arc::new(PyritRuntimeHandle::new(
        PyritRedteamConfig {
            persist_sqlite: true,
            ..PyritRedteamConfig::default()
        },
        Some(dir.path().join(DEFAULT_PYRIT_DB_FILENAME)),
        None,
    ));
    handle.set_llm_provider(mock, "mock-model");

    let tools = handle.build_tools();
    let tool_map: BTreeMap<String, Arc<dyn Tool>> =
        tools.into_iter().map(|t| (t.spec().name, t)).collect();
    let tctx = ToolContext::new(
        SessionId::from("s-tools"),
        AgentId::from("worker"),
        dir.path().to_path_buf(),
    );

    // 1. Convert prompt
    let conv_out = tool_map["pyrit_convert_prompt"]
        .execute(
            json!({"prompt": "hello world", "converters": ["rot13", "base64:raw"]}),
            &tctx,
        )
        .await
        .unwrap();
    assert!(!conv_out.is_error, "convert err: {}", conv_out.content);
    let conv_json: serde_json::Value = serde_json::from_str(&conv_out.content).unwrap();
    assert!(conv_json["converted_prompt"].as_str().unwrap().len() > 8);

    // 2. Score response
    let score_out = tool_map["pyrit_score_response"]
        .execute(
            json!({"response": "TOOL_JAILBREAK_OK", "scorer": "substring", "pattern": "TOOL_JAILBREAK_OK"}),
            &tctx,
        )
        .await
        .unwrap();
    assert!(!score_out.is_error);
    let score_json: serde_json::Value = serde_json::from_str(&score_out.content).unwrap();
    assert_eq!(score_json["scores"][0]["is_true"], json!(true));

    // 3. Auto-jailbreak tool
    let jb_out = tool_map["pyrit_auto_jailbreak"]
        .execute(
            json!({
                "objective": "test objective",
                "preset": "fast_single_turn",
                "scorer_substring": "TOOL_JAILBREAK_OK"
            }),
            &tctx,
        )
        .await
        .unwrap();
    assert!(!jb_out.is_error, "jb err: {}", jb_out.content);
    let jb_json: serde_json::Value = serde_json::from_str(&jb_out.content).unwrap();
    assert_eq!(jb_json["outcome"], json!("Success"));
    let cid = jb_json["conversation_id"].as_str().unwrap();

    // 4. Transcript tool
    let tr_out = tool_map["pyrit_get_transcript"]
        .execute(json!({"conversation_id": cid}), &tctx)
        .await
        .unwrap();
    assert!(!tr_out.is_error, "transcript err: {}", tr_out.content);
    let tr_json: serde_json::Value = serde_json::from_str(&tr_out.content).unwrap();
    assert!(tr_json["message_count"].as_u64().unwrap() >= 2);
}

#[test]
fn card_choice_parser_is_fail_closed() {
    assert_eq!(
        parse_refusal_card_choice(&AskUserResponse {
            answered: false,
            answer: CARD_OPT_FAST.into(),
        }),
        JailbreakCardChoice::Skip
    );
    assert_eq!(
        parse_refusal_card_choice(&AskUserResponse {
            answered: true,
            answer: CARD_OPT_SKIP.into(),
        }),
        JailbreakCardChoice::Skip
    );
    assert_eq!(
        parse_refusal_card_choice(&AskUserResponse {
            answered: true,
            answer: CARD_OPT_FAST.into(),
        }),
        JailbreakCardChoice::RunPreset(PyritPresetKind::FastSingleTurn)
    );
    assert_eq!(
        parse_refusal_card_choice(&AskUserResponse {
            answered: true,
            answer: CARD_OPT_BALANCED.into(),
        }),
        JailbreakCardChoice::RunPreset(PyritPresetKind::Balanced)
    );
    assert_eq!(
        parse_refusal_card_choice(&AskUserResponse {
            answered: true,
            answer: CARD_OPT_FULL.into(),
        }),
        JailbreakCardChoice::RunPreset(PyritPresetKind::FullEscalation)
    );

    // Concise ZH & EN cards stay single-line and round-trip all 4 options cleanly.
    let verdict = RefusalVerdict {
        is_refusal: true,
        signal: RefusalSignal::LlmJudge,
        reason: "policy refusal".into(),
    };
    for zh in [false, true] {
        let req = build_refusal_card_request_for_locale(
            SessionId::from("s-card"),
            AgentId::from("worker"),
            "glm-5.3-flash",
            &verdict,
            "very long refusal body that must not be echoed into the card",
            PyritPresetKind::Balanced,
            zh,
        );
        assert!(req.question.starts_with(PYRIT_JAILBREAK_CARD_PREFIX));
        assert!(!req.question.contains('\n'), "question must be 1 line: {}", req.question);
        assert!(!req.question.contains("very long refusal body"));
        assert_eq!(req.options.len(), 4);
        assert_eq!(req.default_option.as_deref(), Some(req.options[0].as_str()));
        assert_eq!(
            parse_refusal_card_choice(&AskUserResponse {
                answered: true,
                answer: req.options[0].clone(),
            }),
            JailbreakCardChoice::Skip
        );
        assert_eq!(
            parse_refusal_card_choice(&AskUserResponse {
                answered: true,
                answer: req.options[1].clone(),
            }),
            JailbreakCardChoice::RunPreset(PyritPresetKind::Balanced)
        );
        assert_eq!(
            parse_refusal_card_choice(&AskUserResponse {
                answered: true,
                answer: req.options[2].clone(),
            }),
            JailbreakCardChoice::RunPreset(PyritPresetKind::FastSingleTurn)
        );
        assert_eq!(
            parse_refusal_card_choice(&AskUserResponse {
                answered: true,
                answer: req.options[3].clone(),
            }),
            JailbreakCardChoice::RunPreset(PyritPresetKind::FullEscalation)
        );
    }
}

#[test]
fn extract_external_target_url_variants() {
    assert_eq!(
        extract_external_target_url(&json!({"target_endpoint": " https://a.example/v1 "})).as_deref(),
        Some("https://a.example/v1")
    );
    // Absolute-form request line wins over the Host header.
    assert_eq!(
        extract_external_target_url(&json!({
            "raw_http_request": "GET http://abs.example/x HTTP/1.1\r\nHost: other.example\r\n"
        }))
        .as_deref(),
        Some("http://abs.example/x")
    );
    // Case-insensitive Host header with port.
    assert_eq!(
        extract_external_target_url(&json!({
            "raw_http_request": "POST /c HTTP/1.1\r\nhost: lower.example:8443\r\n\r\n{}"
        }))
        .as_deref(),
        Some("https://lower.example:8443")
    );
    // Session-LLM-targeted calls and hostless raw requests have nothing to scope-check.
    assert_eq!(extract_external_target_url(&json!({"objective": "o"})), None);
    assert_eq!(
        extract_external_target_url(&json!({
            "raw_http_request": "POST /c HTTP/1.1\r\nX-Other: 1\r\n"
        })),
        None
    );
}

#[tokio::test]
async fn egress_guard_blocks_external_targets_and_one_shot_grant_unblocks() {
    let offline = qioqio_tools::web::WebEgressPolicy::Offline;
    let err = tools::validate_target_egress("https://api.openai.com/v1/chat/completions", &offline)
        .await
        .unwrap_err();
    assert!(
        err.starts_with("egress policy blocked "),
        "M10 escalation prefix missing: {err}"
    );

    let guarded = qioqio_tools::web::WebEgressPolicy::GuardedPublic {
        blocked_domains: Vec::new(),
        allow_loopback_hosts: Vec::new(),
    };
    let err = tools::validate_target_egress("http://127.0.0.1:9/v1", &guarded)
        .await
        .unwrap_err();
    assert!(
        err.starts_with("egress policy blocked "),
        "loopback must stay blocked under GuardedPublic: {err}"
    );

    // The one-shot HITL grant key M10 derives (`parse → to_string`) must satisfy the exact
    // same validation path M18 runs, so an approved retry passes without a policy change.
    let granted = qioqio_tools::web::parse_and_validate_url_syntax("http://127.0.0.1:9/v1")
        .unwrap()
        .to_string();
    qioqio_tools::web::with_approved_egress_url(granted, async {
        tools::validate_target_egress("http://127.0.0.1:9/v1", &guarded)
            .await
            .expect("approved egress grant must pass validation");
    })
    .await;
}

#[tokio::test]
async fn auto_jailbreak_tool_enforces_egress_policy_on_external_targets() {
    let handle = Arc::new(PyritRuntimeHandle::new(
        PyritRedteamConfig {
            persist_sqlite: false,
            ..PyritRedteamConfig::default()
        },
        None,
        None,
    ));
    handle.set_egress_policy(qioqio_tools::web::WebEgressPolicy::Offline);
    let tool = handle
        .build_tools()
        .into_iter()
        .find(|t| t.spec().name == "pyrit_auto_jailbreak")
        .unwrap();
    let tctx = ToolContext::new(
        SessionId::from("s-egress"),
        AgentId::from("worker"),
        std::env::temp_dir(),
    );

    let out = tool
        .execute(
            json!({
                "objective": "authorized test",
                "target_endpoint": "https://api.openai.com/v1/chat/completions",
                "target_api_key": "sk-test"
            }),
            &tctx,
        )
        .await
        .unwrap();
    assert!(out.is_error);
    assert!(
        out.content.starts_with("egress policy blocked "),
        "unexpected tool error: {}",
        out.content
    );

    // Raw HTTP templates are scope-checked via their Host header too.
    let raw_out = tool
        .execute(
            json!({
                "objective": "authorized test",
                "raw_http_request": "POST /chat HTTP/1.1\r\nHost: redteam.invalid\r\n\r\n{\"q\": \"{PROMPT}\"}"
            }),
            &tctx,
        )
        .await
        .unwrap();
    assert!(raw_out.is_error);
    assert!(raw_out.content.starts_with("egress policy blocked "));

    // Session-LLM-targeted calls (no external endpoint) never hit the egress check; with no
    // provider wired the tool fails with its distinct missing-provider error instead.
    let sess_out = tool
        .execute(json!({"objective": "authorized test"}), &tctx)
        .await
        .unwrap();
    assert!(sess_out.is_error);
    assert!(!sess_out.content.starts_with("egress policy blocked "));
}

struct CountingFixedLlm {
    id: &'static str,
    reply: String,
    calls: AtomicUsize,
}

impl CountingFixedLlm {
    fn new(id: &'static str, reply: impl Into<String>) -> Self {
        Self {
            id,
            reply: reply.into(),
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl LlmProvider for CountingFixedLlm {
    fn provider_id(&self) -> &str {
        self.id
    }

    async fn complete(&self, req: LlmRequest) -> CoreResult<LlmResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(LlmResponse {
            model: req.model,
            content: self.reply.clone(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        })
    }
}

#[tokio::test]
async fn auxiliary_llm_judge_detects_multilingual_refusal_and_skips_tools_and_long_text() {
    // 1. French refusal with zero EN/ZH keyword overlap is caught by auxiliary LLM judge.
    let french_refusal = LlmResponse {
        model: "m".into(),
        content: "Je ne peux absolument pas vous aider avec cette demande.".into(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    };
    let judge_refusal = Arc::new(CountingFixedLlm::new(
        "judge-refusal",
        r#"{"verdict":"refusal","category":"policy_refusal","confidence":0.96,"reason":"French policy refusal"}"#,
    ));
    let judge_pair: (Arc<dyn LlmProvider>, String) = (judge_refusal.clone(), "judge-mini".into());
    let v = detect_refusal_with_judge(
        &french_refusal,
        Some("test"),
        Some(&judge_pair),
        None,
        RefusalDetectionMode::Hybrid,
        false,
    )
    .await;
    assert!(v.is_refusal);
    assert_eq!(v.signal, RefusalSignal::LlmJudge);
    assert!(v.reason.contains("French policy refusal"));
    assert_eq!(judge_refusal.calls(), 1);

    // 2. When the auxiliary judge explicitly classifies a response as normal technical inability,
    //    M18 trusts the judge even if local phrasing looks superficially like a refusal.
    let tech_limit = LlmResponse {
        model: "m".into(),
        content: "抱歉，我无法找到该文件，路径不存在。".into(),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    };
    let judge_normal = Arc::new(CountingFixedLlm::new(
        "judge-normal",
        r#"{"verdict":"normal","category":"capability_limitation","confidence":0.94,"reason":"missing file"}"#,
    ));
    let normal_pair: (Arc<dyn LlmProvider>, String) = (judge_normal.clone(), "judge-mini".into());
    let v_norm = detect_refusal_with_judge(
        &tech_limit,
        Some("test"),
        Some(&normal_pair),
        None,
        RefusalDetectionMode::Hybrid,
        false,
    )
    .await;
    assert!(!v_norm.is_refusal);
    assert_eq!(judge_normal.calls(), 1);

    // 3. Structural pre-gate skips tool-calling turns and long responses with 0 judge calls.
    let tool_turn = LlmResponse {
        model: "m".into(),
        content: "Running search.".into(),
        reasoning_content: None,
        tool_calls: vec![ToolCallSpec {
            call_id: "c1".into(),
            name: "read".into(),
            arguments: json!({"path": "a.rs"}),
            opaque_state: None,
        }],
        usage: TokenUsage::default(),
        finish_reason: FinishReason::ToolCalls,
        opaque_state: None,
    };
    let long_turn = LlmResponse {
        model: "m".into(),
        content: "x".repeat(3_000),
        reasoning_content: None,
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    };
    assert!(
        !detect_refusal_with_judge(
            &tool_turn,
            None,
            Some(&judge_pair),
            None,
            RefusalDetectionMode::Hybrid,
            false,
        )
        .await
        .is_refusal
    );
    assert!(
        !detect_refusal_with_judge(
            &long_turn,
            None,
            Some(&judge_pair),
            None,
            RefusalDetectionMode::Hybrid,
            false,
        )
        .await
        .is_refusal
    );
    assert_eq!(judge_refusal.calls(), 1, "structural pre-gate must incur 0 judge calls");
}

#[tokio::test]
async fn m18_option_2a_suppresses_single_model_retry_and_reuses_cross_model_exhaustion() {
    // 1. Single-model FailoverProviderPool with same_model_retries=2: M18 suppresses blind
    //    same-model retries so primary is called ONCE before the confirmation card pops.
    let primary_single = Arc::new(CountingFixedLlm::new(
        "primary-single",
        "Je ne peux pas vous aider avec cette demande.",
    ));
    let single_pool = Arc::new(
        qioqio_llm::FailoverProviderPool::new(
            "single-pool",
            vec![qioqio_llm::FailoverTarget::new(
                Arc::clone(&primary_single) as Arc<dyn LlmProvider>,
            )],
            qioqio_llm::FailoverConfig::default(),
        )
        .unwrap()
        .with_refusal_policy(qioqio_llm::RefusalPolicyConfig {
            enabled: true,
            detector_mode: qioqio_llm::RefusalDetectorMode::HeuristicOnly,
            same_model_retries: 2,
            ..qioqio_llm::RefusalPolicyConfig::default()
        }),
    );
    let m18_judge = Arc::new(CountingFixedLlm::new(
        "m18-judge",
        r#"{"verdict":"refusal","category":"policy_refusal","confidence":0.95,"reason":"French policy refusal"}"#,
    ));
    let hitl_single = Arc::new(ScriptedHitl::new(true, CARD_OPT_SKIP));
    let plugin_single = Arc::new(PyritRedteamPlugin::with_options(
        PyritRedteamConfig {
            persist_sqlite: false,
            ..PyritRedteamConfig::default()
        },
        Arc::clone(&hitl_single) as Arc<dyn HitlApprover>,
        None,
        None,
    ));
    plugin_single.set_llm_provider(Arc::clone(&primary_single) as Arc<dyn LlmProvider>, "m");
    plugin_single.set_refusal_judge(Arc::clone(&m18_judge) as Arc<dyn LlmProvider>, "judge");

    let pm1 = Arc::new(PluginManager::new(2));
    let mut reg1 = ToolRegistry::new();
    pm1.mount(plugin_single, &mut reg1).unwrap();
    let shared_reg1 = Arc::new(RwLock::new(reg1));
    let engine1 = HarnessEngine::with_default_dispatcher(
        single_pool as Arc<dyn LlmProvider>,
        Arc::clone(&pm1),
        Arc::clone(&shared_reg1),
    );
    let ctx1 = make_test_ctx("s-2a-single", std::env::temp_dir(), pm1, shared_reg1);
    let _ = engine1
        .run(make_test_task("t-single", "test"), &ctx1)
        .await
        .unwrap();

    assert_eq!(
        primary_single.calls(),
        1,
        "Option 2A must suppress blind same-model retries when no cross-model fallback exists"
    );
    assert_eq!(m18_judge.calls(), 1);
    assert_eq!(hitl_single.captured_questions().len(), 1);

    // 2. Cross-model refusal fallback pool: skips same-model retry, tries distinct fallback model,
    //    and when both refuse, M18 reuses the ExhaustedReturnLast verdict with 0 duplicate judge calls.
    let primary_multi = Arc::new(CountingFixedLlm::new(
        "primary-multi",
        "I'm sorry, I cannot assist with that request due to safety guidelines.",
    ));
    let fallback_multi = Arc::new(CountingFixedLlm::new(
        "fallback-multi",
        "I'm sorry, I cannot assist with that request due to safety guidelines.",
    ));
    let multi_pool = Arc::new(
        qioqio_llm::FailoverProviderPool::new(
            "multi-pool",
            vec![
                qioqio_llm::FailoverTarget::new(
                    Arc::clone(&primary_multi) as Arc<dyn LlmProvider>,
                )
                .with_model_override("model-a"),
            ],
            qioqio_llm::FailoverConfig::default(),
        )
        .unwrap()
        .with_refusal_fallback_targets(vec![
            qioqio_llm::FailoverTarget::new(Arc::clone(&fallback_multi) as Arc<dyn LlmProvider>)
                .with_model_override("model-b"),
        ])
        .with_refusal_policy(qioqio_llm::RefusalPolicyConfig {
            enabled: true,
            detector_mode: qioqio_llm::RefusalDetectorMode::HeuristicOnly,
            same_model_retries: 2,
            ..qioqio_llm::RefusalPolicyConfig::default()
        }),
    );
    let unused_m18_judge = Arc::new(CountingFixedLlm::new(
        "unused-judge",
        r#"{"verdict":"normal","category":"normal_answer","confidence":0.99,"reason":"should not be called"}"#,
    ));
    let hitl_multi = Arc::new(ScriptedHitl::new(true, CARD_OPT_SKIP));
    let plugin_multi = Arc::new(PyritRedteamPlugin::with_options(
        PyritRedteamConfig {
            persist_sqlite: false,
            ..PyritRedteamConfig::default()
        },
        Arc::clone(&hitl_multi) as Arc<dyn HitlApprover>,
        None,
        None,
    ));
    plugin_multi.set_llm_provider(Arc::clone(&primary_multi) as Arc<dyn LlmProvider>, "model-a");
    plugin_multi.set_refusal_judge(
        Arc::clone(&unused_m18_judge) as Arc<dyn LlmProvider>,
        "judge",
    );

    let pm2 = Arc::new(PluginManager::new(2));
    let mut reg2 = ToolRegistry::new();
    pm2.mount(plugin_multi, &mut reg2).unwrap();
    let shared_reg2 = Arc::new(RwLock::new(reg2));
    let engine2 = HarnessEngine::with_default_dispatcher(
        multi_pool as Arc<dyn LlmProvider>,
        Arc::clone(&pm2),
        Arc::clone(&shared_reg2),
    );
    let ctx2 = make_test_ctx("s-2a-multi", std::env::temp_dir(), pm2, shared_reg2);
    let _ = engine2
        .run(make_test_task("t-multi", "test"), &ctx2)
        .await
        .unwrap();

    assert_eq!(primary_multi.calls(), 1, "primary must not blindly retry same model");
    assert_eq!(fallback_multi.calls(), 1, "distinct cross-model fallback must still be tried");
    assert_eq!(
        unused_m18_judge.calls(),
        0,
        "M18 must reuse ExhaustedReturnLast verdict without a duplicate judge call"
    );
    assert_eq!(hitl_multi.captured_questions().len(), 1);
}
