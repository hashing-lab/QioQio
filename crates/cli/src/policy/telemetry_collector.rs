//! Live runtime telemetry collector (`HarnessTelemetryCollector`) that builds
//! [`HarnessTelemetrySnapshot`] from `ProfileConfig`, `ToolRegistry`,
//! `ProgressiveSkillsPlugin`, `BlackboardStore`, `EventLog`, and `PrefixStabilityGuard`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use qioqio_core::{
    BlackboardEntryKind, BlackboardLayer, BlackboardQuery, BlackboardStore, EventLog,
    EventPayload, LlmRequest, Role, SessionId, ToolRegistry, ToolSpec,
};
use qioqio_llm::PrefixStabilityGuard;
use qioqio_plugins::m02_progressive_skills::ProgressiveSkillsPlugin;
use qioqio_plugins::m14_frontier_ledger::{FrontierMatrix, load_frontier_summary};
use qioqio_plugins::m17_radix_control::RadixControlPlugin;
use qioqio_profiles::ProfileConfig;
use serde_json::Value;

use crate::wiring::DEFAULT_STATIC_PREFIX;

use super::telemetry::{
    ContextBreakdown, FrontierHudProgress, HarnessTelemetrySnapshot, KNOWN_MODULE_IDS,
    McpServerTelemetry, ModulesStatus, SharedActiveMasks, SkillTelemetryEntry, SkillsStatus,
    ToolTelemetryEntry, ToolTokenEntry, ToolsMcpStatus, autocompact_threshold_with_cap,
    detect_mcp_server_name, effective_context_window, effective_output_ceiling_tokens,
    estimate_text_tokens, estimate_tool_spec_tokens, short_module_id,
};

/// Shared runtime telemetry collector wired across CLI, `RuntimePolicyPlugin`,
/// `HarnessIntrospectionPlugin`, `HarnessStatusTool`, and `/context`.
pub struct HarnessTelemetryCollector {
    profile: RwLock<ProfileConfig>,
    workspace_root: PathBuf,
    session_id: SessionId,
    tool_registry: Arc<RwLock<ToolRegistry>>,
    blackboard: Arc<dyn BlackboardStore>,
    event_log: Arc<dyn EventLog>,
    progressive_skills: Option<Arc<ProgressiveSkillsPlugin>>,
    radix_control: RwLock<Option<Arc<RadixControlPlugin>>>,
    active_masks: SharedActiveMasks,
    shared_guards: RwLock<Arc<RwLock<Vec<Arc<PrefixStabilityGuard>>>>>,
    sandbox_mode: RwLock<String>,
    plan_mode: AtomicBool,
    work_mode: RwLock<String>,
    active_role: RwLock<String>,
    last_snapshot: RwLock<Option<HarnessTelemetrySnapshot>>,
}

impl HarnessTelemetryCollector {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        profile: ProfileConfig,
        workspace_root: PathBuf,
        session_id: SessionId,
        tool_registry: Arc<RwLock<ToolRegistry>>,
        blackboard: Arc<dyn BlackboardStore>,
        event_log: Arc<dyn EventLog>,
        progressive_skills: Option<Arc<ProgressiveSkillsPlugin>>,
        active_masks: SharedActiveMasks,
    ) -> Self {
        let initial_role = profile.scenario.default_role.clone();
        let initial_sandbox = if profile.sandbox.read_only_rootfs {
            "strict".to_owned()
        } else {
            "guard".to_owned()
        };
        Self {
            profile: RwLock::new(profile),
            workspace_root,
            session_id,
            tool_registry,
            blackboard,
            event_log,
            progressive_skills,
            radix_control: RwLock::new(None),
            active_masks,
            shared_guards: RwLock::new(Arc::new(RwLock::new(Vec::new()))),
            sandbox_mode: RwLock::new(initial_sandbox),
            plan_mode: AtomicBool::new(false),
            work_mode: RwLock::new("act".to_owned()),
            active_role: RwLock::new(initial_role),
            last_snapshot: RwLock::new(None),
        }
    }

    pub fn with_radix_control(self, plugin: Arc<RadixControlPlugin>) -> Self {
        self.set_radix_control(Some(plugin));
        self
    }

    pub fn set_radix_control(&self, plugin: Option<Arc<RadixControlPlugin>>) {
        if let Ok(mut g) = self.radix_control.write() {
            *g = plugin;
        }
    }

    pub fn sync_profile(&self, profile: ProfileConfig) {
        if let Ok(mut g) = self.profile.write() {
            *g = profile;
        }
    }

    pub fn set_shared_guards(&self, guards: Arc<RwLock<Vec<Arc<PrefixStabilityGuard>>>>) {
        if let Ok(mut g) = self.shared_guards.write() {
            *g = guards;
        }
    }

    pub fn set_sandbox_mode(&self, mode: impl Into<String>) {
        if let Ok(mut g) = self.sandbox_mode.write() {
            *g = mode.into();
        }
    }

    pub fn set_plan_mode(&self, active: bool) {
        self.plan_mode.store(active, Ordering::Relaxed);
        if active {
            self.set_work_mode("plan");
        } else if self
            .work_mode
            .read()
            .is_ok_and(|g| g.as_str() == "plan")
        {
            self.set_work_mode("act");
        }
    }

    pub fn set_work_mode(&self, mode: impl Into<String>) {
        if let Ok(mut g) = self.work_mode.write() {
            *g = mode.into();
        }
    }

    pub fn work_mode(&self) -> String {
        if self.plan_mode.load(Ordering::Relaxed) {
            return "plan".to_owned();
        }
        self.work_mode.read().map(|g| g.clone()).unwrap_or_else(|_| "act".to_owned())
    }

    pub fn set_active_role(&self, role: impl Into<String>) {
        if let Ok(mut g) = self.active_role.write() {
            *g = role.into();
        }
    }

    pub fn is_hud_enabled(&self) -> bool {
        self.profile
            .read()
            .map(|p| p.model.harness_hud_enabled)
            .unwrap_or(true)
    }

    pub fn last_snapshot(&self) -> Option<HarnessTelemetrySnapshot> {
        self.last_snapshot.read().ok().and_then(|g| g.clone())
    }

    /// Collects a fresh, live [`HarnessTelemetrySnapshot`]. When `live_req` is supplied
    /// (from `wrap_model_call`), message and tool-mask accounting reflects the exact
    /// outgoing request; otherwise it reconstructs active state from the event log & registry.
    pub async fn collect(&self, live_req: Option<&LlmRequest>) -> HarnessTelemetrySnapshot {
        let profile = self
            .profile
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let active_role = self
            .active_role
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| profile.scenario.default_role.clone());
        let sandbox_mode = self
            .sandbox_mode
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "guard".to_owned());
        let plan_mode = self.plan_mode.load(Ordering::Relaxed);
        let work_mode = self.work_mode();

        let enabled_set: BTreeSet<String> = profile.plugins.effective_enabled().into_iter().collect();
        let mut enabled: Vec<String> = enabled_set.iter().cloned().collect();
        enabled.sort();
        let disabled: Vec<String> = KNOWN_MODULE_IDS
            .iter()
            .filter(|id| !enabled_set.contains(**id))
            .map(|id| (*id).to_owned())
            .collect();
        let active_short_ids: Vec<String> = enabled.iter().map(|id| short_module_id(id)).collect();

        let prefix_guard_epochs: Vec<u64> = self
            .shared_guards
            .read()
            .ok()
            .and_then(|holder| holder.read().ok().map(|v| v.iter().map(|g| g.epoch()).collect()))
            .unwrap_or_default();
        let prefix_cache_stable = prefix_guard_epochs.iter().all(|&ep| ep == 0);

        let static_prefix_str = live_req
            .map(|r| r.static_system_prefix.as_str())
            .filter(|s| !s.is_empty())
            .or(profile.model.static_system_prefix.as_deref())
            .unwrap_or(DEFAULT_STATIC_PREFIX);
        let static_system_prefix_tokens = estimate_text_tokens(static_prefix_str);

        let (project_rules_tokens, skill_index_tokens, skills_status) =
            self.collect_skills_and_rules().await;
        let system_rules_tokens = static_system_prefix_tokens.saturating_add(project_rules_tokens);

        let (bb_facts_count, bb_findings_count, blackboard_projection_tokens) =
            self.collect_blackboard(&enabled_set).await;
        let frontier_summary = load_frontier_summary(self.blackboard.as_ref())
            .await
            .unwrap_or_default();
        let (frontier_display, frontier_progress) = if frontier_summary.total > 0 {
            let (wave_phase, next_priority_target) =
                match FrontierMatrix::peek_ranked_queue(self.blackboard.as_ref()).await {
                    Ok((phase, ranked)) => (
                        Some(phase.as_str().to_owned()),
                        ranked
                            .first()
                            .map(|(_, c)| format!("{} [{}]", c.surface_key, c.dimension)),
                    ),
                    Err(_) => (None, None),
                };
            (
                Some(format!(
                    "{}/{}",
                    frontier_summary.covered, frontier_summary.total
                )),
                Some(FrontierHudProgress {
                    covered: frontier_summary.covered,
                    total: frontier_summary.total,
                    uncovered_high_priority: frontier_summary.high_priority_remaining,
                    reopen_candidates: frontier_summary.reopen_candidates,
                    expandable_scoped_tried: frontier_summary.expandable_scoped_tried,
                    wave_phase,
                    next_priority_target,
                }),
            )
        } else if let Some(radix) = self.radix_control.read().ok().and_then(|g| g.clone()) {
            let snap = radix.hud_snapshot();
            if snap.total > 0 || snap.verified_goals > 0 {
                (
                    Some(format!("{}/{}", snap.covered, snap.total)),
                    Some(FrontierHudProgress {
                        covered: snap.covered,
                        total: snap.total,
                        uncovered_high_priority: snap.uncovered_high_priority,
                        reopen_candidates: snap.reopen_candidates,
                        expandable_scoped_tried: 0,
                        wave_phase: Some(snap.stage.as_str().to_owned()),
                        next_priority_target: snap.next_priority_target,
                    }),
                )
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };

        let loaded_skills_tokens: u64 = skills_status
            .loaded
            .iter()
            .map(|s| s.estimated_tokens)
            .sum();
        let skills_blackboard_tokens = skill_index_tokens
            .saturating_add(loaded_skills_tokens)
            .saturating_add(blackboard_projection_tokens);

        let (tools_and_mcp, builtin_tools_tokens, mcp_tools_tokens, top_tools) =
            self.collect_tools_and_mcp(&active_role, live_req).await;
        let tools_mcp_tokens = builtin_tools_tokens.saturating_add(mcp_tools_tokens);

        let (user_assistant_tokens, tool_io_tokens, compaction_message_count, spill_saved_bytes) =
            self.collect_messages_io(live_req).await;
        let messages_io_tokens = user_assistant_tokens.saturating_add(tool_io_tokens);

        let model_id = live_req
            .map(|r| r.model.clone())
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| profile.model.default_model.clone());
        let window_tokens = effective_context_window(&profile, Some(&model_id)).max(1);
        let used_tokens = system_rules_tokens
            .saturating_add(tools_mcp_tokens)
            .saturating_add(skills_blackboard_tokens)
            .saturating_add(messages_io_tokens);
        let used_pct = ((used_tokens as f64 / window_tokens as f64) * 100.0).clamp(0.0, 100.0);
        let free_headroom_tokens = window_tokens.saturating_sub(used_tokens);

        let (output_ceiling_tokens, output_ceiling_src) =
            effective_output_ceiling_tokens(&profile, live_req.and_then(|r| r.max_tokens));
        let output_ceiling_source = output_ceiling_src.to_owned();

        let m05 = &profile.plugins.config.m05_context_hygiene;
        let autocompact_trigger_tokens = autocompact_threshold_with_cap(
            window_tokens,
            output_ceiling_tokens,
            profile.model.compaction_token_threshold,
            m05.compaction_trigger_pct,
            m05.compaction_safety_reserve_tokens,
            m05.compaction_max_tokens,
        );
        let autocompact_trigger_pct = ((u128::from(autocompact_trigger_tokens) * 100
            + u128::from(window_tokens) / 2)
            / u128::from(window_tokens))
        .min(100) as u8;
        let headroom_to_autocompact_tokens =
            autocompact_trigger_tokens.saturating_sub(used_tokens);

        let snap = HarnessTelemetrySnapshot {
            context: ContextBreakdown {
                model_id,
                window_tokens,
                used_tokens,
                used_pct,
                free_headroom_tokens,
                output_ceiling_tokens,
                output_ceiling_source,
                autocompact_trigger_pct,
                autocompact_trigger_tokens,
                headroom_to_autocompact_tokens,
                compaction_message_count,
                compaction_message_threshold: m05.compaction_message_threshold,
                compaction_target_tokens: m05.compaction_target_tokens,
                system_rules_tokens,
                static_system_prefix_tokens,
                project_rules_tokens,
                prefix_cache_stable,
                prefix_guard_epochs,
                tools_mcp_tokens,
                builtin_tools_tokens,
                mcp_tools_tokens,
                top_tools,
                skills_blackboard_tokens,
                skill_index_tokens,
                loaded_skills_tokens,
                blackboard_projection_tokens,
                messages_io_tokens,
                user_assistant_tokens,
                tool_io_tokens,
                spill_saved_bytes,
            },
            modules: ModulesStatus {
                scenario: profile.scenario.id.clone(),
                available_scenarios: qioqio_profiles::CANONICAL_SCENARIOS
                    .iter()
                    .copied()
                    .filter(|s| *s != profile.scenario.id.as_str())
                    .map(str::to_owned)
                    .collect(),
                enabled,
                disabled,
                active_short_ids,
                sandbox_mode,
                sandbox_backend: format!("{:?}", profile.sandbox.kind).to_ascii_lowercase(),
                blackboard_facts_count: bb_facts_count,
                blackboard_findings_count: bb_findings_count,
                frontier: frontier_display,
                frontier_progress,
                topology: format!("{:?}", profile.scenario.topology).to_ascii_lowercase(),
                plan_mode,
                work_mode,
            },
            tools_and_mcp,
            skills: skills_status,
        };

        if let Ok(mut g) = self.last_snapshot.write() {
            *g = Some(snap.clone());
        }
        snap
    }

    async fn collect_skills_and_rules(&self) -> (u64, u64, SkillsStatus) {
        let Some(m02) = &self.progressive_skills else {
            return (
                0,
                0,
                SkillsStatus {
                    loaded_count: 0,
                    available_count: 0,
                    loaded: Vec::new(),
                    available: Vec::new(),
                },
            );
        };

        let mut catalog = m02.catalog_snapshot().await;
        if catalog.skills.is_empty() && catalog.agents_map.is_none() {
            m02.refresh_index(&self.workspace_root, &self.workspace_root)
                .await;
            catalog = m02.catalog_snapshot().await;
        }

        let project_rules_tokens = catalog
            .agents_map
            .as_ref()
            .map(|(_, content)| estimate_text_tokens(content))
            .unwrap_or(0);

        let mut index_text = String::new();
        let mut available = Vec::with_capacity(catalog.skills.len());
        for entry in catalog.skills.values() {
            let line = format!(
                "- {}: {}\n",
                entry.frontmatter.name, entry.frontmatter.description
            );
            index_text.push_str(&line);
            let body_tokens = std::fs::read_to_string(&entry.skill_md_path)
                .map(|raw| estimate_text_tokens(&raw))
                .unwrap_or_else(|_| estimate_text_tokens(&line));
            available.push(SkillTelemetryEntry {
                name: entry.frontmatter.name.clone(),
                description: entry.frontmatter.description.clone(),
                estimated_tokens: body_tokens,
            });
        }
        let skill_index_tokens = if index_text.is_empty() {
            0
        } else {
            estimate_text_tokens("[Available Skills]\n") + estimate_text_tokens(&index_text)
        };

        let activations = m02.activations().session_activations(&self.session_id);
        let mut loaded_names = BTreeSet::new();
        for act in activations {
            loaded_names.insert(act.skill_name);
        }
        if let Ok(all_events) = self.event_log.all_events().await {
            for ev in &all_events {
                if let EventPayload::ToolCall {
                    tool_name,
                    arguments,
                    ..
                } = &ev.payload
                    && tool_name == "skill_load"
                    && let Some(name) = arguments.get("name").and_then(Value::as_str)
                {
                    loaded_names.insert(name.to_owned());
                }
            }
        }

        let loaded: Vec<SkillTelemetryEntry> = loaded_names
            .into_iter()
            .map(|name| {
                if let Some(found) = available.iter().find(|s| s.name == name) {
                    found.clone()
                } else {
                    SkillTelemetryEntry {
                        name,
                        description: String::new(),
                        estimated_tokens: 0,
                    }
                }
            })
            .collect();

        let status = SkillsStatus {
            loaded_count: loaded.len(),
            available_count: available.len(),
            loaded,
            available,
        };
        (project_rules_tokens, skill_index_tokens, status)
    }

    async fn collect_blackboard(&self, enabled_set: &BTreeSet<String>) -> (usize, usize, u64) {
        let entries = self
            .blackboard
            .list(BlackboardQuery {
                layer: None,
                kind: None,
                prefix: None,
                top_k: 256,
            })
            .await
            .unwrap_or_default();
        let total = entries.len();
        let findings = entries
            .iter()
            .filter(|e| e.kind == BlackboardEntryKind::Finding)
            .count();

        if !(enabled_set.contains("m04_state_blackboard")
            || enabled_set.contains("m14_frontier_ledger"))
            || entries.is_empty()
        {
            return (total, findings, 0);
        }

        let mut projected_chars = 0usize;
        let mut proj_buf = String::new();
        for entry in &entries {
            if matches!(entry.layer, BlackboardLayer::Core | BlackboardLayer::Working) {
                let layer_lbl = match entry.layer {
                    BlackboardLayer::Core => "core",
                    BlackboardLayer::Working => "working",
                    BlackboardLayer::Archive => "archive",
                };
                let line = format!("- [{layer_lbl}] {}: {}\n", entry.key, entry.value);
                if projected_chars + line.len() > 12_000 {
                    break;
                }
                projected_chars += line.len();
                proj_buf.push_str(&line);
            }
        }
        (total, findings, estimate_text_tokens(&proj_buf))
    }

    async fn collect_tools_and_mcp(
        &self,
        active_role: &str,
        live_req: Option<&LlmRequest>,
    ) -> (ToolsMcpStatus, u64, u64, Vec<ToolTokenEntry>) {
        let (all_specs, active_mask): (Vec<ToolSpec>, Option<BTreeSet<String>>) =
            if let Some(req) = live_req {
                (req.tools.clone(), req.visible_tool_mask.clone())
            } else {
                let specs = self
                    .tool_registry
                    .read()
                    .map(|g| g.all_specs())
                    .unwrap_or_default();
                let mask = self
                    .active_masks
                    .read()
                    .ok()
                    .and_then(|g| {
                        g.get(&(self.session_id.clone(), active_role.to_owned()))
                            .cloned()
                            .flatten()
                    })
                    .or_else(|| {
                        self.profile
                            .read()
                            .ok()
                            .and_then(|p| super::guards::effective_role_visible_tools(&p, active_role))
                    });
                (specs, mask)
            };

        let total_registered_count = all_specs.len();
        let mut visible_tool_count = 0usize;
        let mut builtin_tools = Vec::new();
        let mut mcp_groups: BTreeMap<String, (Vec<String>, u64)> = BTreeMap::new();
        let mut builtin_tokens = 0u64;
        let mut mcp_tokens = 0u64;
        let mut all_tool_costs: Vec<ToolTokenEntry> = Vec::new();

        for spec in &all_specs {
            let visible = match &active_mask {
                Some(mask) => mask.contains(&spec.name),
                None => !spec.deferred,
            };
            let est = estimate_tool_spec_tokens(spec);
            let mcp_srv = detect_mcp_server_name(spec);
            if visible {
                visible_tool_count += 1;
                all_tool_costs.push(ToolTokenEntry {
                    name: spec.name.clone(),
                    server: mcp_srv.clone(),
                    tokens: est,
                });
            }
            if let Some(srv) = mcp_srv {
                if visible {
                    mcp_tokens = mcp_tokens.saturating_add(est);
                }
                let entry = mcp_groups.entry(srv).or_default();
                entry.0.push(spec.name.clone());
                if visible {
                    entry.1 = entry.1.saturating_add(est);
                }
            } else {
                if visible {
                    builtin_tokens = builtin_tokens.saturating_add(est);
                }
                builtin_tools.push(ToolTelemetryEntry {
                    name: spec.name.clone(),
                    read_only: spec.read_only,
                    deferred: spec.deferred,
                    visible,
                    estimated_tokens: est,
                });
            }
        }

        let mut mcp_servers: Vec<McpServerTelemetry> = mcp_groups
            .into_iter()
            .map(|(name, (tools, estimated_tokens))| McpServerTelemetry {
                name,
                status: "connected".to_owned(),
                tool_count: tools.len(),
                estimated_tokens,
                tools,
            })
            .collect();

        if let Some(m02) = &self.progressive_skills
            && let Ok(Some(mcp_cfg)) = m02.load_mcp_config(&self.workspace_root).await
            && let Some(servers_obj) = mcp_cfg.get("mcpServers").and_then(Value::as_object)
        {
            for srv_name in servers_obj.keys() {
                if !mcp_servers.iter().any(|s| s.name == *srv_name) {
                    mcp_servers.push(McpServerTelemetry {
                        name: srv_name.clone(),
                        status: "configured".to_owned(),
                        tool_count: 0,
                        estimated_tokens: 0,
                        tools: Vec::new(),
                    });
                }
            }
        }

        all_tool_costs.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.name.cmp(&b.name)));
        all_tool_costs.truncate(5);

        (
            ToolsMcpStatus {
                visible_tool_count,
                total_registered_count,
                builtin_tools,
                mcp_servers,
            },
            builtin_tokens,
            mcp_tokens,
            all_tool_costs,
        )
    }

    async fn collect_messages_io(&self, live_req: Option<&LlmRequest>) -> (u64, u64, usize, u64) {
        if let Some(req) = live_req {
            let mut user_asst = 0u64;
            let mut tool_io = 0u64;
            let mut msg_count = 0usize;
            let last_real_user = qioqio_core::last_real_user_message_index(&req.messages);
            for (idx, msg) in req.messages.iter().enumerate() {
                if msg.role == Role::System
                    && (msg.content.starts_with("[Available Skills]")
                        || msg.content.starts_with("[Project Navigation Map")
                        || msg.content.starts_with("[Blackboard"))
                {
                    continue;
                }
                msg_count += 1;
                match msg.role {
                    Role::Tool => {
                        tool_io = tool_io
                            .saturating_add(estimate_text_tokens(&msg.content))
                            .saturating_add(1);
                    }
                    Role::User | Role::Assistant | Role::System => {
                        user_asst = user_asst
                            .saturating_add(estimate_text_tokens(&msg.content))
                            .saturating_add(1);
                        if (last_real_user.is_none_or(|u| idx >= u) || msg.has_thought_signature())
                            && let Some(rc) = &msg.reasoning_content
                        {
                            user_asst = user_asst.saturating_add(estimate_text_tokens(rc));
                        }
                        for tc in &msg.tool_calls {
                            let arg_str = serde_json::to_string(&tc.arguments).unwrap_or_default();
                            tool_io = tool_io
                                .saturating_add(estimate_text_tokens(&tc.name))
                                .saturating_add(estimate_text_tokens(&arg_str))
                                .saturating_add(1);
                        }
                    }
                }
            }
            return (user_asst, tool_io, msg_count, 0);
        }

        let Ok(head) = self.event_log.head().await else {
            return (0, 0, 0, 0);
        };
        let Some(head_id) = head else {
            return (0, 0, 0, 0);
        };
        let Ok(lineage) = self.event_log.lineage(&head_id).await else {
            return (0, 0, 0, 0);
        };

        let start_idx = lineage
            .iter()
            .rposition(|ev| matches!(ev.payload, EventPayload::CompactionCheckpoint { .. }))
            .unwrap_or(0);

        let active_slice = &lineage[start_idx..];
        let last_real_user_ev = active_slice.iter().rposition(|ev| match &ev.payload {
            EventPayload::UserInput { .. } => true,
            EventPayload::SteeringInject { source, .. } => {
                !qioqio_core::is_plugin_context_source(source)
            }
            _ => false,
        });

        let mut user_asst = 0u64;
        let mut tool_io = 0u64;
        let mut msg_count = 0usize;
        for (rel_idx, ev) in active_slice.iter().enumerate() {
            match &ev.payload {
                EventPayload::CompactionCheckpoint {
                    summary,
                    kept_messages,
                    ..
                } => {
                    user_asst = user_asst.saturating_add(estimate_text_tokens(summary));
                    for msg in kept_messages {
                        msg_count += 1;
                        if msg.role == Role::Tool {
                            tool_io = tool_io.saturating_add(estimate_text_tokens(&msg.content));
                        } else {
                            user_asst =
                                user_asst.saturating_add(estimate_text_tokens(&msg.content));
                        }
                    }
                }
                EventPayload::UserInput { content, .. }
                | EventPayload::SteeringInject { content, .. } => {
                    msg_count += 1;
                    user_asst = user_asst
                        .saturating_add(estimate_text_tokens(content))
                        .saturating_add(1);
                }
                EventPayload::ModelResponse {
                    content,
                    reasoning_content,
                    tool_calls,
                    ..
                } => {
                    msg_count += 1;
                    user_asst = user_asst
                        .saturating_add(estimate_text_tokens(content))
                        .saturating_add(1);
                    if last_real_user_ev.is_none_or(|u| rel_idx >= u)
                        && let Some(rc) = reasoning_content
                    {
                        user_asst = user_asst.saturating_add(estimate_text_tokens(rc));
                    }
                    for tc in tool_calls {
                        let arg_str = serde_json::to_string(&tc.arguments).unwrap_or_default();
                        tool_io = tool_io
                            .saturating_add(estimate_text_tokens(&tc.name))
                            .saturating_add(estimate_text_tokens(&arg_str))
                            .saturating_add(1);
                    }
                }
                EventPayload::ToolResult { output, .. } => {
                    msg_count += 1;
                    tool_io = tool_io
                        .saturating_add(estimate_text_tokens(&output.content))
                        .saturating_add(1);
                }
                _ => {}
            }
        }
        let spill_saved_bytes = lineage.iter().filter_map(|event| {
            let EventPayload::ToolResult { output, .. } = &event.payload else {
                return None;
            };
            output.offloaded_path.as_ref()?;
            let raw_bytes = output.metadata.get("offloaded_bytes")
                .or_else(|| output.metadata.get("m13_raw_bytes"))?.as_u64()?;
            Some(raw_bytes.saturating_sub(output.content.len() as u64))
        }).fold(0u64, u64::saturating_add);
        (user_asst, tool_io, msg_count, spill_saved_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{InMemoryBlackboardStore, InMemoryEventLog};
    use qioqio_plugins::m17_radix_control::RadixControlConfig;

    #[tokio::test]
    async fn collect_projects_m17_radix_frontier_progress_when_m14_empty() {
        let mut profile = ProfileConfig::default();
        profile.plugins.enabled.push("m17_radix_control".to_owned());
        let reg = Arc::new(RwLock::new(ToolRegistry::new()));
        let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
        let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let m17 = Arc::new(RadixControlPlugin::new(RadixControlConfig::default()));
        m17.shared_state().write_state(|s| {
            s.upsert_frontier("http://10.0.0.2/admin", "method:GET", 90, 1000);
        });
        let collector = HarnessTelemetryCollector::new(
            profile,
            PathBuf::from("."),
            SessionId::new(),
            reg,
            bb,
            log,
            None,
            Arc::new(RwLock::new(BTreeMap::new())),
        )
        .with_radix_control(m17);

        let snap = collector.collect(None).await;
        assert_eq!(snap.modules.frontier.as_deref(), Some("0/1"));
        let fp = snap
            .modules
            .frontier_progress
            .expect("radix frontier_progress");
        assert_eq!(fp.covered, 0);
        assert_eq!(fp.total, 1);
        assert_eq!(fp.uncovered_high_priority, 1);
        assert_eq!(fp.wave_phase.as_deref(), Some("stage1_fast"));
        assert_eq!(
            fp.next_priority_target.as_deref(),
            Some("http://10.0.0.2/admin [method:GET]")
        );
    }
}
