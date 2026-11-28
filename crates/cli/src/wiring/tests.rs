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

#[test]
fn load_effective_profile_5layer_with_respects_order_and_no_config() {
    let dir = TestTempDir::new("5layer_wiring");
    let profiles_dir = resolve_profiles_dir(None);
    let qioqio_home = dir.path().join("qioqio_home");
    let workdir = dir.path().join("ws");
    std::fs::create_dir_all(&qioqio_home).unwrap();
    std::fs::create_dir_all(workdir.join(".qioqio")).unwrap();

    // User layer ($QIOQIO_HOME/config.toml) sets UI aux + model + sandbox + role override
    std::fs::write(
        qioqio_home.join("config.toml"),
        r#"
[ui]
language = "zh-CN"
default_ui = "tui"

[model]
default_model = "user-model"

[sandbox]
kind = "local"

[roles.worker]
model = "user-worker"
"#,
    )
    .unwrap();

    // Project layers: .qioqio/config.toml (compat) then .qioqio/profile.toml (canonical)
    std::fs::write(
        workdir.join(".qioqio/config.toml"),
        r#"
[roles.worker]
model = "project-compat-worker"
"#,
    )
    .unwrap();
    std::fs::write(
        workdir.join(".qioqio/profile.toml"),
        r#"
[roles.worker]
model = "project-canonical-worker"
"#,
    )
    .unwrap();

    let (loaded, has_overlays) = load_effective_profile_5layer_with(
        &profiles_dir,
        &workdir,
        Some("claude"),
        Some("software-dev"),
        &[],
        None,
        Some(&qioqio_home),
        None,
        None,
        false,
    )
    .expect("5-layer wiring load");
    assert!(has_overlays);
    assert_eq!(loaded.user_aux.language.as_deref(), Some("zh-CN"));
    assert_eq!(loaded.user_aux.default_ui.as_deref(), Some("tui"));
    // Model (claude) overrides User model.default_model; Scenario (software-dev) overrides User sandbox.kind;
    // Project overrides roles.worker.model
    assert_eq!(loaded.profile.model.default_model, "claude-sonnet-4-5");
    assert_eq!(loaded.profile.sandbox.kind, SandboxKind::GitWorktree);
    assert_eq!(
        loaded.profile.roles["worker"].model.as_deref(),
        Some("project-canonical-worker")
    );

    // disable_config = true (QIOQIO_NO_CONFIG=1) skips User & Project layers
    let (no_cfg, has_no_cfg_overlays) = load_effective_profile_5layer_with(
        &profiles_dir,
        &workdir,
        Some("claude"),
        Some("software-dev"),
        &[],
        None,
        Some(&qioqio_home),
        None,
        None,
        true,
    )
    .expect("5-layer with QIOQIO_NO_CONFIG=1");
    assert!(!has_no_cfg_overlays);
    assert_eq!(no_cfg.user_aux.language, None);
    assert_ne!(
        no_cfg.profile.roles["worker"].model.as_deref(),
        Some("project-canonical-worker")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn assemble_plugins_and_tools_gates_ast_grep_and_codemode() {
    let dir = TestTempDir::new("asm_gate");
    let mut profile = ProfileConfig::default();
    profile.plugins.enabled = vec![
        "m01_exact_search".to_owned(),
        "m03_deferred_tools".to_owned(),
    ];
    profile.plugins.config.m01_exact_search.enable_ast_grep = false;
    profile.plugins.config.m03_deferred_tools.enable_codemode = false;

    let log = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let exec_reg = Arc::new(ExecutorRegistry::new());
    let hitl = Arc::new(StdinHitlApprover);

    let (_pm, reg) = assemble_plugins_and_tools(
        &profile,
        dir.path(),
        session,
        bb,
        None,
        None,
        exec_reg,
        None,
        None,
        Vec::new(),
        hitl,
        false,
        false,
        None,
    )
    .expect("assemble plugins with disabled ast_grep and codemode");

    let guard = reg.read().unwrap();
    assert!(guard.contains("audited_rg"));
    assert!(guard.contains("tool_search"));
    assert!(!guard.contains("ast_grep_wrapper"));
    assert!(!guard.contains("code_mode"));
    assert!(!guard.contains("code_mode_batch"));
}

#[test]
fn build_llm_for_role_with_guard_exposes_resettable_prefix_guard() {
    let dir = TestTempDir::new("llm_guard");
    let script_path = dir.path().join("mock.json");
    std::fs::write(
        &script_path,
        r#"{"schema_version":1,"turns":[{"role":"worker","action":"response","response":{"content":"ok"}}]}"#,
    )
    .unwrap();
    let mock = Arc::new(ScriptedMockLlm::from_file(&script_path).unwrap());
    let mut profile = ProfileConfig::default();
    profile.model.fallback_models.clear();

    let (_provider, guard_opt) =
        build_llm_for_role_with_guard(&profile, "worker", Some(&mock)).unwrap();
    let guard = guard_opt.expect("PrefixStabilityGuard should be returned");
    assert_eq!(guard.epoch(), 0);
    guard.reset();
    assert_eq!(guard.epoch(), 1);
}
