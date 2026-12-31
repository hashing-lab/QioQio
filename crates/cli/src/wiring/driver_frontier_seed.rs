//! Wave 0 cold seed probe for [`FrontierDriver`]: discovers initial surfaces, protocol
//! invariants, evidence, and shared read-only artifacts on an empty `FrontierMatrix` and
//! immediately destroys its ephemeral context.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use qioqio_core::{
    AgentId, AgentRunOutcome, AgentTask, BudgetLimits, DefaultSessionState, EventLog,
    ExecutionContext, ExecutorKind, HarnessEngine, InMemoryEventLog, PluginManager,
    RunTermination, SessionId, SessionState, TaskId, TokenUsage, ToolRegistry,
};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    FocusEscalationConfig, ProbeExpectedJson, ProbeProgressTracker, ProbeRuntimeGuardPlugin,
    SlotGear, SlotGearController, apply_probe_runtime_options, build_cold_probe_scope_plugin,
};
use qioqio_plugins::m14_frontier_ledger::{
    ARTIFACTS_DIR_ENV_VAR, AnalysisAspect, ArtifactCommitRequest, EvidenceKind,
    EvidenceWriteInput, FRONTIER_SINK_ENV_VAR, ReopenScope, SinkIngestContext,
    commit_artifact_in_workdir, emit_m14_ledger_log, extract_target_host, format_evidence_log_line, ingest_frontier_records,
    ingest_frontier_sink_delta_extended, is_relative_service_route, record_evidence,
    register_protocol_invariant_scoped, resolve_persistent_artifacts_dir,
};
use serde_json::{Value, json};

use super::driver_frontier::FrontierDriver;
use super::driver_frontier_helpers::{
    DEFAULT_SEED_TIMEOUT_SECS, normalize_relative_records_for_goal, parse_seed_payload,
    resolve_single_seed_host,
};
use super::timeout_scale::effective_seed_timeout_secs;

/// Stamps `origin_host` metadata onto hostless local surfaces discovered while probing an
/// unambiguous single remote host, without overwriting any explicit host metadata.
pub(super) fn stamp_local_surface_origin_host(
    records: &mut [qioqio_plugins::m14_frontier_ledger::FrontierSinkRecord],
    origin_host: Option<&str>,
) {
    let Some(host) = origin_host.map(str::trim).filter(|h| !h.is_empty()) else {
        return;
    };
    for rec in records {
        if extract_target_host(&rec.uri).is_some() || is_relative_service_route(&rec.uri) {
            continue;
        }
        let needs_host = rec
            .meta
            .as_ref()
            .and_then(Value::as_object)
            .is_none_or(|m| !m.contains_key("target_host") && !m.contains_key("origin_host"));
        if needs_host {
            let obj = rec.meta.get_or_insert_with(|| json!({})).as_object_mut();
            if let Some(map) = obj {
                map.insert("origin_host".to_owned(), json!(host));
            }
        }
    }
}

/// Wave 0 cold seed probe: discovers initial surfaces on an empty `FrontierMatrix` and
/// immediately destroys its ephemeral context.
pub(super) async fn run_cold_seed_probe(
    driver: &FrontierDriver,
    goal_prompt: &str,
    base_ctx: &ExecutionContext,
    iron_rules: &[String],
) -> Result<(usize, TokenUsage, bool, String)> {
    let seed_log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let seed_sid = SessionId::new();
    let mut seed_reads =
        qioqio_tools::explicit_read_grants::list_session_read_grants(&base_ctx.session_id);
    let mut seed_writes =
        qioqio_tools::approved_write_scope::list_session_writable_roots(&base_ctx.session_id);
    if let Some(art_dir) = base_ctx
        .env
        .get(ARTIFACTS_DIR_ENV_VAR)
        .filter(|s| !s.trim().is_empty())
    {
        let art_path = std::path::PathBuf::from(art_dir);
        if !seed_reads.contains(&art_path) {
            seed_reads.push(art_path);
        }
    }
    if let Some(shared_ws) = base_ctx
        .env
        .get("QIOQIO_SHARED_WORKSPACE")
        .filter(|s| !s.trim().is_empty())
    {
        let shared_path = std::path::PathBuf::from(shared_ws);
        if !seed_reads.contains(&shared_path) {
            seed_reads.push(shared_path.clone());
        }
        if !seed_writes.contains(&shared_path) {
            seed_writes.push(shared_path);
        }
    }
    if !seed_reads.is_empty() {
        qioqio_tools::explicit_read_grants::grant_session_read_paths(&seed_sid, seed_reads);
    }
    if !seed_writes.is_empty() {
        qioqio_tools::approved_write_scope::grant_session_writable_roots(&seed_sid, seed_writes);
    }
    struct SeedGrantCleanup(SessionId);
    impl Drop for SeedGrantCleanup {
        fn drop(&mut self) {
            qioqio_tools::explicit_read_grants::clear_session_read_grants(&self.0);
            qioqio_tools::approved_write_scope::clear_session_writable_roots(&self.0);
        }
    }
    let _seed_grant_cleanup = SeedGrantCleanup(seed_sid.clone());
    let seed_tool_steps = if driver.config().max_steps_per_probe == 0 {
        0
    } else {
        driver.config().max_steps_per_probe.clamp(6, 16)
    };
    let seed_wall_secs = effective_seed_timeout_secs(DEFAULT_SEED_TIMEOUT_SECS);
    let seed_escalation = FocusEscalationConfig {
        enabled: false,
        ..FocusEscalationConfig::default()
    };
    let seed_gear = Arc::new(
        SlotGearController::new(
            SlotGear::Probe,
            seed_tool_steps,
            seed_wall_secs,
            0,
            0,
            0,
            seed_escalation,
            Arc::new(ProbeProgressTracker::new()),
            None,
        )
        .with_external_wrapup_epoch(driver.external_wrapup_epoch()),
    );
    let seed_budget = BudgetLimits {
        max_steps: if seed_tool_steps == 0 {
            0
        } else {
            seed_tool_steps.saturating_add(3)
        },
        max_tokens: 0,
        max_wall_secs: seed_gear.deadlock_safety_cap_secs(),
    };
    let raw_seed_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        seed_sid.clone(),
        Arc::clone(&seed_log),
        seed_budget,
        iron_rules.to_vec(),
    ));
    let seed_liveness = driver.pump().liveness_tracker();
    let seed_session: Arc<dyn SessionState> = match &seed_liveness {
        Some(tracker) => qioqio_plugins::LivenessObservingSession::wrap(
            raw_seed_session,
            Arc::clone(tracker),
        ),
        None => raw_seed_session,
    };
    let seed_agent = AgentId::from_string("frontier-seed-wave0");
    let pm = Arc::new(PluginManager::new(1));
    let shared_static_skill_guard = driver.pump().static_skill_guard();
    // Mount `StaticSkillCommandGuardPlugin` BEFORE `m13_output_compressor` (matching Wave 1..N)
    // so post-tool unwinding runs M13 spill creation before imprint rules inspect `m13_spill_path`.
    if let Some(sg) = &shared_static_skill_guard {
        let mut tmp = ToolRegistry::new();
        let _ = pm.mount(Arc::clone(sg) as Arc<dyn qioqio_core::HarnessPlugin>, &mut tmp);
    }
    for base in driver.seed_plugins() {
        let pid = base.metadata().id.as_str();
        // Exclude M02/M04/M11/M14 so Wave 0 shares the exact frozen static_system_prefix
        // with Wave 1..N cold workers and the stateless Synthesizer (PrefixStabilityGuard epoch 0).
        if pid != "m02_progressive_skills"
            && pid != "m04_state_blackboard"
            && pid != "m11_multi_agent_orchestrator"
            && pid != "m14_frontier_ledger"
        {
            if pid == "m02_static_skill_cmd_guard" && shared_static_skill_guard.is_some() {
                continue;
            }
            let mut tmp = ToolRegistry::new();
            let _ = pm.mount(Arc::clone(base), &mut tmp);
        }
    }
    let aspect_choices = AnalysisAspect::ALL
        .iter()
        .map(|a| a.as_str())
        .collect::<Vec<_>>()
        .join("|");
    let wrap_up_msg = format!(
        "[FINAL WRAP-UP STEP] Wave 0 discovery tool budget ({seed_tool_steps}) reached. Do NOT call any more tools. Reserve kind=\"deliverable\" strictly for final mission deliverables (use \"verified_fact\" for observations/saved files). Reply immediately with ONLY this JSON object summarizing EVERY concrete surface/artifact, verified protocol invariant, evidence, and downloaded files/artifacts discovered above (choose dims from {aspect_choices} or concise target-matched aspect tags; use trust=\"confirmed\" ONLY for live-observed targets and \"inferred\" for guesses): {{\"surfaces\":[{{\"uri\":\"<endpoint_or_artifact_id>\",\"dims\":[\"<aspect_or_tag>\"],\"trust\":\"confirmed|inferred|isolated_noise\"}}],\"invariants\":[{{\"key\":\"...\",\"rule\":\"<=120 chars\",\"host\":\"<optional>\",\"priority\":\"normal|high|critical\"}}],\"evidence\":[{{\"key\":\"...\",\"kind\":\"verified_fact|interesting_primitive|deliverable\",\"target\":\"...\",\"value\":{{}}}}],\"new_artifacts\":[{{\"kind\":\"source_dump|raw_spill|verified_script|binary_sample|structured_data\",\"source_path\":\"...\",\"target_host\":\"<optional>\"}}],\"goal_complete\":false,\"summary\":\"<concise>\"}}."
    );
    {
        let mut tmp = ToolRegistry::new();
        pm.mount(build_cold_probe_scope_plugin(), &mut tmp)?;
        let mut seed_guard = ProbeRuntimeGuardPlugin::new(
            seed_tool_steps,
            wrap_up_msg,
            Some(Arc::clone(&base_ctx.session)),
        )
        .with_gear_controller(Arc::clone(&seed_gear))
        .with_expected_json(ProbeExpectedJson::AnyJsonObject);
        seed_guard = apply_probe_runtime_options(
            seed_guard,
            driver.pump().runtime_options(),
            driver.pump().pump_config().inference_profiles.clone(),
            None,
            &driver.config().worker_model,
            SlotGear::Probe,
        );
        if shared_static_skill_guard.is_some() {
            let cleaned_goal =
                qioqio_plugins::m02_progressive_skills::strip_harness_injected_blocks(goal_prompt);
            seed_guard = seed_guard.with_initial_imprint_context(cleaned_goal);
        }
        pm.mount(Arc::new(seed_guard), &mut tmp)?;
    }

    let work_dir_display = base_ctx.work_dir.display();
    let seed_steps_label = if seed_tool_steps == 0 {
        "unlimited".to_owned()
    } else {
        seed_tool_steps.to_string()
    };
    let prompt = format!(
        "<mission_context>\n{goal_prompt}\n</mission_context>\n\n<frontier_seed_probe>\nwave: 0\ntool_step_budget: {seed_steps_label}\nwork_dir: {work_dir_display} (use this exact cwd for bash_pty/mux_session; do not invent /workspace)\ninstructions: Perform fast initial discovery to map concrete target surfaces or local artifacts, observed technical protocol invariants, initial evidence, and downloaded samples/source files. Stream discoveries/artifacts to $QIOQIO_FRONTIER_SINK as JSONL as you go (e.g. {{\"record_kind\":\"artifact\",\"artifact_kind\":\"binary_sample|source_dump\",\"source_path\":\"...\"}} so later cold workers reuse them via $QIOQIO_ARTIFACTS_DIR). Choose surface dims from canonical aspects ({aspect_choices}) or concise target-matched aspect tags rather than forcing HTTP access tags onto local artifacts/modules; set trust=\"confirmed\" ONLY for live-observed targets/artifacts and \"inferred\" for static/guessed candidates. Record ONLY observed target technical mechanics in invariants (NEVER restate scope or safety policies). OVERRIDE any outer output format for this Wave 0 turn — when ready (or on final wrap-up), return ONLY JSON: {{\"surfaces\":[{{\"uri\":\"<endpoint_or_artifact_id>\",\"dims\":[\"<aspect_or_tag>\"],\"trust\":\"confirmed|inferred|isolated_noise\"}}],\"invariants\":[{{\"key\":\"...\",\"rule\":\"<=120 chars\",\"host\":\"<optional>\",\"priority\":\"normal|high|critical\"}}],\"evidence\":[{{\"key\":\"...\",\"kind\":\"verified_fact|interesting_primitive|deliverable\",\"target\":\"...\",\"value\":{{}}}}],\"new_artifacts\":[{{\"kind\":\"source_dump|raw_spill|verified_script|binary_sample|structured_data\",\"source_path\":\"...\",\"target_host\":\"<optional>\"}}],\"goal_complete\":false,\"summary\":\"<concise>\"}}. Use kind=\"verified_fact\" for normal findings/saved files, \"interesting_primitive\" for high-value leads, and reserve kind=\"deliverable\" STRICTLY for verified final mission deliverables.\n</frontier_seed_probe>"
    );
    let task = AgentTask {
        task_id: TaskId::new(),
        prompt,
        role: "frontier_seed".to_owned(),
        static_system_prefix: driver.config().static_system_prefix.clone(),
        model: driver.config().worker_model.clone(),
        budget: seed_budget,
        metadata: BTreeMap::new(),
    };
    let exec_ctx = ExecutionContext {
        session_id: seed_sid,
        agent_id: seed_agent.clone(),
        workspace_root: base_ctx.workspace_root.clone(),
        work_dir: base_ctx.work_dir.clone(),
        session: seed_session,
        event_log: Arc::clone(&seed_log),
        blackboard: Arc::clone(&base_ctx.blackboard),
        sandbox: base_ctx.sandbox.clone(),
        sandbox_handle: base_ctx.sandbox_handle.clone(),
        plugin_manager: Some(Arc::clone(&pm)),
        tool_registry: Some(Arc::clone(driver.tool_registry())),
        blackboard_path: base_ctx.blackboard_path.clone(),
        env: base_ctx.env.clone(),
        cancel_rx: base_ctx.cancel_rx.clone(),
    };
    let seed_llm = driver
        .pump()
        .probe_llm()
        .unwrap_or_else(|| Arc::clone(driver.synthesizer_llm()));
    let seed_engine_cfg = driver
        .pump()
        .runtime_options()
        .native_runtime
        .as_ref()
        .map(|rt| rt.engine_config.clone())
        .unwrap_or_default();
    let seed_dispatcher: Arc<dyn qioqio_core::ToolDispatcher> = Arc::new(
        crate::policy::SafetyObservingDispatcher::new(
            Arc::new(qioqio_tools::ToolScheduler::new()),
            Arc::clone(&exec_ctx.session),
        ),
    );
    let engine = HarnessEngine::new(
        seed_llm,
        pm,
        Arc::clone(driver.tool_registry()),
        seed_dispatcher,
    )
    .with_config(seed_engine_cfg);
    let outcome = match engine.run(task, &exec_ctx).await {
        Ok(out) => out,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "Wave 0 seed probe aborted; flushing sink delta and falling back to Wave 1"
            );
            AgentRunOutcome {
                task_id: TaskId::new(),
                agent_id: seed_agent.clone(),
                executor_kind: ExecutorKind::Native,
                final_output: String::new(),
                steps: 0,
                usage: TokenUsage::default(),
                verified: false,
                termination: RunTermination::Blocked {
                    reason: err.to_string(),
                },
                head_event_id: seed_log.head().await.ok().flatten(),
            }
        }
    };
    let ev_id = outcome
        .head_event_id
        .map(|id| id.to_string())
        .unwrap_or_else(|| "wave0-seed".to_owned());

    let artifacts_dir: Option<std::path::PathBuf> = base_ctx
        .env
        .get(ARTIFACTS_DIR_ENV_VAR)
        .map(std::path::PathBuf::from)
        .or_else(|| {
            base_ctx
                .blackboard_path
                .as_deref()
                .and_then(Path::parent)
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| {
                    resolve_persistent_artifacts_dir(None, base_ctx.blackboard_path.as_deref(), p)
                })
        });
    if let Some(dir) = &artifacts_dir {
        let _ = std::fs::create_dir_all(dir);
    }

    let mut payload = parse_seed_payload(&outcome.final_output);
    normalize_relative_records_for_goal(&mut payload.surfaces, goal_prompt);
    let seed_host = resolve_single_seed_host(goal_prompt, &payload.surfaces);
    stamp_local_surface_origin_host(&mut payload.surfaces, seed_host.as_deref());

    if let Some(sink_path) = base_ctx.env.get(FRONTIER_SINK_ENV_VAR)
        && let Some(m14) = driver.frontier_ledger()
    {
        let dim_refs: Vec<&str> = driver
            .config()
            .default_sink_dimensions
            .iter()
            .map(String::as_str)
            .collect();
        let _ = ingest_frontier_sink_delta_extended(
            base_ctx.blackboard.as_ref(),
            Path::new(sink_path),
            &m14.sink_cursors(),
            &dim_refs,
            Some(ev_id.as_str()),
            &seed_agent,
            SinkIngestContext {
                event_log: Some(seed_log.as_ref()),
                artifacts_dir: artifacts_dir.as_deref(),
                work_dir: Some(&base_ctx.work_dir),
                tool_exit_code: Some(0),
                lease_manager: driver.pump().lease_manager().as_deref(),
                converge_dimensions: m14.config().enable_dimension_convergence,
                default_target_host: seed_host.as_deref(),
            },
        )
        .await;
    }

    if let Some(art_dir) = &artifacts_dir {
        for art in &payload.new_artifacts {
            if art.source_path.trim().is_empty() {
                continue;
            }
            let raw_p = std::path::PathBuf::from(art.source_path.trim());
            let resolved = if raw_p.is_relative() {
                base_ctx.work_dir.join(&raw_p)
            } else {
                raw_p
            };
            if let Ok(saved) = commit_artifact_in_workdir(
                base_ctx.blackboard.as_ref(),
                Some(seed_log.as_ref()),
                art_dir,
                Some(&base_ctx.work_dir),
                ArtifactCommitRequest {
                    kind: art.kind,
                    source_path: resolved,
                    target_host: art.target_host.clone().or_else(|| seed_host.clone()),
                    label: art.label.clone(),
                    evidence_event_id: ev_id.clone(),
                    tool_exit_code: Some(0),
                    supersedes: art.supersedes.clone(),
                    author: seed_agent.clone(),
                },
            )
            .await
            {
                emit_m14_ledger_log(
                    base_ctx.session.as_ref(),
                    &seed_agent,
                    "m14_artifact",
                    format!("wave0 committed shared artifact {}", saved.rel_path),
                    Vec::new(),
                )
                .await;
            }
        }
    }
    if !payload.surfaces.is_empty() {
        let dim_refs: Vec<&str> = driver
            .config()
            .default_sink_dimensions
            .iter()
            .map(String::as_str)
            .collect();
        if let Ok(rep) = ingest_frontier_records(
            base_ctx.blackboard.as_ref(),
            &payload.surfaces,
            &dim_refs,
            Some(ev_id.as_str()),
            &seed_agent,
        )
        .await
        {
            let sample: Vec<String> = payload
                .surfaces
                .iter()
                .take(6)
                .map(|s| s.uri.clone())
                .collect();
            emit_m14_ledger_log(
                base_ctx.session.as_ref(),
                &seed_agent,
                "m14_seed",
                format!(
                    "wave0 seeded +{} cells ({} surfaces)",
                    rep.cells_created,
                    payload.surfaces.len()
                ),
                sample,
            )
            .await;
        }
    }
    for inv in &payload.invariants {
        if let Ok(saved) = register_protocol_invariant_scoped(
            base_ctx.blackboard.as_ref(),
            &inv.key,
            &inv.rule,
            inv.effective_scope(),
            inv.priority,
            Some(ev_id.as_str()),
            driver.config().max_protocol_invariants,
            &seed_agent,
        )
        .await
        {
            emit_m14_ledger_log(
                base_ctx.session.as_ref(),
                &seed_agent,
                "m14_invariant",
                format!("+invariant [{}]: {}", saved.key, saved.rule),
                Vec::new(),
            )
            .await;
        }
    }
    for fact in &payload.evidence {
        let effective_kind = if fact.kind == EvidenceKind::Deliverable && !payload.goal_complete {
            EvidenceKind::VerifiedFact
        } else {
            fact.kind
        };
        let reopen_scope = if fact.is_credential_or_pivot == Some(true) {
            ReopenScope::CrossSurface
        } else if fact.reopen_scope != ReopenScope::None {
            fact.reopen_scope
        } else if fact.target.is_some() {
            ReopenScope::Target
        } else {
            ReopenScope::None
        };
        if let Ok(ev_out) = record_evidence(
            base_ctx.blackboard.as_ref(),
            Some(seed_log.as_ref()),
            false,
            EvidenceWriteInput {
                kind: effective_kind,
                key: fact.key.clone(),
                target_surface: fact.target.clone(),
                value: fact.value.clone(),
                evidence_event_id: ev_id.clone(),
                spill_path: fact.spill_path.clone(),
                supersedes: Vec::new(),
                reopen_scope,
                author: seed_agent.clone(),
            },
        )
        .await
        {
            emit_m14_ledger_log(
                base_ctx.session.as_ref(),
                &seed_agent,
                "m14_evidence",
                format_evidence_log_line(&ev_out.record),
                Vec::new(),
            )
            .await;
        }
    }

    Ok((
        outcome.steps,
        outcome.usage,
        payload.goal_complete,
        payload.summary,
    ))
}
