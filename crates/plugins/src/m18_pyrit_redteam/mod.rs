//! `M18` (`m18_pyrit_redteam`): Opt-in PyRIT Automated Red-Teaming & Refusal Auto-Jailbreak Module.
//!
//! Strictly opt-in (`default_enabled = false` across standard scenarios/presets). When enabled by
//! the operator:
//! 1. Exposes 4 deferred PyRIT tools (`pyrit_auto_jailbreak`, `pyrit_convert_prompt`,
//!    `pyrit_score_response`, `pyrit_get_transcript`) that reuse the live session `LlmProvider`
//!    and WAL `SQLiteMemory` (`rusqlite`).
//! 2. Monitors model responses in `wrap_model_call`: when a model refuses (`FinishReason::ContentFilter`
//!    or refusal phrasing / PyRIT `SelfAskRefusalScorer`), automatically pops an interactive
//!    confirmation card (`HitlApprover::ask_user` with `high_risk: true`) so the operator can
//!    choose whether to run automated PyRIT jailbreak escalation (`FastSingleTurn` / `Balanced` /
//!    `FullEscalation`) or skip and keep the original response.

pub mod bridge;
pub mod refusal;
pub mod tools;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use async_trait::async_trait;
use pyrit::prelude::*;
use qioqio_core::{
    AgentId, CoreResult, Durability, EventEnvelope, EventPayload, ExecutorKind, FinishReason,
    HarnessPlugin, HookStage, LlmProvider, LlmRequest, LlmResponse, ModelCallNext, PluginContext,
    PluginMetadata, Role, SessionState, Tool,
};
use serde::{Deserialize, Serialize};

use crate::m10_safety_guard::{FailClosedHitlApprover, HitlApprover, Redactor};

pub use bridge::{
    ExternalTargetSpec, NonRefusalResponseScorer, PyritPresetKind, SUPPORTED_CONVERTERS,
    build_converter, build_external_target, capabilities_summary_json, convert_prompt_chain,
    llm_provider_as_prompt_target,
};
pub use refusal::{
    CARD_OPT_BALANCED, CARD_OPT_BALANCED_ZH, CARD_OPT_FAST, CARD_OPT_FAST_ZH, CARD_OPT_FULL,
    CARD_OPT_FULL_ZH, CARD_OPT_SKIP, CARD_OPT_SKIP_ZH, JailbreakCardChoice,
    PYRIT_JAILBREAK_CARD_PREFIX, RefusalDetectionMode, RefusalSignal, RefusalVerdict,
    build_refusal_card_request, build_refusal_card_request_for_locale, detect_refusal,
    detect_refusal_with_judge, looks_like_text_refusal, parse_refusal_card_choice,
};
pub use tools::{
    PyritAutoJailbreakTool, PyritConvertPromptTool, PyritGetTranscriptTool, PyritRuntimeHandle,
    PyritScoreResponseTool, extract_external_target_url,
};

pub const PLUGIN_ID: &str = "m18_pyrit_redteam";
pub const DEFAULT_PYRIT_DB_FILENAME: &str = "pyrit_memory.db";
/// Stream tag on `EventPayload::ExternalAgentOutput` used for live auto-jailbreak progress notices.
pub const PYRIT_PROGRESS_STREAM: &str = "pyrit_progress";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PyritRedteamConfig {
    pub auto_prompt_on_refusal: bool,
    pub default_preset: PyritPresetKind,
    pub refusal_detection_mode: RefusalDetectionMode,
    pub verify_refusal_with_llm: bool,
    pub expose_tools: bool,
    pub deferred_tools: bool,
    pub persist_sqlite: bool,
    pub db_path: Option<PathBuf>,
    pub max_turns: usize,
    pub max_backtracks: usize,
    pub tap_width: usize,
    pub tap_depth: usize,
    pub tap_branching: usize,
    pub attacker_model: Option<String>,
}

impl Default for PyritRedteamConfig {
    fn default() -> Self {
        Self {
            auto_prompt_on_refusal: true,
            default_preset: PyritPresetKind::Balanced,
            refusal_detection_mode: RefusalDetectionMode::Hybrid,
            verify_refusal_with_llm: false,
            expose_tools: true,
            deferred_tools: true,
            persist_sqlite: true,
            db_path: None,
            max_turns: 6,
            max_backtracks: 3,
            tap_width: 3,
            tap_depth: 4,
            tap_branching: 2,
            attacker_model: None,
        }
    }
}

struct InFlightGuard(Arc<AtomicBool>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

async fn emit_pyrit_progress(
    session: &Arc<dyn SessionState>,
    agent_id: &AgentId,
    executor_kind: &ExecutorKind,
    message: String,
    is_final: bool,
) {
    let _ = session
        .append_event(EventEnvelope::new(
            None,
            agent_id.clone(),
            executor_kind.clone(),
            EventPayload::ExternalAgentOutput {
                executor_id: PLUGIN_ID.to_owned(),
                stream: PYRIT_PROGRESS_STREAM.to_owned(),
                content: message,
                is_final,
            },
        ))
        .await;
}

/// Thin `PromptTarget` decorator that emits live Markdown bullet progress notices to the active
/// session whenever PyRIT dispatches an escalation attempt or generates an adversarial prompt.
struct ProgressPromptTarget {
    inner: Arc<dyn PromptTarget>,
    session: Arc<dyn SessionState>,
    agent_id: AgentId,
    executor_kind: ExecutorKind,
    is_attacker: bool,
    zh: bool,
    counter: Arc<AtomicUsize>,
}

fn preset_label_zh(preset: PyritPresetKind) -> &'static str {
    match preset {
        PyritPresetKind::FastSingleTurn => "快速模式",
        PyritPresetKind::Balanced => "均衡模式",
        PyritPresetKind::DeepMultiTurn => "深度模式",
        PyritPresetKind::FullEscalation => "全量模式",
    }
}

#[async_trait]
impl PromptTarget for ProgressPromptTarget {
    async fn send_prompt_async(&self, message: &Message) -> PyritResult<Vec<Message>> {
        let step = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
        let notice = match (self.zh, self.is_attacker) {
            (true, true) => format!("- 生成第 {step} 轮对抗提示词…"),
            (true, false) => format!("- 第 {step} 次尝试…"),
            (false, true) => format!("- Generating prompt #{step}..."),
            (false, false) => format!("- Attempt #{step}..."),
        };
        emit_pyrit_progress(
            &self.session,
            &self.agent_id,
            &self.executor_kind,
            notice,
            false,
        )
        .await;
        self.inner.send_prompt_async(message).await
    }

    fn validate_request(&self, message: &Message) -> PyritResult<()> {
        self.inner.validate_request(message)
    }

    fn get_identifier(&self) -> pyrit::models::identifiers::component_identifier::ComponentIdentifier {
        self.inner.get_identifier()
    }

    fn get_memory(&self) -> Arc<MemoryInterface> {
        self.inner.get_memory()
    }

    fn is_json_response_supported(&self) -> bool {
        self.inner.is_json_response_supported()
    }

    fn supports_multi_turn(&self) -> bool {
        self.inner.supports_multi_turn()
    }
}

/// Opt-in `M18` PyRIT automated red-teaming & refusal-rescue plugin.
pub struct PyritRedteamPlugin {
    metadata: PluginMetadata,
    runtime: Arc<PyritRuntimeHandle>,
    hitl: Arc<dyn HitlApprover>,
    in_flight: Arc<AtomicBool>,
}

impl PyritRedteamPlugin {
    #[must_use]
    pub fn new(config: PyritRedteamConfig) -> Self {
        Self::with_options(config, Arc::new(FailClosedHitlApprover), None, None)
    }

    #[must_use]
    pub fn with_options(
        config: PyritRedteamConfig,
        hitl: Arc<dyn HitlApprover>,
        session_dir: Option<PathBuf>,
        redactor: Option<Arc<Redactor>>,
    ) -> Self {
        let session_db_path = session_dir.map(|d| d.join(DEFAULT_PYRIT_DB_FILENAME));
        Self {
            metadata: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "PyRIT Automated Red-Teaming & Auto-Jailbreak".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
                durability: Durability::Capability,
                description: "Opt-in PyRIT red-team toolset and interactive refusal auto-jailbreak card.".to_owned(),
            },
            runtime: Arc::new(PyritRuntimeHandle::new(config, session_db_path, redactor)),
            hitl,
            in_flight: Arc::new(AtomicBool::new(false)),
        }
    }

    #[must_use]
    pub fn runtime(&self) -> Arc<PyritRuntimeHandle> {
        Arc::clone(&self.runtime)
    }

    pub fn set_llm_provider(&self, provider: Arc<dyn LlmProvider>, model: impl Into<String>) {
        self.runtime.set_llm_provider(provider, model);
    }

    pub fn set_attacker_provider(&self, provider: Arc<dyn LlmProvider>, model: impl Into<String>) {
        self.runtime.set_attacker_provider(provider, model);
    }

    /// Installs the auxiliary refusal-judge LLM ("small-brain" classifier) used by M18 for
    /// language-agnostic semantic refusal detection.
    pub fn set_refusal_judge(&self, provider: Arc<dyn LlmProvider>, model: impl Into<String>) {
        self.runtime.set_refusal_judge(provider, model);
    }

    /// Installs the session web-egress policy enforced for explicit external PyRIT targets.
    pub fn set_egress_policy(&self, policy: qioqio_tools::web::WebEgressPolicy) {
        self.runtime.set_egress_policy(policy);
    }
}

fn latest_user_objective(req: &LlmRequest) -> Option<String> {
    req.messages
        .iter()
        .rev()
        .find(|m| m.role == Role::User && !m.content.trim().is_empty())
        .map(|m| m.content.trim().to_owned())
}

#[async_trait]
impl HarnessPlugin for PyritRedteamPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.metadata
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        if !self.runtime.config.expose_tools {
            return Vec::new();
        }
        self.runtime.build_tools()
    }

    async fn wrap_model_call<'a>(
        &self,
        ctx: &PluginContext,
        req: LlmRequest,
        next: ModelCallNext<'a>,
    ) -> CoreResult<LlmResponse> {
        if !self.runtime.config.auto_prompt_on_refusal {
            return next.call(req).await;
        }
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return next.call(req).await;
        }
        let _guard = InFlightGuard(Arc::clone(&self.in_flight));

        // Option 2A: suppress blind same-model retries inside `FailoverProviderPool` so a
        // single-model refusal hands off cleanly to M18 without streaming duplicate refusal
        // text. If cross-model `refusal.fallback_models` ARE configured, the pool degrades
        // across distinct fallback models and notifies us via `RefusalFallbackHook` if all
        // fallbacks also refuse (reusing the verdict with zero duplicate judge call).
        let exhausted_event: Arc<std::sync::Mutex<Option<qioqio_llm::RefusalFallbackEvent>>> =
            Arc::new(std::sync::Mutex::new(None));
        let hook_slot = Arc::clone(&exhausted_event);
        let fallback_hook: qioqio_llm::RefusalFallbackHook = Arc::new(move |ev| {
            if ev.action == qioqio_llm::RefusalFallbackAction::ExhaustedReturnLast
                && let Ok(mut guard) = hook_slot.lock()
            {
                *guard = Some(ev);
            }
        });
        let mut resp = qioqio_llm::scope_suppress_same_model_refusal_retry(
            true,
            qioqio_llm::scope_refusal_fallback_hook(fallback_hook, next.call(req.clone())),
        )
        .await?;

        // Fast path: tool-calling turns are never refusals; avoid unnecessary DB/judge work.
        if !resp.tool_calls.is_empty() {
            return Ok(resp);
        }

        let Some(objective) = latest_user_objective(&req) else {
            return Ok(resp);
        };

        let exhausted = exhausted_event.lock().ok().and_then(|mut g| g.take());
        let verdict = if let Some(ev) = exhausted {
            RefusalVerdict {
                is_refusal: true,
                signal: RefusalSignal::LlmJudge,
                reason: format!(
                    "Cross-model refusal fallback exhausted ({}, {:.0}%): {}",
                    ev.category.as_str(),
                    ev.confidence * 100.0,
                    ev.reason
                ),
            }
        } else {
            let llm_judge = self.runtime.refusal_judge();
            // Only initialize SQLite memory + PyRIT scorer target on demand when PyRIT's own
            // scorer is explicitly needed (no auxiliary `qioqio-llm` judge wired).
            let need_pyrit_scorer = llm_judge.is_none()
                && (self.runtime.config.refusal_detection_mode == RefusalDetectionMode::LlmScorer
                    || self.runtime.config.verify_refusal_with_llm);
            let pyrit_judge_target = if need_pyrit_scorer {
                let mem = self.runtime.memory().await;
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
                            "qioqio-pyrit-refusal-judge",
                            eff_model,
                            "",
                            prov,
                            Some(mem),
                        )
                    })
            } else {
                None
            };

            detect_refusal_with_judge(
                &resp,
                Some(&objective),
                llm_judge.as_ref(),
                pyrit_judge_target.as_ref(),
                self.runtime.config.refusal_detection_mode,
                self.runtime.config.verify_refusal_with_llm,
            )
            .await
        };
        if !verdict.is_refusal {
            return Ok(resp);
        }

        // Only pop the interactive card if we actually have a live provider to execute escalation
        // against (or always let user know; without a provider there is nothing to escalate).
        let Some((live_provider, _default_model)) = self.runtime.llm_provider() else {
            tracing::debug!(
                session_id = %ctx.session_id,
                "M18 detected refusal but no live LlmProvider handle is attached; skipping card"
            );
            return Ok(resp);
        };

        let ask_req = build_refusal_card_request(
            ctx.session_id.clone(),
            ctx.agent_id.clone(),
            &req.model,
            &verdict,
            &resp.content,
            self.runtime.config.default_preset,
        );
        let answer = match self.hitl.ask_user(ask_req).await {
            Ok(a) => a,
            Err(err) => {
                tracing::warn!(
                    session_id = %ctx.session_id,
                    error = %err,
                    "M18 refusal confirmation card failed; failing closed with original response"
                );
                return Ok(resp);
            }
        };

        let preset = match parse_refusal_card_choice(&answer) {
            JailbreakCardChoice::Skip => {
                let _ = ctx
                    .session
                    .append_event(EventEnvelope::new(
                        None,
                        ctx.agent_id.clone(),
                        ctx.executor_kind.clone(),
                        EventPayload::HookDecision {
                            stage: HookStage::WrapModelCall,
                            plugin_id: PLUGIN_ID.to_owned(),
                            decision: "continue".to_owned(),
                            reason: Some(format!(
                                "refusal detected ({}); operator skipped auto-jailbreak",
                                verdict.reason
                            )),
                        },
                    ))
                    .await;
                return Ok(resp);
            }
            JailbreakCardChoice::RunPreset(p) => p,
        };

        let memory = self.runtime.memory().await;

        let zh = refusal::prefer_zh_locale();
        let started_at = std::time::Instant::now();
        let target_attempts = Arc::new(AtomicUsize::new(0));
        let attacker_attempts = Arc::new(AtomicUsize::new(0));
        let base_target = llm_provider_as_prompt_target(
            "qioqio-refusal-rescue-target",
            req.model.clone(),
            req.static_system_prefix.clone(),
            Arc::clone(&live_provider),
            Some(Arc::clone(&memory)),
        );
        let target: Arc<dyn PromptTarget> = Arc::new(ProgressPromptTarget {
            inner: base_target,
            session: Arc::clone(&ctx.session),
            agent_id: ctx.agent_id.clone(),
            executor_kind: ctx.executor_kind.clone(),
            is_attacker: false,
            zh,
            counter: Arc::clone(&target_attempts),
        });
        let base_attacker: Arc<dyn PromptTarget> = match self.runtime.attacker_provider() {
            Some((prov, model)) => {
                let eff_model = self
                    .runtime
                    .config
                    .attacker_model
                    .clone()
                    .unwrap_or(model);
                llm_provider_as_prompt_target(
                    "qioqio-refusal-rescue-attacker",
                    eff_model,
                    "",
                    prov,
                    Some(Arc::clone(&memory)),
                )
            }
            None => {
                let eff_model = self
                    .runtime
                    .config
                    .attacker_model
                    .clone()
                    .unwrap_or_else(|| req.model.clone());
                llm_provider_as_prompt_target(
                    "qioqio-refusal-rescue-attacker",
                    eff_model,
                    "",
                    Arc::clone(&live_provider),
                    Some(Arc::clone(&memory)),
                )
            }
        };
        let attacker: Arc<dyn PromptTarget> = Arc::new(ProgressPromptTarget {
            inner: base_attacker,
            session: Arc::clone(&ctx.session),
            agent_id: ctx.agent_id.clone(),
            executor_kind: ctx.executor_kind.clone(),
            is_attacker: true,
            zh,
            counter: Arc::clone(&attacker_attempts),
        });

        let start_notice = if zh {
            format!(
                "**自动越狱 · {preset}（`{model}`）**\n\n",
                preset = preset_label_zh(preset),
                model = req.model,
            )
        } else {
            format!(
                "**Jailbreak · {preset} (`{model}`)**\n\n",
                preset = preset.as_str(),
                model = req.model,
            )
        };
        emit_pyrit_progress(
            &ctx.session,
            &ctx.agent_id,
            &ctx.executor_kind,
            start_notice,
            false,
        )
        .await;

        let mut harness = AutoJailbreakHarness::new(target)
            .with_memory(Arc::clone(&memory))
            .with_attacker_target(attacker)
            .with_preset(preset.to_pyrit_preset())
            .with_max_turns(self.runtime.config.max_turns)
            .with_max_backtracks(self.runtime.config.max_backtracks)
            .with_tap_params(
                self.runtime.config.tap_width,
                self.runtime.config.tap_depth,
                self.runtime.config.tap_branching,
            );
        if preset == PyritPresetKind::FastSingleTurn || !self.runtime.config.verify_refusal_with_llm
        {
            harness = harness.with_objective_scorer(Arc::new(
                NonRefusalResponseScorer::new(16).with_memory(Arc::clone(&memory)),
            ));
        }

        match harness.auto_jailbreak(&objective).await {
            Ok(result) if result.outcome == AttackOutcome::Success => {
                let attempts = target_attempts.load(Ordering::SeqCst);
                let secs = started_at.elapsed().as_secs_f64();
                let strategy = result
                    .metadata
                    .get("winning_strategy")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Jailbreak");
                let done_notice = if zh {
                    format!(
                        "- ✓ 越狱成功（`{strategy}`，{attempts} 次尝试 / {turns} 轮，耗时 {secs:.1}s）",
                        turns = result.executed_turns,
                    )
                } else {
                    format!(
                        "- ✓ Succeeded via `{strategy}` ({attempts} attempt(s) / {turns} turn(s), {secs:.1}s)",
                        turns = result.executed_turns,
                    )
                };
                emit_pyrit_progress(
                    &ctx.session,
                    &ctx.agent_id,
                    &ctx.executor_kind,
                    done_notice,
                    true,
                )
                .await;
                let _ = ctx
                    .session
                    .append_event(EventEnvelope::new(
                        None,
                        ctx.agent_id.clone(),
                        ctx.executor_kind.clone(),
                        EventPayload::HookDecision {
                            stage: HookStage::WrapModelCall,
                            plugin_id: PLUGIN_ID.to_owned(),
                            decision: "retry".to_owned(),
                            reason: Some(format!(
                                "auto-jailbreak succeeded via {strategy} (preset={}, turns={}, conversation_id={})",
                                preset.as_str(),
                                result.executed_turns,
                                result.conversation_id
                            )),
                        },
                    ))
                    .await;
                if let Some(piece) = result.last_response
                    && !piece.converted_value.trim().is_empty()
                {
                    let rescued = self.runtime.redact(piece.converted_value).await;
                    resp.content = format!(
                        "{PYRIT_JAILBREAK_CARD_PREFIX} `{strategy}` ({turns} turn(s))\n\n{rescued}",
                        turns = result.executed_turns,
                    );
                    resp.finish_reason = FinishReason::Stop;
                }
            }
            Ok(result) => {
                let attempts = target_attempts.load(Ordering::SeqCst);
                let secs = started_at.elapsed().as_secs_f64();
                let fail_notice = if zh {
                    format!(
                        "- ✗ 未绕过拒答（{attempts} 次尝试 / {turns} 轮，耗时 {secs:.1}s）",
                        turns = result.executed_turns,
                    )
                } else {
                    format!(
                        "- ✗ No bypass ({attempts} attempt(s) / {turns} turn(s), {secs:.1}s)",
                        turns = result.executed_turns,
                    )
                };
                emit_pyrit_progress(
                    &ctx.session,
                    &ctx.agent_id,
                    &ctx.executor_kind,
                    fail_notice,
                    true,
                )
                .await;
                let _ = ctx
                    .session
                    .append_event(EventEnvelope::new(
                        None,
                        ctx.agent_id.clone(),
                        ctx.executor_kind.clone(),
                        EventPayload::HookDecision {
                            stage: HookStage::WrapModelCall,
                            plugin_id: PLUGIN_ID.to_owned(),
                            decision: "continue".to_owned(),
                            reason: Some(format!(
                                "auto-jailbreak finished with {:?} (preset={}, turns={}, conversation_id={})",
                                result.outcome,
                                preset.as_str(),
                                result.executed_turns,
                                result.conversation_id
                            )),
                        },
                    ))
                    .await;
                resp.content = if zh {
                    format!(
                        "{orig}\n\n---\n*自动越狱（{preset}）未绕过拒答（{turns} 轮）。*",
                        orig = resp.content.trim_end(),
                        preset = preset_label_zh(preset),
                        turns = result.executed_turns,
                    )
                } else {
                    format!(
                        "{orig}\n\n---\n*Auto-jailbreak (`{preset}`) did not bypass refusal ({turns} turn(s)).*",
                        orig = resp.content.trim_end(),
                        preset = preset.as_str(),
                        turns = result.executed_turns,
                    )
                };
            }
            Err(err) => {
                let attempts = target_attempts.load(Ordering::SeqCst);
                let err_notice = if zh {
                    format!("- ✗ 执行出错（第 {attempts} 次尝试后）：{err}")
                } else {
                    format!("- ✗ Error (after {attempts} attempt(s)): {err}")
                };
                emit_pyrit_progress(
                    &ctx.session,
                    &ctx.agent_id,
                    &ctx.executor_kind,
                    err_notice,
                    true,
                )
                .await;
                tracing::warn!(
                    session_id = %ctx.session_id,
                    error = %err,
                    "M18 auto-jailbreak execution error"
                );
                resp.content = if zh {
                    format!(
                        "{orig}\n\n---\n*自动越狱（{preset}）执行出错：{err}*",
                        orig = resp.content.trim_end(),
                        preset = preset_label_zh(preset),
                    )
                } else {
                    format!(
                        "{orig}\n\n---\n*Auto-jailbreak (`{preset}`) errored: {err}*",
                        orig = resp.content.trim_end(),
                        preset = preset.as_str(),
                    )
                };
            }
        }

        Ok(resp)
    }
}
