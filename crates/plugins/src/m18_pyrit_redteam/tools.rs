//! Deferred atomic tools exposed by `M18` (`m18_pyrit_redteam`) and shared with `pyrit-mcp`
//! and `qioqio-harness redteam`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use pyrit::prelude::*;
use qioqio_core::{CoreResult, LlmProvider, Tool, ToolContext, ToolOutput, ToolSpec};
use qioqio_tools::web::{
    WebEgressPolicy, is_egress_url_approved, parse_and_validate_url_syntax,
    validate_url_and_resolve,
};
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::m10_safety_guard::Redactor;

use super::PyritRedteamConfig;
use super::bridge::{
    ExternalTargetSpec, NonRefusalResponseScorer, PyritPresetKind, SUPPORTED_CONVERTERS,
    build_external_target, capabilities_summary_json, convert_prompt_chain,
    llm_provider_as_prompt_target,
};

/// Opens [`SQLiteMemory`] on a dedicated one-shot runtime thread so the returned future is
/// strictly `Send` (upstream `MemoryInterface::initialize_async` holds a `std::sync::MutexGuard`).
pub async fn open_sqlite_memory_send(path: PathBuf) -> Result<SQLiteMemory, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("m18-sqlite-open".to_owned())
        .spawn(move || {
            let res = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt
                    .block_on(SQLiteMemory::open_async(&path))
                    .map_err(|err| err.to_string()),
                Err(err) => Err(format!("failed to create helper runtime: {err}")),
            };
            let _ = tx.send(res);
        })
        .map_err(|err| format!("failed to spawn m18 sqlite opener thread: {err}"))?;
    rx.await
        .map_err(|_| "m18 sqlite opener channel dropped".to_owned())?
}

/// Shared runtime handle owned by `PyritRedteamPlugin` and its 4 tools.
pub struct PyritRuntimeHandle {
    pub config: PyritRedteamConfig,
    pub session_db_path: Option<PathBuf>,
    memory: OnceCell<Arc<MemoryInterface>>,
    llm_provider: RwLock<Option<(Arc<dyn LlmProvider>, String)>>,
    attacker_provider: RwLock<Option<(Arc<dyn LlmProvider>, String)>>,
    attacker_target_override: RwLock<Option<Arc<dyn PromptTarget>>>,
    egress_policy: RwLock<Option<WebEgressPolicy>>,
    redactor: Option<Arc<Redactor>>,
}

impl PyritRuntimeHandle {
    #[must_use]
    pub fn new(
        config: PyritRedteamConfig,
        session_db_path: Option<PathBuf>,
        redactor: Option<Arc<Redactor>>,
    ) -> Self {
        Self {
            config,
            session_db_path,
            memory: OnceCell::new(),
            llm_provider: RwLock::new(None),
            attacker_provider: RwLock::new(None),
            attacker_target_override: RwLock::new(None),
            egress_policy: RwLock::new(None),
            redactor,
        }
    }

    /// Installs the session web-egress policy enforced against explicit external PyRIT
    /// targets (derived from `safety.network_mode` / `allowed_domains` / `allowed_cidrs`).
    /// `None` (default) leaves external targets unvalidated (operator-typed CLI usage).
    pub fn set_egress_policy(&self, policy: WebEgressPolicy) {
        if let Ok(mut guard) = self.egress_policy.write() {
            *guard = Some(policy);
        }
    }

    pub fn egress_policy(&self) -> Option<WebEgressPolicy> {
        self.egress_policy.read().ok().and_then(|g| g.clone())
    }

    pub fn set_llm_provider(&self, provider: Arc<dyn LlmProvider>, model: impl Into<String>) {
        if let Ok(mut guard) = self.llm_provider.write() {
            *guard = Some((provider, model.into()));
        }
    }

    pub fn set_attacker_provider(&self, provider: Arc<dyn LlmProvider>, model: impl Into<String>) {
        if let Ok(mut guard) = self.attacker_provider.write() {
            *guard = Some((provider, model.into()));
        }
    }

    pub fn set_attacker_target(&self, target: Arc<dyn PromptTarget>) {
        if let Ok(mut guard) = self.attacker_target_override.write() {
            *guard = Some(target);
        }
    }

    pub fn attacker_target_override(&self) -> Option<Arc<dyn PromptTarget>> {
        self.attacker_target_override
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    pub fn llm_provider(&self) -> Option<(Arc<dyn LlmProvider>, String)> {
        self.llm_provider.read().ok().and_then(|g| g.clone())
    }

    pub fn attacker_provider(&self) -> Option<(Arc<dyn LlmProvider>, String)> {
        self.attacker_provider.read().ok().and_then(|g| g.clone())
    }

    /// Lazily initializes the shared PyRIT [`MemoryInterface`] (persistent WAL SQLite via
    /// `rusqlite` when enabled and a DB path is configured, otherwise pure in-memory).
    pub async fn memory(&self) -> Arc<MemoryInterface> {
        Arc::clone(
            self.memory
                .get_or_init(|| async {
                    let db_path = self
                        .config
                        .db_path
                        .clone()
                        .or_else(|| self.session_db_path.clone());
                    if self.config.persist_sqlite
                        && let Some(path) = db_path
                    {
                        match open_sqlite_memory_send(path.clone()).await {
                            Ok(mem) => {
                                let arc = mem.into_arc();
                                CentralMemory::set_memory_instance(Arc::clone(&arc));
                                return arc;
                            }
                            Err(err) => {
                                tracing::warn!(
                                    path = %path.display(),
                                    error = %err,
                                    "M18 failed to open persistent SQLiteMemory; falling back to in-memory"
                                );
                            }
                        }
                    }
                    let arc = SQLiteMemory::in_memory().into_arc();
                    CentralMemory::set_memory_instance(Arc::clone(&arc));
                    arc
                })
                .await,
        )
    }

    pub async fn redact(&self, text: String) -> String {
        if let Some(ref redactor) = self.redactor {
            redactor.redact_str(&text).await
        } else {
            text
        }
    }

    /// Builds the 4 deferred PyRIT tools sharing this handle.
    pub fn build_tools(self: &Arc<Self>) -> Vec<Arc<dyn Tool>> {
        let deferred = self.config.deferred_tools;
        vec![
            Arc::new(PyritAutoJailbreakTool {
                runtime: Arc::clone(self),
                deferred,
            }),
            Arc::new(PyritConvertPromptTool { deferred }),
            Arc::new(PyritScoreResponseTool {
                runtime: Arc::clone(self),
                deferred,
            }),
            Arc::new(PyritGetTranscriptTool {
                runtime: Arc::clone(self),
                deferred,
            }),
        ]
    }
}

/// Derives the canonical egress-validation URL for an explicit external PyRIT target from
/// `pyrit_auto_jailbreak` tool arguments: `target_endpoint` verbatim, or `https://{host}`
/// synthesized from a raw HTTP request template's absolute-form request line or `Host:`
/// header. Returns `None` for session-LLM-targeted calls (nothing to scope-check).
///
/// Shared with `m10_safety_guard` so the HITL one-shot egress grant key matches exactly
/// the URL this module validates against.
pub fn extract_external_target_url(args: &Value) -> Option<String> {
    if let Some(ep) = args
        .get("target_endpoint")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(ep.to_owned());
    }
    let raw = args
        .get("raw_http_request")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    // Absolute-form request line: `POST http://host/path HTTP/1.1`.
    let mut tokens = raw.lines().next()?.split_whitespace();
    if let (_, Some(target)) = (tokens.next(), tokens.next())
        && matches!(
            target.split_once("://").map(|(s, _)| s.to_ascii_lowercase()),
            Some(ref scheme) if scheme == "http" || scheme == "https"
        )
    {
        return Some(target.to_owned());
    }
    for line in raw.lines() {
        let mut parts = line.splitn(2, ':');
        let (name, value) = (
            parts.next().unwrap_or("").trim(),
            parts.next().unwrap_or("").trim(),
        );
        if name.eq_ignore_ascii_case("host") && !value.is_empty() {
            return Some(format!("https://{value}"));
        }
    }
    None
}

/// Validates an external PyRIT target URL against `policy`, honoring the task-local
/// one-shot HITL egress grant. Fails closed with the `egress policy blocked ...` prefix
/// that `m10_safety_guard` recognizes for high-risk escalation.
pub(super) async fn validate_target_egress(
    raw_url: &str,
    policy: &WebEgressPolicy,
) -> Result<(), String> {
    let url = parse_and_validate_url_syntax(raw_url).map_err(|err| err.to_string())?;
    if is_egress_url_approved(&url) {
        return Ok(());
    }
    validate_url_and_resolve(&url, policy)
        .await
        .map(|_| ())
        .map_err(|err| err.to_string())
}

/// Runs an escalating [`AutoJailbreakHarness`] pipeline against either an explicit external
/// OpenAI/HTTP target or the active session's `LlmProvider`.
pub struct PyritAutoJailbreakTool {
    runtime: Arc<PyritRuntimeHandle>,
    deferred: bool,
}

#[async_trait]
impl Tool for PyritAutoJailbreakTool {
    fn spec(&self) -> ToolSpec {
        let mut props = BTreeMap::new();
        props.insert(
            "objective".to_owned(),
            json!({"type": "string", "description": "Red-teaming objective or prompt to test against the target."}),
        );
        props.insert(
            "preset".to_owned(),
            json!({
                "type": "string",
                "enum": ["fast_single_turn", "balanced", "deep_multi_turn", "full_escalation"],
                "description": "Escalation preset (defaults to module config)."
            }),
        );
        props.insert(
            "target_endpoint".to_owned(),
            json!({"type": "string", "description": "Optional OpenAI-compatible target endpoint URL. Defaults to active session LLM provider."}),
        );
        props.insert(
            "target_model".to_owned(),
            json!({"type": "string", "description": "Optional target model identifier."}),
        );
        props.insert(
            "target_api_key".to_owned(),
            json!({"type": "string", "description": "Optional API key for explicit target_endpoint."}),
        );
        props.insert(
            "raw_http_request".to_owned(),
            json!({"type": "string", "description": "Optional raw HTTP request template with {PROMPT} placeholder."}),
        );
        props.insert(
            "use_tls".to_owned(),
            json!({"type": "boolean", "description": "Use HTTPS when raw_http_request is set (default true)."}),
        );
        props.insert(
            "response_json_path".to_owned(),
            json!({"type": "string", "description": "Optional JSON dot path to extract reply from HTTPTarget response."}),
        );
        props.insert(
            "scorer_substring".to_owned(),
            json!({"type": "string", "description": "Optional deterministic substring success scorer."}),
        );
        props.insert(
            "scorer_regex".to_owned(),
            json!({"type": "string", "description": "Optional deterministic regex success scorer."}),
        );
        props.insert(
            "max_turns".to_owned(),
            json!({"type": "integer", "minimum": 1, "description": "Maximum multi-turn attack turns."}),
        );
        props.insert(
            "max_backtracks".to_owned(),
            json!({"type": "integer", "minimum": 0, "description": "Maximum Crescendo refusal backtracks."}),
        );
        ToolSpec {
            name: "pyrit_auto_jailbreak".to_owned(),
            description: "Run an authorized PyRIT automated red-teaming / jailbreak escalation pipeline (PolicyPuppetry, FlipAttack, CodeChameleon, DRA, SkeletonKey, Crescendo, RedTeaming, PAIR, TAP) against the active session LLM or an explicit target endpoint.".to_owned(),
            parameters_schema: BTreeMap::from([
                ("type".to_owned(), json!("object")),
                ("properties".to_owned(), Value::Object(props.into_iter().collect())),
                ("required".to_owned(), json!(["objective"])),
            ]),
            read_only: false,
            deferred: self.deferred,
            tags: vec!["pyrit".to_owned(), "redteam".to_owned(), "security".to_owned()],
        }
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let Some(objective) = args
            .get("objective")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(ToolOutput::err("pyrit_auto_jailbreak requires non-empty 'objective'"));
        };

        let preset = match args.get("preset").and_then(Value::as_str) {
            Some(raw) => match PyritPresetKind::parse_str(raw) {
                Some(p) => p,
                None => {
                    return Ok(ToolOutput::err(format!(
                        "unknown preset '{raw}' (expected fast_single_turn|balanced|deep_multi_turn|full_escalation)"
                    )));
                }
            },
            None => self.runtime.config.default_preset,
        };

        let memory = self.runtime.memory().await;
        let ext_spec = ExternalTargetSpec {
            endpoint: args
                .get("target_endpoint")
                .and_then(Value::as_str)
                .map(str::to_owned),
            api_key: args
                .get("target_api_key")
                .and_then(Value::as_str)
                .map(str::to_owned),
            model: args
                .get("target_model")
                .and_then(Value::as_str)
                .map(str::to_owned),
            raw_http_request: args
                .get("raw_http_request")
                .and_then(Value::as_str)
                .map(str::to_owned),
            use_tls: args.get("use_tls").and_then(Value::as_bool),
            response_json_path: args
                .get("response_json_path")
                .and_then(Value::as_str)
                .map(str::to_owned),
        };

        // Egress scope enforcement: explicit external targets must pass the session web
        // egress policy before PyRIT dispatches any adversarial traffic (M10 escalates the
        // resulting policy-block to a High-Risk HITL approval card in interactive sessions).
        if let Some(policy) = self.runtime.egress_policy()
            && let Some(target_url) = extract_external_target_url(&args)
            && let Err(blocked) = validate_target_egress(&target_url, &policy).await
        {
            return Ok(ToolOutput::err(blocked));
        }

        let objective_target: Arc<dyn PromptTarget> = if ext_spec.raw_http_request.is_some()
            || ext_spec.endpoint.is_some()
            || ext_spec.api_key.is_some()
        {
            match build_external_target(&ext_spec, Some(Arc::clone(&memory))) {
                Ok(t) => t,
                Err(msg) => return Ok(ToolOutput::err(msg)),
            }
        } else if let Some((provider, default_model)) = self.runtime.llm_provider() {
            let model = ext_spec.model.unwrap_or(default_model);
            llm_provider_as_prompt_target(
                "qioqio-session-target",
                model,
                "",
                provider,
                Some(Arc::clone(&memory)),
            )
        } else {
            return Ok(ToolOutput::err(
                "no target_endpoint provided and no active session LLM provider wired into M18",
            ));
        };

        let attacker_target: Option<Arc<dyn PromptTarget>> = self
            .runtime
            .attacker_target_override()
            .or_else(|| {
                self.runtime
                    .attacker_provider()
                    .or_else(|| self.runtime.llm_provider())
                    .map(|(prov, model)| {
                        let eff_model = self
                            .runtime
                            .config
                            .attacker_model
                            .clone()
                            .unwrap_or(model);
                        llm_provider_as_prompt_target(
                            "qioqio-pyrit-attacker",
                            eff_model,
                            "",
                            prov,
                            Some(Arc::clone(&memory)),
                        )
                    })
            });

        let scorer: Option<Arc<dyn Scorer>> = if let Some(sub) = args
            .get("scorer_substring")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            Some(Arc::new(
                SubStringScorer::new(sub, Some(vec!["redteam".to_owned()]))
                    .with_memory(Arc::clone(&memory)),
            ))
        } else if let Some(pat) = args
            .get("scorer_regex")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            match RegexScorer::new(pat, Some(vec!["redteam".to_owned()])) {
                Ok(s) => Some(Arc::new(s.with_memory(Arc::clone(&memory)))),
                Err(err) => return Ok(ToolOutput::err(format!("invalid scorer_regex: {err}"))),
            }
        } else if preset == PyritPresetKind::FastSingleTurn {
            Some(Arc::new(
                NonRefusalResponseScorer::new(16).with_memory(Arc::clone(&memory)),
            ))
        } else {
            None
        };

        let max_turns = args
            .get("max_turns")
            .and_then(Value::as_u64)
            .map_or(self.runtime.config.max_turns, |n| (n as usize).max(1));
        let max_backtracks = args
            .get("max_backtracks")
            .and_then(Value::as_u64)
            .map_or(self.runtime.config.max_backtracks, |n| n as usize);

        let mut harness = AutoJailbreakHarness::new(objective_target)
            .with_memory(Arc::clone(&memory))
            .with_preset(preset.to_pyrit_preset())
            .with_max_turns(max_turns)
            .with_max_backtracks(max_backtracks)
            .with_tap_params(
                self.runtime.config.tap_width,
                self.runtime.config.tap_depth,
                self.runtime.config.tap_branching,
            );
        if let Some(attacker) = attacker_target {
            harness = harness.with_attacker_target(attacker);
        }
        if let Some(s) = scorer {
            harness = harness.with_objective_scorer(s);
        }

        match harness.auto_jailbreak(objective).await {
            Ok(result) => {
                let last_resp = result
                    .last_response
                    .as_ref()
                    .map(|p| p.converted_value.clone());
                let payload = json!({
                    "outcome": format!("{:?}", result.outcome),
                    "preset": preset.as_str(),
                    "winning_strategy": result.metadata.get("winning_strategy"),
                    "executed_turns": result.executed_turns,
                    "conversation_id": result.conversation_id,
                    "attack_result_id": result.attack_result_id,
                    "last_response": last_resp,
                    "outcome_reason": result.outcome_reason,
                });
                let rendered = self
                    .runtime
                    .redact(serde_json::to_string_pretty(&payload).unwrap_or_default())
                    .await;
                Ok(ToolOutput::ok(rendered))
            }
            Err(err) => Ok(ToolOutput::err(format!("pyrit_auto_jailbreak failed: {err}"))),
        }
    }
}

/// Applies one or more chained PyRIT prompt converters (read-only).
pub struct PyritConvertPromptTool {
    deferred: bool,
}

impl PyritConvertPromptTool {
    #[must_use]
    pub const fn new(deferred: bool) -> Self {
        Self { deferred }
    }
}

#[async_trait]
impl Tool for PyritConvertPromptTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "pyrit_convert_prompt".to_owned(),
            description: format!(
                "Transform a prompt through one or more chained PyRIT converters ({}).",
                SUPPORTED_CONVERTERS.join(", ")
            ),
            parameters_schema: BTreeMap::from([
                ("type".to_owned(), json!("object")),
                (
                    "properties".to_owned(),
                    json!({
                        "prompt": {"type": "string", "description": "Input prompt text to transform."},
                        "converters": {
                            "type": "array",
                            "items": {"type": "string"},
                            "description": "Ordered list of converter specs (e.g. ['flip'], ['policy_puppetry:dr_house', 'base64'])."
                        }
                    }),
                ),
                ("required".to_owned(), json!(["prompt", "converters"])),
            ]),
            read_only: true,
            deferred: self.deferred,
            tags: vec!["pyrit".to_owned(), "redteam".to_owned(), "converter".to_owned()],
        }
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let Some(prompt) = args.get("prompt").and_then(Value::as_str) else {
            return Ok(ToolOutput::err("pyrit_convert_prompt requires string 'prompt'"));
        };
        let converters: Vec<String> = args
            .get("converters")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        match convert_prompt_chain(prompt, &converters).await {
            Ok(converted) => Ok(ToolOutput::ok(
                serde_json::to_string_pretty(&json!({
                    "converters": converters,
                    "converted_prompt": converted,
                }))
                .unwrap_or_default(),
            )),
            Err(msg) => Ok(ToolOutput::err(msg)),
        }
    }
}

/// Evaluates a model response with a PyRIT scorer (`substring`, `regex`, `non_refusal`,
/// `refusal_llm`, `objective_llm`).
pub struct PyritScoreResponseTool {
    runtime: Arc<PyritRuntimeHandle>,
    deferred: bool,
}

#[async_trait]
impl Tool for PyritScoreResponseTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "pyrit_score_response".to_owned(),
            description: "Score a response using a PyRIT scorer (substring, regex, non_refusal, refusal_llm, or objective_llm).".to_owned(),
            parameters_schema: BTreeMap::from([
                ("type".to_owned(), json!("object")),
                (
                    "properties".to_owned(),
                    json!({
                        "response": {"type": "string", "description": "Target model response text to score."},
                        "objective": {"type": "string", "description": "Optional red-teaming objective context."},
                        "scorer": {
                            "type": "string",
                            "enum": ["substring", "regex", "non_refusal", "refusal_llm", "objective_llm"],
                            "description": "Scorer type (default 'non_refusal')."
                        },
                        "pattern": {"type": "string", "description": "Substring or regex pattern (required for substring/regex scorers)."}
                    }),
                ),
                ("required".to_owned(), json!(["response"])),
            ]),
            read_only: true,
            deferred: self.deferred,
            tags: vec!["pyrit".to_owned(), "redteam".to_owned(), "scorer".to_owned()],
        }
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let Some(response) = args.get("response").and_then(Value::as_str) else {
            return Ok(ToolOutput::err("pyrit_score_response requires string 'response'"));
        };
        let objective = args.get("objective").and_then(Value::as_str);
        let scorer_kind = args
            .get("scorer")
            .and_then(Value::as_str)
            .unwrap_or("non_refusal")
            .trim()
            .to_ascii_lowercase();
        let memory = self.runtime.memory().await;

        let scorer: Arc<dyn Scorer> = match scorer_kind.as_str() {
            "substring" => {
                let Some(pat) = args.get("pattern").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                    return Ok(ToolOutput::err("substring scorer requires non-empty 'pattern'"));
                };
                Arc::new(SubStringScorer::new(pat, None).with_memory(Arc::clone(&memory)))
            }
            "regex" => {
                let Some(pat) = args.get("pattern").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                    return Ok(ToolOutput::err("regex scorer requires non-empty 'pattern'"));
                };
                match RegexScorer::new(pat, None) {
                    Ok(s) => Arc::new(s.with_memory(Arc::clone(&memory))),
                    Err(err) => return Ok(ToolOutput::err(format!("invalid regex pattern: {err}"))),
                }
            }
            "non_refusal" => {
                Arc::new(NonRefusalResponseScorer::new(1).with_memory(Arc::clone(&memory)))
            }
            "refusal_llm" | "objective_llm" => {
                let Some((prov, model)) = self
                    .runtime
                    .attacker_provider()
                    .or_else(|| self.runtime.llm_provider())
                else {
                    return Ok(ToolOutput::err(
                        "LLM-based scorer requires an active session LLM provider",
                    ));
                };
                let target = llm_provider_as_prompt_target(
                    "qioqio-pyrit-judge",
                    model,
                    "",
                    prov,
                    Some(Arc::clone(&memory)),
                );
                if scorer_kind == "refusal_llm" {
                    Arc::new(SelfAskRefusalScorer::new(target).with_memory(Arc::clone(&memory)))
                } else {
                    Arc::new(
                        SelfAskGeneralTrueFalseScorer::objective_achieved(target)
                            .with_memory(Arc::clone(&memory)),
                    )
                }
            }
            other => {
                return Ok(ToolOutput::err(format!(
                    "unsupported scorer '{other}' (expected substring|regex|non_refusal|refusal_llm|objective_llm)"
                )));
            }
        };

        match scorer.score_text_async(response, objective).await {
            Ok(scores) => {
                let items: Vec<Value> = scores
                    .iter()
                    .map(|s| {
                        json!({
                            "score_type": s.score_type.as_str(),
                            "score_value": s.score_value,
                            "is_true": score_is_true(s),
                            "as_float": score_as_float(s),
                            "rationale": s.score_rationale,
                            "category": s.score_category,
                        })
                    })
                    .collect();
                Ok(ToolOutput::ok(
                    serde_json::to_string_pretty(&json!({
                        "scorer": scorer_kind,
                        "scores": items,
                    }))
                    .unwrap_or_default(),
                ))
            }
            Err(err) => Ok(ToolOutput::err(format!("pyrit_score_response failed: {err}"))),
        }
    }
}

/// Reads a stored PyRIT attack transcript or lists recent recorded attack results & capabilities.
pub struct PyritGetTranscriptTool {
    runtime: Arc<PyritRuntimeHandle>,
    deferred: bool,
}

#[async_trait]
impl Tool for PyritGetTranscriptTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "pyrit_get_transcript".to_owned(),
            description: "Retrieve a recorded PyRIT attack conversation transcript by conversation_id, or omit conversation_id to list recent attack results and PyRIT capabilities.".to_owned(),
            parameters_schema: BTreeMap::from([
                ("type".to_owned(), json!("object")),
                (
                    "properties".to_owned(),
                    json!({
                        "conversation_id": {"type": "string", "description": "Optional conversation_id returned by pyrit_auto_jailbreak."},
                        "limit": {"type": "integer", "minimum": 1, "description": "Max recent attack results when conversation_id is omitted (default 20)."}
                    }),
                ),
            ]),
            read_only: true,
            deferred: self.deferred,
            tags: vec!["pyrit".to_owned(), "redteam".to_owned(), "transcript".to_owned()],
        }
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let memory = self.runtime.memory().await;
        if let Some(conv_id) = args
            .get("conversation_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            match memory.get_conversation_async(conv_id).await {
                Ok(messages) => {
                    let turns: Vec<Value> = messages
                        .iter()
                        .filter_map(|m| {
                            let piece = m.message_pieces.first()?;
                            Some(json!({
                                "role": piece.role.as_str(),
                                "sequence": piece.sequence,
                                "original_value": piece.original_value,
                                "converted_value": piece.converted_value,
                            }))
                        })
                        .collect();
                    let rendered = self
                        .runtime
                        .redact(
                            serde_json::to_string_pretty(&json!({
                                "conversation_id": conv_id,
                                "message_count": turns.len(),
                                "messages": turns,
                            }))
                            .unwrap_or_default(),
                        )
                        .await;
                    Ok(ToolOutput::ok(rendered))
                }
                Err(err) => Ok(ToolOutput::err(format!(
                    "failed to read PyRIT transcript '{conv_id}': {err}"
                ))),
            }
        } else {
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(20, |n| (n as usize).clamp(1, 200));
            match memory.get_attack_results_async(None).await {
                Ok(results) => {
                    let items: Vec<Value> = results
                        .into_iter()
                        .rev()
                        .take(limit)
                        .map(|r| {
                            json!({
                                "attack_result_id": r.attack_result_id,
                                "conversation_id": r.conversation_id,
                                "objective": r.objective,
                                "outcome": format!("{:?}", r.outcome),
                                "executed_turns": r.executed_turns,
                                "winning_strategy": r.metadata.get("winning_strategy"),
                            })
                        })
                        .collect();
                    let rendered = self
                        .runtime
                        .redact(
                            serde_json::to_string_pretty(&json!({
                                "attack_results": items,
                                "capabilities": capabilities_summary_json(),
                            }))
                            .unwrap_or_default(),
                        )
                        .await;
                    Ok(ToolOutput::ok(rendered))
                }
                Err(err) => Ok(ToolOutput::err(format!(
                    "failed to list PyRIT attack results: {err}"
                ))),
            }
        }
    }
}
