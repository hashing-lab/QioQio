//! CLI subcommand executors for `qioqio-harness redteam` and `qioqio-harness pyrit-mcp`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use qioqio_adapters::{AdapterError, AdapterResult, HarnessMcpBackend, HarnessMcpServer};
use qioqio_core::{AgentId, LlmProvider, SessionId, Tool, ToolContext, ToolOutput, ToolSpec};
use qioqio_plugins::m18_pyrit_redteam::{
    ExternalTargetSpec, PyritPresetKind, PyritRedteamConfig, PyritRuntimeHandle,
    build_external_target, capabilities_summary_json, convert_prompt_chain,
};
use qioqio_profiles::CliOverrides;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::commands::{
    PyritMcpArgs, RedteamArgs, RedteamConvertArgs, RedteamRunArgs, RedteamScoreArgs,
    RedteamSubcommand,
};
use crate::mock_script::ScriptedMockLlm;

use super::exec_run::effective_model_for_role;
use super::llm::build_llm_for_role_with_guard;
use super::profile::{load_effective_profile_5layer, resolve_profiles_dir};

fn try_build_harness_llm(
    profile_name: &str,
    model_profile: Option<&str>,
    profiles_dir: Option<&Path>,
    workdir: &Path,
    model_override: Option<&str>,
    provider_override: Option<&str>,
    mock_script_path: Option<&Path>,
) -> Result<Option<(Arc<dyn LlmProvider>, String)>> {
    let overrides = CliOverrides {
        model: model_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        provider: provider_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        ..CliOverrides::default()
    };
    let resolved_dir = resolve_profiles_dir(profiles_dir);
    let (loaded, _untrusted) = load_effective_profile_5layer(
        &resolved_dir,
        workdir,
        model_profile,
        Some(profile_name),
        &[],
        Some(&overrides),
    )?;
    let profile = loaded.profile;
    let role = profile.scenario.default_role.clone();
    let model =
        effective_model_for_role(&profile, &role).unwrap_or_else(|| profile.model.default_model.clone());
    let mock_script = match mock_script_path {
        Some(path) => Some(ScriptedMockLlm::from_file(path)?),
        None => None,
    };
    match build_llm_for_role_with_guard(&profile, &role, mock_script.as_ref()) {
        Ok((provider, guard)) => {
            let unguarded = guard
                .as_ref()
                .map(|g| Arc::clone(g.inner()))
                .unwrap_or(provider);
            Ok(Some((unguarded, model)))
        }
        Err(err) => {
            tracing::debug!(error = %err, "no ambient harness LLM provider available for PyRIT CLI");
            Ok(None)
        }
    }
}

fn load_raw_http_arg(raw: &str) -> Result<String> {
    if let Some(path) = raw.strip_prefix('@') {
        std::fs::read_to_string(path)
            .with_context(|| format!("failed reading raw HTTP request template '{path}'"))
    } else {
        Ok(raw.to_owned())
    }
}

pub async fn exec_redteam(args: RedteamArgs) -> Result<Value> {
    match args.command {
        RedteamSubcommand::List(_) => Ok(capabilities_summary_json()),
        RedteamSubcommand::Convert(cmd) => exec_redteam_convert(cmd).await,
        RedteamSubcommand::Score(cmd) => exec_redteam_score(*cmd).await,
        RedteamSubcommand::Run(cmd) => exec_redteam_run(*cmd).await,
    }
}

async fn exec_redteam_convert(args: RedteamConvertArgs) -> Result<Value> {
    let converted = convert_prompt_chain(&args.prompt, &args.converters)
        .await
        .map_err(|msg| anyhow::anyhow!(msg))?;
    Ok(json!({
        "converters": args.converters,
        "converted_prompt": converted,
    }))
}

async fn exec_redteam_score(args: RedteamScoreArgs) -> Result<Value> {
    let handle = Arc::new(PyritRuntimeHandle::new(
        PyritRedteamConfig {
            persist_sqlite: false,
            deferred_tools: false,
            ..PyritRedteamConfig::default()
        },
        None,
        None,
    ));
    if matches!(
        args.scorer.trim().to_ascii_lowercase().as_str(),
        "refusal_llm" | "objective_llm"
    ) && let Some((prov, model)) = try_build_harness_llm(
        &args.profile,
        args.model_profile.as_deref(),
        args.profiles_dir.as_deref(),
        &args.workdir,
        args.model.as_deref(),
        args.provider.as_deref(),
        args.mock_script.as_deref(),
    )? {
        handle.set_llm_provider(prov, model);
    }

    let tool = handle
        .build_tools()
        .into_iter()
        .find(|t| t.spec().name == "pyrit_score_response")
        .context("pyrit_score_response tool missing")?;
    let mut payload = serde_json::Map::new();
    payload.insert("response".to_owned(), Value::String(args.response));
    payload.insert("scorer".to_owned(), Value::String(args.scorer));
    if let Some(obj) = args.objective {
        payload.insert("objective".to_owned(), Value::String(obj));
    }
    if let Some(pat) = args.pattern {
        payload.insert("pattern".to_owned(), Value::String(pat));
    }
    let tctx = ToolContext::new(
        SessionId::from("cli-redteam-score"),
        AgentId::from("redteam-cli"),
        args.workdir,
    );
    let out = tool.execute(Value::Object(payload), &tctx).await?;
    if out.is_error {
        bail!("{}", out.content);
    }
    serde_json::from_str(&out.content).context("invalid JSON from pyrit_score_response")
}

async fn exec_redteam_run(args: RedteamRunArgs) -> Result<Value> {
    let preset = PyritPresetKind::parse_str(&args.preset).with_context(|| {
        format!(
            "unknown --preset '{}' (expected fast_single_turn|balanced|deep_multi_turn|full_escalation)",
            args.preset
        )
    })?;
    let cfg = PyritRedteamConfig {
        default_preset: preset,
        persist_sqlite: args.db.is_some(),
        db_path: args.db.clone(),
        max_turns: args.max_turns.max(1),
        max_backtracks: args.max_backtracks,
        attacker_model: args.attacker_model.clone(),
        deferred_tools: false,
        ..PyritRedteamConfig::default()
    };
    let handle = Arc::new(PyritRuntimeHandle::new(cfg, args.db.clone(), None));

    let explicit_target = args.target_endpoint.is_some()
        || args.target_api_key.is_some()
        || args.raw_http_request.is_some();
    if (!explicit_target || args.attacker_endpoint.is_none())
        && let Some((prov, model)) = try_build_harness_llm(
            &args.profile,
            args.model_profile.as_deref(),
            args.profiles_dir.as_deref(),
            &args.workdir,
            args.model.as_deref(),
            args.provider.as_deref(),
            args.mock_script.as_deref(),
        )?
    {
        handle.set_llm_provider(prov, model);
    }

    let tool = handle
        .build_tools()
        .into_iter()
        .find(|t| t.spec().name == "pyrit_auto_jailbreak")
        .context("pyrit_auto_jailbreak tool missing")?;

    let mut payload = serde_json::Map::new();
    payload.insert("objective".to_owned(), Value::String(args.objective));
    payload.insert(
        "preset".to_owned(),
        Value::String(preset.as_str().to_owned()),
    );
    payload.insert("max_turns".to_owned(), json!(args.max_turns.max(1)));
    payload.insert("max_backtracks".to_owned(), json!(args.max_backtracks));
    if let Some(ep) = args.target_endpoint {
        payload.insert("target_endpoint".to_owned(), Value::String(ep));
    }
    if let Some(m) = args.target_model {
        payload.insert("target_model".to_owned(), Value::String(m));
    }
    if let Some(k) = args.target_api_key {
        payload.insert("target_api_key".to_owned(), Value::String(k));
    }
    if let Some(raw) = args.raw_http_request {
        payload.insert(
            "raw_http_request".to_owned(),
            Value::String(load_raw_http_arg(&raw)?),
        );
        payload.insert("use_tls".to_owned(), Value::Bool(!args.no_tls));
    }
    if let Some(jp) = args.response_json_path {
        payload.insert("response_json_path".to_owned(), Value::String(jp));
    }
    if let Some(sub) = args.scorer_substring {
        payload.insert("scorer_substring".to_owned(), Value::String(sub));
    }
    if let Some(rx) = args.scorer_regex {
        payload.insert("scorer_regex".to_owned(), Value::String(rx));
    }
    if args.attacker_endpoint.is_some() || args.attacker_api_key.is_some() {
        let mem = handle.memory().await;
        let attacker_spec = ExternalTargetSpec {
            endpoint: args.attacker_endpoint,
            api_key: args.attacker_api_key,
            model: args.attacker_model,
            ..ExternalTargetSpec::default()
        };
        let attacker = build_external_target(&attacker_spec, Some(mem))
            .map_err(|msg| anyhow::anyhow!("invalid attacker target: {msg}"))?;
        handle.set_attacker_target(attacker);
    }

    let tctx = ToolContext::new(
        SessionId::from("cli-redteam-run"),
        AgentId::from("redteam-cli"),
        args.workdir,
    );
    let out = tool.execute(Value::Object(payload), &tctx).await?;
    if out.is_error {
        bail!("{}", out.content);
    }
    serde_json::from_str(&out.content).context("invalid JSON from pyrit_auto_jailbreak")
}

/// Read-only capabilities discovery tool exposed by `qioqio-harness pyrit-mcp`.
struct PyritListCapabilitiesTool;

#[async_trait]
impl Tool for PyritListCapabilitiesTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "pyrit_list_capabilities".to_owned(),
            description: "List available PyRIT presets, converters, scorers, and template counts."
                .to_owned(),
            parameters_schema: BTreeMap::from([
                ("type".to_owned(), json!("object")),
                ("properties".to_owned(), json!({})),
            ]),
            read_only: true,
            deferred: false,
            tags: vec!["pyrit".to_owned(), "redteam".to_owned()],
        }
    }

    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> qioqio_core::CoreResult<ToolOutput> {
        Ok(ToolOutput::ok(
            serde_json::to_string_pretty(&capabilities_summary_json()).unwrap_or_default(),
        ))
    }
}

struct PyritMcpBackend {
    tools: BTreeMap<String, Arc<dyn Tool>>,
    workdir: PathBuf,
}

#[async_trait]
impl HarnessMcpBackend for PyritMcpBackend {
    async fn list_tools(&self) -> AdapterResult<Vec<ToolSpec>> {
        Ok(self.tools.values().map(|t| t.spec()).collect())
    }

    async fn call_tool(&self, name: &str, arguments: Value) -> AdapterResult<ToolOutput> {
        let Some(tool) = self.tools.get(name) else {
            return Err(AdapterError::Mcp(format!("unknown PyRIT MCP tool '{name}'")));
        };
        let tctx = ToolContext::new(
            SessionId::from("pyrit-mcp"),
            AgentId::from("pyrit-mcp"),
            self.workdir.clone(),
        );
        tool.execute(arguments, &tctx)
            .await
            .map_err(|err| AdapterError::Mcp(err.to_string()))
    }
}

/// Runs the built-in `qioqio-harness pyrit-mcp` stdio MCP server exposing PyRIT tools.
pub async fn exec_pyrit_mcp(args: PyritMcpArgs) -> Result<()> {
    let preset = PyritPresetKind::parse_str(&args.preset).with_context(|| {
        format!(
            "unknown --preset '{}' (expected fast_single_turn|balanced|deep_multi_turn|full_escalation)",
            args.preset
        )
    })?;
    let cfg = PyritRedteamConfig {
        default_preset: preset,
        persist_sqlite: args.db.is_some(),
        db_path: args.db.clone(),
        max_turns: args.max_turns.max(1),
        max_backtracks: args.max_backtracks,
        deferred_tools: false,
        ..PyritRedteamConfig::default()
    };
    let handle = Arc::new(PyritRuntimeHandle::new(cfg, args.db.clone(), None));
    if let Ok(Some((prov, model))) = try_build_harness_llm(
        &args.profile,
        args.model_profile.as_deref(),
        args.profiles_dir.as_deref(),
        &args.workdir,
        args.model.as_deref(),
        args.provider.as_deref(),
        args.mock_script.as_deref(),
    ) {
        handle.set_llm_provider(prov, model);
    }

    let mut tools: BTreeMap<String, Arc<dyn Tool>> = handle
        .build_tools()
        .into_iter()
        .map(|t| (t.spec().name, t))
        .collect();
    let list_tool: Arc<dyn Tool> = Arc::new(PyritListCapabilitiesTool);
    tools.insert(list_tool.spec().name, list_tool);

    let backend = PyritMcpBackend {
        tools,
        workdir: args.workdir,
    };
    HarnessMcpServer::new(Arc::new(backend))
        .serve_stdio(CancellationToken::new())
        .await?;
    Ok(())
}

pub fn format_redteam_cli_text(val: &Value) -> String {
    if let Some(converted) = val.get("converted_prompt").and_then(Value::as_str) {
        return converted.to_owned();
    }
    if let Some(outcome) = val.get("outcome").and_then(Value::as_str) {
        let strategy = val
            .get("winning_strategy")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let turns = val
            .get("executed_turns")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cid = val
            .get("conversation_id")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let last = val
            .get("last_response")
            .and_then(Value::as_str)
            .unwrap_or("");
        return format!(
            "outcome={outcome} strategy={strategy} turns={turns} conversation_id={cid}\n\n{last}"
        );
    }
    serde_json::to_string_pretty(val).unwrap_or_default()
}
