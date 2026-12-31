use std::fmt::Write as _;

use anyhow::{Result, anyhow, bail};
use qioqio_core::{ChatMessage, LlmRequest, ReasoningEffort};
use qioqio_profiles::KNOWN_PLUGIN_IDS;

use crate::auth::model_discovery::collect_local_model_candidates;
use crate::auth::scanner::{ScannerEnv, scan_host_credentials};
use crate::auth::store::{
    load_credentials, set_toml_subtable_value, update_user_config, upsert_provider_entry,
};
use crate::auth::{BUILTIN_PROVIDERS, StoredProviderEntry, canonical_provider_name};
use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::controller::{ActorState, ControllerEvent};
use crate::interactive::doctor::{
    execute_login_args, execute_logout_arg, format_doctor_text, format_provider_text,
    format_status_text,
};
use crate::interactive::history::rollback_session_tree;
use crate::interactive::settings::{
    PendingSettingsDiff, SettingScope, SettingsChange, apply_changes_to_candidate,
    build_setting_change, effort_label, format_nl_diff_text, format_plugins_text,
    format_settings_text, parse_effort, persist_changes_to_scope, persist_global_model_defaults,
    push_recent_model, resolve_plugin_id, toggle_setting_change,
};
use crate::interactive::settings_nl::parse_nl_settings_with_context;
use crate::interactive::session_repair;
use crate::interactive::slash::{SlashCommand, SlashOutcome, execute_readonly_slash};
use crate::wiring::is_offline_env;

pub(crate) fn auto_import_agent_credential(
    qioqio_home: &std::path::Path,
    target_prov: &str,
    model: &str,
    import_agent: bool,
    env: &ScannerEnv,
) -> Vec<String> {
    let report = scan_host_credentials(env);
    let Some(cred) = report
        .credentials
        .into_iter()
        .find(|c| c.provider == target_prov && c.secret.is_some())
    else {
        return Vec::new();
    };
    let mut added = Vec::new();
    if let Some(sec) = &cred.secret {
        added.push(sec.clone());
    }
    let existing = load_credentials(qioqio_home)
        .ok()
        .and_then(|c| c.providers.get(target_prov).cloned());
    let missing_or_empty = existing.is_none_or(|e| {
        e.api_key
            .as_deref()
            .is_none_or(|k| k.trim().is_empty())
            && e.external_ref.is_none()
    });
    if import_agent || missing_or_empty {
        let _ = upsert_provider_entry(
            qioqio_home,
            target_prov,
            StoredProviderEntry {
                api_key: cred.secret,
                base_url: cred.base_url,
                adapter_kind: cred.adapter_kind,
                source: Some("imported".to_owned()),
                external_ref: None,
                model: Some(model.to_owned()),
            },
        );
    }
    added
}

impl ActorState {
    pub(super) async fn run_slash(&mut self, cmd: SlashCommand, has_active_turn: bool) -> Result<SlashOutcome> {
        if let Some(res) = execute_readonly_slash(
            &cmd,
            self.locale,
            self.base_ctx.event_log.as_ref(),
            self.base_ctx.blackboard.as_ref(),
        )
        .await
        {
            return res;
        }
        match cmd {
            SlashCommand::Lang(None) => Ok(SlashOutcome::Output(format!(
                "{} {}",
                tr(self.locale, TextKey::LangCurrentPrefix),
                self.locale.code()
            ))),
            SlashCommand::Lang(Some(raw)) => {
                let Some(new_loc) = Locale::parse(&raw) else {
                    bail!(
                        "{}: '{raw}' ({})",
                        tr(self.locale, TextKey::LangInvalidPrefix),
                        tr(self.locale, TextKey::LangUsage)
                    );
                };
                self.set_active_locale(new_loc);
                if self.persist_user_config {
                    let _ = update_user_config(&self.qioqio_home, |tbl| {
                        set_toml_subtable_value(
                            tbl,
                            "ui",
                            "language",
                            toml::Value::String(new_loc.code().to_owned()),
                        );
                    });
                }
                self.user_aux.language = Some(new_loc.code().to_owned());
                self.emit_settings_synced();
        self.emit_hud_updated();
                Ok(SlashOutcome::Output(format!(
                    "{} {}",
                    tr(new_loc, TextKey::LangSwitchedPrefix),
                    new_loc.code()
                )))
            }
            SlashCommand::Status => Ok(SlashOutcome::Output(format_status_text(
                self.locale,
                &self.profile,
                &self.metrics,
                &self.qioqio_home,
                &ScannerEnv::from_env(),
            ))),
            SlashCommand::Context => {
                self.telemetry.sync_profile(self.profile.clone());
                self.telemetry.set_plan_mode(self.plan_plugin.is_active());
                self.telemetry
                    .set_active_role(self.effective_default_role.clone());
                self.telemetry.set_sandbox_mode(
                    match self.persistent_sandbox.sandbox_status().mode {
                        qioqio_sandbox::SandboxMode::Guard => "guard",
                        qioqio_sandbox::SandboxMode::StrictUntrusted => "strict",
                        qioqio_sandbox::SandboxMode::Off => "off",
                    },
                );
                let snap = self.telemetry.collect(None).await;
                let data = crate::ui_core::ContextInspectorData::from_telemetry(&snap);
                Ok(SlashOutcome::ContextInspector(Box::new(data)))
            }
            SlashCommand::Diff(args) => {
                let report =
                    crate::interactive::git_diff::collect_workspace_diff(&self.workdir, args.as_deref())?;
                Ok(SlashOutcome::DiffReport(Box::new(report)))
            }
            SlashCommand::Review(args) => {
                if has_active_turn {
                    anyhow::bail!("cannot start /review while a turn is running; wait or cancel first");
                }
                let req = crate::interactive::review::parse_interactive_review_args(args.as_deref());
                let built = crate::interactive::review::build_review_prompt(&self.workdir, &req)?;
                Ok(SlashOutcome::SubmitPrompt {
                    banner: built.banner,
                    prompt: built.prompt,
                })
            }
            SlashCommand::SecurityReview(args) => {
                if has_active_turn {
                    anyhow::bail!(
                        "cannot start /security-review while a turn is running; wait or cancel first"
                    );
                }
                let req = crate::interactive::review::parse_interactive_review_args(args.as_deref());
                let built =
                    crate::interactive::review::build_security_review_prompt(&self.workdir, &req)?;
                Ok(SlashOutcome::SubmitPrompt {
                    banner: built.banner,
                    prompt: built.prompt,
                })
            }
            SlashCommand::Doctor => Ok(SlashOutcome::Output(format_doctor_text(
                self.locale,
                &self.profile,
                &self.qioqio_home,
                &ScannerEnv::from_env(),
            ))),
            SlashCommand::Ps => {
                use std::fmt::Write as _;
                let mut out = String::new();
                let turn_state = if has_active_turn { "running" } else { "idle" };
                let _ = writeln!(out, "Active turn: {turn_state} (session={})", self.session_id.as_str());
                let _ = writeln!(out, "Subagent lanes ({}):", self.hud.lanes.len());
                if self.hud.lanes.is_empty() {
                    let _ = writeln!(out, "  (none)");
                } else {
                    for lane in &self.hud.lanes {
                        let focused = if self.hud.focused_lane.as_deref() == Some(lane.role_label.as_str()) {
                            " [focused]"
                        } else {
                            ""
                        };
                        let _ = writeln!(out, "  - {}{focused}: {}", lane.role_label, lane.status);
                    }
                }
                if let Ok(intents) = self.base_ctx.blackboard.list_intents().await
                    && !intents.is_empty()
                {
                    let _ = writeln!(out, "Intent locks ({}):", intents.len());
                    for claim in intents {
                        let _ = writeln!(out, "  - {} (owner={}, lease={}s)", claim.key, claim.owner, claim.lease_secs);
                    }
                }
                Ok(SlashOutcome::Output(out.trim_end().to_owned()))
            }
            SlashCommand::Mcp => {
                use std::fmt::Write as _;
                let snap = self.telemetry.collect(None).await;
                let servers = &snap.tools_and_mcp.mcp_servers;
                if servers.is_empty() {
                    return Ok(SlashOutcome::Output(
                        "No MCP servers configured in the active profile or .mcp.json.".to_owned(),
                    ));
                }
                let mut out = format!("MCP servers ({}):\n", servers.len());
                for srv in servers {
                    let tools_preview = if srv.tools.is_empty() {
                        "(no tools)".to_owned()
                    } else {
                        let preview: Vec<&str> = srv.tools.iter().take(6).map(String::as_str).collect();
                        let more = srv.tools.len().saturating_sub(preview.len());
                        if more > 0 {
                            format!("{} (+{more} more)", preview.join(", "))
                        } else {
                            preview.join(", ")
                        }
                    };
                    let _ = writeln!(
                        out,
                        "  - {} [{}] · {} tools · ~{} tok · {}",
                        srv.name, srv.status, srv.tool_count, srv.estimated_tokens, tools_preview
                    );
                }
                Ok(SlashOutcome::Output(out.trim_end().to_owned()))
            }
            SlashCommand::Permissions(arg) => {
                let status = self.persistent_sandbox.sandbox_status();
                let sb_name = match status.mode {
                    qioqio_sandbox::SandboxMode::Guard => "guard",
                    qioqio_sandbox::SandboxMode::StrictUntrusted => "strict",
                    qioqio_sandbox::SandboxMode::Off => "off",
                };
                let Some(raw) = arg.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                    let mode_label = if self.plan_plugin.is_active() {
                        "plan (read-only)"
                    } else {
                        match self.interaction_mode {
                            crate::interactive::mode_switch::InteractionMode::Auto => "auto",
                            crate::interactive::mode_switch::InteractionMode::PlanMode => "plan (read-only)",
                            _ => "act",
                        }
                    };
                    return Ok(SlashOutcome::Output(format!(
                        "Permissions: mode={mode_label}, sandbox={sb_name} ({})\nPresets:\n  /permissions read-only          Plan mode (no edits) + guard sandbox\n  /permissions workspace-write    Act mode (confirm edits) + guard sandbox\n  /permissions full-auto          Auto mode (autonomous edits) + guard sandbox\n  /permissions danger-full-access Auto mode + sandbox off (high risk)",
                        status.backend
                    )));
                };
                let key = raw.to_ascii_lowercase();
                let (target_mode, target_sb, label) = match key.as_str() {
                    "read-only" | "readonly" | "ro" => (
                        "plan",
                        qioqio_sandbox::SandboxMode::Guard,
                        "read-only (plan + guard sandbox)",
                    ),
                    "workspace-write" | "write" | "act" => (
                        "act",
                        qioqio_sandbox::SandboxMode::Guard,
                        "workspace-write (act + guard sandbox)",
                    ),
                    "full-auto" | "auto" => (
                        "auto",
                        qioqio_sandbox::SandboxMode::Guard,
                        "full-auto (auto + guard sandbox)",
                    ),
                    "danger-full-access" | "danger" => (
                        "auto",
                        qioqio_sandbox::SandboxMode::Off,
                        "danger-full-access (auto + sandbox off)",
                    ),
                    _ => anyhow::bail!(
                        "unknown permissions preset '{raw}'; expected read-only | workspace-write | full-auto | danger-full-access"
                    ),
                };
                let sb_status = self.persistent_sandbox.set_sandbox_mode(target_sb);
                self.telemetry.set_sandbox_mode(match target_sb {
                    qioqio_sandbox::SandboxMode::Guard => "guard",
                    qioqio_sandbox::SandboxMode::StrictUntrusted => "strict",
                    qioqio_sandbox::SandboxMode::Off => "off",
                });
                self.emit(ControllerEvent::SandboxStatusChanged(sb_status));
                let _ = self.execute_mode_slash(Some(target_mode), has_active_turn).await?;
                Ok(SlashOutcome::Output(format!("Permissions preset applied: {label}.")))
            }
            SlashCommand::Provider => Ok(SlashOutcome::Output(format_provider_text(
                self.locale,
                &self.profile,
                &self.qioqio_home,
                &ScannerEnv::from_env(),
            ))),
            SlashCommand::ProviderSwitch(raw) => {
                self.execute_provider_slash(&raw, has_active_turn).await
            }
            SlashCommand::Model(args) => self.execute_model_slash(&args, has_active_turn).await,
            SlashCommand::Effort(arg) => {
                self.execute_effort_slash(arg.as_deref(), has_active_turn).await
            }
            SlashCommand::Settings(tail) => self.execute_settings_slash(&tail, has_active_turn).await,
            SlashCommand::Plugins(args) => self.execute_plugins_slash(&args, has_active_turn).await,
            SlashCommand::ApplySettingsDiff(diff) => {
                self.apply_nl_diff(diff, has_active_turn).await
            }
            SlashCommand::Login(args) => {
                let res = execute_login_args(&args, &self.qioqio_home, self.locale, &ScannerEnv::from_env())?;
                self.register_secrets(res.added_secrets).await;
                if let Some(prov) = res.configured_provider {
                    self.apply_runtime_updates(Some(prov), None, None);
                }
                if self.mock_script.is_none() {
                    self.clear_native_role_executors();
                }
                Ok(SlashOutcome::Output(res.message))
            }
            SlashCommand::Logout(prov) => {
                let msg = execute_logout_arg(prov.as_deref(), &self.qioqio_home, self.locale)?;
                if self.mock_script.is_none() {
                    self.clear_native_role_executors();
                }
                Ok(SlashOutcome::Output(msg))
            }
            SlashCommand::ApplySetup {
                locale,
                secrets,
                chosen_provider,
                chosen_model,
                chosen_scenario,
            } => {
                self.set_active_locale(locale);
                self.register_secrets(secrets).await;
                self.apply_runtime_updates(chosen_provider, chosen_model, chosen_scenario);
                if self.mock_script.is_none() {
                    self.clear_native_role_executors();
                }
                Ok(SlashOutcome::Output(format!(
                    "{} {}",
                    tr(locale, TextKey::LangSwitchedPrefix),
                    locale.code()
                )))
            }
            SlashCommand::TreeRollback(target) => {
                if has_active_turn {
                    bail!("cannot run mutating slash command while a turn is running; cancel the active turn first");
                }
                let res = rollback_session_tree(
                    self.base_ctx.session.as_ref(),
                    &self.history_plugin.history_handle(),
                    &target,
                    &self.profile.scenario.id,
                    &self.effective_default_role,
                    &self.default_model,
                )
                .await?;
                self.metrics = res.metrics.clone();
                self.sync_metrics_snapshot();
                self.acp_needs_session_reset = true;
                Ok(SlashOutcome::HistorySynced {
                    notice: format!("Rolled back .head to event '{}'.", res.target_id),
                    entries: res.entries,
                    metrics: res.metrics,
                })
            }
            SlashCommand::Compact(target) => {
                if has_active_turn {
                    bail!("cannot run mutating slash command while a turn is running; cancel the active turn first");
                }
                Ok(SlashOutcome::Output(self.run_compact(target).await?))
            }
            SlashCommand::Hud(_)
            | SlashCommand::Rewind { .. }
            | SlashCommand::Sandbox(_)
            | SlashCommand::New
            | SlashCommand::Resume(_)
            | SlashCommand::Fork(_)
            | SlashCommand::Rename(_)
            | SlashCommand::Init { .. }
            | SlashCommand::Export(_)
            | SlashCommand::Memory(_)
            | SlashCommand::AddDir(_)
            | SlashCommand::Todos(_)
            | SlashCommand::Schedule(_)
            | SlashCommand::Skills(_)
            | SlashCommand::Hooks
            | SlashCommand::Copy
            | SlashCommand::Distill(_)
            | SlashCommand::ConfirmDistill(_)
            | SlashCommand::BbWrite { .. }
            | SlashCommand::History(_)
            | SlashCommand::Seed(_)
            | SlashCommand::Plan(_)
            | SlashCommand::Approve
            | SlashCommand::Mode(_)
            | SlashCommand::Scenario(_)
            | SlashCommand::Undo
            | SlashCommand::Focus(_)
            | SlashCommand::Kill(_)
            | SlashCommand::Spawn(_)
            | SlashCommand::Team(_)
            | SlashCommand::Retest(_)
            | SlashCommand::Graph
            | SlashCommand::Detach
            // v0.7.0 evolution commands route through the same UX dispatcher;
            // each handler enforces its own active-turn rejection.
            | SlashCommand::Curate(_)
            | SlashCommand::ConfirmCurate(_)
            | SlashCommand::Goal(_)
            | SlashCommand::ConfirmSkillPatch(_) => self.run_ux_slash(cmd, has_active_turn).await,
            _ => unreachable!("readonly slash handled above"),
        }
    }

    pub(super) async fn apply_settings_changes(&mut self, changes: &[SettingsChange]) -> Result<String> {
        let mut cand_profile = self.profile.clone();
        let mut cand_aux = self.user_aux.clone();
        let mut cand_locale = self.locale;
        let apply_res =
            apply_changes_to_candidate(changes, &mut cand_profile, &mut cand_aux, &mut cand_locale)
                .map_err(|e| anyhow!(e))?;

        persist_changes_to_scope(
            changes,
            &cand_profile,
            &cand_aux,
            cand_locale,
            &self.qioqio_home,
            &self.workdir,
            self.persist_user_config,
        )?;

        let prev_locale = self.locale;
        self.profile = cand_profile;
        self.user_aux = cand_aux;
        // Live-toggle: disabling self-heal drops any armed retry cycle immediately.
        if !session_repair::self_heal_enabled(&self.user_aux)
            && self.heal.take().is_some()
        {
            self.emit(ControllerEvent::SystemNotice(
                tr(self.locale, TextKey::SelfHealCancelled).to_owned(),
            ));
        }
        self.sync_untrusted_repo();
        self.hud.enabled = self.user_aux.hud_enabled.unwrap_or(true);
        if cand_locale != prev_locale {
            self.set_active_locale(cand_locale);
        }

        if apply_res.sync_budget {
            let _ = self
                .base_ctx
                .session
                .set_budget_limits(self.profile.safety.budget.to_budget_limits())
                .await;
        }

        self.rebuild_runtime_handles(
            apply_res.reset_prefix,
            apply_res.rebuild_sandbox,
            apply_res.rebuild_blackboard,
            apply_res.rebuild_executors,
            apply_res.rebuild_plugins,
        )
        .await?;

        self.emit_settings_synced();
        self.emit_hud_updated();
        for w in &apply_res.warnings {
            self.emit(ControllerEvent::SystemNotice(w.clone()));
        }

        let mut out = String::new();
        for ch in changes {
            let _ = writeln!(
                out,
                "Updated {}: {} -> {} [{}] [{}]",
                ch.key,
                ch.old_value,
                ch.new_value,
                ch.kv_impact.badge(self.locale),
                ch.scope.label(self.locale)
            );
        }
        for w in &apply_res.warnings {
            let _ = writeln!(out, "! {w}");
        }
        Ok(out.trim_end().to_owned())
    }

    pub(super) async fn execute_settings_slash(
        &mut self,
        tail: &str,
        has_active_turn: bool,
    ) -> Result<SlashOutcome> {
        let trimmed = tail.trim();
        if trimmed.is_empty() {
            return Ok(SlashOutcome::Output(format_settings_text(
                self.locale,
                &self.profile,
                &self.user_aux,
                self.active_scope,
            )));
        }
        if has_active_turn {
            bail!("{}", tr(self.locale, TextKey::SettingsActiveTurnRejected));
        }

        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts[0].eq_ignore_ascii_case("scope") {
            let Some(raw_scope) = parts.get(1) else {
                bail!("usage: /settings scope <session|user|project>");
            };
            let Some(scope) = SettingScope::parse(raw_scope) else {
                bail!("invalid scope '{raw_scope}' (expected session | user | project)");
            };
            self.active_scope = scope;
            self.emit_settings_synced();
        self.emit_hud_updated();
            return Ok(SlashOutcome::Output(format!(
                "{} {}",
                tr(self.locale, TextKey::SettingsScopeUpdatedPrefix),
                scope.label(self.locale)
            )));
        }

        if parts[0].eq_ignore_ascii_case("set") {
            let mut idx = 1usize;
            let mut requested_scope: Option<SettingScope> = None;
            if idx < parts.len() {
                if parts[idx].eq_ignore_ascii_case("--scope") {
                    let Some(raw_scope) = parts.get(idx + 1) else {
                        bail!("usage: /settings set [--scope <session|user|project>] <key> <value>");
                    };
                    let Some(parsed) = SettingScope::parse(raw_scope) else {
                        bail!("invalid scope '{raw_scope}' (expected session | user | project)");
                    };
                    requested_scope = Some(parsed);
                    idx += 2;
                } else if let Some(raw_scope) = parts[idx].strip_prefix("--scope=") {
                    let Some(parsed) = SettingScope::parse(raw_scope) else {
                        bail!("invalid scope '{raw_scope}' (expected session | user | project)");
                    };
                    requested_scope = Some(parsed);
                    idx += 1;
                }
            }
            if parts.len() < idx + 2 {
                bail!("usage: /settings set [--scope <session|user|project>] <key> <value>");
            }
            let key = parts[idx];
            let val = parts[idx + 1..].join(" ");
            let target_scope = requested_scope.unwrap_or(self.active_scope);
            let ch = build_setting_change(
                key,
                &val,
                &self.profile,
                &self.user_aux,
                target_scope,
                self.locale,
            )
            .map_err(|e| anyhow!(e))?;
            let prev_scope = self.active_scope;
            self.active_scope = target_scope;
            match self.apply_settings_changes(&[ch]).await {
                Ok(msg) => return Ok(SlashOutcome::Output(msg)),
                Err(err) => {
                    self.active_scope = prev_scope;
                    return Err(err);
                }
            }
        }

        if parts.len() == 1 && let Some((k, v)) = parts[0].split_once('=') {
            let ch = build_setting_change(
                k,
                v,
                &self.profile,
                &self.user_aux,
                self.active_scope,
                self.locale,
            )
            .map_err(|e| anyhow!(e))?;
            let msg = self.apply_settings_changes(&[ch]).await?;
            return Ok(SlashOutcome::Output(msg));
        }

        match parse_nl_settings_with_context(
            trimmed,
            &self.profile,
            &self.user_aux,
            self.active_scope,
            self.locale,
        ) {
            Ok(diff) => Ok(SlashOutcome::ConfirmNlDiff(diff)),
            Err(det_err) => {
                if !is_offline_env()
                    && self.mock_script.is_none()
                    && !det_err.contains("API")
                    && !det_err.contains("must be > 0")
                    && let Ok(diff) = self.assist_nl_settings_with_llm(trimmed).await
                {
                    return Ok(SlashOutcome::ConfirmNlDiff(diff));
                }
                bail!("{det_err}")
            }
        }
    }

    async fn assist_nl_settings_with_llm(&self, instruction: &str) -> Result<PendingSettingsDiff> {
        let Some((llm, _)) = self.role_llms.get(&self.effective_default_role) else {
            bail!("no active live LLM for NL settings assist");
        };
        let req = LlmRequest {
            model: self.default_model.clone(),
            static_system_prefix: "Return ONLY a JSON array of {\"key\":\"...\",\"value\":\"...\"} objects for valid qioqio settings.".to_owned(),
            messages: vec![ChatMessage::user(instruction.to_owned())],
            tools: Vec::new(),
            visible_tool_mask: None,
            temperature: Some(0.0),
            max_tokens: Some(256),
            reasoning_effort: Some(ReasoningEffort::Low),
            cache_hint: None,
            timeout_ms: Some(15_000),
        };
        let resp = llm.complete(req).await?;
        let pairs: Vec<serde_json::Value> = serde_json::from_str(resp.content.trim())?;
        let mut changes = Vec::new();
        for item in pairs {
            if let (Some(k), Some(v)) = (
                item.get("key").and_then(|v| v.as_str()),
                item.get("value").and_then(|v| v.as_str()),
            ) {
                let ch = build_setting_change(
                    k,
                    v,
                    &self.profile,
                    &self.user_aux,
                    self.active_scope,
                    self.locale,
                )
                .map_err(|e| anyhow!(e))?;
                changes.push(ch);
            }
        }
        if changes.is_empty() {
            bail!("{}", tr(self.locale, TextKey::NlUnsupportedErr));
        }
        Ok(PendingSettingsDiff {
            instruction: instruction.to_owned(),
            changes,
        })
    }

    pub(super) async fn execute_plugins_slash(
        &mut self,
        args: &[String],
        has_active_turn: bool,
    ) -> Result<SlashOutcome> {
        if args.is_empty() {
            return Ok(SlashOutcome::Output(format_plugins_text(
                self.locale,
                &self.profile,
                self.active_scope,
            )));
        }
        if has_active_turn {
            bail!("{}", tr(self.locale, TextKey::SettingsActiveTurnRejected));
        }
        let (op, raw_id) = match args {
            [op, id] => (op.to_ascii_lowercase(), id.as_str()),
            [id] => ("toggle".to_owned(), id.as_str()),
            _ => bail!("usage: /plugins [toggle|enable|disable <plugin_id>]"),
        };
        let Some(pid) = resolve_plugin_id(raw_id) else {
            bail!("{} '{raw_id}'", tr(self.locale, TextKey::PluginsUnknownPrefix));
        };
        if !KNOWN_PLUGIN_IDS.contains(&pid) {
            bail!("{} '{raw_id}'", tr(self.locale, TextKey::PluginsUnknownPrefix));
        }
        let ch = match op.as_str() {
            "toggle" => toggle_setting_change(pid, &self.profile, &self.user_aux, self.active_scope, self.locale)
                .map_err(|e| anyhow!(e))?,
            "enable" | "on" => build_setting_change(pid, "true", &self.profile, &self.user_aux, self.active_scope, self.locale)
                .map_err(|e| anyhow!(e))?,
            "disable" | "off" => build_setting_change(pid, "false", &self.profile, &self.user_aux, self.active_scope, self.locale)
                .map_err(|e| anyhow!(e))?,
            _ => bail!("usage: /plugins [toggle|enable|disable <plugin_id>]"),
        };
        let msg = self.apply_settings_changes(&[ch]).await?;
        Ok(SlashOutcome::Output(msg))
    }

}

mod settings_exec;
