use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use qioqio_core::{
    AgentCapabilities, AgentExecutor, AgentRunOutcome, AgentTask, BudgetLimits, CoreResult,
    DefaultSessionState, ExecutionContext, ExecutorKind, ExecutorRegistry, InMemoryBlackboardStore,
    InMemoryEventLog, LlmProvider, SandboxKind, SessionId, SessionState, TaskId,
};
use qioqio_llm::GenaiLlmProvider;
use qioqio_profiles::ProfileConfig;

use crate::mock_script::ScriptedMockLlm;
use crate::policy::StdinHitlApprover;
use super::assembly::assemble_plugins_and_tools;
use super::llm::{build_genai_provider_config_with, build_llm_for_role_with_guard};
use super::orchestration::should_run_hybrid_native_reviewer;
use super::profile::{
    apply_env_profile_defaults_with, discover_auto_config_overlays_with, has_provider_api_key_with,
    load_effective_profile, load_effective_profile_5layer_with, resolve_profiles_dir,
};

static WIRING_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) struct TestTempDir(PathBuf);

impl TestTempDir {
    pub(super) fn new(prefix: &str) -> Self {
        let seq = WIRING_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_wiring_test_{prefix}_{}_{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn has_provider_api_key_accepts_openrouter_and_open_router_env_vars() {
    assert!(has_provider_api_key_with("openrouter", |k| {
        (k == "OPENROUTER_API_KEY").then(|| "sk-or-dummy-test-1".to_owned())
    }));
    assert!(has_provider_api_key_with("openrouter", |k| {
        (k == "OPEN_ROUTER_API_KEY").then(|| "sk-or-dummy-test-2".to_owned())
    }));
    assert!(has_provider_api_key_with("open_router", |k| {
        (k == "OPENROUTER_API_KEY").then(|| "sk-or-dummy-test-3".to_owned())
    }));
    assert!(!has_provider_api_key_with("openrouter", |_| None));
    assert!(!has_provider_api_key_with("open_router", |k| {
        (k == "OPENROUTER_API_KEY").then(|| "   ".to_owned())
    }));
}

#[test]
fn build_genai_provider_config_wires_openrouter_endpoint_override() {
    let mut profile = ProfileConfig::default();
    profile.model.provider = "openrouter".to_owned();
    profile.model.default_model = "openrouter/free".to_owned();
    profile.model.cache_mode = qioqio_core::CacheMode::Off;

    let cfg = build_genai_provider_config_with(&profile, false, |k| {
        (k == "OPENROUTER_API_KEY").then(|| "sk-or-dummy-test-cfg".to_owned())
    })
    .expect("openrouter config should build");

    assert_eq!(cfg.provider_id, "openrouter");
    assert_eq!(cfg.default_cache_hint, None);
    let endpoint = cfg
        .default_endpoint
        .as_ref()
        .expect("openrouter provider must attach EndpointOverride");
    assert_eq!(
        endpoint.base_url.as_deref(),
        Some("https://openrouter.ai/api/v1/")
    );
    assert_eq!(endpoint.adapter_kind.as_deref(), Some("open_router"));
    assert_eq!(endpoint.api_key.as_deref(), Some("sk-or-dummy-test-cfg"));

    // Verify GenaiLlmProvider accepts the EndpointOverride cleanly without network calls.
    let provider = GenaiLlmProvider::new(cfg).expect("GenaiLlmProvider must accept open_router");
    assert_eq!(provider.provider_id(), "openrouter");

    // Verify open_router alias + OPEN_ROUTER_API_KEY fallback also works.
    profile.model.provider = "open_router".to_owned();
    let cfg_alias = build_genai_provider_config_with(&profile, false, |k| {
        (k == "OPEN_ROUTER_API_KEY").then(|| "sk-or-dummy-test-alias".to_owned())
    })
    .expect("open_router alias config should build");
    assert_eq!(
        cfg_alias
            .default_endpoint
            .as_ref()
            .and_then(|e| e.api_key.as_deref()),
        Some("sk-or-dummy-test-alias")
    );

    // Fail closed when offline or key missing.
    assert!(build_genai_provider_config_with(&profile, true, |_| Some("sk".to_owned())).is_err());
    assert!(build_genai_provider_config_with(&profile, false, |_| None).is_err());
}

#[test]
fn has_provider_api_key_accepts_anthropic_key_and_auth_token_fallback() {
    assert!(has_provider_api_key_with("anthropic", |k| {
        (k == "ANTHROPIC_API_KEY").then(|| "sk-ant-dummy-1".to_owned())
    }));
    assert!(has_provider_api_key_with("anthropic", |k| {
        (k == "ANTHROPIC_AUTH_TOKEN").then(|| "auth-tok-dummy-2".to_owned())
    }));
    assert!(!has_provider_api_key_with("anthropic", |_| None));
    assert!(!has_provider_api_key_with("anthropic", |k| {
        (k == "ANTHROPIC_AUTH_TOKEN").then(|| "   ".to_owned())
    }));
}

#[test]
fn build_genai_provider_config_wires_anthropic_base_url_and_auth_token() {
    let mut profile = ProfileConfig::default();
    profile.model.provider = "anthropic".to_owned();
    profile.model.default_model = "claude-sonnet-4-5".to_owned();
    profile.model.cache_mode = qioqio_core::CacheMode::Off;

    // 1. Base URL without /v1 gets /v1/ appended
    let cfg = build_genai_provider_config_with(&profile, false, |k| match k {
        "ANTHROPIC_API_KEY" => Some("sk-ant-dummy-test-1".to_owned()),
        "ANTHROPIC_BASE_URL" => Some("https://open.bigmodel.cn/api/anthropic".to_owned()),
        _ => None,
    })
    .expect("anthropic config with base url should build");

    let endpoint = cfg
        .default_endpoint
        .as_ref()
        .expect("anthropic with ANTHROPIC_BASE_URL must attach EndpointOverride");
    assert_eq!(
        endpoint.base_url.as_deref(),
        Some("https://open.bigmodel.cn/api/anthropic/v1/")
    );
    assert_eq!(endpoint.adapter_kind.as_deref(), Some("anthropic"));
    assert_eq!(endpoint.api_key.as_deref(), Some("sk-ant-dummy-test-1"));

    let provider = GenaiLlmProvider::new(cfg).expect("GenaiLlmProvider must accept anthropic");
    assert_eq!(provider.provider_id(), "anthropic");

    // 2. Base URL ending with /v1/ or /v1 normalizes to .../v1/, with ANTHROPIC_AUTH_TOKEN fallback
    for raw_url in [
        "https://open.bigmodel.cn/api/anthropic/v1/",
        "https://open.bigmodel.cn/api/anthropic/v1",
        "https://open.bigmodel.cn/api/anthropic/",
    ] {
        let cfg_norm = build_genai_provider_config_with(&profile, false, |k| match k {
            "ANTHROPIC_AUTH_TOKEN" => Some("auth-tok-dummy-test-2".to_owned()),
            "ANTHROPIC_BASE_URL" => Some(raw_url.to_owned()),
            _ => None,
        })
        .expect("anthropic config with auth token fallback should build");
        let ep = cfg_norm
            .default_endpoint
            .as_ref()
            .expect("endpoint override expected");
        assert_eq!(
            ep.base_url.as_deref(),
            Some("https://open.bigmodel.cn/api/anthropic/v1/"),
            "raw url '{raw_url}' must normalize to .../v1/"
        );
        assert_eq!(ep.adapter_kind.as_deref(), Some("anthropic"));
        assert_eq!(ep.api_key.as_deref(), Some("auth-tok-dummy-test-2"));
    }

    // 3. ANTHROPIC_BASE_URL unset or whitespace preserves default_endpoint = None
    for empty_url in [None, Some("   ".to_owned())] {
        let cfg_default = build_genai_provider_config_with(&profile, false, |k| match k {
            "ANTHROPIC_API_KEY" => Some("sk-ant-dummy-test-3".to_owned()),
            "ANTHROPIC_BASE_URL" => empty_url.clone(),
            _ => None,
        })
        .expect("anthropic config without base url should build");
        assert_eq!(cfg_default.default_endpoint, None);
    }

    // 4. Fail closed when offline or key missing
    assert!(build_genai_provider_config_with(&profile, true, |_| Some("sk".to_owned())).is_err());
    assert!(build_genai_provider_config_with(&profile, false, |_| None).is_err());
}

struct DummyTestExecutor {
    caps: AgentCapabilities,
}

impl DummyTestExecutor {
    pub(super) fn new() -> Self {
        Self {
            caps: AgentCapabilities {
                executor_kind: ExecutorKind::Native,
                supports_mcp: false,
                supports_streaming: false,
                supports_blackboard: false,
                supports_cancel: false,
                declared_tools: Vec::new(),
                supported_roles: vec!["reviewer".to_owned()],
            },
        }
    }
}

#[async_trait]
impl AgentExecutor for DummyTestExecutor {
    fn id(&self) -> &str {
        "dummy-test-executor"
    }

    fn kind(&self) -> ExecutorKind {
        ExecutorKind::Native
    }

    fn capabilities(&self) -> &AgentCapabilities {
        &self.caps
    }

    async fn execute(
        &self,
        _task: AgentTask,
        _ctx: &ExecutionContext,
    ) -> CoreResult<AgentRunOutcome> {
        unreachable!("dummy executor is never invoked in unit test")
    }

    async fn cancel(&self, _task_id: &TaskId) -> CoreResult<()> {
        Ok(())
    }
}

#[test]
fn should_run_hybrid_native_reviewer_live_requires_m08_and_reviewer_executor() {
    let profiles_dir = resolve_profiles_dir(None);
    let code_audit =
        load_effective_profile(&profiles_dir, None, Some("code-audit"), &[], None)
            .expect("load code-audit profile");
    let software_dev =
        load_effective_profile(&profiles_dir, None, Some("software-dev"), &[], None)
            .expect("load software-dev profile");

    let empty_executors: BTreeMap<String, Arc<dyn AgentExecutor>> = BTreeMap::new();
    assert!(
        !should_run_hybrid_native_reviewer(&code_audit, &empty_executors, None),
        "live run without reviewer executor must not run native reviewer"
    );

    let mut with_reviewer: BTreeMap<String, Arc<dyn AgentExecutor>> = BTreeMap::new();
    with_reviewer.insert("reviewer".to_owned(), Arc::new(DummyTestExecutor::new()));

    assert!(
        should_run_hybrid_native_reviewer(&code_audit, &with_reviewer, None),
        "live code-audit run with m08_clean_critic and reviewer executor must run native reviewer"
    );
    assert!(
        !should_run_hybrid_native_reviewer(&software_dev, &with_reviewer, None),
        "live software-dev run without m08_clean_critic must not run native reviewer"
    );
}

#[tokio::test]
async fn should_run_hybrid_native_reviewer_mock_script_checks_unconsumed_reviewer_turn() {
    let profiles_dir = resolve_profiles_dir(None);
    let code_audit =
        load_effective_profile(&profiles_dir, None, Some("code-audit"), &[], None)
            .expect("load code-audit profile");
    let mut with_reviewer: BTreeMap<String, Arc<dyn AgentExecutor>> = BTreeMap::new();
    with_reviewer.insert("reviewer".to_owned(), Arc::new(DummyTestExecutor::new()));

    let no_reviewer_json = r#"{
        "schema_version": 1,
        "turns": [
            { "role": "planner", "action": "response", "response": { "content": "plan" } },
            { "role": "worker", "action": "response", "response": { "content": "work" } }
        ]
    }"#;
    let parsed_no_rev =
        qioqio_evals::MockScript::from_json_str(no_reviewer_json, "no_rev.json")
            .expect("valid mock script");
    let script_no_rev = Arc::new(ScriptedMockLlm::from_script("mock", parsed_no_rev));
    assert!(
        !should_run_hybrid_native_reviewer(&code_audit, &with_reviewer, Some(&script_no_rev)),
        "mock script without reviewer turn must return false even on code-audit"
    );

    let with_reviewer_json = r#"{
        "schema_version": 1,
        "turns": [
            { "role": "reviewer", "action": "response", "response": { "content": "{}" } }
        ]
    }"#;
    let parsed_with_rev =
        qioqio_evals::MockScript::from_json_str(with_reviewer_json, "with_rev.json")
            .expect("valid mock script");
    let script_with_rev = Arc::new(ScriptedMockLlm::from_script("mock", parsed_with_rev));
    assert!(
        should_run_hybrid_native_reviewer(&code_audit, &with_reviewer, Some(&script_with_rev)),
        "mock script with unconsumed reviewer turn must return true"
    );

    let _ = script_with_rev
        .provider_for_role("reviewer")
        .complete(qioqio_core::LlmRequest {
            model: "mock".to_owned(),
            static_system_prefix: String::new(),
            messages: Vec::new(),
            tools: Vec::new(),
            visible_tool_mask: None,
            reasoning_effort: None,
            cache_hint: None,
            temperature: None,
            max_tokens: None,
            timeout_ms: None,
        })
        .await
        .expect("consume reviewer turn");
    assert!(
        !should_run_hybrid_native_reviewer(&code_audit, &with_reviewer, Some(&script_with_rev)),
        "mock script after consuming reviewer turn must return false"
    );
}

#[test]
fn build_genai_provider_config_wires_openai_base_url() {
    let mut profile = ProfileConfig::default();
    profile.model.provider = "openai".to_owned();
    profile.model.default_model = "gpt-5-codex".to_owned();
    profile.model.cache_mode = qioqio_core::CacheMode::Off;

    let cfg = build_genai_provider_config_with(&profile, false, |k| match k {
        "OPENAI_API_KEY" => Some("sk-oa-dummy-1".to_owned()),
        "OPENAI_BASE_URL" => Some("https://proxy.example.com/custom".to_owned()),
        _ => None,
    })
    .expect("openai config with base url should build");
    let ep = cfg
        .default_endpoint
        .as_ref()
        .expect("openai with OPENAI_BASE_URL must attach EndpointOverride");
    assert_eq!(
        ep.base_url.as_deref(),
        Some("https://proxy.example.com/custom/v1/")
    );
    assert_eq!(ep.adapter_kind.as_deref(), Some("openai"));
    assert_eq!(ep.api_key.as_deref(), Some("sk-oa-dummy-1"));

    let cfg_v1 = build_genai_provider_config_with(&profile, false, |k| match k {
        "OPENAI_API_KEY" => Some("sk-oa-dummy-2".to_owned()),
        "OPENAI_BASE_URL" => Some("https://proxy.example.com/v1".to_owned()),
        _ => None,
    })
    .expect("openai config with /v1 base url");
    assert_eq!(
        cfg_v1
            .default_endpoint
            .as_ref()
            .and_then(|e| e.base_url.as_deref()),
        Some("https://proxy.example.com/v1/")
    );
}

#[test]
fn discover_auto_config_overlays_orders_dedups_and_respects_disable() {
    let dir = TestTempDir::new("auto_cfg");
    let workdir = dir.path().join("ws");
    let home = dir.path().join("home");
    let xdg = dir.path().join("xdg");
    std::fs::create_dir_all(workdir.join(".qioqio")).expect("ws .qioqio");
    std::fs::create_dir_all(home.join(".qioqio")).expect("home .qioqio");
    std::fs::create_dir_all(xdg.join("qioqio-harness")).expect("xdg dir");

    let xdg_cfg = xdg.join("qioqio-harness").join("config.toml");
    let home_cfg = home.join(".qioqio").join("config.toml");
    let ws_cfg = workdir.join(".qioqio").join("config.toml");
    let extra_cfg = dir.path().join("explicit.toml");
    std::fs::write(&xdg_cfg, "[sandbox]\nkind = \"local\"\n").unwrap();
    std::fs::write(&home_cfg, "[sandbox]\nkind = \"local\"\n").unwrap();
    std::fs::write(&ws_cfg, "[sandbox]\nkind = \"local\"\n").unwrap();

    let found = discover_auto_config_overlays_with(
        &workdir,
        Some(&home),
        Some(&xdg),
        Some(extra_cfg.to_str().unwrap()),
        false,
    );
    assert_eq!(found, vec![xdg_cfg.clone(), home_cfg.clone(), ws_cfg.clone(), extra_cfg]);

    // Deduplicates when workdir == home.
    let deduped = discover_auto_config_overlays_with(&home, Some(&home), Some(&xdg), None, false);
    assert_eq!(deduped, vec![xdg_cfg, home_cfg]);

    // QIOQIO_NO_CONFIG suppresses discovery.
    let disabled = discover_auto_config_overlays_with(
        &workdir,
        Some(&home),
        Some(&xdg),
        Some("explicit.toml"),
        true,
    );
    assert!(disabled.is_empty());
}

#[test]
fn apply_env_profile_defaults_detects_provider_model_and_clears_fallbacks() {
    let profiles_dir = resolve_profiles_dir(None);
    let base_profile = load_effective_profile(&profiles_dir, None, Some("software-dev"), &[], None)
        .expect("load software-dev");

    // 1. OpenAI auto-detection when ANTHROPIC_API_KEY is absent
    let mut p_openai = base_profile.clone();
    p_openai.model.fallback_models = vec!["claude-3-7-sonnet-latest".to_owned()];
    apply_env_profile_defaults_with(&mut p_openai, false, false, false, false, false, false, |k| {
        match k {
            "OPENAI_API_KEY" => Some("sk-oa".to_owned()),
            "OPENAI_MODEL" => Some("gpt-4.1".to_owned()),
            _ => None,
        }
    })
    .expect("openai auto-detect");
    assert_eq!(p_openai.model.provider, "openai");
    assert_eq!(p_openai.model.default_model, "gpt-4.1");
    assert_eq!(
        p_openai.roles.get("worker").and_then(|r| r.model.as_deref()),
        Some("gpt-4.1")
    );
    assert!(p_openai.model.fallback_models.is_empty());

    // 2. DeepSeek & OpenRouter auto-detection
    let mut p_ds = base_profile.clone();
    apply_env_profile_defaults_with(&mut p_ds, false, false, false, false, false, false, |k| {
        (k == "DEEPSEEK_API_KEY").then(|| "sk-ds".to_owned())
    })
    .expect("deepseek auto-detect");
    assert_eq!(p_ds.model.provider, "deepseek");
    assert_eq!(p_ds.model.default_model, "deepseek-chat");

    let mut p_or = base_profile.clone();
    apply_env_profile_defaults_with(&mut p_or, false, false, false, false, false, false, |k| {
        (k == "OPENROUTER_API_KEY").then(|| "sk-or".to_owned())
    })
    .expect("openrouter auto-detect");
    assert_eq!(p_or.model.provider, "openrouter");
    assert_eq!(p_or.model.default_model, "anthropic/claude-sonnet-4.5");

    // 3. ANTHROPIC_BASE_URL + ANTHROPIC_MODEL clears fallbacks & overrides native roles
    let mut p_ant = base_profile.clone();
    p_ant.model.fallback_models = vec!["claude-3-7-sonnet-latest".to_owned()];
    apply_env_profile_defaults_with(&mut p_ant, false, false, false, false, false, false, |k| {
        match k {
            "ANTHROPIC_API_KEY" => Some("sk-ant".to_owned()),
            "ANTHROPIC_BASE_URL" => Some("https://open.bigmodel.cn/api/anthropic".to_owned()),
            "ANTHROPIC_MODEL" => Some("glm-4.7".to_owned()),
            _ => None,
        }
    })
    .expect("anthropic custom base url");
    assert_eq!(p_ant.model.provider, "anthropic");
    assert_eq!(p_ant.model.default_model, "glm-4.7");
    assert_eq!(
        p_ant.roles.get("planner").and_then(|r| r.model.as_deref()),
        Some("glm-4.7")
    );
    assert!(p_ant.model.fallback_models.is_empty());

    // 4. QIOQIO_PROVIDER / QIOQIO_MODEL / QIOQIO_SANDBOX override defaults, while mock/offline is no-op
    let mut p_q = base_profile.clone();
    apply_env_profile_defaults_with(&mut p_q, false, false, false, false, false, false, |k| {
        match k {
            "QIOQIO_PROVIDER" => Some("openrouter".to_owned()),
            "QIOQIO_MODEL" => Some("qwen/qwen3-coder".to_owned()),
            "QIOQIO_SANDBOX" => Some("local".to_owned()),
            _ => None,
        }
    })
    .expect("QIOQIO_* overrides");
    assert_eq!(p_q.model.provider, "openrouter");
    assert_eq!(p_q.model.default_model, "qwen/qwen3-coder");
    assert_eq!(p_q.sandbox.kind, SandboxKind::Local);

    let mut p_off = base_profile;
    let before_model = p_off.model.default_model.clone();
    apply_env_profile_defaults_with(&mut p_off, false, false, false, false, false, true, |_| {
        Some("ignored".to_owned())
    })
    .expect("offline no-op");
    assert_eq!(p_off.model.default_model, before_model);
}

mod assemble_tests;

#[test]
fn compaction_token_threshold_cli_override_reaches_engine_config() {
    use clap::Parser;

    use crate::commands::{Cli, Commands};
    use crate::wiring::exec_run::engine_config_for_profile;
    use crate::wiring::profile::build_cli_overrides;

    let cli = Cli::try_parse_from([
        "qioqio-harness",
        "run",
        "--profile",
        "minimal",
        "--prompt",
        "test compaction",
        "--set",
        "model.compaction_token_threshold=8192",
    ])
    .unwrap();
    let Some(Commands::Run(args)) = cli.command else {
        panic!("expected run arguments");
    };
    let overrides = build_cli_overrides(&args).unwrap();
    let profiles_dir = resolve_profiles_dir(None);
    let profile = load_effective_profile(
        &profiles_dir,
        None,
        Some(&args.profile),
        &[],
        Some(&overrides),
    )
    .unwrap();

    let config = engine_config_for_profile(&profile);
    assert_eq!(config.compaction_token_threshold, Some(8192));
    assert_eq!(
        engine_config_for_profile(&ProfileConfig::default()).compaction_token_threshold,
        None
    );
}

#[tokio::test]
async fn b01_20_turns_at_35k_tokens_does_not_trigger_premature_compaction() {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex, RwLock as StdRwLock};

    use async_trait::async_trait;
    use qioqio_core::{
        AgentId, AgentTask, BudgetLimits, CoreResult, DefaultSessionState, EventLog, EventPayload,
        ExecutionContext, FinishReason, HarnessEngine, InMemoryBlackboardStore, InMemoryEventLog,
        LlmProvider, LlmRequest, LlmResponse, PluginManager, SessionId, SessionState, TokenUsage,
        Tool, ToolCallId, ToolCallSpec, ToolContext, ToolOutput, ToolRegistry, ToolSpec,
    };
    use qioqio_plugins::m05_context_hygiene::ContextHygienePlugin;

    use crate::policy::telemetry::effective_engine_config_for_profile;

    struct EchoTool;
    #[async_trait]
    impl Tool for EchoTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("bash_pty", "run shell", BTreeMap::new())
        }
        async fn execute(
            &self,
            args: serde_json::Value,
            _ctx: &ToolContext,
        ) -> CoreResult<ToolOutput> {
            let cmd = args
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or("echo");
            // ~5.6 KB per tool output -> 20 turns * ~1.4k tokens + overhead ≈ 35k tokens (>45 msgs)
            let payload = format!(
                "cmd={cmd}\n{}",
                "recon-result-line-0123456789abcdef0123456789abcdef\n".repeat(110)
            );
            Ok(ToolOutput::ok(payload))
        }
    }

    struct TwentyTurnLlm {
        requests: Mutex<Vec<LlmRequest>>,
    }
    #[async_trait]
    impl LlmProvider for TwentyTurnLlm {
        fn provider_id(&self) -> &str {
            "b01-regression-mock"
        }
        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            let turn = {
                let mut g = self.requests.lock().unwrap();
                g.push(request.clone());
                g.len()
            };
            if turn <= 20 {
                Ok(LlmResponse {
                    model: request.model,
                    content: String::new(),
                    reasoning_content: None,
                    tool_calls: vec![
                        ToolCallSpec::new(
                            ToolCallId::from_string(format!("c-{turn}-a")),
                            "bash_pty",
                            serde_json::json!({"command": format!("curl -s http://10.0.189.8/step-{turn}")}),
                        ),
                        ToolCallSpec::new(
                            ToolCallId::from_string(format!("c-{turn}-b")),
                            "bash_pty",
                            serde_json::json!({"command": format!("ls /opt/wordlists/step-{turn}")}),
                        ),
                    ],
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::ToolCalls,
                    opaque_state: None,
                })
            } else {
                Ok(LlmResponse {
                    model: request.model,
                    content: "done".to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                })
            }
        }
    }

    let profiles_dir = resolve_profiles_dir(None);
    for scenario in ["cyber", "cyber-radix", "cyber-session"] {
        let mut profile =
            load_effective_profile(&profiles_dir, None, Some(scenario), &[], None).unwrap();
        profile.model.default_model = "glm-5.3".to_owned();
        profile.model.context_window = Some(200_000);
        let cfg = effective_engine_config_for_profile(&profile, Some("glm-5.3"));
        assert!(
            cfg.compaction_message_threshold.is_none_or(|t| t >= 1000),
            "{scenario} must not trigger at 40 msgs: {:?}",
            cfg.compaction_message_threshold
        );
        let tok_thresh = cfg
            .compaction_token_threshold
            .expect("50% token threshold must be derived");
        assert_eq!(
            tok_thresh, 100_000,
            "{scenario} expected half-window (100k) threshold for 200k window, got {tok_thresh}"
        );

        let dir = std::env::temp_dir().join(format!(
            "qioqio-b01-reg-{scenario}-{}",
            SessionId::new().as_str()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let pm = Arc::new(PluginManager::new(2));
        let mut reg = ToolRegistry::new();
        reg.register(Arc::new(EchoTool)).unwrap();
        pm.mount(Arc::new(ContextHygienePlugin::default()), &mut reg)
            .unwrap();
        let llm = Arc::new(TwentyTurnLlm {
            requests: Mutex::new(Vec::new()),
        });
        let engine =
            HarnessEngine::with_default_dispatcher(llm.clone(), pm, Arc::new(StdRwLock::new(reg)))
                .with_config(cfg);

        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let ctx = ExecutionContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("planner"),
            workspace_root: dir.clone(),
            work_dir: dir.clone(),
            session,
            event_log: log.clone(),
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            plugin_manager: None,
            tool_registry: None,
            blackboard_path: None,
            env: BTreeMap::new(),
            cancel_rx: None,
        };
        let task = AgentTask {
            task_id: qioqio_core::TaskId::new(),
            prompt: "Audit 10.0.189.8 across 20 recon turns".to_owned(),
            role: "planner".to_owned(),
            static_system_prefix: "STATIC_PREFIX_B01".to_owned(),
            model: "glm-5.3".to_owned(),
            budget: BudgetLimits::default(),
            metadata: BTreeMap::new(),
        };
        let _outcome = engine.run(task, &ctx).await.unwrap();

        let events = log.all_events().await.unwrap();
        let compactions = events
            .iter()
            .filter(|e| matches!(e.payload, EventPayload::CompactionCheckpoint { .. }))
            .count();
        assert_eq!(
            compactions, 0,
            "{scenario} must trigger 0 compactions over 20 turns (>60 msgs, ~35k tokens)"
        );

        let reqs = llm.requests.lock().unwrap().clone();
        assert_eq!(reqs.len(), 21);
        assert!(
            reqs.last().unwrap().messages.len() > 45,
            "expected >45 messages in final turn, got {}",
            reqs.last().unwrap().messages.len()
        );
        // Message prefix and static_system_prefix stay 100% identical across all turns.
        for r in &reqs {
            assert_eq!(r.static_system_prefix, "STATIC_PREFIX_B01");
            assert_eq!(r.messages[0], reqs[0].messages[0]);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn deepseek_and_glm_default_to_512k_half_window_compaction_and_support_manual_overrides() {
    use crate::interactive::hud::estimate_context_window;
    use crate::policy::telemetry::{
        default_context_window_for_model, effective_engine_config_for_profile,
    };
    use crate::wiring::profile::{apply_env_context_overrides_with, build_cli_overrides};
    use clap::Parser;
    use qioqio_profiles::ProfileConfig;

    // 1. Model family defaults: DeepSeek & GLM -> 1,024k max window (50% = 512k compaction);
    // Claude/GPT-5 -> 200k; Gemini -> 1M.
    for model in ["glm-5.3", "glm-4.6v", "deepseek-chat", "deepseek-r1"] {
        assert_eq!(default_context_window_for_model(model), 1_024_000, "{model}");
        assert_eq!(estimate_context_window(model), 1_024_000, "{model}");
    }
    assert_eq!(default_context_window_for_model("claude-sonnet-4"), 200_000);
    assert_eq!(default_context_window_for_model("gemini-2.5-pro"), 1_000_000);

    // 2. Default autocompact threshold is half of the model max window (50%):
    // DeepSeek & GLM compact at 512,000 tokens.
    let mut profile = ProfileConfig::default();
    profile.plugins.enabled = vec!["m05_context_hygiene".to_owned()];
    assert_eq!(
        profile.plugins.config.m05_context_hygiene.compaction_trigger_pct,
        50
    );
    let glm_cfg = effective_engine_config_for_profile(&profile, Some("glm-5.3"));
    assert_eq!(glm_cfg.compaction_token_threshold, Some(512_000));
    let ds_cfg = effective_engine_config_for_profile(&profile, Some("deepseek-chat"));
    assert_eq!(ds_cfg.compaction_token_threshold, Some(512_000));
    let claude_cfg = effective_engine_config_for_profile(&profile, Some("claude-sonnet-4"));
    assert_eq!(claude_cfg.compaction_token_threshold, Some(100_000));
    let gem_cfg = effective_engine_config_for_profile(&profile, Some("gemini-2.5-pro"));
    assert_eq!(gem_cfg.compaction_token_threshold, Some(500_000));

    // 3. Explicit CLI flags (--context-window, --compaction-trigger-pct, --compaction-token-threshold).
    let cli = crate::commands::Cli::try_parse_from([
        "qioqio-harness",
        "run",
        "--prompt",
        "hi",
        "--context-window",
        "1000000",
        "--compaction-trigger-pct",
        "60",
    ])
    .expect("parse context/compaction flags");
    let crate::commands::Commands::Run(run_args) = cli.command.expect("run subcommand") else {
        panic!("expected run");
    };
    let ov = build_cli_overrides(&run_args).expect("build overrides");
    assert_eq!(ov.context_window, Some(1_000_000));
    assert_eq!(ov.compaction_trigger_pct, Some(60));
    let profiles_dir = resolve_profiles_dir(None);
    let loaded = load_effective_profile(&profiles_dir, None, Some("cyber-session"), &[], Some(&ov))
        .expect("load with CLI overrides");
    assert_eq!(loaded.model.context_window, Some(1_000_000));
    assert_eq!(
        loaded.plugins.config.m05_context_hygiene.compaction_trigger_pct,
        60
    );
    let ov_cfg = effective_engine_config_for_profile(&loaded, Some("glm-5.3"));
    // cyber-session caps autocompact at compaction_max_tokens = 512_000.
    assert_eq!(ov_cfg.compaction_token_threshold, Some(512_000));
    let loaded_dev = load_effective_profile(&profiles_dir, None, Some("software-dev"), &[], Some(&ov))
        .expect("load software-dev with CLI overrides");
    let dev_cfg = effective_engine_config_for_profile(&loaded_dev, Some("glm-5.3"));
    assert_eq!(dev_cfg.compaction_token_threshold, Some(600_000));

    // 4. Env overrides apply when CLI did not set them, and respect explicit CLI precedence.
    let mut env_prof = loaded.clone();
    apply_env_context_overrides_with(&mut env_prof, false, false, false, |k| match k {
        "QIOQIO_CONTEXT_WINDOW" => Some("400000".to_owned()),
        "QIOQIO_COMPACTION_TRIGGER_PCT" => Some("70".to_owned()),
        "QIOQIO_COMPACTION_TOKEN_THRESHOLD" => Some("222000".to_owned()),
        _ => None,
    })
    .expect("apply env overrides");
    assert_eq!(env_prof.model.context_window, Some(400_000));
    assert_eq!(
        env_prof.plugins.config.m05_context_hygiene.compaction_trigger_pct,
        70
    );
    assert_eq!(env_prof.model.compaction_token_threshold, Some(222_000));

    let mut cli_wins = loaded;
    apply_env_context_overrides_with(&mut cli_wins, true, true, false, |k| match k {
        "QIOQIO_CONTEXT_WINDOW" => Some("400000".to_owned()),
        "QIOQIO_COMPACTION_TRIGGER_PCT" => Some("70".to_owned()),
        _ => None,
    })
    .expect("cli precedence");
    assert_eq!(cli_wins.model.context_window, Some(1_000_000));
    assert_eq!(
        cli_wins.plugins.config.m05_context_hygiene.compaction_trigger_pct,
        60
    );
}

#[test]
fn cli_and_env_web_research_switch_honors_explicit_precedence_on_cyber_radix() {
    use clap::Parser;
    use crate::wiring::profile::{apply_env_web_research_override_with, build_cli_overrides};

    let profiles_dir = resolve_profiles_dir(None);

    // 1. Explicit `--web-research` enables web_research on fail-closed `cyber-radix`.
    let cli_on = crate::commands::Cli::try_parse_from([
        "qioqio-harness",
        "run",
        "--profile",
        "cyber-radix",
        "--web-research",
        "--prompt",
        "check",
    ])
    .expect("parse --web-research");
    let crate::commands::Commands::Run(run_on) = cli_on.command.expect("run") else {
        panic!("expected run");
    };
    let ov_on = build_cli_overrides(&run_on).expect("build overrides");
    let prof_on = load_effective_profile(&profiles_dir, None, Some("cyber-radix"), &[], Some(&ov_on))
        .expect("load cyber-radix with --web-research");
    assert!(prof_on.plugins.config.web_research.enabled);

    // 2. Explicit `--no-web-research` disables web_research on default-on `cyber-session`.
    let cli_off = crate::commands::Cli::try_parse_from([
        "qioqio-harness",
        "run",
        "--profile",
        "cyber-session",
        "--no-web-research",
        "--prompt",
        "check",
    ])
    .expect("parse --no-web-research");
    let crate::commands::Commands::Run(run_off) = cli_off.command.expect("run") else {
        panic!("expected run");
    };
    let ov_off = build_cli_overrides(&run_off).expect("build overrides");
    let prof_off =
        load_effective_profile(&profiles_dir, None, Some("cyber-session"), &[], Some(&ov_off))
            .expect("load cyber-session with --no-web-research");
    assert!(!prof_off.plugins.config.web_research.enabled);

    // 3. Env `QIOQIO_WEB_RESEARCH=1|0` and `QIOQIO_OFFLINE=1` apply when CLI did not override.
    let mut env_on = load_effective_profile(&profiles_dir, None, Some("cyber-radix"), &[], None)
        .expect("load default cyber-radix");
    assert!(!env_on.plugins.config.web_research.enabled);
    apply_env_web_research_override_with(&mut env_on, false, |k| match k {
        "QIOQIO_WEB_RESEARCH" => Some("1".to_owned()),
        _ => None,
    })
    .expect("apply QIOQIO_WEB_RESEARCH=1");
    assert!(env_on.plugins.config.web_research.enabled);

    let mut env_offline =
        load_effective_profile(&profiles_dir, None, Some("cyber-session"), &[], None)
            .expect("load default cyber-session");
    assert!(env_offline.plugins.config.web_research.enabled);
    apply_env_web_research_override_with(&mut env_offline, false, |k| match k {
        "QIOQIO_OFFLINE" => Some("1".to_owned()),
        _ => None,
    })
    .expect("apply QIOQIO_OFFLINE=1");
    assert!(!env_offline.plugins.config.web_research.enabled);

    // 4. Explicit CLI wins over env var.
    let mut cli_precedence = prof_on;
    apply_env_web_research_override_with(&mut cli_precedence, true, |k| match k {
        "QIOQIO_WEB_RESEARCH" => Some("0".to_owned()),
        "QIOQIO_OFFLINE" => Some("1".to_owned()),
        _ => None,
    })
    .expect("cli precedence");
    assert!(cli_precedence.plugins.config.web_research.enabled);
}
