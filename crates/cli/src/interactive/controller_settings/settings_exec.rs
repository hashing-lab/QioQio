use super::*;

impl ActorState {
    pub(super) async fn execute_model_slash(
        &mut self,
        args: &[String],
        has_active_turn: bool,
    ) -> Result<SlashOutcome> {
        if args.is_empty() {
            let eff = self
                .profile
                .model
                .reasoning_effort
                .unwrap_or(ReasoningEffort::Medium);
            let env = if cfg!(test) {
                ScannerEnv::default()
            } else {
                ScannerEnv::from_env()
            };
            let discovered = collect_local_model_candidates(
                &self.profile,
                &self.user_aux,
                &self.qioqio_home,
                &env,
                &[],
            );
            let preview: Vec<String> = discovered
                .iter()
                .take(16)
                .map(|m| format!("  - {} ({}, {})", m.model_id, m.provider, m.source_label))
                .collect();
            return Ok(SlashOutcome::Output(format!(
                "{} {} (provider: {}, effort: {})\n{}\nusage: /model <name> | /model --save <name>",
                tr(self.locale, TextKey::ModelCurrentPrefix),
                self.default_model,
                self.profile.model.provider,
                effort_label(eff),
                preview.join("\n")
            )));
        }
        if has_active_turn {
            bail!("{}", tr(self.locale, TextKey::SettingsActiveTurnRejected));
        }

        let mut save_global = false;
        let mut import_agent = false;
        let mut provider_override: Option<String> = None;
        let mut effort_override: Option<ReasoningEffort> = None;
        let mut name_parts: Vec<String> = Vec::new();
        let mut i = 0usize;
        while i < args.len() {
            let tok = args[i].as_str();
            if tok == "--save" || (i == 0 && tok.eq_ignore_ascii_case("save")) {
                save_global = true;
            } else if tok == "--import-agent" {
                import_agent = true;
            } else if tok == "--provider" && i + 1 < args.len() {
                let p = canonical_provider_name(&args[i + 1]);
                if !p.is_empty() {
                    provider_override = Some(p);
                }
                i += 1;
            } else if tok == "--effort" && i + 1 < args.len() {
                effort_override = parse_effort(&args[i + 1]);
                i += 1;
            } else {
                name_parts.push(args[i].clone());
            }
            i += 1;
        }

        let raw_joined = name_parts.join(" ");
        let mut model_trimmed = raw_joined.trim();
        if model_trimmed.len() >= 2
            && ((model_trimmed.starts_with('"') && model_trimmed.ends_with('"'))
                || (model_trimmed.starts_with('\'') && model_trimmed.ends_with('\'')))
        {
            model_trimmed = model_trimmed[1..model_trimmed.len() - 1].trim();
        }
        if model_trimmed.is_empty() {
            bail!("{}", tr(self.locale, TextKey::ModelEmptyRejected));
        }
        let model = model_trimmed.to_owned();

        if let Some(ref target_prov) = provider_override
            && (import_agent || !cfg!(test))
        {
            let env = ScannerEnv::from_env();
            let added = auto_import_agent_credential(
                &self.qioqio_home,
                target_prov,
                &model,
                import_agent,
                &env,
            );
            if !added.is_empty() {
                self.register_secrets(added).await;
            }
        }

        if let Some(eff) = effort_override {
            self.profile.model.reasoning_effort = Some(eff);
            self.profile.model.reasoning_sandwich.execution = eff;
            self.profile
                .roles
                .entry(self.effective_default_role.clone())
                .or_default()
                .reasoning_effort = Some(eff);
        }
        if let Some(rb) = self.profile.roles.get_mut(&self.effective_default_role)
            && rb.model.is_some()
        {
            rb.model = Some(model.clone());
        }
        push_recent_model(&mut self.user_aux.recent_models, &model);
        let switching_provider = provider_override
            .as_deref()
            .is_some_and(|p| p != self.profile.model.provider);
        self.apply_runtime_updates(provider_override.clone(), Some(model.clone()), None);
        if (switching_provider || import_agent) && self.mock_script.is_none() {
            self.clear_native_role_executors();
        }

        if save_global && self.persist_user_config {
            let eff = self
                .profile
                .model
                .reasoning_effort
                .unwrap_or(ReasoningEffort::Medium);
            if let Some(prov) = &provider_override {
                let _ = update_user_config(&self.qioqio_home, |tbl| {
                    set_toml_subtable_value(
                        tbl,
                        "model",
                        "provider",
                        toml::Value::String(prov.clone()),
                    );
                });
            }
            persist_global_model_defaults(
                &self.qioqio_home,
                &model,
                eff,
                &self.user_aux.recent_models,
            )?;
            return Ok(SlashOutcome::Output(format!(
                "{} {model} ({})",
                tr(self.locale, TextKey::ModelSavedGlobalPrefix),
                effort_label(eff)
            )));
        }

        Ok(SlashOutcome::Output(format!(
            "{} {model} ({})",
            tr(self.locale, TextKey::ModelUpdatedSessionPrefix),
            self.profile.model.provider
        )))
    }

    pub(super) async fn execute_effort_slash(
        &mut self,
        arg: Option<&str>,
        has_active_turn: bool,
    ) -> Result<SlashOutcome> {
        let current = self
            .profile
            .model
            .reasoning_effort
            .unwrap_or(ReasoningEffort::Medium);
        let Some(raw) = arg.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(SlashOutcome::Output(format!(
                "{} {}",
                tr(self.locale, TextKey::EffortCurrentPrefix),
                effort_label(current)
            )));
        };
        if has_active_turn {
            bail!("{}", tr(self.locale, TextKey::SettingsActiveTurnRejected));
        }
        let Some(eff) = parse_effort(raw) else {
            bail!("{} '{raw}'", tr(self.locale, TextKey::EffortInvalidPrefix));
        };
        self.profile.model.reasoning_effort = Some(eff);
        self.profile.model.reasoning_sandwich.execution = eff;
        self.profile
            .roles
            .entry(self.effective_default_role.clone())
            .or_default()
            .reasoning_effort = Some(eff);
        self.enriching_session.sync_from_profile(&self.profile);
        if let Some(rp) = &self.runtime_policy {
            rp.sync_profile(self.profile.clone());
        }
        self.emit_settings_synced();
        self.emit_hud_updated();
        Ok(SlashOutcome::Output(format!(
            "{} {}",
            tr(self.locale, TextKey::EffortUpdatedPrefix),
            effort_label(eff)
        )))
    }

    pub(super) async fn execute_provider_slash(
        &mut self,
        raw: &str,
        has_active_turn: bool,
    ) -> Result<SlashOutcome> {
        if has_active_turn {
            bail!("{}", tr(self.locale, TextKey::SettingsActiveTurnRejected));
        }
        let canon = canonical_provider_name(raw);
        let env = ScannerEnv::from_env();
        let creds = load_credentials(&self.qioqio_home).unwrap_or_default();
        let report = scan_host_credentials(&env);
        let known = BUILTIN_PROVIDERS.contains(&canon.as_str())
            || creds.providers.contains_key(&canon)
            || report.credentials.iter().any(|c| c.provider == canon);
        if canon.is_empty() || !known {
            bail!("{} '{raw}'", tr(self.locale, TextKey::ProviderUnknownPrefix));
        }
        self.apply_runtime_updates(Some(canon.clone()), None, None);
        if self.mock_script.is_none() {
            self.clear_native_role_executors();
        }
        Ok(SlashOutcome::Output(format!(
            "{} {canon} (model: {})",
            tr(self.locale, TextKey::ProviderSwitchedPrefix),
            self.default_model
        )))
    }

    pub(super) async fn apply_nl_diff(&mut self, diff: PendingSettingsDiff, has_active_turn: bool) -> Result<SlashOutcome> {
        if has_active_turn {
            bail!("{}", tr(self.locale, TextKey::SettingsActiveTurnRejected));
        }
        let msg = self.apply_settings_changes(&diff.changes).await?;
        Ok(SlashOutcome::Output(msg))
    }

    pub(super) fn _unused_diff_fmt_guard(diff: &PendingSettingsDiff, locale: crate::i18n::Locale) -> String {
        format_nl_diff_text(diff, locale)
    }
}
