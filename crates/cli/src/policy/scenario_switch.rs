//! Dynamic LLM-driven scenario hot-switching (`switch_scenario` tool) with
//! zero KV-cache prefix breakage, user-lock protection, and sandbox-downgrade guard.
//!
//! Never mutates `static_system_prefix` or `ToolRegistry` membership/order:
//! - Updates `RuntimePolicyPlugin` live `ProfileConfig` (`visible_tool_mask`,
//!   sandbox write/network policies, safety rules) so the very next model/tool
//!   step sees the newly unlocked tools and constraints;
//! - Updates `HarnessTelemetryCollector` so `<harness_hud .../>` and `/context`
//!   immediately reflect the new scenario, active modules, and tool count;
//! - Optionally activates `PlanModePlugin` when entering `general-collab-proposal`;
//! - Injects scenario-specific behavioral guidelines strictly via the
//!   `switch_scenario` tool output (dynamic message layer) so `PrefixStabilityGuard`
//!   remains at epoch 0 with zero prefix drift.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use qioqio_plugins::m02_progressive_skills::ProgressiveSkillsPlugin;
use qioqio_plugins::m05_context_hygiene::ContextHygienePlugin;
use qioqio_plugins::m07_deterministic_verifier::DeterministicVerifierPlugin;
use qioqio_plugins::m10_safety_guard::{ApprovalRequest, HitlApprover};
use qioqio_plugins::m13_output_compressor::OutputCompressorPlugin;
use qioqio_plugins::m14_frontier_ledger::FrontierLedgerPlugin;
use qioqio_profiles::{CANONICAL_SCENARIOS, ProfileConfig, normalize_scenario_name};
use qioqio_sandbox::SandboxMode;
use qioqio_tools::{AutoDetachConfig, BashPtyTool};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::interactive::mode_switch::{
    apply_scenario_overlay_preserving_prefix, is_untrusted_profile,
};
use crate::interactive::hosted_state::HostedSessionState;
use crate::interactive::plan_lease::PlanModePlugin;

use super::runtime_policy::RuntimePolicyPlugin;
use super::telemetry::{HarnessTelemetryCollector, short_module_id};

/// Emitted whenever a scenario hot-switch completes (by LLM tool call or `/scenario`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScenarioSwitchEvent {
    pub from: String,
    pub to: String,
    pub reason: String,
    pub by_user: bool,
    pub plan_mode_active: bool,
}

/// Summary returned after applying a live scenario hot-switch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScenarioSwitchOutcome {
    pub switched: bool,
    pub from: String,
    pub to: String,
    pub reason: String,
    pub active_modules: Vec<String>,
    pub visible_tools: Option<Vec<String>>,
    pub work_mode: String,
    pub sandbox_mode: String,
    pub guidelines: &'static str,
}

/// Restriction rank used to detect sandbox/isolation downgrades (e.g. `cyber` -> `minimal`).
pub fn scenario_restriction_rank(scenario: &str) -> u8 {
    match normalize_scenario_name(scenario).as_str() {
        "minimal" => 0,
        "software-dev" | "general-collab-proposal" | "infinity" => 1,
        "code-audit" | "zero-day-audit" | "research-fast" | "deep-research" => 2,
        "cyber" => 3,
        _ => 1,
    }
}

/// Compact HUD short tag displayed next to the work mode badge for non-minimal scenarios.
pub fn scenario_short_badge(scenario: &str) -> Option<&'static str> {
    match normalize_scenario_name(scenario).as_str() {
        "minimal" => None,
        "software-dev" => Some("[dev]"),
        "code-audit" => Some("[audit]"),
        "zero-day-audit" => Some("[0day]"),
        "cyber" => Some("[cyber]"),
        "general-collab-proposal" => Some("[collab]"),
        "infinity" => Some("[∞]"),
        "research-fast" => Some("[research]"),
        "deep-research" => Some("[deep-research]"),
        _ => None,
    }
}

/// Scenario-specific behavioral guidelines injected via the dynamic `switch_scenario`
/// tool output (never written to `static_system_prefix`).
pub fn scenario_guidelines(scenario: &str) -> &'static str {
    match normalize_scenario_name(scenario).as_str() {
        "minimal" => {
            "Minimal triage mode active: answer everyday Q&A concisely using core read/search tools. Call switch_scenario if the user enters coding, security auditing, authorized cyber/pentest/CTF work, or multi-party design."
        }
        "software-dev" => {
            "Software development mode active (M01/M04/M07/M11 enabled, full dev tools unlocked): inspect before editing, make minimal verified diffs, and run deterministic build/test verification before completing."
        }
        "code-audit" => {
            "Read-only code & security audit mode active (file writes/mutating commands blocked, M14 FrontierMatrix & EvidenceRecord ledger enabled): cite exact file:line evidence, trace concrete exploit paths, use frontier_sweep for isolated deep sweeps, and avoid unverified speculation."
        }
        "zero-day-audit" => {
            "Zero-Day Audit mode active (read-only rootfs, M15 Fact Cloud, M16 Asset Space, M17 Radix Control enabled): map attack surfaces systematically across all 4 vantages, verify concrete exploit paths with exact file:line evidence, and preserve clean-epoch continuity."
        }
        "cyber" => {
            "Authorized cyber security / pentest / CTF mode active (strict sandbox & scoped target network whitelist, M14 FrontierMatrix & M11 FrontierPump enabled): stay strictly within authorized target scope, drive systematic coverage via pump_frontier_wave or isolated frontier_sweep, record verified evidence/invariants with evidence_event_id, and never exfiltrate unrelated secrets."
        }
        "general-collab-proposal" => {
            "Collaborative proposal & architecture design mode active (Plan read-only mode linked, multi-round critique enabled): explore distinct alternatives, surface concrete trade-offs, preserve minority dissent, and synthesize an actionable proposal."
        }
        "infinity" => "All software-development and design modules are available.",
        "research-fast" => {
            "Fast research mode active (API-first web search with browser-extension fallback, read-only project access, session snapshots under .qioqio/research/): decompose concise queries, fetch primary sources via web_fetch, and deliver a structured cited answer."
        }
        "deep-research" => {
            "Deep research mode active (exact-document URI frontier coverage, independent-source triangulation, conflict preservation, deterministic citation verification, deliverable report under .qioqio/research/): verify primary sources across independent domains and anchor every citation to persisted session snapshots."
        }
        _ => "Scenario active.",
    }
}

#[derive(Default)]
struct LiveScenarioPlugins {
    progressive_skills: Option<Arc<ProgressiveSkillsPlugin>>,
    context_hygiene: Option<Arc<ContextHygienePlugin>>,
    output_compressor: Option<Arc<OutputCompressorPlugin>>,
    frontier_ledger: Option<Arc<FrontierLedgerPlugin>>,
    deterministic_verifier: Option<Arc<DeterministicVerifierPlugin>>,
    bash_pty: Option<Arc<BashPtyTool>>,
    sandbox_mode_sync: Option<Arc<dyn Fn(SandboxMode) + Send + Sync>>,
}

/// Shared live controller that executes zero-KV-cache-breakage scenario hot-switches
/// and enforces user-lock & anti-downgrade HITL checks.
pub struct ScenarioSwitchController {
    runtime_policy: Arc<RuntimePolicyPlugin>,
    telemetry: Arc<HarnessTelemetryCollector>,
    hitl: Arc<dyn HitlApprover>,
    plan_plugin: RwLock<Option<Arc<PlanModePlugin>>>,
    live_plugins: RwLock<LiveScenarioPlugins>,
    user_locked: AtomicBool,
    plan_auto_enabled_by_collab: AtomicBool,
    event_tx: RwLock<Option<mpsc::UnboundedSender<ScenarioSwitchEvent>>>,
    hosted: Option<Arc<HostedSessionState>>,
}

impl ScenarioSwitchController {
    pub fn new(
        runtime_policy: Arc<RuntimePolicyPlugin>,
        telemetry: Arc<HarnessTelemetryCollector>,
        hitl: Arc<dyn HitlApprover>,
    ) -> Self {
        Self {
            runtime_policy,
            telemetry,
            hitl,
            plan_plugin: RwLock::new(None),
            live_plugins: RwLock::new(LiveScenarioPlugins::default()),
            user_locked: AtomicBool::new(false),
            plan_auto_enabled_by_collab: AtomicBool::new(false),
            event_tx: RwLock::new(None),
            hosted: None,
        }
    }

    pub(crate) fn with_hosted_state(mut self, state: Arc<HostedSessionState>) -> Self {
        self.hosted = Some(state);
        self
    }

    pub(crate) fn hosted_state(&self) -> Option<&HostedSessionState> {
        self.hosted.as_deref()
    }

    pub(crate) fn guidelines_for_profile(
        &self,
        target: &str,
        profile: &ProfileConfig,
    ) -> &'static str {
        if self.hosted.is_some() {
            return match target {
                "minimal" => "Answer everyday questions concisely. Switch scenarios for software development, code review, or design.",
                "code-audit" if !profile.sandbox.read_only_rootfs => {
                    "Code and security audit mode active: inspect local or external sources, trace concrete exploit paths with exact file:line evidence, run verification tools/PoCs, and write audit reports in the workspace."
                }
                "cyber" if !profile.sandbox.read_only_rootfs => {
                    "Security research & vulnerability verification mode active: inspect sources, use Shell tools and PoC harnesses to verify findings, and keep credentials/.env/docker.sock protected."
                }
                "cyber" | "code-audit" => "Review local code and configuration. Record evidence, risks, and remediations using read-only workspace tools.",
                _ => scenario_guidelines(target),
            };
        }
        scenario_guidelines(target)
    }

    pub fn bind_live_plugins(
        &self,
        progressive_skills: Option<Arc<ProgressiveSkillsPlugin>>,
        output_compressor: Option<Arc<OutputCompressorPlugin>>,
        frontier_ledger: Option<Arc<FrontierLedgerPlugin>>,
        deterministic_verifier: Option<Arc<DeterministicVerifierPlugin>>,
    ) {
        if let Ok(mut g) = self.live_plugins.write() {
            g.progressive_skills = progressive_skills;
            g.output_compressor = output_compressor;
            g.frontier_ledger = frontier_ledger;
            g.deterministic_verifier = deterministic_verifier;
        }
    }

    pub fn bind_runtime_controls(
        &self,
        context_hygiene: Option<Arc<ContextHygienePlugin>>,
        bash_pty: Option<Arc<BashPtyTool>>,
    ) {
        if let Ok(mut g) = self.live_plugins.write() {
            g.context_hygiene = context_hygiene;
            g.bash_pty = bash_pty;
        }
    }

    pub fn bind_sandbox_mode_sync(&self, sync_fn: Arc<dyn Fn(SandboxMode) + Send + Sync>) {
        if let Ok(mut g) = self.live_plugins.write() {
            g.sandbox_mode_sync = Some(sync_fn);
        }
    }

    /// Synchronizes live scenario-scoped plugin options (M02/M05/M06/M07/M13/M14 & BashPtyTool)
    /// from `profile` without mutating `ToolRegistry` or `static_system_prefix`.
    pub fn sync_live_plugins(&self, profile: &ProfileConfig) {
        let Ok(g) = self.live_plugins.read() else {
            return;
        };
        let enabled = profile.plugins.effective_enabled();
        let resolved_sandbox_mode = crate::wiring::plugin_configs::resolve_sandbox_mode(profile);
        let sandbox_off = matches!(resolved_sandbox_mode, SandboxMode::Off)
            && !enabled.iter().any(|id| id == "m06_sandbox_isolation");

        if let Some(m02) = &g.progressive_skills {
            let cfg = &profile.plugins.config.m02_progressive_skills;
            if self.hosted.is_some() {
                m02.set_builtin_skill_roots(
                    crate::wiring::profile::hosted_builtin_skill_roots(profile),
                );
            }
            m02.sync_scenario_policy(
                cfg.force_enable.clone(),
                cfg.quarantine_workspace_skills,
                is_untrusted_profile(profile)
                    || self
                        .hosted_state()
                        .is_some_and(HostedSessionState::explicit_untrusted),
            );
        }
        if let Some(m13) = &g.output_compressor {
            let cfg = &profile.plugins.config.m13_output_compressor;
            m13.sync_scenario_config(
                cfg.enable_dehydrator,
                cfg.lossless_valve_mode,
                cfg.enable_fingerprint_dedup,
                cfg.enable_http_dom_strip,
                cfg.min_compress_bytes,
                cfg.min_spill_bytes,
                cfg.max_line_bytes,
                cfg.valve_head_lines,
                cfg.valve_tail_lines,
            );
        }
        if let Some(m05) = &g.context_hygiene {
            let m13_active = enabled.iter().any(|id| id == "m13_output_compressor");
            let delegate_tools = if m13_active
                && profile
                    .plugins
                    .config
                    .m13_output_compressor
                    .lossless_valve_mode
            {
                g.output_compressor
                    .as_ref()
                    .map(|m13| m13.live_enabled_tools())
                    .unwrap_or_default()
            } else {
                BTreeSet::new()
            };
            m05.set_l1_skip_tools(delegate_tools);
        }
        if let Some(bash) = &g.bash_pty {
            bash.set_unsandboxed_fallback(sandbox_off);
            bash.set_auto_detach_config(AutoDetachConfig {
                sync_detach_ms: profile.sandbox.bash_sync_detach_ms,
                max_background_jobs: profile.sandbox.max_background_jobs,
                background_job_max_wall_secs: profile.sandbox.background_job_max_wall_secs,
            });
        }
        if let Some(sync_sandbox) = &g.sandbox_mode_sync {
            sync_sandbox(resolved_sandbox_mode);
        }
        if let Some(m14) = &g.frontier_ledger {
            m14.set_lease_invalidation_enabled(
                profile
                    .plugins
                    .config
                    .m14_frontier_ledger
                    .enable_lease_invalidation,
            );
        }
        if let Some(m07) = &g.deterministic_verifier {
            let cfg = &profile.plugins.config.m07_deterministic_verifier;
            m07.sync_frontier_options(cfg.enforce_frontier_completeness, cfg.target_flags);
            if self.hosted.is_some() {
                m07.sync_commands(
                    crate::wiring::plugin_configs::build_m07_stop_checklist(cfg),
                    crate::wiring::plugin_configs::build_m07_post_checks(cfg),
                    cfg.fail_on_missing_verifier,
                );
            }
        }
    }

    pub fn set_user_locked(&self, locked: bool) {
        self.user_locked.store(locked, Ordering::Relaxed);
    }

    pub fn is_user_locked(&self) -> bool {
        self.user_locked.load(Ordering::Relaxed)
    }

    pub fn bind_plan_plugin(&self, plan: Arc<PlanModePlugin>) {
        if let Ok(mut g) = self.plan_plugin.write() {
            *g = Some(plan);
        }
    }

    pub fn bind_event_sender(&self, tx: mpsc::UnboundedSender<ScenarioSwitchEvent>) {
        if let Ok(mut g) = self.event_tx.write() {
            *g = Some(tx);
        }
    }

    pub fn current_scenario(&self) -> String {
        self.runtime_policy.profile_snapshot().scenario.id
    }

    pub fn current_profile(&self) -> ProfileConfig {
        self.runtime_policy.profile_snapshot()
    }

    fn scenario_visible_tools(&self, profile: &ProfileConfig) -> Option<Vec<String>> {
        if let Some(tools) = self.runtime_policy.hosted_tools() {
            return Some(tools.scenario_mask(profile));
        }
        profile.roles.get(&profile.scenario.default_role).and_then(|role| role.visible_tools.clone())
    }

    pub(crate) fn route_hosted_plugins(&self, prompt: &str) {
        let mut profile = self.current_profile();
        let adaptive_env = std::env::var("QIOQIO_ADAPTIVE_PLUGINS")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"));
        if profile.plugins.adaptive_routing || adaptive_env {
            profile.plugins.enabled = qioqio_profiles::plan_adaptive_plugins(prompt, &profile.plugins).active_plugins;
            self.runtime_policy.sync_profile(profile.clone());
            self.telemetry.sync_profile(profile);
        }
    }

    /// Hot-switches the active scenario in-place without mutating `static_system_prefix`
    /// or `ToolRegistry` membership/order.
    pub fn apply_hot_switch(
        &self,
        target: &str,
        reason: &str,
        by_user: bool,
    ) -> Result<ScenarioSwitchOutcome, String> {
        let target_owned = normalize_scenario_name(target);
        let target = target_owned.as_str();
        if !CANONICAL_SCENARIOS.contains(&target) {
            return Err(format!(
                "unknown scenario '{target}'; expected one of: {}",
                CANONICAL_SCENARIOS.join(", ")
            ));
        }

        let mut profile = self.runtime_policy.profile_snapshot();
        let from = profile.scenario.id.clone();
        if from != target {
            if let Some(hosted) = self.hosted_state() {
                hosted.apply_scenario(&mut profile, target).map_err(|err| err.to_string())?;
            } else {
                apply_scenario_overlay_preserving_prefix(&mut profile, target);
            }
        }
        if let Some(hosted) = self.hosted_state() {
            hosted.save_scenario(target, by_user || self.is_user_locked())
                .map_err(|err| err.to_string())?;
        }
        if by_user {
            self.set_user_locked(true);
        }

        if from == target {
            let active_modules = profile
                .plugins
                .effective_enabled()
                .iter()
                .map(|id| short_module_id(id))
                .collect();
            let visible_tools = self.scenario_visible_tools(&profile);
            return Ok(ScenarioSwitchOutcome {
                switched: false,
                from: from.clone(),
                to: target.to_owned(),
                reason: reason.to_owned(),
                active_modules,
                visible_tools,
                work_mode: self.telemetry.work_mode(),
                sandbox_mode: if profile.sandbox.read_only_rootfs {
                    "strict"
                } else {
                    match crate::wiring::plugin_configs::resolve_sandbox_mode(&profile) {
                        SandboxMode::Off => "off",
                        SandboxMode::StrictUntrusted => "strict",
                        SandboxMode::Guard => "guard",
                    }
                }
                .to_owned(),
                guidelines: self.guidelines_for_profile(target, &profile),
            });
        }

        // Link `general-collab-proposal` with `plan` work mode; restore `act` when
        // leaving collab if plan mode was auto-enabled by the collab scenario.
        let mut plan_active = self
            .plan_plugin
            .read()
            .ok()
            .and_then(|g| g.as_ref().map(|p| p.is_active()))
            .unwrap_or(false);
        if target == "general-collab-proposal"
            && profile.sandbox.read_only_rootfs
            && profile.sandbox.allow_shell != Some(true)
        {
            if let Ok(g) = self.plan_plugin.read()
                && let Some(plan) = g.as_ref()
                && !plan.is_active()
            {
                plan.set_active(true);
                self.plan_auto_enabled_by_collab.store(true, Ordering::Relaxed);
            }
            self.telemetry.set_plan_mode(true);
            plan_active = true;
        } else if self
            .plan_auto_enabled_by_collab
            .swap(false, Ordering::Relaxed)
        {
            if let Ok(g) = self.plan_plugin.read()
                && let Some(plan) = g.as_ref()
            {
                plan.set_active(false);
            }
            self.telemetry.set_plan_mode(false);
            plan_active = false;
        }

        let sandbox_mode = if profile.sandbox.read_only_rootfs {
            "strict"
        } else {
            match crate::wiring::plugin_configs::resolve_sandbox_mode(&profile) {
                SandboxMode::Off => "off",
                SandboxMode::StrictUntrusted => "strict",
                SandboxMode::Guard => "guard",
            }
        };
        let active_modules: Vec<String> = profile
            .plugins
            .effective_enabled()
            .iter()
            .map(|id| short_module_id(id))
            .collect();
        let visible_tools = self.scenario_visible_tools(&profile);

        // Update live policy, plugin toggles & telemetry without touching static_system_prefix or ToolRegistry.
        self.runtime_policy.sync_profile(profile.clone());
        self.sync_live_plugins(&profile);
        // Refresh cached active_masks immediately so `harness_status` / `/context`
        // called right after `switch_scenario` see the updated tool mask immediately.
        let new_mask_opt: Option<BTreeSet<String>> = visible_tools
            .as_ref()
            .map(|list| list.iter().cloned().collect());
        if let Ok(mut masks) = self.runtime_policy.active_masks().write() {
            for slot in masks.values_mut() {
                *slot = new_mask_opt.clone();
            }
        }
        let guidelines = self.guidelines_for_profile(target, &profile);
        self.telemetry.sync_profile(profile.clone());
        self.telemetry.set_sandbox_mode(sandbox_mode);
        self.telemetry.set_active_role(profile.scenario.default_role);

        if let Ok(g) = self.event_tx.read()
            && let Some(tx) = g.as_ref()
        {
            let _ = tx.send(ScenarioSwitchEvent {
                from: from.clone(),
                to: target.to_owned(),
                reason: reason.to_owned(),
                by_user,
                plan_mode_active: plan_active,
            });
        }

        Ok(ScenarioSwitchOutcome {
            switched: true,
            from,
            to: target.to_owned(),
            reason: reason.to_owned(),
            active_modules,
            visible_tools,
            work_mode: self.telemetry.work_mode(),
            sandbox_mode: sandbox_mode.to_owned(),
            guidelines,
        })
    }

    pub(crate) async fn switch_by_user(
        &self,
        target: &str,
        session_id: &qioqio_core::SessionId,
    ) -> Result<ScenarioSwitchOutcome, String> {
        let target = normalize_scenario_name(target);
        let current = self.current_scenario();
        if CANONICAL_SCENARIOS.contains(&target.as_str())
            && scenario_restriction_rank(&target) < scenario_restriction_rank(&current)
        {
            let response = self.hitl.request_approval(ApprovalRequest {
                session_id: session_id.clone(),
                agent_id: qioqio_core::AgentId::from_string("user"),
                tool_name: "switch_scenario".to_owned(),
                arguments: json!({ "from": current, "scenario": target, "downgrade": true }),
                reason: format!("Switching from '{current}' to '{target}' relaxes the session's restrictions."),
            }).await.map_err(|err| err.to_string())?;
            if !response.approved {
                return Err("Scenario change declined.".to_owned());
            }
        }
        self.apply_hot_switch(&target, "user selection", true)
    }
}

/// Built-in tool enabling the LLM to dynamically transition from `minimal` into a
/// specialized scenario (or switch between scenarios with lock/downgrade safety).
pub struct SwitchScenarioTool {
    controller: Arc<ScenarioSwitchController>,
}

impl SwitchScenarioTool {
    pub fn new(controller: Arc<ScenarioSwitchController>) -> Self {
        Self { controller }
    }
}

#[async_trait]
impl Tool for SwitchScenarioTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert(
            "properties".to_owned(),
            json!({
                "scenario": {
                    "type": "string",
                    "enum": CANONICAL_SCENARIOS,
                    "description": "Target scenario profile to activate."
                },
                "reason": {
                    "type": "string",
                    "description": "Concise explanation of why the user's request matches this scenario."
                }
            }),
        );
        schema.insert("required".to_owned(), json!(["scenario", "reason"]));
        schema.insert("additionalProperties".to_owned(), json!(false));

        let description = if self.controller.hosted.is_some() {
            "Switch the active session scenario and tool mask. Use for software development, defensive code review, or collaborative design."
        } else {
            "Hot-switches the active harness scenario (modules, visible tool mask, sandbox/safety policy) without breaking KV-cache prefix stability. Use from 'minimal' when the user starts software development, code/security auditing, authorized cyber/pentest/CTF work, or collaborative proposal design."
        };
        ToolSpec::new("switch_scenario", description, schema)
        .with_read_only(true)
        .with_tags(vec!["scenario".to_owned(), "harness".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let raw_target = args
            .get("scenario")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let target_owned = normalize_scenario_name(raw_target);
        let target = target_owned.as_str();
        let reason = args
            .get("reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("intent triage");

        if !CANONICAL_SCENARIOS.contains(&target) {
            return Ok(ToolOutput::err(format!(
                "invalid scenario '{raw_target}': expected one of {}",
                CANONICAL_SCENARIOS.join(", ")
            )));
        }

        let current = self.controller.current_scenario();
        if current == target {
            let outcome = self
                .controller
                .apply_hot_switch(target, reason, false)
                .map_err(qioqio_core::CoreError::InvalidState)?;
            return Ok(ToolOutput::ok(serde_json::to_string_pretty(&json!({
                "switched": false,
                "scenario": outcome.to,
                "note": "Already in requested scenario.",
                "active_modules": outcome.active_modules,
                "work_mode": outcome.work_mode,
                "sandbox_mode": outcome.sandbox_mode,
            }))?));
        }

        let user_locked = self.controller.is_user_locked();
        let is_downgrade =
            scenario_restriction_rank(target) < scenario_restriction_rank(&current);
        if user_locked || is_downgrade {
            let guard_reason = if user_locked && is_downgrade {
                format!(
                    "Scenario '{current}' is locked by user AND switching to '{target}' lowers sandbox restrictions (reason: {reason}). Allow switch?"
                )
            } else if user_locked {
                format!(
                    "Scenario '{current}' was explicitly selected by the user. Allow LLM to switch to '{target}' (reason: {reason})?"
                )
            } else {
                format!(
                    "Switching from '{current}' to lower-restriction scenario '{target}' relaxes sandbox/safety controls (reason: {reason}). Allow switch?"
                )
            };
            let req = ApprovalRequest {
                session_id: ctx.session_id.clone(),
                agent_id: ctx.agent_id.clone(),
                tool_name: "switch_scenario".to_owned(),
                arguments: json!({
                    "from": current,
                    "scenario": target,
                    "reason": reason,
                    "user_locked": user_locked,
                    "downgrade": is_downgrade,
                }),
                reason: guard_reason,
            };
            let resp = self.controller.hitl.request_approval(req).await?;
            if !resp.approved {
                let note = resp
                    .note
                    .unwrap_or_else(|| "operator denied scenario switch".to_owned());
                return Ok(ToolOutput::err(format!(
                    "Scenario switch '{current}' -> '{target}' denied: {note}"
                )));
            }
        }

        let outcome = match self.controller.apply_hot_switch(target, reason, false) {
            Ok(o) => o,
            Err(err) => return Ok(ToolOutput::err(err)),
        };

        let payload = json!({
            "switched": outcome.switched,
            "from": outcome.from,
            "to": outcome.to,
            "reason": outcome.reason,
            "active_modules": outcome.active_modules,
            "visible_tools": outcome.visible_tools,
            "work_mode": outcome.work_mode,
            "sandbox_mode": outcome.sandbox_mode,
            "scenario_guidelines": outcome.guidelines,
        });
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&payload)?))
    }
}
